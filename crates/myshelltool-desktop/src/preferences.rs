use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

use myshelltool_desktop::asset_lock::{lock_profile_file, verify_directory, verify_path};
use myshelltool_desktop::terminal::TerminalPreferences;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppearancePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub theme: AppearancePreference,
    pub terminal_font: Option<String>,
    pub terminal_font_size: u8,
    #[serde(skip_serializing_if = "default_line_height")]
    pub terminal_line_height_tenths: u8,
    #[serde(skip_serializing_if = "default_mouse_reporting")]
    pub terminal_mouse_reporting: bool,
    #[serde(skip_serializing_if = "default_middle_scroll")]
    pub terminal_middle_scroll: bool,
    pub scrollback_lines: usize,
    pub transfer_limit: u8,
    pub auto_reconnect: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub restore_asset_windows_on_start: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: AppearancePreference::System,
            terminal_font: None,
            terminal_font_size: 12,
            terminal_line_height_tenths: 10,
            terminal_mouse_reporting: true,
            terminal_middle_scroll: false,
            scrollback_lines: 10_000,
            transfer_limit: 3,
            auto_reconnect: false,
            restore_asset_windows_on_start: false,
        }
    }
}

fn default_line_height(value: &u8) -> bool {
    *value == 10
}

fn default_mouse_reporting(value: &bool) -> bool {
    *value
}

fn default_middle_scroll(value: &bool) -> bool {
    is_false(value)
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Preferences {
    pub fn terminal(&self) -> TerminalPreferences<'_> {
        TerminalPreferences {
            font_family: self.terminal_font.as_deref(),
            font_size: self.terminal_font_size,
            line_height_tenths: self.terminal_line_height_tenths,
            scrollback_lines: self.scrollback_lines,
            mouse_reporting: self.terminal_mouse_reporting,
            middle_scroll: self.terminal_middle_scroll,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if !(9..=28).contains(&self.terminal_font_size)
            || !(10..=20).contains(&self.terminal_line_height_tenths)
            || !(1000..=50_000).contains(&self.scrollback_lines)
            || !(1..=5).contains(&self.transfer_limit)
        {
            return Err("设置数值超出允许范围。".into());
        }
        if self.terminal_font.as_ref().is_some_and(|font| {
            font.trim().is_empty() || font.len() > 150 || font.chars().any(char::is_control)
        }) {
            return Err("终端字体名称无效。".into());
        }
        Ok(())
    }
}

const MAX_PREFERENCES: u64 = 16 * 1024;

fn settings_path(root: &Path) -> PathBuf {
    root.join("preferences.json")
}

pub fn load(root: &Path) -> Result<Preferences, String> {
    let path = settings_path(root);
    verify_directory(root)?;
    verify_path(&path, false)?;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Preferences::default()),
        Err(_) => return Err("无法读取原生设置。原文件已保留。".into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_PREFERENCES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取原生设置。原文件已保留。")?;
    if bytes.len() as u64 > MAX_PREFERENCES {
        return Err("原生设置文件过大。原文件已保留。".into());
    }
    let settings: Preferences =
        serde_json::from_slice(&bytes).map_err(|_| "原生设置无法解析。原文件已保留。")?;
    settings.validate()?;
    Ok(settings)
}

pub fn save(
    root: &Path,
    previously_read: &Preferences,
    preferences: &Preferences,
) -> Result<(), String> {
    preferences.validate()?;
    let _lock = lock_profile_file(root, "preferences.lock", "原生设置")?;
    let current = load(root)?;
    if &current != previously_read {
        return Err("另一个原生窗口已修改设置，请重新打开窗口后再保存。".into());
    }
    let bytes = serde_json::to_vec_pretty(preferences).map_err(|_| "无法序列化原生设置。")?;
    myshelltool_core::write_atomic(settings_path(root), bytes)
        .map_err(|_| "无法写入原生设置。原文件已保留。".into())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn defaults_and_corrupt_or_concurrent_values_do_not_get_overwritten() {
        let root = std::env::temp_dir().join(format!(
            "myshelltool-native-settings-test-{:032x}",
            rand::random::<u128>()
        ));
        let initial = load(&root).unwrap();
        assert!(!root.exists());
        let changed = Preferences {
            terminal_font_size: 18,
            ..initial.clone()
        };
        save(&root, &initial, &changed).unwrap();
        assert_eq!(load(&root).unwrap().terminal_font_size, 18);
        let concurrent_save = lock_profile_file(&root, "preferences.lock", "原生设置").unwrap();
        assert!(save(&root, &changed, &initial).is_err());
        drop(concurrent_save);
        assert!(save(&root, &initial, &initial).is_err());
        let path = settings_path(&root);
        fs::write(&path, b"{").unwrap();
        assert!(save(&root, &changed, &initial).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{");
        fs::remove_file(path).unwrap();
        fs::remove_file(root.join("preferences.lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn terminal_settings_preserve_defaults_for_older_profiles_and_validate_updates() {
        let old = r#"{"terminal_font_size":14,"scrollback_lines":4000}"#;
        let original: Preferences = serde_json::from_str(old).unwrap();
        assert_eq!(original.terminal_line_height_tenths, 10);
        assert!(original.terminal_mouse_reporting);
        assert!(!original.terminal_middle_scroll);
        let encoded = serde_json::to_string(&original).unwrap();
        for field in ["line_height", "mouse_reporting", "middle_scroll"] {
            assert!(!encoded.contains(field));
        }
        let changed = Preferences {
            terminal_line_height_tenths: 16,
            terminal_mouse_reporting: false,
            terminal_middle_scroll: true,
            ..original
        };
        changed.validate().unwrap();
        let parsed: Preferences =
            serde_json::from_str(&serde_json::to_string(&changed).unwrap()).unwrap();
        assert!(parsed == changed);
        for invalid in [9, 21, 255] {
            assert!(
                Preferences {
                    terminal_line_height_tenths: invalid,
                    ..changed.clone()
                }
                .validate()
                .is_err()
            );
        }
    }
}
