use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{ErrorKind, Read},
    path::Path,
};

use gpui_kit::{App, Bounds, Pixels, Size, Window, WindowBounds, point, px, size};
use myshelltool_desktop::asset_lock::{lock_profile_file, verify_directory, verify_path};
use serde::{Deserialize, Serialize};

use super::panes::PaneSizes;

const FILE_NAME: &str = "workbench-windows.json";
const MAX_BYTES: u64 = 64 * 1024;
const MAX_RECORDS: usize = 128;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WindowLayout {
    pub(super) sidebar_collapsed: Option<bool>,
    pub(super) summary_collapsed: Option<bool>,
    pub(super) collapsed_asset_groups: BTreeSet<String>,
    pub(super) placement: Option<Placement>,
    #[serde(skip_serializing_if = "PaneSizes::is_default")]
    pub(super) panes: PaneSizes,
}

/// GPUI reports monitor-local logical pixel units. The offsets below are measured
/// relative to that same monitor's visible work area, never across DPI domains.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Placement {
    pub(super) display: String,
    x_offset: i32,
    y_offset: i32,
    width: u32,
    height: u32,
}

impl Placement {
    fn is_valid(&self) -> bool {
        self.display.len() == 36
            && self
                .display
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b'-')
            && self.x_offset.unsigned_abs() <= 65000
            && self.y_offset.unsigned_abs() <= 65000
            && (1..=65000).contains(&self.width)
            && (1..=65000).contains(&self.height)
    }

    pub(super) fn capture(window: &Window, cx: &App) -> Option<Self> {
        let display = window.display(cx)?;
        let id = display.uuid().ok()?.to_string();
        let area = display.visible_bounds();
        if !matches!(window.window_bounds(), WindowBounds::Windowed(_)) {
            return None;
        }
        // The live client origin is in the desktop coordinate space used by GPUI's
        // work area. The saved WINDOWPLACEMENT normal position can use a work-area
        // offset on Windows and must not be mixed with that space.
        let bounds = window.bounds();
        let offset = bounds.origin - area.origin;
        let to_i32 = |value: Pixels| value.as_f32().round() as i32;
        let saved = Self {
            display: id,
            x_offset: to_i32(offset.x),
            y_offset: to_i32(offset.y),
            width: to_i32(bounds.size.width).try_into().ok()?,
            height: to_i32(bounds.size.height).try_into().ok()?,
        };
        saved.is_valid().then_some(saved)
    }

    pub(super) fn fit(&self, area: Bounds<Pixels>, minimum: Size<Pixels>) -> Bounds<Pixels> {
        let minimum = minimum.min(&area.size);
        let restored = size(
            px(self.width as f32)
                .max(minimum.width)
                .min(area.size.width),
            px(self.height as f32)
                .max(minimum.height)
                .min(area.size.height),
        );
        let origin = area.origin
            + point(
                px(self.x_offset as f32)
                    .max(px(0.))
                    .min(area.size.width - restored.width),
                px(self.y_offset as f32)
                    .max(px(0.))
                    .min(area.size.height - restored.height),
            );
        Bounds::new(origin, restored)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetWindow {
    open: bool,
    layout: WindowLayout,
}

#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WindowState {
    #[serde(skip_serializing_if = "Option::is_none")]
    main: Option<WindowLayout>,
    assets: BTreeMap<String, AssetWindow>,
}

fn valid_asset_id(id: &str) -> bool {
    (1..=80).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl WindowState {
    pub(super) fn layout(&self, is_main: bool, asset_id: Option<&str>) -> Option<&WindowLayout> {
        if is_main {
            self.main.as_ref()
        } else {
            self.assets.get(asset_id?).map(|entry| &entry.layout)
        }
    }

    pub(super) fn open_assets(&self) -> impl Iterator<Item = &str> {
        self.assets
            .iter()
            .filter(|(_, entry)| entry.open)
            .map(|(id, _)| id.as_str())
    }

    fn validate(&self) -> Result<(), String> {
        let valid_layout = |layout: &WindowLayout| {
            layout.placement.as_ref().is_none_or(Placement::is_valid)
                && layout.collapsed_asset_groups.len() <= 128
                && layout
                    .collapsed_asset_groups
                    .iter()
                    .all(|path| path.len() <= 256 && !path.chars().any(char::is_control))
        };
        if self.assets.len() > MAX_RECORDS
            || self
                .main
                .as_ref()
                .is_some_and(|layout| !valid_layout(layout))
            || self
                .assets
                .iter()
                .any(|(id, entry)| !valid_asset_id(id) || !valid_layout(&entry.layout))
        {
            return Err("窗口记录含无效的布局或资产标识。原文件已保留。".into());
        }
        Ok(())
    }

    pub(super) fn load(root: &Path) -> Result<Self, String> {
        verify_directory(root)?;
        let path = root.join(FILE_NAME);
        verify_path(&path, false)?;
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(_) => return Err("无法读取原生窗口记录。".into()),
        };
        let mut data = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(|_| "无法读取原生窗口记录。")?;
        if data.len() as u64 > MAX_BYTES {
            return Err("原生窗口记录过大。原文件已保留。".into());
        }
        let state: Self =
            serde_json::from_slice(&data).map_err(|_| "原生窗口记录无法解析。原文件已保留。")?;
        state.validate()?;
        Ok(state)
    }

    pub(super) fn persist(
        root: &Path,
        is_main: bool,
        asset_id: Option<&str>,
        layout: WindowLayout,
        open: bool,
    ) -> Result<(), String> {
        if !is_main && asset_id.is_none() {
            return Ok(());
        }
        let _lock = lock_profile_file(root, "workbench-windows.lock", "原生窗口记录")?;
        let mut state = Self::load(root)?;
        let old = serde_json::to_vec(&state).map_err(|_| "无法序列化原生窗口记录。")?;
        if is_main {
            state.main = Some(layout);
        } else if let Some(id) = asset_id.filter(|id| valid_asset_id(id)) {
            state
                .assets
                .insert(id.to_owned(), AssetWindow { open, layout });
        } else {
            return Err("资产标识无效，未保存窗口记录。".into());
        }
        state.validate()?;
        let bytes = serde_json::to_vec(&state).map_err(|_| "无法序列化原生窗口记录。")?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err("新的窗口记录超出大小限制。原文件已保留。".into());
        }
        if bytes != old {
            myshelltool_core::write_atomic(root.join(FILE_NAME), bytes)
                .map_err(|_| "无法保存原生窗口记录。原文件已保留。")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_is_clamped_inside_a_smaller_or_negative_monitor_work_area() {
        let saved = Placement {
            display: "00000000-0000-0000-0000-000000000000".into(),
            x_offset: -400,
            y_offset: 1000,
            width: 1800,
            height: 3,
        };
        assert!(saved.is_valid());
        let area = Bounds::new(point(px(-1024.), px(32.)), size(px(1024.), px(680.)));
        let expected = Bounds::new(point(px(-1024.), px(112.)), size(px(1024.), px(600.)));
        assert_eq!(saved.fit(area, size(px(800.), px(600.))), expected);
        let area = Bounds::new(point(px(-600.), px(-32.)), size(px(600.), px(510.)));
        assert_eq!(saved.fit(area, size(px(800.), px(600.))), area);
    }

    #[test]
    fn updates_merge_distinct_windows_and_corruption_cannot_be_overwritten() {
        let root = std::env::temp_dir().join(format!(
            "myshelltool-window-state-{:032x}",
            rand::random::<u128>()
        ));
        let compact = WindowLayout {
            summary_collapsed: Some(true),
            ..Default::default()
        };
        WindowState::persist(&root, false, Some("asset-1"), compact.clone(), true).unwrap();
        WindowState::persist(&root, false, Some("asset-2"), WindowLayout::default(), true).unwrap();
        WindowState::persist(
            &root,
            false,
            Some("asset-2"),
            WindowLayout::default(),
            false,
        )
        .unwrap();
        WindowState::persist(&root, true, None, WindowLayout::default(), true).unwrap();
        let state = WindowState::load(&root).unwrap();
        assert_eq!(state.open_assets().collect::<Vec<_>>(), ["asset-1"]);
        assert_eq!(state.layout(false, Some("asset-1")), Some(&compact));
        let file = root.join(FILE_NAME);
        std::fs::write(&file, b"{").unwrap();
        assert!(WindowState::persist(&root, true, None, compact, true).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"{");
        std::fs::remove_file(file).unwrap();
        std::fs::remove_file(root.join("workbench-windows.lock")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
