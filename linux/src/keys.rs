//! evdev 遥控器按键处理：grab 设备、uinput 透传、手势检测、PTT 门控。
//!
//! - 语音键（F5）→ PTT 事件，抑制透传
//! - 未配置手势的键 → 通过 uinput 虚拟键盘原样透传（含连发）
//! - 配置了手势的键 → 单击/双击/长按检测，执行「启动命令」或「模拟组合键」
//! - grab 遥控器设备避免「透传键 + 内核原始键」双重输入

use crate::mapping::{self, Mapping};
use anyhow::{Context, Result};
use evdev::{AttributeSet, Device, EventType, InputEvent, Key};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc as tokio_mpsc;

#[derive(Debug, Clone, Copy)]
pub enum PttEvent {
    Press,
    Release,
}

const KEY_F5: u16 = 63; // 语音键 HID 键值
const DOUBLE_MS: u128 = 280; // 双击判定窗口
const LONG_MS: u128 = 600; // 长按判定阈值

/// 虚拟键盘要声明的按键集合：足够宽，覆盖透传与组合键注入。
fn virtual_keys() -> AttributeSet<Key> {
    let mut set = AttributeSet::new();
    let mut add = |c: u16| set.insert(Key::new(c));
    // 修饰键 + 常用编辑键
    for c in [29, 42, 56, 125, 28, 57, 15, 1, 14, 102, 107, 104, 109, 99] {
        add(c);
    }
    // 字母 / 数字
    for c in 2..=11 {
        add(c); // KEY_1..KEY_0
    }
    for c in 30..=56 {
        add(c); // KEY_A..KEY_Z
    }
    // 方向 + 翻页
    for c in [103, 108, 105, 106] {
        add(c);
    }
    // F1..F12
    for c in 58..=68 {
        add(c);
    }
    for c in [87, 88] {
        add(c);
    }
    // 遥控器常见键：音量、静音、电源、返回、主页、菜单、播放
    for c in [113, 114, 115, 116, 158, 172, 139, 164] {
        add(c);
    }
    // F13..F24（部分遥控键会映射到这里）
    for c in 183..=193 {
        add(c);
    }
    set
}

struct VirtualKbd {
    dev: evdev::uinput::VirtualDevice,
}

impl VirtualKbd {
    fn new() -> Result<Self> {
        let dev = evdev::uinput::VirtualDeviceBuilder::new()?
            .name("Xiaomi Remote Keys")
            .with_keys(&virtual_keys())?
            .build()?;
        Ok(Self { dev })
    }

    /// 发送一组键码的按下+松开（组合键）。
    fn tap(&mut self, codes: &[u16]) -> Result<()> {
        for &c in codes {
            self.dev.emit(&[InputEvent::new(EventType::KEY, c, 1)])?;
        }
        for &c in codes.iter().rev() {
            self.dev.emit(&[InputEvent::new(EventType::KEY, c, 0)])?;
        }
        Ok(())
    }

    /// 原样透传一个按键事件（含连发 value=2）。
    fn forward(&mut self, code: u16, value: i32) -> Result<()> {
        self.dev.emit(&[InputEvent::new(EventType::KEY, code, value)])?;
        Ok(())
    }
}

enum Action {
    Ptt(PttEvent),
    /// 键值学习模式：上报所有非 PTT 按键的原始键码
    Learn(u16),
}

fn find_remote_device() -> Result<(PathBuf, Device)> {
    let names = ["小米蓝牙语音遥控器", "MI RC", "Xiaomi Bluetooth Remote", "MI Remote"];
    for (path, mut dev) in evdev::enumerate() {
        if let Some(name) = dev.name() {
            if names.iter().any(|n| name.to_lowercase().contains(&n.to_lowercase())) {
                dev.grab().context("grab 遥控器设备失败")?;
                return Ok((path, dev));
            }
        }
    }
    anyhow::bail!("未找到遥控器的 evdev 设备（请在蓝牙设置中完成配对，且当前用户有 input 组权限）")
}

#[derive(Default)]
struct GestureState {
    pressed_at: Option<Instant>,
    long_fired: bool,
    /// 等待判定的单击（到达时间就发射，若期间再按一次则升级为双击）
    pending_click: Option<(u16, Instant)>,
}

fn exec_command(cmd: &str) {
    log::info!("执行命令: {cmd}");
    let _ = std::process::Command::new("sh").arg("-c").arg(cmd).spawn();
}

/// 手势引擎核心：处理一个 (code, value) 事件 + 定时器心跳。
struct Dispatcher {
    mapping: Arc<Mutex<Mapping>>,
    vkbd: VirtualKbd,
    ptt_tx: tokio_mpsc::Sender<PttEvent>,
    learn_tx: Option<mpsc::Sender<u16>>,
    learning: Arc<std::sync::atomic::AtomicBool>,
    gestures: std::collections::HashMap<u16, GestureState>,
}

impl Dispatcher {
    fn cfg_for(&self, code: u16) -> Option<crate::mapping::KeyConfig> {
        self.mapping.lock().unwrap().get(code).cloned()
    }

    fn run_action(&mut self, action: &crate::mapping::Action) {
        match action.kind.as_str() {
            "exec" if !action.value.is_empty() => exec_command(&action.value),
            "keys" => match mapping::parse_combo(&action.value) {
                Some(codes) => {
                    log::info!("注入组合键: {}", action.value);
                    if let Err(e) = self.vkbd.tap(&codes) {
                        log::error!("组合键注入失败: {e}");
                    }
                }
                None => log::warn!("组合键无法解析: {}", action.value),
            },
            _ => {}
        }
    }

    /// 处理单个原始事件。返回是否已被手势系统接管（true = 不透传）。
    fn on_event(&mut self, code: u16, value: i32) -> Result<bool> {
        if code == KEY_F5 {
            if value != 2 {
                let ev = if value == 1 { PttEvent::Press } else { PttEvent::Release };
                let _ = self.ptt_tx.blocking_send(ev);
            }
            return Ok(true);
        }

        if self.learning.load(std::sync::atomic::Ordering::Relaxed) {
            if value == 1 {
                if let Some(tx) = &self.learn_tx {
                    let _ = tx.send(code);
                }
            }
            return Ok(true); // 学习模式下抑制一切透传
        }

        let cfg = match self.cfg_for(code) {
            Some(c) if !c.is_empty() => c,
            _ => return Ok(false), // 未配置 → 透传
        };

        // —— 手势模式 ——
        let state = self.gestures.entry(code).or_default();
        match value {
            1 => {
                state.pressed_at = Some(Instant::now());
                state.long_fired = false;
            }
            0 => {
                // 松开
                if let Some(t0) = state.pressed_at.take() {
                    if state.long_fired {
                        return Ok(true); // 长按已触发，忽略松开
                    }
                    if t0.elapsed().as_millis() >= LONG_MS {
                        state.long_fired = true;
                        if !cfg.long_press.is_none() {
                            self.run_action(&cfg.long_press);
                        }
                    } else {
                        // 短按：先挂起，等双击窗口
                        let already_pending = state.pending_click.is_some();
                        state.pending_click = Some((code, Instant::now()));
                        if already_pending {
                            // 第二次快速单击 → 双击
                            state.pending_click = None;
                            if !cfg.double_click.is_none() {
                                self.run_action(&cfg.double_click);
                            }
                        }
                    }
                }
            }
            2 => { /* 连发：手势模式忽略 */ }
            _ => {}
        }
        Ok(true)
    }

    /// 心跳：检查待发射单击与未触发的长按（先收集动作再执行，避免借用冲突）。
    fn tick(&mut self) {
        let mut to_run: Vec<crate::mapping::Action> = Vec::new();
        let codes: Vec<u16> = self.gestures.keys().copied().collect();
        for code in codes {
            let cfg = match self.cfg_for(code) {
                Some(c) if !c.is_empty() => c,
                _ => continue,
            };
            let state = self.gestures.get_mut(&code).unwrap();
            // 长按：按住超过阈值且未触发
            if let Some(t0) = state.pressed_at {
                if !state.long_fired && t0.elapsed().as_millis() >= LONG_MS {
                    state.long_fired = true;
                    if !cfg.long_press.is_none() {
                        to_run.push(cfg.long_press.clone());
                    }
                }
            }
            // 待发射单击：双击窗口已过且未再按下
            if let Some((_, t)) = state.pending_click {
                if t.elapsed().as_millis() >= DOUBLE_MS {
                    state.pending_click = None;
                    if !cfg.click.is_none() {
                        to_run.push(cfg.click.clone());
                    }
                }
            }
        }
        for a in to_run {
            self.run_action(&a);
        }
    }
}

/// 阻塞监听：设备读取线程 + 手势调度线程。
pub fn listen(
    mapping: Arc<Mutex<Mapping>>,
    ptt_tx: tokio_mpsc::Sender<PttEvent>,
    learn_tx: Option<mpsc::Sender<u16>>,
    learning: Arc<std::sync::atomic::AtomicBool>,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let (raw_tx, raw_rx) = mpsc::channel::<(u16, i32)>();
    let (path, mut dev) = find_remote_device()?;
    log::info!("已接管遥控器按键: {} ({})", dev.name().unwrap_or("?"), path.display());
    let shutdown2 = shutdown.clone();

    // 调度线程（每 40ms 心跳）
    let disp_handle = std::thread::spawn(move || -> Result<()> {
        let mut dispatcher = Dispatcher {
            mapping,
            vkbd: VirtualKbd::new()?,
            ptt_tx,
            learn_tx,
            learning,
            gestures: Default::default(),
        };
        loop {
            if *shutdown2.borrow() {
                return Ok(());
            }
            // 非阻塞地搬运原始事件
            loop {
                match raw_rx.try_recv() {
                    Ok((code, value)) => {
                        dispatcher.on_event(code, value)?;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                }
            }
            dispatcher.tick();
            std::thread::sleep(Duration::from_millis(40));
        }
    });

    // 读取线程
    let mut replacement: Option<(PathBuf, Device)> = None;
    let mut last_path = path.display().to_string();
    let read_result = loop {
        if *shutdown.borrow() {
            break Ok(());
        }
        match dev.fetch_events() {
            Ok(events) => {
                let mut done = false;
                for ev in events {
                    if ev.event_type() == EventType::KEY {
                        if raw_tx.send((ev.code(), ev.value())).is_err() {
                            done = true;
                            break;
                        }
                    }
                }
                if done {
                    break Ok(());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                log::warn!("evdev 读取失败，1 秒后重试");
                std::thread::sleep(Duration::from_secs(1));
                replacement = find_remote_device().ok();
            }
        }
        if let Some((p, d)) = replacement.take() {
            dev = d;
            last_path = p.display().to_string();
            log::info!("重新接管遥控器设备: {last_path}");
        }
    };

    let _ = disp_handle.join();
    read_result
}

/// 便捷包装：给 main 用。返回 PTT 接收端、学习事件接收端、学习开关。
pub fn spawn_key_listener(
    mapping: Arc<Mutex<Mapping>>,
) -> Result<(
    tokio_mpsc::Receiver<PttEvent>,
    mpsc::Receiver<u16>,
    Arc<std::sync::atomic::AtomicBool>,
    tokio::sync::watch::Sender<bool>,
)> {
    let (ptt_tx, ptt_rx) = tokio_mpsc::channel::<PttEvent>(32);
    let (learn_tx, learn_rx) = mpsc::channel::<u16>();
    let learning = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (stx, srx) = tokio::sync::watch::channel(false);
    let learning2 = learning.clone();
    std::thread::spawn(move || {
        if let Err(e) = listen(mapping, ptt_tx, Some(learn_tx), learning2, srx) {
            log::error!("按键监听退出: {e}");
        }
    });
    Ok((ptt_rx, learn_rx, learning, stx))
}
