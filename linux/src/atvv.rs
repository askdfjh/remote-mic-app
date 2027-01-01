//! ATVV 协议常量与报文构造/解析。
//! 协议细节提取自上游 SayAll（HD838A/remote-mic-app）的 ATVVProtocol.swift 与
//! XiaomiBluetoothBridge.swift，遵循 GPL-3.0。

use anyhow::{bail, Result};

pub const SERVICE_UUID: &str = "ab5e0001-5a21-4f05-bc7d-af01f617b664";
pub const TRANSMIT_UUID: &str = "ab5e0002-5a21-4f05-bc7d-af01f617b664";
pub const AUDIO_UUID: &str = "ab5e0003-5a21-4f05-bc7d-af01f617b664";
pub const CONTROL_UUID: &str = "ab5e0004-5a21-4f05-bc7d-af01f617b664";
#[allow(dead_code)]
pub const MODEL_UUID: &str = "00002a24-0000-1000-8000-00805f9b34fb"; // 0x2A24 设备型号

pub const DEFAULT_DEVICE_NAME: &str = "小米蓝牙语音遥控器";
pub const DEFAULT_FRAME_SIZE: usize = 120;

/// 能力请求（v1.0 报文），写到 Transmit 特征。
pub fn get_capabilities() -> [u8; 6] {
    [0x0A, 0x01, 0x00, 0x00, 0x03, 0x03]
}

/// 开麦。固件 >= 1.0 用两字节报文，旧固件附带编解码选择。
pub fn microphone_open(version: u16, codec: u8) -> Vec<u8> {
    if version >= 0x0100 {
        vec![0x0C, 0x00]
    } else {
        vec![0x0C, 0x00, codec]
    }
}

/// 关麦。固件 >= 1.0 带会话 ID。
pub fn microphone_close(version: u16, session_id: u8) -> Vec<u8> {
    if version >= 0x0100 {
        vec![0x0D, session_id]
    } else {
        vec![0x0D]
    }
}

/// 延长会话（仅 >= 1.0）。
#[allow(dead_code)]
pub fn microphone_extend(version: u16, session_id: u8) -> Option<Vec<u8>> {
    if version >= 0x0100 {
        Some(vec![0x0E, session_id])
    } else {
        None
    }
}

/// 遥控器上报的能力参数。
#[derive(Debug, Clone, Copy)]
pub struct Capabilities {
    pub version: u16,
    #[allow(dead_code)]
    pub codecs: u8,
    pub frame_size: usize,
    pub selected_codec: u8,
    pub sample_rate: u32,
}

/// 解析 Control 通道 opcode 0x0B 的能力响应。
pub fn parse_capabilities(data: &[u8]) -> Result<Capabilities> {
    if data.len() < 7 || data[0] != 0x0B {
        bail!("无效的能力响应（长度 {}，opcode {:?}）", data.len(), data.first());
    }
    let version = ((data[1] as u16) << 8) | data[2] as u16;
    let (codecs, _interaction) = if version >= 0x0100 {
        let mut c = data[3];
        if c == 0 && data.len() >= 9 && data[4] & 0x03 != 0 {
            c = data[4];
        }
        (c, data[4])
    } else {
        if data.len() < 9 {
            bail!("旧固件能力响应长度不足");
        }
        (data[4], 0u8)
    };
    let frame_size_raw = ((data[5] as usize) << 8) | data[6] as usize;
    let frame_size = if frame_size_raw == 0 { DEFAULT_FRAME_SIZE } else { frame_size_raw };
    let selected_codec = if codecs & 0x02 != 0 { 0x02 } else { 0x01 };
    let sample_rate = if selected_codec == 0x02 { 16_000 } else { 8_000 };
    Ok(Capabilities { version, codecs, frame_size, selected_codec, sample_rate })
}

/// Control 通道通知。
#[derive(Debug)]
pub enum ControlMessage {
    /// 0x0B 能力响应
    Capabilities(Capabilities),
    /// 0x08 遥控器请求开麦
    MicOpenRequest,
    /// 0x04 音频流开始（interaction, codec, session_id）
    StreamStart { interaction: u8, codec: u8, session_id: u8 },
    /// 0x00 音频流结束（true = 遥控器超时切断，false = 松开语音键）
    StreamStop { timeout: bool },
    /// 0x0A ADPCM 同步：predictor + step index，应用于下一个完整帧
    Sync { predictor: i16, step_index: u8 },
    /// 其他/未识别
    Other(u8),
}

pub fn parse_control(data: &[u8]) -> ControlMessage {
    let opcode = match data.first() {
        Some(&b) => b,
        None => return ControlMessage::Other(0xFF),
    };
    match opcode {
        0x0B => match parse_capabilities(data) {
            Ok(c) => ControlMessage::Capabilities(c),
            Err(_) => ControlMessage::Other(opcode),
        },
        0x08 => ControlMessage::MicOpenRequest,
        0x04 => ControlMessage::StreamStart {
            interaction: data.get(1).copied().unwrap_or(0),
            codec: data.get(2).copied().unwrap_or(0),
            session_id: data.get(3).copied().unwrap_or(0),
        },
        0x00 => ControlMessage::StreamStop { timeout: data.get(1).copied() == Some(0x08) },
        0x0A => {
            if data.len() >= 7 {
                let raw = ((data[4] as u16) << 8) | data[5] as u16;
                ControlMessage::Sync {
                    predictor: raw as i16,
                    step_index: data[6],
                }
            } else {
                ControlMessage::Other(opcode)
            }
        }
        _ => ControlMessage::Other(opcode),
    }
}
