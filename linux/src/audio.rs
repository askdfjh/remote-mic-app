//! PulseAudio/PipeWire 虚拟麦克风输出。
//!
//! 原理：加载 module-null-sink 作为「遥控器麦克风」设备，把解码后的 PCM 写进
//! 该 sink；应用把「Monitor of Xiaomi-Remote-Mic」选作麦克风即可收音。
//! PipeWire 的 pulse 兼容层同样支持（Ubuntu 24.04 默认桌面即 PipeWire）。

use anyhow::{anyhow, Context, Result};
use libpulse_binding::channelmap::Map;
use libpulse_binding::def::BufferAttr;
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_simple_binding::Simple;
use std::process::Command;

pub const SINK_NAME: &str = "xiaomi_remote_mic";

/// 确保虚拟 sink 存在（幂等）。
pub fn ensure_virtual_sink() -> Result<()> {
    let exists = Command::new("pactl")
        .args(["list", "short", "sinks"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(SINK_NAME))
        .unwrap_or(false);
    if !exists {
        let status = Command::new("pactl")
            .args([
                "load-module",
                "module-null-sink",
                &format!("sink_name={SINK_NAME}"),
                "sink_properties=device.description=Xiaomi-Remote-Mic",
            ])
            .status()
            .context("执行 pactl 失败（需要 PulseAudio/PipeWire 会话）")?;
        if !status.success() {
            anyhow::bail!("加载 module-null-sink 失败");
        }
        log::info!("已创建虚拟声卡 {SINK_NAME}（麦克风源：{SINK_NAME}.monitor）");
    } else {
        log::info!("虚拟声卡 {SINK_NAME} 已存在");
    }
    Ok(())
}

/// 16 kHz 单声道 S16LE 写入通道。
pub struct AudioOut {
    simple: Simple,
    sample_rate: u32,
}

impl AudioOut {
    pub fn new(sample_rate: u32) -> Result<Self> {
        let spec = Spec {
            format: Format::S16le,
            channels: 1,
            rate: sample_rate,
        };
        let simple = Simple::new(
            None,                                  // 默认服务器
            "xiaomi-remote-mic",                   // 客户端应用名
            Direction::Playback,                   // 播放方向（写入 sink）
            Some(SINK_NAME),                       // 写入虚拟 sink
            "Xiaomi Remote Voice",                 // 流名
            &spec,
            None::<&Map>,
            None::<&BufferAttr>,
        )
        .map_err(|e| anyhow!("连接 PulseAudio 失败: {e}"))?;
        Ok(Self { simple, sample_rate })
    }

    /// 写入一帧解码后的样本；8 kHz 输入自动倍频到目标采样率。
    pub fn write(&mut self, samples: &[i16]) -> Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        let buf: Vec<u8> = if self.sample_rate == 16_000 {
            let mut out = Vec::with_capacity(samples.len() * 2);
            for s in samples {
                out.extend_from_slice(&s.to_le_bytes());
            }
            out
        } else {
            let mut out = Vec::with_capacity(samples.len() * 4);
            for &s in samples {
                out.extend_from_slice(&s.to_le_bytes());
                out.extend_from_slice(&s.to_le_bytes());
            }
            out
        };
        self.simple
            .write(&buf)
            .map_err(|e| anyhow!("写入音频失败: {e}"))
    }
}
