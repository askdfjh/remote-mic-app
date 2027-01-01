//! 键位映射：TOML 配置的加载/保存、动作模型、组合键解析。

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// 单个手势绑定的动作。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Action {
    /// "none" | "exec"（命令/打开 App）| "keys"（模拟组合键）| "text"（常用语）| "mouse"（鼠标）
    pub kind: String,
    /// exec: shell 命令；keys: 组合键（"ctrl+alt+t"）；text: 要输入的文本；
    /// mouse: "up"/"down"/"left"/"right"/"click"（可选 ":距离"）
    #[serde(default)]
    pub value: String,
}

impl Action {
    pub fn none() -> Self {
        Self { kind: "none".into(), value: String::new() }
    }
    pub fn is_none(&self) -> bool {
        self.kind == "none"
    }
    pub fn is_empty_value(&self) -> bool {
        self.value.trim().is_empty()
    }
}

impl Default for Action {
    fn default() -> Self {
        Self::none()
    }
}

/// 按住手势的模式（对齐原版 hold profile）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct HoldConfig {
    /// "none" 不启用 | "repeat" 按住重复单击动作 | "hold" 按住模拟按键持续 | "long_hold" 长按后按住模拟键
    #[serde(default)]
    pub mode: String,
    /// "hold"/"long_hold" 时要持续按住的组合键（取第一个键码）
    #[serde(default)]
    pub action: Action,
}

impl HoldConfig {
    pub fn is_none(&self) -> bool {
        self.mode == "none" || self.mode.is_empty()
    }
}

/// 单个按键的手势配置。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct KeyConfig {
    #[serde(default)]
    pub click: Action,
    #[serde(default)]
    pub double_click: Action,
    #[serde(default)]
    pub long_press: Action,
    #[serde(default)]
    pub hold: HoldConfig,
}

impl KeyConfig {
    /// 所有手势都没配置 → 该键直接透传给系统（保持原生键盘行为）。
    pub fn is_empty(&self) -> bool {
        self.click.is_none()
            && self.double_click.is_none()
            && self.long_press.is_none()
            && self.hold.is_none()
    }
}

/// 手势识别时间（全部按键共用，对齐原版「识别时间」设置）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Timings {
    #[serde(default = "default_double_ms")]
    pub double_ms: u32,
    #[serde(default = "default_long_ms")]
    pub long_ms: u32,
    /// 按键速度：按住重复的间隔（毫秒，越小越快）
    #[serde(default = "default_repeat_ms")]
    pub repeat_ms: u32,
    /// 鼠标每次移动距离（1–100 点，默认 20，对齐原版）
    #[serde(default = "default_mouse_distance")]
    pub mouse_distance: u32,
}

fn default_double_ms() -> u32 {
    280
}
fn default_long_ms() -> u32 {
    600
}
fn default_repeat_ms() -> u32 {
    100
}
fn default_mouse_distance() -> u32 {
    20
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            double_ms: default_double_ms(),
            long_ms: default_long_ms(),
            repeat_ms: default_repeat_ms(),
            mouse_distance: default_mouse_distance(),
        }
    }
}

/// 整份映射：键码 → 手势配置。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Mapping {
    #[serde(default, rename = "keys")]
    pub keys: BTreeMap<String, KeyConfig>,
    /// 手势识别时间（毫秒）
    #[serde(default)]
    pub timings: Timings,
}

impl Mapping {
    pub fn get(&self, code: u16) -> Option<&KeyConfig> {
        self.keys.get(&code.to_string())
    }
}

/// 配置文件路径：~/.config/xiaomi-remote-mic/mapping.toml
pub fn config_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".config/xiaomi-remote-mic/mapping.toml")
}

/// 守护进程状态文件（GUI 读取显示）。
pub fn status_path() -> PathBuf {
    config_path().with_file_name("status")
}

/// 守护进程写入当前按键连接状态（"connected" | "waiting"）。
pub fn write_status(s: &str) {
    if let Some(dir) = config_path().parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(status_path(), s);
}

/// GUI 读取状态（文件不存在返回 None）。
pub fn read_status() -> Option<String> {
    std::fs::read_to_string(status_path()).ok().map(|s| s.trim().to_string())
}

pub fn load() -> Mapping {
    let path = config_path();
    match std::fs::read_to_string(&path) {
        Ok(s) => match toml::from_str(&s) {
            Ok(m) => m,
            Err(e) => {
                log::warn!("映射配置解析失败（{}），使用空配置", e);
                Mapping::default()
            }
        },
        Err(_) => Mapping::default(),
    }
}

pub fn save(m: &Mapping) -> Result<()> {
    let path = config_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, toml::to_string_pretty(m)?)
        .with_context(|| format!("写入 {}", path.display()))?;
    Ok(())
}

/// GUI 里预置展示的按键（Linux 键码 → 显示名）。
/// 实际键码以「键值学习」捕获为准；此表只是常用遥控键的常见映射。
pub const KNOWN_KEYS: &[(u16, &str)] = &[
    (116, "电源"),
    (103, "方向上"),
    (108, "方向下"),
    (105, "方向左"),
    (106, "方向右"),
    (28, "OK / 回车"),
    (158, "返回"),
    (172, "主页"),
    (139, "菜单"),
    (115, "音量+"),
    (114, "音量-"),
    (113, "静音"),
    (164, "播放/暂停"),
    (63, "语音键（PTT 专用，不可映射）"),
];

pub fn key_label(code: u16, map: &Mapping) -> String {
    if let Some((_, name)) = KNOWN_KEYS.iter().find(|(c, _)| *c == code) {
        return format!("{name} ({code})");
    }
    if map.keys.contains_key(&code.to_string()) {
        return format!("自定义键 {code}");
    }
    format!("未知键 {code}")
}

/// 组合键字符串 → Linux 键码列表。返回 None 表示解析失败。
/// 支持 "ctrl+shift+t"、"super+e"、"alt+F4"、"0x2e"、纯数字键码。
pub fn parse_combo(combo: &str) -> Option<Vec<u16>> {
    let mut codes = Vec::new();
    for part in combo.split('+') {
        let p = part.trim().to_lowercase();
        if p.is_empty() {
            return None;
        }
        let code = match p.as_str() {
            "ctrl" | "control" => 29,        // KEY_LEFTCTRL
            "shift" => 42,                   // KEY_LEFTSHIFT
            "alt" => 56,                     // KEY_LEFTALT
            "super" | "meta" | "win" => 125, // KEY_LEFTMETA
            "enter" | "return" => 28,
            "space" => 57,
            "tab" => 15,
            "esc" | "escape" => 1,
            "backspace" => 14,
            "up" => 103,
            "down" => 108,
            "left" => 105,
            "right" => 106,
            "home" => 102,
            "end" => 107,
            "pageup" => 104,
            "pagedown" => 109,
            "volumeup" => 115,
            "volumedown" => 114,
            "mute" => 113,
            "print" => 99,
            _ => {
                if let Some(hex) = p.strip_prefix("0x") {
                    u16::from_str_radix(hex, 16).ok()?
                } else if let Ok(n) = p.parse::<u16>() {
                    n
                } else if p.len() == 1 {
                    let c = p.chars().next().unwrap();
                    match c {
                        'a'..='z' => 30 + (c as u16 - 'a' as u16), // KEY_A = 30
                        '1'..='9' => c as u16 - '1' as u16 + 2,    // KEY_1 = 2
                        '0' => 11,
                        _ => return None,
                    }
                } else if let Some(f) = p.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                    if (1..=12).contains(&f) {
                        if f <= 10 { 58 + f as u16 } else { 87 + f as u16 - 11 } // F1=59..F10=68, F11=87, F12=88
                    } else {
                        return None;
                    }
                } else {
                    return None;
                }
            }
        };
        codes.push(code);
    }
    if codes.is_empty() { None } else { Some(codes) }
}

/// 鼠标动作解析："up" / "left:40" / "click" → (方向或点击, 距离)。
/// 返回 None 表示无效。
pub fn parse_mouse(value: &str) -> Option<(String, u32)> {
    let lowered = value.trim().to_lowercase();
    let mut parts = lowered.splitn(2, ':');
    let dir = parts.next()?.trim().to_string();
    let dist: u32 = match parts.next() {
        Some(d) => d.trim().parse().ok()?,
        None => 0,
    };
    match dir.as_str() {
        "up" | "down" | "left" | "right" => {
            if dist > 100 {
                None
            } else {
                Some((dir, if dist == 0 { 0 } else { dist })) // 距离 0 = 用全局默认
            }
        }
        "click" if dist == 0 => Some((dir, 0)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_combo() {
        assert_eq!(parse_combo("ctrl+alt+t"), Some(vec![29, 56, 30 + ('t' as u16 - 'a' as u16)]));
        assert_eq!(parse_combo("volumeup"), Some(vec![115]));
        assert_eq!(parse_combo("0x2e"), Some(vec![46]));
        assert_eq!(parse_combo("F5"), Some(vec![63]));
        assert_eq!(parse_combo("随便"), None);
    }

    #[test]
    fn test_mapping_roundtrip() {
        let mut m = Mapping::default();
        let kc = KeyConfig {
            click: Action { kind: "exec".into(), value: "firefox".into() },
            double_click: Action::none(),
            long_press: Action { kind: "keys".into(), value: "ctrl+alt+t".into() },
            hold: Default::default(),
        };
        m.keys.insert("116".into(), kc);
        let s = toml::to_string_pretty(&m).unwrap();
        let m2: Mapping = toml::from_str(&s).unwrap();
        assert_eq!(m, m2);
        assert!(!m2.get(116).unwrap().is_empty());
    }

    #[test]
    fn test_text_mouse_roundtrip() {
        let mut m = Mapping::default();
        m.keys.insert(
            "28".into(),
            KeyConfig {
                click: Action { kind: "text".into(), value: "你好，世界".into() },
                double_click: Action::none(),
                long_press: Action::none(),
                hold: HoldConfig {
                    mode: "repeat".into(),
                    action: Action { kind: "mouse".into(), value: "up".into() },
                },
            },
        );
        let s = toml::to_string_pretty(&m).unwrap();
        let m2: Mapping = toml::from_str(&s).unwrap();
        let kc = m2.get(28).unwrap();
        assert_eq!(kc.click.value, "你好，世界");
        assert_eq!(kc.hold.action.kind, "mouse");
        assert!(!kc.is_empty());
    }

    #[test]
    fn test_parse_mouse() {
        assert_eq!(parse_mouse("up"), Some(("up".into(), 0)));
        assert_eq!(parse_mouse("left:40"), Some(("left".into(), 40)));
        assert_eq!(parse_mouse("click"), Some(("click".into(), 0)));
        assert_eq!(parse_mouse("right:101"), None);
        assert_eq!(parse_mouse("跳"), None);
    }
}
