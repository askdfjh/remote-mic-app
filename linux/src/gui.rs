//! 键位映射设置窗口（独立进程，egui/eframe）。
//!
//! 不触碰 BLE/音频，只编辑映射配置文件；守护进程监听文件变化自动热重载。
//! 键值学习由本进程自己打开 evdev 只读监听（不 grab，不影响守护进程）。
//!
//! 版式对齐原版 SayAll：
//! - 「识别时间」区：双击 / 长按 / 按键速度，全部按键共用
//! - 「鼠标」区：移动距离
//! - 「键位映射」表格：按键 / 单击 / 双击 / 长按 / 按住 五列，列内控件统一宽度垂直对齐
//! - 每键四手势，动作类型：无 / 命令 / 按键 / 常用语 / 鼠标
//! - 「按住」对齐原版 hold profile：重复单击 / 模拟按键持续 / 长按后按住
//!
//! 视觉规范：GNOME 浅色，动作列统一「下拉 64 + 输入 116」结构，
//! 说明文字放卡片底部统一行，不挤进格子里。

use crate::mapping::{self, Action, Mapping};
use anyhow::Result;
use eframe::egui;
use std::time::Duration;

pub struct MappingApp {
    /// GUI 本地编辑副本；「保存」时写入 TOML（守护进程自动热重载）
    local: Mapping,
    learning: bool,
    learn_dev: Option<evdev::Device>,
    learn_hint: String,
    status: String,
    /// 守护进程按键连接状态（读 status 文件）
    dev_status: Option<String>,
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
                .insert(0, "cjk".into());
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

// —— 列宽常量：所有动作列共用同一结构，保证垂直对齐 ——
const COMBO_W: f32 = 64.0;
const INPUT_W: f32 = 116.0;
const KEYCOL_W: f32 = 120.0;

impl MappingApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        load_cjk_fonts(&cc.egui_ctx);
        configure_style(&cc.egui_ctx);
        let local = mapping::load();
        let rows = collect_rows(&local);
        Self {
            local,
            learning: false,
            learn_dev: None,
            learn_hint: String::new(),
            status: String::new(),
            dev_status: None,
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

/// 动作类型下拉（统一宽度）。
fn kind_combo(ui: &mut egui::Ui, kind: &mut String, uid: &str) {
    let selected = match kind.as_str() {
        "exec" => "命令",
        "keys" => "按键",
        "text" => "常用语",
        "mouse" => "鼠标",
        _ => "无",
    };
    egui::ComboBox::from_id_salt(uid)
        .selected_text(selected)
        .width(COMBO_W)
        .show_ui(ui, |ui| {
            ui.set_min_width(88.0);
            ui.selectable_value(kind, "none".to_string(), "无");
            ui.selectable_value(kind, "exec".to_string(), "命令");
            ui.selectable_value(kind, "keys".to_string(), "按键");
            ui.selectable_value(kind, "text".to_string(), "常用语");
            ui.selectable_value(kind, "mouse".to_string(), "鼠标");
        });
}

/// 动作格：类型下拉 + 输入框，「无」时输入框置灰显示占位。
fn action_editor(ui: &mut egui::Ui, action: &mut Action, uid: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        kind_combo(ui, &mut action.kind, uid);
        let enabled = action.kind != "none";
        let hint = match action.kind.as_str() {
            "exec" => "命令，如 firefox",
            "keys" => "如 ctrl+alt+t",
            "text" => "要输入的文字",
            "mouse" => "up/down/click",
            _ => "—",
        };
        ui.add_enabled(
            enabled,
            egui::TextEdit::singleline(&mut action.value)
                .desired_width(INPUT_W)
                .hint_text(hint),
        );
    });
}

/// 按住格：模式下拉 + 参数输入（同一列宽结构）。
fn hold_editor(ui: &mut egui::Ui, cfg: &mut crate::mapping::HoldConfig, uid: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let mut mode = if cfg.mode.is_empty() { "none".to_string() } else { cfg.mode.clone() };
        let selected = match mode.as_str() {
            "repeat" => "重复",
            "hold" => "按住键",
            "long_hold" => "长按按住",
            _ => "无",
        };
        egui::ComboBox::from_id_salt(uid)
            .selected_text(selected)
            .width(COMBO_W)
            .show_ui(ui, |ui| {
                ui.set_min_width(96.0);
                ui.selectable_value(&mut mode, "none".to_string(), "无");
                ui.selectable_value(&mut mode, "repeat".to_string(), "重复");
                ui.selectable_value(&mut mode, "hold".to_string(), "按住键");
                ui.selectable_value(&mut mode, "long_hold".to_string(), "长按按住");
            });
        cfg.mode = mode;
        match cfg.mode.as_str() {
            "repeat" => {
                // 输入框占位保持列结构（连发的就是上面配置的单击动作）
                ui.add_enabled(
                    false,
                    egui::TextEdit::singleline(&mut String::new())
                        .desired_width(INPUT_W)
                        .hint_text("连发单击动作"),
                );
            }
            m if m == "hold" || m == "long_hold" => {
                let hint = if m == "hold" { "松手释放，如 up" } else { "长按后按住，如 up" };
                ui.add_enabled(
                    true,
                    egui::TextEdit::singleline(&mut cfg.action.value)
                        .desired_width(INPUT_W)
                        .hint_text(hint),
                );
            }
            _ => {
                ui.add_enabled(
                    false,
                    egui::TextEdit::singleline(&mut String::new())
                        .desired_width(INPUT_W)
                        .hint_text("—"),
                );
            }
        }
    });
}

fn accent_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let btn = egui::Button::new(egui::RichText::new(text).strong().color(egui::Color32::WHITE))
        .fill(egui::Color32::from_rgb(53, 132, 228)) // GNOME 蓝
        .min_size(egui::vec2(0.0, 32.0));
    ui.add(btn)
}

/// 状态徽章：圆点 + 文案，带浅色底。
fn status_badge(ui: &mut egui::Ui, text: &str, dot: egui::Color32, bg: egui::Color32) {
    egui::Frame::default()
        .fill(bg)
        .rounding(egui::Rounding::same(12.0))
        .inner_margin(egui::Margin::symmetric(10.0, 4.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("●").color(dot).size(11.0));
                ui.label(egui::RichText::new(text).size(12.5));
            });
        });
}

/// 区块卡片容器：标题行（标题 + 右侧可选说明）。
fn card(ui: &mut egui::Ui, title: &str, subtitle: &str, add_body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::default()
        .fill(egui::Color32::from_rgb(250, 250, 249))
        .rounding(egui::Rounding::same(10.0))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(222, 221, 218)))
        .inner_margin(egui::Margin::symmetric(16.0, 12.0))
        .outer_margin(egui::Margin::symmetric(0.0, 8.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong(egui::RichText::new(title).size(16.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !subtitle.is_empty() {
                        ui.small(egui::RichText::new(subtitle)
                            .color(egui::Color32::from_rgb(120, 118, 112)));
                    }
                });
            });
            ui.add_space(6.0);
            add_body(ui);
        });
}

/// 统一宽度的滑块行（标签 + 滑块同行对齐）。
fn slider_row(
    ui: &mut egui::Ui,
    label: &str,
    val: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    suffix: &str,
) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).size(14.0));
        ui.add_sized([320.0, 20.0], egui::Slider::new(val, range).suffix(suffix).text(""));
    });
}

impl eframe::App for MappingApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 学习模式：轮询 evdev（只读，不 grab）
        if self.learning {
            let mut captured: Vec<u16> = Vec::new();
            let mut dev_error: Option<String> = None;
            if let Some(dev) = self.learn_dev.as_mut() {
                loop {
                    match dev.fetch_events() {
                        Ok(events) => {
                            let mut empty = true;
                            for ev in events {
                                empty = false;
                                if ev.event_type() == evdev::EventType::KEY
                                    && ev.value() == 1
                                    && ev.code() != 63
                                {
                                    captured.push(ev.code());
                                }
                            }
                            if empty {
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) => {
                            dev_error = Some(e.to_string());
                            break;
                        }
                    }
                }
            }
            if let Some(err) = dev_error {
                self.learn_hint = format!("✗ 读取遥控器失败: {err}");
                self.learning = false;
                self.learn_dev = None;
            }
            for code in captured {
                let key = code.to_string();
                if !self.local.keys.contains_key(&key) {
                    self.local.keys.insert(key, Default::default());
                    self.rows = collect_rows(&self.local);
                }
                self.learn_hint = format!("✓ 已捕获键码 {code}，可继续配置；再次点击「键值学习」停止");
                self.learning = false;
                self.learn_dev = None;
            }
        }

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.heading("小米遥控器键位映射");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if accent_button(ui, "保存").clicked() {
                        match mapping::save(&self.local) {
                            Ok(()) => {
                                self.status = "✓ 已保存。新设置从下一次按键开始生效。".to_string();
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
                        if self.learning {
                            self.learning = false;
                            self.learn_dev = None;
                            self.learn_hint.clear();
                        } else {
                            match crate::keys::find_remote_path()
                                .and_then(|p| evdev::Device::open(p).map_err(|e| e.into()))
                            {
                                Ok(dev) => {
                                    self.learn_dev = Some(dev);
                                    self.learning = true;
                                    self.learn_hint = "请按遥控器上的任意键…".to_string();
                                }
                                Err(e) => self.learn_hint = format!("✗ {e}"),
                            }
                        }
                    }
                });
            });
            ui.add_space(2.0);
            // 状态条（徽章样式，统一排一行）
            ui.horizontal(|ui| {
                if self.learning {
                    status_badge(
                        ui,
                        &self.learn_hint,
                        egui::Color32::from_rgb(53, 132, 228),
                        egui::Color32::from_rgb(232, 241, 252),
                    );
                } else if !self.learn_hint.is_empty() {
                    ui.label(&self.learn_hint);
                }
                if !self.status.is_empty() {
                    status_badge(
                        ui,
                        &self.status,
                        egui::Color32::from_rgb(38, 130, 66),
                        egui::Color32::from_rgb(230, 244, 233),
                    );
                }
                match self.dev_status.as_deref() {
                    Some("connected") => status_badge(
                        ui,
                        "按键功能已连接",
                        egui::Color32::from_rgb(38, 130, 66),
                        egui::Color32::from_rgb(230, 244, 233),
                    ),
                    Some("waiting") => status_badge(
                        ui,
                        "正在等待遥控器按键连接",
                        egui::Color32::from_rgb(224, 138, 0),
                        egui::Color32::from_rgb(253, 244, 226),
                    ),
                    _ => status_badge(
                        ui,
                        "按键映射未启用（守护进程未运行）",
                        egui::Color32::from_rgb(140, 130, 110),
                        egui::Color32::from_rgb(242, 241, 239),
                    ),
                }
            });
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                // —— 识别时间 ——
                card(ui, "识别时间", "全部普通按键共用", |ui| {
                    let mut double_ms = self.local.timings.double_ms as f32;
                    let mut long_ms = self.local.timings.long_ms as f32;
                    let mut repeat_ms = self.local.timings.repeat_ms as f32;
                    slider_row(ui, "双击等待时间", &mut double_ms, 100.0..=500.0, " ms");
                    slider_row(ui, "长按判定时间", &mut long_ms, 300.0..=1500.0, " ms");
                    slider_row(ui, "按键速度", &mut repeat_ms, 30.0..=300.0, " ms");
                    ui.small(
                        "设置了双击的按键，单击会稍等片刻以区分双击；设置了长按的按键，按住重复会停用。",
                    );
                    self.local.timings.double_ms = double_ms.round() as u32;
                    self.local.timings.long_ms = long_ms.round() as u32;
                    self.local.timings.repeat_ms = repeat_ms.round() as u32;
                });

                // —— 鼠标 ——
                card(ui, "鼠标", "连续移动需把「按住」设为重复", |ui| {
                    let mut md = self.local.timings.mouse_distance as f32;
                    slider_row(ui, "每次移动", &mut md, 1.0..=100.0, " 点");
                    ui.small(
                        "鼠标动作填 up / down / left / right（可带 \":距离\"，如 left:40）或 click；按住越久移动越快（最高 5 倍），松手停止。",
                    );
                    self.local.timings.mouse_distance = md.round() as u32;
                });

                // —— 键位映射 ——
                card(
                    ui,
                    "键位映射",
                    "全部手势为「无」的按键原样透传；语音键固定按住说话",
                    |ui| {
                        let configured =
                            self.local.keys.values().filter(|k| !k.is_empty()).count();
                        if configured == 0 {
                            ui.colored_label(
                                egui::Color32::from_rgb(140, 130, 110),
                                "💡 还没有配置任何动作：点右上角「键值学习」后按遥控器按键开始。",
                            );
                            ui.add_space(2.0);
                        }
                        egui::Grid::new("mapping_grid")
                            .striped(true)
                            .num_columns(5)
                            .spacing([16.0, 8.0])
                            .show(ui, |ui| {
                                // 表头（与列内容同宽对齐）
                                ui.add_sized(
                                    [KEYCOL_W, 20.0],
                                    egui::Label::new(egui::RichText::new("按键").strong()),
                                );
                                for h in ["单击", "双击", "长按", "按住"] {
                                    ui.add_sized(
                                        [COMBO_W + INPUT_W + 12.0, 20.0],
                                        egui::Label::new(egui::RichText::new(h).strong()),
                                    );
                                }
                                ui.end_row();

                                let codes: Vec<u16> = self.rows.iter().copied().collect();
                                for (i, code) in codes.iter().enumerate() {
                                    let is_voice = *code == 63;
                                    let key_str = code.to_string();
                                    let label = mapping::key_label(*code, &self.local);
                                    if is_voice {
                                        ui.add_sized(
                                            [KEYCOL_W, 20.0],
                                            egui::Label::new(egui::RichText::new(label).strong()),
                                        );
                                        ui.add_sized(
                                            [COMBO_W + INPUT_W + 12.0, 20.0],
                                            egui::Label::new(egui::RichText::new(
                                                "固定功能：按住说话（PTT），不可映射",
                                            )
                                            .color(egui::Color32::from_rgb(53, 132, 228))),
                                        );
                                        for _ in 0..3 {
                                            ui.add_sized(
                                                [COMBO_W + INPUT_W + 12.0, 20.0],
                                                egui::Label::new(""),
                                            );
                                        }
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
                                    ui.add_sized(
                                        [KEYCOL_W, 20.0],
                                        egui::Label::new(name_text).truncate(),
                                    );
                                    let kc = self.local.keys.entry(key_str).or_default();
                                    let base = format!("k{i}_");
                                    action_editor(ui, &mut kc.click, &format!("{base}c"));
                                    action_editor(ui, &mut kc.double_click, &format!("{base}d"));
                                    action_editor(ui, &mut kc.long_press, &format!("{base}l"));
                                    hold_editor(ui, &mut kc.hold, &format!("{base}h"));
                                    ui.end_row();
                                }
                            });
                        ui.add_space(4.0);
                        ui.small(
                            "「按住」模式：重复 = 按住时按按键速度连发单击动作；按住键 = 按住期间持续按住该键，松手释放；长按按住 = 达到长按时间后持续按住。",
                        );
                    },
                );

                ui.add_space(4.0);
                ui.small(format!("配置文件：{}", mapping::config_path().display()));
            });
        });

        // 学习模式与状态轮询需要持续重绘
        if self.learning {
            ctx.request_repaint_after(Duration::from_millis(30));
        } else {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}

/// GUI 入口：独立进程运行，不接触 BLE/音频/按键 grab。
pub fn run_gui_blocking() -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            // GNOME 标题栏字体回退不了 CJK（会显示方框），标题用英文
            .with_title("Xiaomi Remote - Key Mapping")
            .with_inner_size([1000.0, 720.0])
            .with_min_inner_size([820.0, 540.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Xiaomi Remote - Key Mapping",
        options,
        Box::new(|cc| Ok(Box::new(MappingApp::new(cc)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI 退出: {e}"))
}
