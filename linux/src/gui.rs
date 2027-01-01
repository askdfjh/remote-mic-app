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
                .insert(0, "cjk".into()); // CJK 优先，避免中文回退缺字形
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

/// 浅色主题 + 排版（贴合 GNOME 浅色桌面）。
fn configure_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::light();
    style.visuals.override_text_color = Some(egui::Color32::from_rgb(36, 41, 47));
    style.visuals.window_rounding = egui::Rounding::same(12.0);
    for rounding in [
        &mut style.visuals.widgets.active.rounding,
        &mut style.visuals.widgets.hovered.rounding,
        &mut style.visuals.widgets.inactive.rounding,
    ] {
        *rounding = egui::Rounding::same(6.0);
    }
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(14.0, 6.0);
    style.spacing.menu_margin = egui::Margin::symmetric(8.0, 6.0);
    style.text_styles = [
        (egui::TextStyle::Heading, egui::FontId::proportional(20.0)),
        (egui::TextStyle::Body, egui::FontId::proportional(14.5)),
        (egui::TextStyle::Button, egui::FontId::proportional(14.5)),
        (egui::TextStyle::Small, egui::FontId::proportional(12.0)),
    ]
    .into();
    ctx.set_style(style);
}

impl MappingApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        shared: Arc<Mutex<Mapping>>,
        learn_rx: mpsc::Receiver<u16>,
        learning_flag: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        load_cjk_fonts(&cc.egui_ctx);
        configure_style(&cc.egui_ctx);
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
    let mut set: Vec<u16> = mapping::KNOWN_KEYS.iter().map(|(c, _)| *c).collect();
    for k in m.keys.keys() {
        if let Ok(code) = k.parse::<u16>() {
            if !set.contains(&code) {
                set.push(code);
            }
        }
    }
    set
}

/// 单个动作格：类型下拉 + 输入框常驻（「无」时置灰显示占位提示）。
fn action_editor(ui: &mut egui::Ui, action: &mut Action, uid: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let mut kind = action.kind.clone();
        egui::ComboBox::from_id_salt(uid)
            .selected_text(match kind.as_str() {
                "exec" => "命令",
                "keys" => "按键",
                _ => "无",
            })
            .width(62.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut kind, "none".to_string(), "无");
                ui.selectable_value(&mut kind, "exec".to_string(), "命令");
                ui.selectable_value(&mut kind, "keys".to_string(), "按键");
            });
        action.kind = kind;
        let enabled = action.kind != "none";
        let hint = match action.kind.as_str() {
            "exec" => "如 gnome-calculator",
            "keys" => "如 ctrl+alt+t",
            _ => "—",
        };
        ui.add_enabled(
            enabled,
            egui::TextEdit::singleline(&mut action.value)
                .desired_width(130.0)
                .hint_text(hint),
        );
    });
}

fn accent_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let btn = egui::Button::new(egui::RichText::new(text).strong().color(egui::Color32::WHITE))
        .fill(egui::Color32::from_rgb(53, 132, 228)) // GNOME 蓝
        .min_size(egui::vec2(0.0, 32.0));
    ui.add(btn)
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
                self.learn_hint = format!("✓ 已捕获键码 {code}，可继续配置或再点「键值学习」停止");
                self.learning = false;
                self.learning_flag.store(false, Ordering::Relaxed);
            }
        }

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.heading("小米遥控器键位映射");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if accent_button(ui, "保存并应用").clicked() {
                        match mapping::save(&self.local) {
                            Ok(()) => {
                                *self.shared.lock().unwrap() = self.local.clone();
                                self.status =
                                    format!("✓ 已保存并生效：{}", mapping::config_path().display());
                            }
                            Err(e) => self.status = format!("✗ 保存失败: {e}"),
                        }
                    }
                    let learn_btn = egui::Button::new(if self.learning {
                        egui::RichText::new("学习中…点击停止").weak()
                    } else {
                        egui::RichText::new("键值学习")
                    })
                    .min_size(egui::vec2(0.0, 32.0));
                    if ui.add(learn_btn).clicked() {
                        self.learning = !self.learning;
                        self.learning_flag.store(self.learning, Ordering::Relaxed);
                        self.learn_hint = if self.learning {
                            "请按遥控器上的任意键…".to_string()
                        } else {
                            String::new()
                        };
                    }
                });
            });
            if self.learning {
                ui.colored_label(egui::Color32::from_rgb(53, 132, 228), &self.learn_hint);
            } else if !self.learn_hint.is_empty() {
                ui.label(&self.learn_hint);
            }
            if !self.status.is_empty() {
                ui.colored_label(egui::Color32::from_rgb(38, 130, 66), &self.status);
            }
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.small("配置了手势的按键由本程序接管；三个手势都为「无」的按键原样透传给系统。语音键固定为按住说话。");
            ui.add_space(4.0);

            let configured = self.local.keys.values().filter(|k| !k.is_empty()).count();
            if configured == 0 {
                ui.add_space(2.0);
                ui.colored_label(
                    egui::Color32::from_rgb(140, 130, 110),
                    "💡 还没有配置任何动作：点右上角「键值学习」后按遥控器按键开始，或直接在下表选择动作类型。",
                );
                ui.add_space(2.0);
            }

            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                egui::Grid::new("mapping_grid")
                    .striped(true)
                    .num_columns(4)
                    .spacing([18.0, 10.0])
                    .min_col_width(200.0)
                    .show(ui, |ui| {
                        // 表头
                        ui.strong("按键");
                        ui.strong("单击");
                        ui.strong("双击");
                        ui.strong("长按");
                        ui.end_row();

                        let codes: Vec<u16> = self.rows.iter().copied().collect();
                        for (i, code) in codes.iter().enumerate() {
                            let is_voice = *code == 63;
                            let key_str = code.to_string();
                            let label = mapping::key_label(*code, &self.local);
                            if is_voice {
                                ui.label(egui::RichText::new(label).strong());
                                ui.colored_label(
                                    egui::Color32::from_rgb(53, 132, 228),
                                    "固定功能：按住说话（PTT），不可映射",
                                );
                                ui.label("");
                                ui.label("");
                                ui.end_row();
                                continue;
                            }
                            let has_cfg = self
                                .local
                                .keys
                                .get(&key_str)
                                .map(|k| !k.is_empty())
                                .unwrap_or(false);
                            let name_text = if has_cfg {
                                egui::RichText::new(label).strong()
                            } else {
                                egui::RichText::new(label)
                            };
                            ui.add_sized([180.0, 20.0], egui::Label::new(name_text).truncate());
                            let kc = self.local.keys.entry(key_str).or_default();
                            let base = format!("k{i}_");
                            action_editor(ui, &mut kc.click, &format!("{base}c"));
                            action_editor(ui, &mut kc.double_click, &format!("{base}d"));
                            action_editor(ui, &mut kc.long_press, &format!("{base}l"));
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
            // GNOME 标题栏字体回退不了 CJK（会显示方框），标题用英文
            .with_title("Xiaomi Remote - Key Mapping")
            .with_inner_size([960.0, 640.0])
            .with_min_inner_size([780.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Xiaomi Remote - Key Mapping",
        options,
        Box::new(move |cc| Ok(Box::new(MappingApp::new(cc, shared, learn_rx, learning_flag)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI 退出: {e}"))
}
