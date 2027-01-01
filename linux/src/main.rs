//! 小米蓝牙遥控器 2 / 2 Pro → Linux 无线麦 + 键位映射（ATVV over BLE）。
//!
//! 用法：
//!   cargo run --release -- --name 小米蓝牙语音遥控器 --gain 6
//!   应用里把麦克风选为「Monitor of Xiaomi-Remote-Mic」即可收音。
//!   默认弹出键位映射设置窗口（GUI 在主线程），加 --no-gui 关闭。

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
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // 极简参数解析：--name <串> --gain <dB> [--no-gui]
    let mut name = atvv::DEFAULT_DEVICE_NAME.to_string();
    let mut gain_db = 0.0f64;
    let mut no_gui = false;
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
            "--no-gui" => no_gui = true,
            other => {
                eprintln!("未知参数 {other}。用法: xiaomi-remote-mic [--name <蓝牙名>] [--gain <dB>] [--no-gui]");
                std::process::exit(2);
            }
        }
    }
    gain_db = gain_db.clamp(-24.0, 24.0);

    audio::ensure_virtual_sink()?;

    let mapping_shared = Arc::new(Mutex::new(mapping::load()));
    let (ptt_rx, learn_rx, learning_flag, shutdown_tx) = keys::spawn_key_listener(mapping_shared.clone())?;
    let config = BleConfig { name_substring: name, gain_db };

    if no_gui {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let result = rt.block_on(run_ble(config, ptt_rx, shutdown_tx));
        result
    } else {
        // eframe 必须在主线程：蓝牙模块放到后台线程
        let bt = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            if let Err(e) = rt.block_on(run_ble(config, ptt_rx, shutdown_tx)) {
                log::error!("蓝牙模块退出: {e}");
            }
        });
        let gui_result = gui::run_gui_blocking(mapping_shared, learn_rx, learning_flag);
        bt.join().ok();
        gui_result
    }
}

async fn run_ble(
    config: BleConfig,
    ptt_rx: mpsc::Receiver<keys::PttEvent>,
    shutdown_tx: watch::Sender<bool>,
) -> Result<()> {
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
    log::info!("键位映射: 未配置的键原样透传；配置过的键按单击/双击/长按执行动作（GUI 中编辑）");
    let result = bridge.run(ptt_rx, srx).await;
    ctrl.abort();
    result
}
