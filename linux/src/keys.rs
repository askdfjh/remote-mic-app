//! evdev 遥控器按键处理：grab 设备、uinput 透传、手势检测、PTT 门控。
//!
//! - 语音键（F5）→ PTT 事件，抑制透传
//! - 未配置手势的键 → 通过 uinput 虚拟键盘原样透传（含连发）
//! - 配置了手势的键 → 单击/双击/长按检测，执行「启动命令」或「模拟组合键」
//! - grab 遥控器设备避免「透传键 + 内核原始键」双重输入
//! - 映射配置文件被 GUI 修改后自动热重载（mtime 轮询）

use crate::mapping::{self, Mapping, Timings};
use anyhow::{Context, Result};
use evdev::{AttributeSet, Device, EventType, InputEvent, Key, RelativeAxisType};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc as tokio_mpsc;

#[derive(Debug, Clone, Copy)]
pub enum PttEvent {
    Press,
    Release,
}

const KEY_F5: u16 = 63; // 语音键 HID 键值

/// 虚拟键盘要声明的按键集合：足够宽，覆盖透传与组合键注入。
fn virtual_keys() -> AttributeSet<Key> {
    let mut set = AttributeSet::new();
    let mut add = |c: u16| set.insert(Key::new(c));
    // 修饰键 + 常用编辑键
    for c in [29, 42, 56, 125, 28, 57, 15, 1, 14, 102, 107, 104, 109, 99] {
        add(c);
    }
    // 数字 / 字母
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

/// 虚拟鼠标（对齐原版鼠标动作：方向移动 + 左键单击）。
struct VirtualMouse {
    dev: evdev::uinput::VirtualDevice,
}

impl VirtualMouse {
    fn new() -> Result<Self> {
        let mut rel: AttributeSet<RelativeAxisType> = AttributeSet::new();
        rel.insert(RelativeAxisType::REL_X);
        rel.insert(RelativeAxisType::REL_Y);
        let mut keys: AttributeSet<Key> = AttributeSet::new();
        keys.insert(Key::new(0x110)); // BTN_LEFT
        keys.insert(Key::new(0x111)); // BTN_RIGHT
        let dev = evdev::uinput::VirtualDeviceBuilder::new()?
            .name("Xiaomi Remote Mouse")
            .with_relative_axes(&rel)?
            .with_keys(&keys)?
            .build()?;
        Ok(Self { dev })
    }

    /// 相对移动（可带加速系数，对齐原版「按住越久移动越快，最高 5 倍」）。
    fn move_rel(&mut self, dir: &str, distance: i32, accel: f32) -> Result<()> {
        let (dx, dy) = match dir {
            "up" => (0, -1),
            "down" => (0, 1),
            "left" => (-1, 0),
            "right" => (1, 0),
            _ => return Ok(()),
        };
        let scaled = ((distance as f32) * accel).round().max(1.0) as i32;
        self.dev.emit(&[
            InputEvent::new(EventType::RELATIVE, 0, dx * scaled), // REL_X
            InputEvent::new(EventType::RELATIVE, 1, dy * scaled), // REL_Y
        ])?;
        Ok(())
    }

    fn click(&mut self, button: u16) -> Result<()> {
        self.dev.emit(&[
            InputEvent::new(EventType::KEY, button, 1),
            InputEvent::new(EventType::KEY, button, 0),
        ])?;
        Ok(())
    }
}

/// 常用语注入：文本 → wl-copy 进剪贴板 → uinput 注入 ctrl+v 粘贴。
/// （Wayland 下无法用 uinput 直接打 CJK 字符，剪贴板粘贴是可靠通路。）
fn paste_text(text: &str) -> Result<()> {
    let clip = std::process::Command::new("wl-copy").arg(text).spawn()?.wait()?;
    if !clip.success() {
        anyhow::bail!("wl-copy 写入剪贴板失败（请确认 wl-clipboard 已安装）");
    }
    // 稍等 Wayland 剪贴板管理器接管选区
    std::thread::sleep(Duration::from_millis(80));
    Ok(())
}

/// 按名称找遥控器 evdev 节点路径（不 grab，供 GUI 键值学习复用）。
pub fn find_remote_path() -> Result<PathBuf> {
    let names = ["小米蓝牙语音遥控器", "MI RC", "Xiaomi Bluetooth Remote", "MI Remote"];
    for (path, dev) in evdev::enumerate() {
        if let Some(name) = dev.name() {
            if names.iter().any(|n| name.to_lowercase().contains(&n.to_lowercase())) {
                return Ok(path);
            }
        }
    }
    anyhow::bail!("未找到遥控器的 evdev 设备（请在蓝牙设置中完成配对，且当前用户有 input 组权限）")
}

fn find_remote_device() -> Result<(PathBuf, Device)> {
    let path = find_remote_path()?;
    let mut dev = Device::open(&path).context("打开 evdev 设备失败")?;
    dev.grab().context("grab 遥控器设备失败")?;
    Ok((path, dev))
}

#[derive(Default)]
struct GestureState {
    pressed_at: Option<Instant>,
    long_fired: bool,
    /// 等待判定的单击（到达时间就发射，若期间再按一次则升级为双击）
    pending_click: Option<(Instant,)>,
    /// 按住模拟键：当前持续按住的键码（None = 无）
    held_code: Option<u16>,
    /// 「重复单击」按住模式：下次重复执行时刻
    next_repeat: Option<Instant>,
    /// 按住期间已执行过重复 → 松手时抑制单击
    repeats_fired: bool,
}

fn exec_command(cmd: &str) {
    log::info!("执行命令: {cmd}");
    let _ = std::process::Command::new("sh").arg("-c").arg(cmd).spawn();
}

/// 手势引擎核心：处理一个 (code, value) 事件 + 定时器心跳 + 配置热重载。
struct Dispatcher {
    mapping: Arc<std::sync::Mutex<Mapping>>,
    last_mtime: Option<SystemTime>,
    timings: Timings,
    vkbd: VirtualKbd,
    vmouse: Option<VirtualMouse>,
    ptt_tx: tokio_mpsc::Sender<PttEvent>,
    gestures: std::collections::HashMap<u16, GestureState>,
}

/// 鼠标按住加速系数：随按住时长线性增长，上限 5 倍（对齐原版）。
fn mouse_accel(elapsed_ms: u128) -> f32 {
    (1.0 + elapsed_ms as f32 / 1000.0).min(5.0)
}

impl Dispatcher {
    /// 配置文件变化 → 重载映射与识别时间。
    fn maybe_reload(&mut self) {
        let mtime = mapping::config_path()
            .metadata()
            .and_then(|m| m.modified())
            .ok();
        if mtime != self.last_mtime {
            self.last_mtime = mtime;
            let fresh = mapping::load();
            self.timings = fresh.timings.clone();
            log::info!(
                "映射配置已重载（{} 个按键，双击 {}ms / 长按 {}ms）",
                fresh.keys.len(),
                self.timings.double_ms,
                self.timings.long_ms
            );
            *self.mapping.lock().unwrap() = fresh;
        }
    }

    fn cfg_for(&self, code: u16) -> Option<crate::mapping::KeyConfig> {
        self.mapping.lock().unwrap().get(code).cloned()
    }

    fn run_action(&mut self, action: &crate::mapping::Action, accel: f32) {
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
            "text" if !action.value.is_empty() => {
                if let Err(e) = paste_text(&action.value) {
                    log::error!("常用语注入失败: {e}");
                    return;
                }
                if let Err(e) = self.vkbd.tap(&[29, 47]) {
                    log::error!("粘贴键注入失败: {e}");
                }
            }
            "mouse" => match mapping::parse_mouse(&action.value) {
                Some((dir, dist)) if dir == "click" => {
                    if let Some(m) = self.vmouse.as_mut() {
                        if let Err(e) = m.click(0x110) {
                            log::error!("鼠标单击失败: {e}");
                        }
                    } else {
                        log::warn!("虚拟鼠标不可用");
                    }
                }
                Some((dir, dist)) => {
                    let d = if dist == 0 { self.timings.mouse_distance } else { dist };
                    if let Some(m) = self.vmouse.as_mut() {
                        if let Err(e) = m.move_rel(&dir, d as i32, accel) {
                            log::error!("鼠标移动失败: {e}");
                        }
                    } else {
                        log::warn!("虚拟鼠标不可用");
                    }
                }
                None => log::warn!("鼠标动作无法解析: {}", action.value),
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

        let cfg = match self.cfg_for(code) {
            Some(c) if !c.is_empty() => c,
            _ => return Ok(false), // 未配置 → 透传
        };

        // —— 手势模式 ——
        let (double_ms, long_ms) = (self.timings.double_ms as u128, self.timings.long_ms as u128);
        // 原版规则：设置了长按后，「按住重复单击」停用
        let hold = if cfg.long_press.is_none() { Some(&cfg.hold) } else { None };
        let state = self.gestures.entry(code).or_default();
        match value {
            1 => {
                state.pressed_at = Some(Instant::now());
                state.long_fired = false;
                state.repeats_fired = false;
                state.next_repeat = None;
                // 按住模拟键：按下立即持续按住
                if let Some(h) = hold.filter(|h| h.mode == "hold") {
                    if let Some(codes) = mapping::parse_combo(&h.action.value) {
                        let c = codes[0];
                        if self.vkbd.forward(c, 1).is_ok() {
                            state.held_code = Some(c);
                        }
                    }
                }
                // 重复单击：按住超过双击窗口后开始连发
                if hold.map(|h| h.mode == "repeat").unwrap_or(false) && !cfg.click.is_none() {
                    state.next_repeat = Some(Instant::now() + Duration::from_millis(double_ms as u64));
                }
            }
            0 => {
                // 松开
                if let Some(c) = state.held_code.take() {
                    let _ = self.vkbd.forward(c, 0);
                }
                state.next_repeat = None;
                if let Some(t0) = state.pressed_at.take() {
                    if state.long_fired {
                        return Ok(true); // 长按已触发，忽略松开
                    }
                    if state.repeats_fired {
                        return Ok(true); // 按住重复已执行，不再发单击
                    }
                    if t0.elapsed().as_millis() >= long_ms {
                        state.long_fired = true;
                        if !cfg.long_press.is_none() {
                            self.run_action(&cfg.long_press, 1.0);
                        }
                    } else if state.pending_click.is_some() {
                        // 双击窗口内第二次松开 → 双击
                        state.pending_click = None;
                        if !cfg.double_click.is_none() {
                            self.run_action(&cfg.double_click, 1.0);
                        }
                    } else {
                        // 短按：挂起，等双击窗口确认
                        state.pending_click = Some((Instant::now(),));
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
        self.maybe_reload();
        let double_ms = self.timings.double_ms as u128;
        let long_ms = self.timings.long_ms as u128;
        let codes: Vec<u16> = self.gestures.keys().copied().collect();
        for code in codes {
            let cfg = match self.cfg_for(code) {
                Some(c) if !c.is_empty() => c,
                _ => continue,
            };
            // 按住相关状态需要可变借用，动作延后执行
            let mut action_to_run: Option<(crate::mapping::Action, f32)> = None;
            let mut hold_down: Option<u16> = None;
            {
                let state = self.gestures.get_mut(&code).unwrap();
                if let Some(t0) = state.pressed_at {
                    let elapsed = t0.elapsed().as_millis();
                    // 原版规则：设置了长按后，「按住重复单击」停用
                    let hold_usable = cfg.long_press.is_none();
                    // 长按：按住超过阈值且未触发（配置了 long_hold 时不发长按动作，改为按住模拟键）
                    if !state.long_fired && elapsed >= long_ms {
                        state.long_fired = true;
                        if cfg.hold.mode == "long_hold" {
                            if let Some(codes) = mapping::parse_combo(&cfg.hold.action.value) {
                                hold_down = Some(codes[0]);
                            }
                        } else if !cfg.long_press.is_none() {
                            action_to_run = Some((cfg.long_press.clone(), 1.0));
                        }
                    }
                    // 重复单击：按「按键速度」连发；鼠标移动带加速
                    if hold_usable && cfg.hold.mode == "repeat" && !cfg.click.is_none() {
                        if let Some(nr) = state.next_repeat {
                            if elapsed >= double_ms && Instant::now() >= nr {
                                state.next_repeat = Some(
                                    Instant::now()
                                        + Duration::from_millis(self.timings.repeat_ms.max(30) as u64),
                                );
                                state.repeats_fired = true;
                                let accel = if cfg.click.kind == "mouse" { mouse_accel(elapsed) } else { 1.0 };
                                action_to_run = Some((cfg.click.clone(), accel));
                            }
                        }
                    }
                }
                // 待发射单击：双击窗口已过且未再按下
                if let Some((t,)) = state.pending_click {
                    if t.elapsed().as_millis() >= double_ms {
                        state.pending_click = None;
                        if !cfg.click.is_none() && !state.repeats_fired {
                            action_to_run = Some((cfg.click.clone(), 1.0));
                        }
                    }
                }
            }
            if let Some(c) = hold_down {
                if self.vkbd.forward(c, 1).is_ok() {
                    self.gestures.get_mut(&code).unwrap().held_code = Some(c);
                }
            }
            if let Some((a, accel)) = action_to_run {
                self.run_action(&a, accel);
            }
        }
    }
}

/// 阻塞监听：设备读取线程 + 手势调度线程。
pub fn listen(
    mapping: Arc<std::sync::Mutex<Mapping>>,
    ptt_tx: tokio_mpsc::Sender<PttEvent>,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let (raw_tx, raw_rx) = mpsc::channel::<(u16, i32)>();
    let find_result = find_remote_device();
    let (path, mut dev) = match find_result {
        Ok(pair) => {
            mapping::write_status("connected");
            pair
        }
        Err(e) => {
            mapping::write_status("waiting");
            return Err(e);
        }
    };
    log::info!("已接管遥控器按键: {} ({})", dev.name().unwrap_or("?"), path.display());
    let shutdown2 = shutdown.clone();

    // 调度线程（每 40ms 心跳）
    let disp_handle = std::thread::spawn(move || -> Result<()> {
        let mut dispatcher = Dispatcher {
            mapping,
            last_mtime: None,
            timings: mapping::load().timings,
            vkbd: VirtualKbd::new()?,
            vmouse: VirtualMouse::new().ok(),
            ptt_tx,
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
                mapping::write_status("waiting");
                std::thread::sleep(Duration::from_secs(1));
                replacement = find_remote_device().ok();
                if replacement.is_some() {
                    mapping::write_status("connected");
                }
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

/// 便捷包装：给守护进程用。返回 PTT 接收端与停机信号发送端。
pub fn spawn_key_listener(
    mapping: Arc<std::sync::Mutex<Mapping>>,
) -> Result<(
    tokio_mpsc::Receiver<PttEvent>,
    tokio::sync::watch::Sender<bool>,
)> {
    let (ptt_tx, ptt_rx) = tokio_mpsc::channel::<PttEvent>(32);
    let (stx, srx) = tokio::sync::watch::channel(false);
    std::thread::spawn(move || {
        if let Err(e) = listen(mapping, ptt_tx, srx) {
            log::error!("按键监听退出: {e}");
        }
    });
    Ok((ptt_rx, stx))
}
