//! 小米蓝牙遥控器 2 / 2 Pro → Linux 无线麦（ATVV over BLE）。
//!
//! 用法：
//!   cargo run --release -- --name 小米蓝牙语音遥控器 --gain 6
//!   应用里把麦克风选为「Monitor of Xiaomi-Remote-Mic」即可收音。

mod adpcm;
mod atvv;
mod audio;
mod ble;
mod keys;

use anyhow::Result;
use ble::{BleConfig, RemoteBridge};

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // 极简参数解析：--name <串> --gain <dB>
    let mut name = atvv::DEFAULT_DEVICE_NAME.to_string();
    let mut gain_db = 0.0f64;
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
            other => {
                eprintln!("未知参数 {other}。用法: xiaomi-remote-mic [--name <蓝牙名>] [--gain <dB>]");
                std::process::exit(2);
            }
        }
    }
    gain_db = gain_db.clamp(-24.0, 24.0);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async_main(BleConfig { name_substring: name, gain_db }))
}

async fn async_main(config: BleConfig) -> Result<()> {
    audio::ensure_virtual_sink()?;
    let (ptt_rx, shutdown_tx) = keys::spawn_voice_key_listener()?;

    let bridge = match RemoteBridge::connect(&config).await {
        Ok(b) => b,
        Err(e) => {
            shutdown_tx.send(true)?;
            return Err(e);
        }
    };

    let (stx, srx) = tokio::sync::watch::channel(false);
    let _ = shutdown_tx; // keys 线程的停机信号保持打开
    // Ctrl-C → 优雅退出
    let ctrl = tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        log::info!("Ctrl-C");
        let _ = stx.send(true);
    });

    log::info!("就绪。按住遥控器语音键说话，应用中把麦克风选为「Monitor of Xiaomi-Remote-Mic」");
    let result = bridge.run(ptt_rx, srx).await;
    let _ = ctrl.abort();
    result
}
