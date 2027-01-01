//! evdev 监听遥控器语音键（HID F5，usage 0x3E）实现 PTT 门控。
//!
//! 遥控器配对后由内核 HOGP 栈接管：方向键/OK 等按键照常作为标准键盘工作，
//! 本模块只读事件判断语音键按下/松开，不做按键转发。

use anyhow::Result;
use evdev::{Device, EventType};
use std::path::PathBuf;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy)]
pub enum PttEvent {
    Press,
    Release,
}

const KEY_F5: u16 = 63; // KEY_F5，遥控器语音键的 HID 键值

/// 找到遥控器对应的 evdev 设备（按名称模糊匹配）。
fn find_remote_device() -> Result<(PathBuf, Device)> {
    let names = ["小米蓝牙语音遥控器", "MI RC", "Xiaomi Bluetooth Remote", "MI Remote"];
    let mut candidates = Vec::new();
    for (path, dev) in evdev::enumerate() {
        if let Some(name) = dev.name() {
            if names.iter().any(|n| name.to_lowercase().contains(&n.to_lowercase())) {
                candidates.push((path, dev));
            }
        }
    }
    match candidates.pop() {
        Some(found) => Ok(found),
        None => anyhow::bail!(
            "未找到遥控器的 evdev 设备（请在蓝牙设置中完成配对，且当前用户有 input 组权限）"
        ),
    }
}

enum FetchOutcome {
    Ok,
    WouldBlock,
    Failed,
}

/// 读取一批事件并转发 PTT 事件。借用限制在函数内，便于外层重绑设备。
fn fetch_once(dev: &mut Device, tx: &mpsc::Sender<PttEvent>) -> FetchOutcome {
    let events = match dev.fetch_events() {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return FetchOutcome::WouldBlock,
        Err(_) => return FetchOutcome::Failed,
    };
    for ev in events {
        if ev.event_type() == EventType::KEY {
            let code = ev.code();
            let pressed = ev.value() != 0;
            // F5 = 语音键；其余按键由内核 HOGP 正常处理，不干预
            if code == KEY_F5 {
                let event = if pressed { PttEvent::Press } else { PttEvent::Release };
                log::debug!("PTT {:?}", event);
                if tx.blocking_send(event).is_err() {
                    return FetchOutcome::Ok; // 接收端已退出
                }
            }
        }
    }
    FetchOutcome::Ok
}

/// 阻塞监听语音键，事件推入 tokio mpsc。放到独立线程里跑。
pub fn listen_voice_key(tx: mpsc::Sender<PttEvent>, shutdown: tokio::sync::watch::Receiver<bool>) -> Result<()> {
    let (path, mut dev) = find_remote_device()?;
    log::info!("已监听遥控器按键: {} ({})", dev.name().unwrap_or("?"), path.display());

    loop {
        if *shutdown.borrow() {
            return Ok(());
        }
        match fetch_once(&mut dev, &tx) {
            FetchOutcome::Ok => {}
            FetchOutcome::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            FetchOutcome::Failed => {
                log::warn!("evdev 读取失败，1 秒后重试");
                std::thread::sleep(std::time::Duration::from_secs(1));
                // 设备重连后 evdev 节点可能变化，重新查找
                if let Ok((p, d)) = find_remote_device() {
                    log::info!("重新绑定遥控器设备: {}", p.display());
                    dev = d;
                }
            }
        }
    }
}

/// 便捷包装：给 main 用的非阻塞入口。
pub fn spawn_voice_key_listener() -> Result<(mpsc::Receiver<PttEvent>, tokio::sync::watch::Sender<bool>)> {
    let (tx, rx) = mpsc::channel::<PttEvent>(32);
    let (stx, srx) = tokio::sync::watch::channel(false);
    std::thread::spawn(move || {
        if let Err(e) = listen_voice_key(tx, srx) {
            log::error!("语音键监听退出: {e}");
        }
    });
    Ok((rx, stx))
}
