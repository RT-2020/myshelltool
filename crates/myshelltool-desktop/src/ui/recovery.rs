use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::Path,
};

use gpui_kit::{Context, Focusable, Window};
use myshelltool_core::ConnectionAsset;
use myshelltool_desktop::asset_lock::{lock_profile_file, verify_directory, verify_path};
use serde::{Deserialize, Serialize};

use super::{Target, Workbench};

const FILE_NAME: &str = "workspace-restore.json";
const MAX_ASSETS: usize = 64;
const MAX_BYTES: u64 = 16 * 1024;

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RestorePlan {
    pub(super) assets: Vec<String>,
    pub(super) sidebar_collapsed: Option<bool>,
    pub(super) summary_collapsed: Option<bool>,
}

impl RestorePlan {
    fn validate(&self) -> Result<(), String> {
        if self.assets.len() > MAX_ASSETS
            || self.assets.iter().any(|id| {
                id.is_empty()
                    || id.len() > 80
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        {
            return Err("工作区恢复记录无效。原文件已保留。".into());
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
            Err(_) => return Err("无法读取工作区恢复记录。".into()),
        };
        let mut data = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(|_| "无法读取工作区恢复记录。")?;
        if data.len() as u64 > MAX_BYTES {
            return Err("工作区恢复记录超出大小限制。".into());
        }
        let plan: Self =
            serde_json::from_slice(&data).map_err(|_| "工作区恢复记录无法解析。原文件已保留。")?;
        plan.validate()?;
        Ok(plan)
    }

    fn save(&self, root: &Path, expected: &Self) -> Result<(), String> {
        self.validate()?;
        let _lock = lock_profile_file(root, "workspace-restore.lock", "工作区恢复记录")?;
        if &Self::load(root)? != expected {
            return Err("另一个窗口已保存工作区，请重新打开窗口后再保存。".into());
        }
        myshelltool_core::write_atomic(
            root.join(FILE_NAME),
            serde_json::to_vec(self).map_err(|_| "无法序列化工作区。")?,
        )
        .map_err(|_| "无法保存工作区。原文件已保留。".into())
    }
}

impl Workbench {
    pub(super) fn save_workspace(&mut self) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        let assets: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|session| session.asset_id.as_ref())
            .filter(|id| seen.insert(*id))
            .take(MAX_ASSETS + 1)
            .cloned()
            .collect();
        if assets.len() > MAX_ASSETS {
            return Err("工作区最多可记录 64 个已保存资产。".into());
        }
        let plan = RestorePlan {
            assets,
            sidebar_collapsed: self.sidebar_collapsed,
            summary_collapsed: self.summary_collapsed,
        };
        let expected = self.restore_plan.as_ref().map_err(Clone::clone)?;
        plan.save(self.asset_book.data_directory()?, expected)?;
        self.restore_plan = Ok(plan);
        Ok(())
    }

    pub(super) fn restored_assets(&self) -> impl Iterator<Item = &ConnectionAsset> {
        self.restore_plan
            .iter()
            .flat_map(|plan| &plan.assets)
            .filter_map(|id| {
                self.asset_book
                    .entries()
                    .assets
                    .iter()
                    .find(|asset| &asset.id == id)
            })
    }

    pub(super) fn restore_saved_asset(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let recovered = self.restored_assets().find(|asset| asset.id == id).cloned();
        if let Some(asset) = recovered {
            self.fill_target(&Target::from_asset(&asset), window, cx);
            self.form.configure_asset(asset, window, cx);
            self.form.host.focus_handle(cx).focus(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn snapshot_schema_blocks_secret_fields_and_only_accepts_asset_ids() {
        assert!(serde_json::from_str::<RestorePlan>(r#"{"assets":["native-id"],"sidebar_collapsed":null,"summary_collapsed":null,"password":"unused"}"#).is_err());
        assert!(
            RestorePlan {
                assets: vec!["../elsewhere".into()],
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            RestorePlan {
                assets: vec!["native-1_2".into()],
                ..Default::default()
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn snapshot_round_trip_refuses_stale_or_corrupt_updates() {
        let root = std::env::temp_dir().join(format!(
            "myshelltool-native-restore-test-{:032x}",
            rand::random::<u128>()
        ));
        let initial = RestorePlan::load(&root).unwrap();
        let changed = RestorePlan {
            assets: vec!["asset-2".into(), "asset-1".into()],
            sidebar_collapsed: Some(true),
            summary_collapsed: None,
        };
        changed.save(&root, &initial).unwrap();
        assert_eq!(RestorePlan::load(&root).unwrap(), changed);
        assert!(initial.save(&root, &initial).is_err());
        let path = root.join(FILE_NAME);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            r#"{"assets":["asset-2","asset-1"],"sidebar_collapsed":true,"summary_collapsed":null}"#
        );
        fs::write(&path, b"{").unwrap();
        assert!(initial.save(&root, &changed).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{");
        fs::remove_file(path).unwrap();
        fs::remove_file(root.join("workspace-restore.lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
