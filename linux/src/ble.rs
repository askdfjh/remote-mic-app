//! BLE 连接与 ATVV 会话（基于 bluer/BlueZ）。
//!
//! 时序：发现并连接遥控器 → 找到 ATVV 服务 → 订阅 Audio/Control 通知 →
//! 写能力请求 → 处理 Control 通知 → PTT 按下时开麦、松开时关麦 →
//! 音频帧累积 → ADPCM 解码 → 写入虚拟麦克风。

use crate::adpcm::{postprocess, AdpcmDecoder, FrameAccumulator};
use crate::atvv::{self, Capabilities, ControlMessage};
use crate::audio::AudioOut;
use crate::keys::PttEvent;
use anyhow::{anyhow, Context, Result};
use bluer::gatt::remote::{Characteristic, CharacteristicWriteRequest};
use bluer::gatt::WriteOp;
use bluer::{Adapter, AdapterEvent, Device, Session};
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;

pub struct BleConfig {
    pub name_substring: String,
    pub gain_db: f64,
}

struct BridgeState {
    caps: Option<Capabilities>,
    streaming: bool,
    session_id: u8,
    mic_opened: bool,
    accumulator: FrameAccumulator,
    decoder: AdpcmDecoder,
    pending_sync: Option<(i16, u8)>,
    last_stop_at: Option<std::time::Instant>,
}

impl BridgeState {
    fn new() -> Self {
        Self {
            caps: None,
            streaming: false,
            session_id: 0,
            mic_opened: false,
            accumulator: FrameAccumulator::default(),
            decoder: AdpcmDecoder::new(),
            pending_sync: None,
            last_stop_at: None,
        }
    }
}

pub struct RemoteBridge {
    _session: Arc<Session>,
    #[allow(dead_code)]
    adapter: Adapter,
    device: Device,
    transmit: Characteristic,
    audio: Characteristic,
    control: Characteristic,
    state: BridgeState,
    audio_out: AudioOut,
    gain_db: f64,
}

async fn find_characteristic(
    device: &Device,
    service_uuid: &str,
    char_uuid: &str,
) -> Result<Characteristic> {
    let target_service: bluer::Uuid = service_uuid.parse()?;
    let target_char: bluer::Uuid = char_uuid.parse()?;
    for service in device.services().await? {
        if service.uuid().await? != target_service {
            continue;
        }
        for ch in service.characteristics().await? {
            if ch.uuid().await? == target_char {
                return Ok(ch);
            }
        }
    }
    anyhow::bail!("未找到特征 {char_uuid}");
}

async fn read_model_number(device: &Device) -> Option<String> {
    for service in device.services().await.ok()? {
        for ch in service.characteristics().await.ok()? {
            if let Ok(uuid) = ch.uuid().await {
                if uuid.to_string().to_lowercase().starts_with("00002a24") {
                    if let Ok(bytes) = ch.read().await {
                        return Some(String::from_utf8_lossy(&bytes).to_string());
                    }
                }
            }
        }
    }
    None
}

impl RemoteBridge {
    pub async fn connect(config: &BleConfig) -> Result<Self> {
        let session = Arc::new(Session::new().await.context("创建 BlueZ 会话失败")?);
        let adapter = session.default_adapter().await?;
        adapter.set_powered(true).await?;

        log::info!("扫描遥控器（名称含「{}」）…", config.name_substring);
        let discovery = adapter
            .discover_devices()
            .await
            .context("启动 BLE 扫描失败")?;
        let mut discovery = pin!(discovery);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut device: Option<Device> = None;
        while tokio::time::Instant::now() < deadline {
            tokio::select! {
                evt = discovery.next() => {
                    match evt {
                        Some(AdapterEvent::DeviceAdded(addr)) => {
                            if let Ok(dev) = adapter.device(addr) {
                                if let Ok(Some(name)) = dev.name().await {
                                    log::debug!("发现设备: {name}");
                                    if name.contains(&config.name_substring) {
                                        device = Some(dev);
                                        break;
                                    }
                                }
                            }
                        }
                        Some(_) => {}
                        None => break,
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
        }
        let device = device.ok_or_else(|| {
            anyhow!("未找到遥控器。请确认：1) 遥控器已开机并靠近电脑；2) 若从未配对，长按「主页+菜单」进入配对模式")
        })?;
        let name = device.name().await?.unwrap_or_default();
        log::info!("找到遥控器: {name}，连接中…");
        device.connect().await.context("BLE 连接失败")?;
        log::info!("BLE 已连接");

        let transmit = find_characteristic(&device, atvv::SERVICE_UUID, atvv::TRANSMIT_UUID).await?;
        let audio = find_characteristic(&device, atvv::SERVICE_UUID, atvv::AUDIO_UUID).await?;
        let control = find_characteristic(&device, atvv::SERVICE_UUID, atvv::CONTROL_UUID).await?;

        // 若是 ARN9 固件（型号串含 ARN9），ADPCM 为低半字节优先
        let mut decoder = AdpcmDecoder::new();
        if let Some(model) = read_model_number(&device).await {
            log::info!("遥控器型号: {model}");
            if model.to_uppercase().contains("ARN9") {
                decoder.low_nibble_first = true;
                log::info!("检测到 ARN9 固件，切换为低半字节优先解码");
            }
        }

        let audio_out = AudioOut::new(16_000)?;

        Ok(Self {
            _session: session,
            adapter,
            device,
            transmit,
            audio,
            control,
            state: BridgeState::new(),
            audio_out,
            gain_db: config.gain_db,
        })
        .map(|mut b| {
            b.state.decoder = decoder;
            b
        })
    }

    async fn send(&self, data: &[u8]) -> Result<()> {
        // ATVV 命令一律 write-without-response
        let req = CharacteristicWriteRequest { op_type: WriteOp::Command, ..Default::default() };
        self.transmit
            .write_ext(data, &req)
            .await
            .with_context(|| format!("写入 Transmit 失败: {data:02X?}"))
    }

    async fn request_mic_open(&mut self) {
        let Some(caps) = self.state.caps else {
            log::warn!("能力未确认，忽略开麦请求");
            return;
        };
        if self.state.mic_opened || self.state.streaming {
            return;
        }
        let cmd = atvv::microphone_open(caps.version, caps.selected_codec);
        match self.send(&cmd).await {
            Ok(()) => {
                self.state.mic_opened = true;
                log::info!("MIC_OPEN 已发送（codec=0x{:02X}）", caps.selected_codec);
            }
            Err(e) => log::error!("MIC_OPEN 发送失败: {e}"),
        }
    }

    async fn request_mic_close(&mut self) {
        if !self.state.mic_opened && !self.state.streaming {
            return;
        }
        let version = self.state.caps.map(|c| c.version).unwrap_or(0x0100);
        let cmd = atvv::microphone_close(version, self.state.session_id);
        match self.send(&cmd).await {
            Ok(()) => log::info!("MIC_CLOSE 已发送 session={}", self.state.session_id),
            Err(e) => log::error!("MIC_CLOSE 发送失败: {e}"),
        }
        self.state.mic_opened = false;
        self.state.streaming = false;
        self.state.accumulator.reset();
        self.state.pending_sync = None;
    }

    fn reset_stream_state(&mut self) {
        self.state.accumulator.reset();
        self.state.pending_sync = None;
        self.state.decoder.reset(0, 0);
    }

    async fn handle_control(&mut self, data: &[u8]) {
        match atvv::parse_control(data) {
            ControlMessage::Capabilities(caps) => {
                if caps.sample_rate != 16_000 {
                    log::warn!("遥控器不支持 16kHz 编解码（codec=0x{:02X}），音质可能受限", caps.selected_codec);
                }
                log::info!(
                    "能力确认: version=0x{:04X} codec=0x{:02X} frame={}B ({} 样本/帧, 15ms)",
                    caps.version, caps.selected_codec, caps.frame_size, caps.frame_size * 2
                );
                self.state.caps = Some(caps);
            }
            ControlMessage::MicOpenRequest => {
                log::info!("遥控器请求开麦");
                self.request_mic_open().await;
            }
            ControlMessage::StreamStart { interaction, codec, session_id } => {
                let Some(caps) = self.state.caps else {
                    log::warn!("能力未确认，忽略音频流开始");
                    return;
                };
                let _ = interaction;
                let effective_codec = if codec != 0 { codec } else { caps.selected_codec };
                self.state.session_id = session_id;
                self.state.streaming = true;
                self.state.last_stop_at = None;
                self.reset_stream_state();
                let rate = if effective_codec == 0x02 { 16_000 } else { 8_000 };
                log::info!("音频流开始 session={session_id} codec=0x{effective_codec:02X} rate={rate}");
            }
            ControlMessage::StreamStop { timeout } => {
                if self.state.streaming {
                    log::info!("音频流结束（{}）", if timeout { "超时" } else { "松开语音键" });
                }
                self.state.streaming = false;
                self.state.mic_opened = false;
                self.state.last_stop_at = Some(std::time::Instant::now());
                self.state.accumulator.reset();
                self.state.pending_sync = None;
            }
            ControlMessage::Sync { predictor, step_index } => {
                self.state.accumulator.reset();
                self.state.pending_sync = Some((predictor, step_index));
            }
            ControlMessage::Other(op) => {
                log::debug!("未处理的控制指令 0x{op:02X}");
            }
        }
    }

    async fn handle_audio(&mut self, data: &[u8]) {
        if !self.state.streaming {
            // 0.3 秒内的音频属于上一会话尾巴，丢弃
            if let Some(t) = self.state.last_stop_at {
                if t.elapsed() < Duration::from_millis(300) {
                    return;
                }
            }
            log::info!("收到音频但流未标记开始，隐式启动");
            self.state.streaming = true;
            self.reset_stream_state();
        }
        let Some(caps) = self.state.caps else { return };
        let frames = self.state.accumulator.append(data, caps.frame_size);
        for frame in frames {
            if let Some((predictor, step_index)) = self.state.pending_sync.take() {
                self.state.decoder.reset(predictor, step_index);
            }
            let decoded = self.state.decoder.decode(&frame);
            let samples = postprocess(&decoded, self.gain_db);
            if let Err(e) = self.audio_out.write(&samples) {
                log::error!("音频输出失败: {e}");
                break;
            }
        }
    }

    /// 主循环：并行处理 Audio/Control 通知与 PTT 事件，直到出错或收到停机信号。
    pub async fn run(
        mut self,
        mut ptt_rx: mpsc::Receiver<PttEvent>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        let control_stream = self
            .control
            .notify()
            .await
            .context("订阅 Control 通知失败")?;
        let audio_stream = self.audio.notify().await.context("订阅 Audio 通知失败")?;
        log::info!("Audio/Control 通知已订阅，发送能力请求…");

        // 发送能力请求（订阅完成后）
        self.send(&atvv::get_capabilities()).await?;

        let mut control_stream = std::pin::pin!(control_stream);
        let mut audio_stream = std::pin::pin!(audio_stream);

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        let _ = self.request_mic_close().await;
                        log::info!("收到退出信号，断开连接");
                        let _ = self.device.disconnect().await;
                        return Ok(());
                    }
                }
                Some(data) = control_stream.next() => {
                    self.handle_control(&data).await;
                }
                Some(data) = audio_stream.next() => {
                    self.handle_audio(&data).await;
                }
                Some(ptt) = ptt_rx.recv() => {
                    match ptt {
                        PttEvent::Press => self.request_mic_open().await,
                        PttEvent::Release => self.request_mic_close().await,
                    }
                }
            }
        }
    }
}
