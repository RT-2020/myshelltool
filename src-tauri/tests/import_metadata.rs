//! 只使用临时文件，验证真实预览和批量保存命令。路径已由测试创建，不访问用户的 SSH 配置。
use myshelltool_core::ConnectionAsset;
use std::{path::PathBuf, sync::Mutex};
use tauri::Manager;

struct AppState {
    asset_store_path: PathBuf,
    local_write_lock: Mutex<()>,
}
#[derive(serde::Serialize)]
struct ConnectionAssetList {
    source: &'static str,
    count: usize,
    assets: Vec<ConnectionAsset>,
    groups: Vec<String>,
}

mod ssh {
    pub fn expand_home_path(raw: &str) -> Result<String, String> {
        assert!(std::path::Path::new(raw).is_absolute());
        Ok(raw.to_owned())
    }
}

#[path = "../src/ssh_config_import.rs"]
mod ssh_config_import;
use ssh_config_import::{import_connection_metadata, import_ssh_config_preview};

#[test]
fn preview_and_atomic_append_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("connections.CSV");
    let saved = dir.path().join("connection-assets.json");
    let app = tauri::test::mock_app();
    app.manage(AppState {
        asset_store_path: saved.clone(),
        local_write_lock: Mutex::new(()),
    });
    let fixture = uuid::Uuid::new_v4().to_string();
    std::fs::write(&file, format!("\u{feff}name,host,port,username,group,password\r\n\"A,1\",example.invalid,22,qa,ops,{fixture}\r\nB,EXAMPLE.invalid,22,qa,ops,\r\nC,example.invalid,0,qa,ops,\r\n")).unwrap();
    let preview = |path: &std::path::Path| {
        serde_json::to_value(
            import_ssh_config_preview(app.state(), Some(path.to_str().unwrap().to_owned()), None)
                .unwrap(),
        )
        .unwrap()
    };
    let data = preview(&file);
    assert_eq!(data["candidates"].as_array().unwrap().len(), 2);
    assert!(data["candidates"][1]["conflictReason"].is_string());
    assert_eq!(data["warnings"].as_array().unwrap().len(), 2);
    assert!(!data.to_string().contains(&fixture));
    assert!(!saved.exists());

    let row = |source: &str, name: &str| {
        serde_json::from_value(serde_json::json!({
        "originalName":source, "name":name, "host":"example.invalid", "port":22, "username":"qa", "group":"ops"
    })).unwrap()
    };
    let first = import_connection_metadata(app.state(), vec![row("A,1", "A,1")]).unwrap();
    assert_eq!(first.count, 1);
    let baseline = std::fs::read(&saved).unwrap();
    let again = preview(&file);
    assert_eq!(
        again["candidates"][0]["conflictExistingId"],
        first.assets[0].id
    );
    assert!(
        import_connection_metadata(app.state(), vec![row("B", "renamed"), row("A,1", "A,1")])
            .is_err()
    );
    assert_eq!(std::fs::read(&saved).unwrap(), baseline);
    let result = import_connection_metadata(app.state(), vec![row("B", "renamed")]).unwrap();
    assert_eq!(result.count, 2);
    assert_eq!(result.assets[0], first.assets[0]);
    let disk = myshelltool_core::load_connection_asset_store(&saved).unwrap();
    assert_eq!(disk.assets, result.assets);
    assert_eq!(disk.groups, vec!["ops"]);
    assert!(disk
        .assets
        .iter()
        .all(|a| a.credential_id.is_none() && a.private_key_credential_id.is_none()));
    assert!(!std::fs::read_to_string(&saved).unwrap().contains(&fixture));
    let config = dir.path().join("config");
    std::fs::write(
        &config,
        "User qa\nHost single\nHostName example.invalid\nIdentityFile \"path with space\"\n",
    )
    .unwrap();
    let item = preview(&config);
    assert_eq!(item["candidates"][0]["identityFile"], "path with space");
    assert!(item["candidates"][0]["conflictReason"].is_string());
}
