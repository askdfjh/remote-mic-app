//! 小米蓝牙遥控器 2 / 2 Pro → Linux 无线麦 + 键位映射（ATVV over BLE）。
//!
//! 进程模型：
//!   默认     → 守护进程（BLE 语音 + 按键映射）+ 拉起独立 GUI 子进程
//!   --gui    → 仅启动键位映射设置窗口（不接触蓝牙/音频/按键 grab）
//!   --no-gui → 仅守护进程
//!
//! GUI 与守护进程通过 mapping.toml 交换配置，守护进程监听文件变化热重载。
//!
//! 用法：
//!   cargo run --release -- --name 小米蓝牙语音遥控器 --gain 6
//!   应用里把麦克风选为「Monitor of Xiaomi-Remote-Mic」即可收音。

mod adpcm;
mod atvv;
mod audio;
mod ble;
mod gui;
mod keys;
mod mapping;

use anyhow::Result;
use ble::{BleConfig, RemoteBridge};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio::sync::watch;

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(
        "info,zbus=warn,tracing=warn",
    ))
    .init();

    // 参数解析：--name <串> --gain <dB> [--gui | --no-gui]
    let mut name = atvv::DEFAULT_DEVICE_NAME.to_string();
    let mut gain_db = 0.0f64;
    let mut mode = Mode::Auto;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--name" => {
                name = args.next().unwrap_or_else(|| {
                    eprintln!("--name 需要参数");
                    std::process::exit(2);
                });
            }
            "--gain" => {
                gain_db = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| {
                        eprintln!("--gain 需要数字参数（dB，-24 ~ 24）");
                        std::process::exit(2);
                    });
            }
            "--gui" => mode = Mode::Gui,
            "--no-gui" => mode = Mode::Daemon,
            other => {
                eprintln!("未知参数 {other}。用法: xiaomi-remote-mic [--name <蓝牙名>] [--gain <dB>] [--gui | --no-gui]");
                std::process::exit(2);
            }
        }
    }
    gain_db = gain_db.clamp(-24.0, 24.0);

    match mode {
        Mode::Gui => gui::run_gui_blocking(),
        Mode::Daemon => run_daemon(BleConfig { name_substring: name, gain_db }),
        Mode::Auto => {
            spawn_gui_child();
            run_daemon(BleConfig { name_substring: name, gain_db })
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Auto,
    Gui,
    Daemon,
}

/// 拉起独立 GUI 子进程（失败只警告，不影响守护进程）。
fn spawn_gui_child() {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            log::warn!("无法定位可执行文件，跳过 GUI 启动: {e}");
            return;
        }
    };
    match std::process::Command::new(exe).arg("--gui").spawn() {
        Ok(_) => log::info!("键位映射窗口已启动"),
        Err(e) => log::warn!("GUI 启动失败（不影响语音/按键服务）: {e}"),
    }
}

/// 守护进程：BLE 语音 + 按键映射。
fn run_daemon(config: BleConfig) -> Result<()> {
    audio::ensure_virtual_sink()?;

    let mapping_shared = Arc::new(Mutex::new(mapping::load()));
    let (ptt_rx, shutdown_tx) = keys::spawn_key_listener(mapping_shared)?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    rt.block_on(async {
        let bridge = match RemoteBridge::connect(&config).await {
            Ok(b) => b,
            Err(e) => {
                let _ = shutdown_tx.send(true);
                return Err(e);
            }
        };

        let (stx, srx) = watch::channel(false);
        let ctrl = tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            log::info!("Ctrl-C");
            let _ = stx.send(true);
        });

        log::info!("就绪。按住遥控器语音键说话，应用中把麦克风选为「Monitor of Xiaomi-Remote-Mic」");
        log::info!("键位映射: 未配置的键原样透传；配置过的键按单击/双击/长按执行动作");
        let result = bridge.run(ptt_rx, srx).await;
        ctrl.abort();
        result
    })
}
