//! 键位映射设置窗口（egui/eframe）。
//!
//! 每行一个遥控器按键，三列手势（单击/双击/长按），
//! 每格可选动作类型：无 / 启动命令 / 模拟组合键。
//! 「键值学习」模式下按遥控器任意键即可添加该键的配置行。

use crate::mapping::{self, Action, Mapping};
use anyhow::Result;
use eframe::egui;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};

pub struct MappingApp {
    /// GUI 本地编辑副本；「保存并应用」时写入共享配置与 TOML 文件
    local: Mapping,
    shared: Arc<Mutex<Mapping>>,
    learn_rx: mpsc::Receiver<u16>,
    learning_flag: Arc<std::sync::atomic::AtomicBool>,
    learning: bool,
    learn_hint: String,
    status: String,
    /// 配置里的键码列表（保持插入顺序由 BTreeMap 排序即可）
    rows: Vec<u16>,
}

fn load_cjk_fonts(ctx: &egui::Context) {
    let candidates = [
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJKSC-Regular.otf",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("cjk".into(), egui::FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push("cjk".into());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("cjk".into());
            ctx.set_fonts(fonts);
            log::info!("GUI 中文字体: {path}");
            return;
        }
    }
    log::warn!("未找到中文字体，GUI 中文可能显示为方块");
}

impl MappingApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        shared: Arc<Mutex<Mapping>>,
        learn_rx: mpsc::Receiver<u16>,
        learning_flag: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        load_cjk_fonts(&cc.egui_ctx);
        let local = shared.lock().unwrap().clone();
        let rows = collect_rows(&local);
        Self {
            local,
            shared,
            learn_rx,
            learning_flag,
            learning: false,
            learn_hint: String::new(),
            status: String::new(),
            rows,
        }
    }
}

fn collect_rows(m: &Mapping) -> Vec<u16> {
    let mut set: Vec<u16> = mapping::KNOWN_KEYS
        .iter()
        .map(|(c, _)| *c)
        .collect();
    for k in m.keys.keys() {
        if let Ok(code) = k.parse::<u16>() {
            if !set.contains(&code) {
                set.push(code);
            }
        }
    }
    set
}

/// 单个动作格的编辑控件。
fn action_editor(ui: &mut egui::Ui, action: &mut Action) {
    ui.horizontal(|ui| {
        let mut kind = action.kind.clone();
        egui::ComboBox::from_id_salt(egui::Id::new("kind").with(ui.next_auto_id()))
            .selected_text(match kind.as_str() {
                "exec" => "命令",
                "keys" => "按键",
                _ => "无",
            })
            .width(64.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut kind, "none".to_string(), "无");
                ui.selectable_value(&mut kind, "exec".to_string(), "命令");
                ui.selectable_value(&mut kind, "keys".to_string(), "按键");
            });
        action.kind = kind;
        if action.kind != "none" {
            ui.add_sized(
                [ui.available_width(), 18.0],
                egui::TextEdit::singleline(&mut action.value)
                    .hint_text(if action.kind == "exec" { "如: firefox" } else { "如: ctrl+alt+t" }),
            );
        }
    });
}

impl eframe::App for MappingApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 学习模式：收键码
        if self.learning {
            while let Ok(code) = self.learn_rx.try_recv() {
                let key = code.to_string();
                if !self.local.keys.contains_key(&key) {
                    self.local.keys.insert(key, Default::default());
                    self.rows = collect_rows(&self.local);
                }
                self.learn_hint = format!("已捕获键码 {code}，已添加到列表");
                self.learning = false;
                self.learning_flag.store(false, Ordering::Relaxed);
            }
        }

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("小米遥控器键位映射");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("保存并应用").clicked() {
                        match mapping::save(&self.local) {
                            Ok(()) => {
                                *self.shared.lock().unwrap() = self.local.clone();
                                self.status = format!("已保存 {}", mapping::config_path().display());
                            }
                            Err(e) => self.status = format!("保存失败: {e}"),
                        }
                    }
                    let btn_text = if self.learning { "学习中…(再点停止)" } else { "键值学习" };
                    if ui.button(btn_text).clicked() {
                        self.learning = !self.learning;
                        self.learning_flag.store(self.learning, Ordering::Relaxed);
                        self.learn_hint = if self.learning {
                            "按遥控器任意键…".to_string()
                        } else {
                            String::new()
                        };
                    }
                });
            });
            if !self.learn_hint.is_empty() {
                ui.colored_label(egui::Color32::from_rgb(0, 128, 255), &self.learn_hint);
            }
            if !self.status.is_empty() {
                ui.label(&self.status);
            }
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.label("说明：配置了手势的按键由本程序接管；三个手势都为「无」的按键原样透传给系统。语音键（F5）固定为按住说话。");
            ui.add_space(6.0);
            egui::ScrollArea::vertical().show(ui, |ui| {
                let mut widths = vec![110.0, 190.0, 190.0, 190.0];
                let _ = &mut widths;
                egui::Grid::new("mapping_grid")
                    .striped(true)
                    .min_col_width(150.0)
                    .show(ui, |ui| {
                        ui.strong("按键");
                        ui.strong("单击");
                        ui.strong("双击");
                        ui.strong("长按");
                        ui.end_row();

                        let codes: Vec<u16> = self.rows.iter().copied().collect();
                        for code in codes {
                            let key_str = code.to_string();
                            let label = mapping::key_label(code, &self.local);
                            ui.label(label);
                            let kc = self.local.keys.entry(key_str).or_default();
                            action_editor(ui, &mut kc.click);
                            action_editor(ui, &mut kc.double_click);
                            action_editor(ui, &mut kc.long_press);
                            ui.end_row();
                        }
                    });
            });
        });

        // 学习模式需要轮询，保持重绘
        if self.learning {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

pub fn run_gui_blocking(
    shared: Arc<Mutex<Mapping>>,
    learn_rx: mpsc::Receiver<u16>,
    learning_flag: Arc<std::sync::atomic::AtomicBool>,
) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("小米遥控器键位映射")
            .with_inner_size([860.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "小米遥控器键位映射",
        options,
        Box::new(move |cc| Ok(Box::new(MappingApp::new(cc, shared, learn_rx, learning_flag)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI 退出: {e}"))
}
