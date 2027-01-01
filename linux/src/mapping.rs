//! 键位映射：TOML 配置的加载/保存、动作模型、组合键解析。

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// 单个手势绑定的动作。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Action {
    /// "none" | "exec" | "keys"
    pub kind: String,
    /// exec 时为 shell 命令；keys 时为组合键（如 "ctrl+alt+t"）；none 时忽略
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
}

impl Default for Action {
    fn default() -> Self {
        Self::none()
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
}

impl KeyConfig {
    /// 三个手势都没配置 → 该键直接透传给系统（保持原生键盘行为）。
    pub fn is_empty(&self) -> bool {
        self.click.is_none() && self.double_click.is_none() && self.long_press.is_none()
    }
}

/// 手势识别时间（全部按键共用，对齐原版「识别时间」设置）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Timings {
    #[serde(default = "default_double_ms")]
    pub double_ms: u32,
    #[serde(default = "default_long_ms")]
    pub long_ms: u32,
}

fn default_double_ms() -> u32 {
    280
}
fn default_long_ms() -> u32 {
    600
}

impl Default for Timings {
    fn default() -> Self {
        Self { double_ms: default_double_ms(), long_ms: default_long_ms() }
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
        };
        m.keys.insert("116".into(), kc);
        let s = toml::to_string_pretty(&m).unwrap();
        let m2: Mapping = toml::from_str(&s).unwrap();
        assert_eq!(m, m2);
        assert!(!m2.get(116).unwrap().is_empty());
    }
}
