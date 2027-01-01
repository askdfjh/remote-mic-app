//! 键位映射设置窗口（独立进程，egui/eframe）。
//!
//! 不触碰 BLE/音频，只编辑映射配置文件；守护进程监听文件变化自动热重载。
//! 键值学习由本进程自己打开 evdev 只读监听（不 grab，不影响守护进程）。
//!
//! 版式与概念对齐原版 SayAll：
//! - 「识别时间」区：双击等待时间 / 长按判定时间，全部按键共用
//! - 每键四手势（单击/双击/长按/按住），动作类型：无 / 启动命令 / 模拟组合键
//! - 「按住」对齐原版 hold profile：重复单击 / 模拟按键持续 / 长按后按住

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

/// 单个动作格：类型下拉 + 输入框常驻（「无」时置灰显示占位提示）。
fn action_editor(ui: &mut egui::Ui, action: &mut Action, uid: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let mut kind = action.kind.clone();
        egui::ComboBox::from_id_salt(uid)
            .selected_text(match kind.as_str() {
                "exec" => "命令",
                "keys" => "按键",
                "text" => "常用语",
                "mouse" => "鼠标",
                _ => "无",
            })
            .width(62.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut kind, "none".to_string(), "无");
                ui.selectable_value(&mut kind, "exec".to_string(), "命令");
                ui.selectable_value(&mut kind, "keys".to_string(), "按键");
                ui.selectable_value(&mut kind, "text".to_string(), "常用语");
                ui.selectable_value(&mut kind, "mouse".to_string(), "鼠标");
            });
        action.kind = kind;
        let enabled = action.kind != "none";
        let hint = match action.kind.as_str() {
            "exec" => "如 gnome-calculator",
            "keys" => "如 ctrl+alt+t",
            "text" => "要输入的文字",
            "mouse" => "up/down/left/right/click",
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

/// 按住手势格：模式下拉 + 参数输入（对齐原版 hold profile）。
fn hold_editor(ui: &mut egui::Ui, cfg: &mut crate::mapping::HoldConfig, uid: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let mut mode = if cfg.mode.is_empty() { "none".to_string() } else { cfg.mode.clone() };
        egui::ComboBox::from_id_salt(uid)
            .selected_text(match mode.as_str() {
                "repeat" => "重复单击",
                "hold" => "模拟按键",
                "long_hold" => "长按后按住",
                _ => "无",
            })
            .width(78.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut mode, "none".to_string(), "无");
                ui.selectable_value(&mut mode, "repeat".to_string(), "重复单击");
                ui.selectable_value(&mut mode, "hold".to_string(), "模拟按键");
                ui.selectable_value(&mut mode, "long_hold".to_string(), "长按后按住");
            });
        cfg.mode = mode;
        match cfg.mode.as_str() {
            "repeat" => {
                ui.small("按住时重复执行单击动作");
            }
            m if m == "hold" || m == "long_hold" => {
                let hint = if m == "hold" { "按键，松手释放" } else { "长按时间后按住" };
                ui.add_enabled(
                    true,
                    egui::TextEdit::singleline(&mut cfg.action.value)
                        .desired_width(96.0)
                        .hint_text(hint),
                );
            }
            _ => {
                ui.add_enabled(false, egui::TextEdit::singleline(&mut String::new()).desired_width(96.0));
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

/// 区块卡片容器。
fn card(ui: &mut egui::Ui, title: &str, subtitle: &str, add_body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::default()
        .fill(egui::Color32::from_rgb(250, 250, 249))
        .rounding(egui::Rounding::same(10.0))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(222, 221, 218)))
        .inner_margin(egui::Margin::symmetric(14.0, 10.0))
        .outer_margin(egui::Margin::symmetric(0.0, 6.0))
        .show(ui, |ui| {
            ui.strong(egui::RichText::new(title).size(16.0));
            if !subtitle.is_empty() {
                ui.small(subtitle);
            }
            ui.add_space(4.0);
            add_body(ui);
        });
}

impl eframe::App for MappingApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 轮询守护进程状态（对齐原版状态文案）
        self.dev_status = mapping::read_status();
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
            if self.learning {
                ui.colored_label(egui::Color32::from_rgb(53, 132, 228), &self.learn_hint);
            } else if !self.learn_hint.is_empty() {
                ui.label(&self.learn_hint);
            }
            if !self.status.is_empty() {
                ui.colored_label(egui::Color32::from_rgb(38, 130, 66), &self.status);
            }
            match self.dev_status.as_deref() {
                Some("connected") => {
                    ui.colored_label(
                        egui::Color32::from_rgb(38, 130, 66),
                        "● 按键功能已连接",
                    );
                }
                Some("waiting") => {
                    ui.colored_label(
                        egui::Color32::from_rgb(224, 138, 0),
                        "◌ 正在等待遥控器按键连接",
                    );
                }
                _ => {
                    ui.colored_label(
                        egui::Color32::from_rgb(140, 130, 110),
                        "○ 按键映射未启用（守护进程未运行）",
                    );
                }
            }
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                // —— 识别时间 ——
                card(ui, "识别时间", "全部普通按键共用以下识别时间。", |ui| {
                    let mut double_ms = self.local.timings.double_ms as f32;
                    let mut long_ms = self.local.timings.long_ms as f32;
                    let mut repeat_ms = self.local.timings.repeat_ms as f32;
                    ui.add(
                        egui::Slider::new(&mut double_ms, 100.0..=500.0)
                            .text("双击等待时间")
                            .suffix(" ms"),
                    );
                    ui.add(
                        egui::Slider::new(&mut long_ms, 300.0..=1500.0)
                            .text("长按判定时间")
                            .suffix(" ms"),
                    );
                    ui.add(
                        egui::Slider::new(&mut repeat_ms, 30.0..=300.0)
                            .text("按键速度（按住重复间隔）")
                            .suffix(" ms"),
                    );
                    ui.small("设置了双击的按键，单击会稍等片刻以区分双击；设置了长按的按键，按住重复会停用。");
                    self.local.timings.double_ms = double_ms.round() as u32;
                    self.local.timings.long_ms = long_ms.round() as u32;
                    self.local.timings.repeat_ms = repeat_ms.round() as u32;
                });

                // —— 鼠标 ——
                card(
                    ui,
                    "鼠标",
                    "鼠标动作默认移动一次；把「按住」设为重复执行后可连续移动，按住越久移动越快（最高 5 倍），松手停止。",
                    |ui| {
                        let mut md = self.local.timings.mouse_distance as f32;
                        ui.add(
                            egui::Slider::new(&mut md, 1.0..=100.0).text("每次移动").suffix(" 点"),
                        );
                        ui.small("鼠标动作填 up / down / left / right（可加 \":距离\"，如 left:40），或 click（移动后按 OK 单击）。");
                        self.local.timings.mouse_distance = md.round() as u32;
                    },
                );

                // —— 键位映射 ——
                card(
                    ui,
                    "键位映射",
                    "配置了手势的按键由本程序接管；全部手势为「无」的按键原样透传给系统。语音键固定为按住说话。设置了长按的按键，「按住：重复单击」会停用。",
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
                            .spacing([18.0, 10.0])
                            .min_col_width(170.0)
                            .show(ui, |ui| {
                                ui.strong("按键");
                                ui.strong("单击");
                                ui.strong("双击");
                                ui.strong("长按");
                                ui.strong("按住");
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
                                    ui.add_sized(
                                        [150.0, 20.0],
                                        egui::Label::new(name_text).truncate(),
                                    );
                                    let kc = self.local.keys.entry(key_str).or_default();
                                    let long_set = !kc.long_press.is_none();
                                    let base = format!("k{i}_");
                                    action_editor(ui, &mut kc.click, &format!("{base}c"));
                                    action_editor(ui, &mut kc.double_click, &format!("{base}d"));
                                    action_editor(ui, &mut kc.long_press, &format!("{base}l"));
                                    hold_editor(ui, &mut kc.hold, &format!("{base}h"));
                                    if long_set && kc.hold.mode == "repeat" {
                                        ui.small("⚠ 设置了长按，按住重复已停用");
                                    }
                                    ui.end_row();
                                }
                            });
                    },
                );

                ui.add_space(4.0);
                ui.small(format!("配置文件：{}", mapping::config_path().display()));
            });
        });

        // 学习模式需要轮询，保持重绘
        if self.learning {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }
}

/// GUI 入口：独立进程运行，不接触 BLE/音频/按键 grab。
pub fn run_gui_blocking() -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            // GNOME 标题栏字体回退不了 CJK（会显示方框），标题用英文
            .with_title("Xiaomi Remote - Key Mapping")
            .with_inner_size([960.0, 680.0])
            .with_min_inner_size([780.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Xiaomi Remote - Key Mapping",
        options,
        Box::new(|cc| Ok(Box::new(MappingApp::new(cc)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI 退出: {e}"))
}
