//! 独立于 Tauri 运行时，直接编译桌面实际使用的 Git 和 REST 适配器。
use myshelltool_core::sync::SyncPayload;
use serde::{Deserialize, Serialize};
#[allow(dead_code)]
#[path = "../src/sync/gist.rs"]
mod gist;
#[allow(dead_code)]
#[path = "../src/http.rs"]
mod http;
#[path = "../src/sync/transport.rs"]
mod transport;

const GITHUB_API_BASE: &str = "https://api.github.com";
const GIST_FILENAME: &str = "myshelltool-sync.json";
use gist::valid_gist_id;

#[tokio::test]
async fn invalid_id_never_opens_transport() {
    assert!(transport::transfer("invalid", "", "", None).await.is_err());
}

#[tokio::test]
#[ignore = "需用户明确授权新建和清理专用非公开 Gist，使用本机已授权的 GitHub CLI"]
async fn live_concurrent_gist() {
    use myshelltool_core::{
        sync::{pack_vault, unpack_vault, SyncVaultData},
        ConnectionAssetStore,
    };
    use serde_json::Value;
    let auth = std::process::Command::new("gh")
        .args(["auth", "token"])
        .output()
        .expect("需要 GitHub CLI");
    assert!(auth.status.success());
    let pat = std::str::from_utf8(&auth.stdout)
        .ok()
        .expect("无法读取授权")
        .trim();
    let client = http::shared_client().unwrap();
    let account: Value = client
        .get(format!("{GITHUB_API_BASE}/user"))
        .bearer_auth(pat)
        .send()
        .await
        .ok()
        .and_then(|r| r.error_for_status().ok())
        .expect("账号不可用")
        .json()
        .await
        .ok()
        .unwrap();
    let owner = account["id"].as_u64().unwrap();
    let marker = format!("myshelltool-test-{}", uuid::Uuid::new_v4());
    eprintln!("test label {marker}");
    let key = uuid::Uuid::new_v4().to_string();
    let vault = |name: &str| {
        SyncVaultData::new(
            ConnectionAssetStore {
                assets: vec![],
                groups: vec![format!("{marker}-{name}")],
            },
            vec![],
        )
    };
    let initial = pack_vault(&vault("base"), &key, 1).unwrap();
    let a = pack_vault(&vault("A"), &key, 2).unwrap();
    let b = pack_vault(&vault("B"), &key, 2).unwrap();
    let mut large = vault("large");
    large.assets_store.groups.push("X".repeat(1_100_000));
    let big = pack_vault(&large, &key, 3).unwrap();
    let raw = |p: &SyncPayload| serde_json::to_string(p).unwrap();
    let expected = [raw(&initial), raw(&a), raw(&b), raw(&big)];
    let created=client.post(format!("{GITHUB_API_BASE}/gists")).bearer_auth(pat)
        .json(&serde_json::json!({"public":false,"description":marker,"files":{(GIST_FILENAME):{"content":expected[0]}}}))
        .send().await.ok().and_then(|r|r.error_for_status().ok()).expect("专用备份创建失败");
    let meta: Value = created.json().await.ok().unwrap();
    let id = meta["id"].as_str().unwrap();
    assert!(valid_gist_id(id));
    let url = format!("{GITHUB_API_BASE}/gists/{id}");
    let owned = |value: &Value| {
        value["owner"]["id"].as_u64() == Some(owner)
            && value["public"] == false
            && value["description"] == marker
            && value["id"] == id
            && value["files"]
                .as_object()
                .is_some_and(|f| f.len() == 1 && f.contains_key(GIST_FILENAME))
    };
    assert!(owned(&meta) && meta["files"][GIST_FILENAME]["content"] == expected[0]);
    let exercise: Result<(), String> = async {
        let left = gist::read_backup(pat, id).await?;
        let right = gist::read_backup(pat, id).await?;
        if left.revision != right.revision || left.payload != initial {
            return Err("初始修订异常".into());
        }
        let (one, two) = tokio::join!(
            gist::write_backup(pat, id, left, &a),
            gist::write_backup(pat, id, right, &b)
        );
        eprintln!(
            "A={} B={}",
            one.as_ref().err().map_or("confirmed", String::as_str),
            two.as_ref().err().map_or("confirmed", String::as_str)
        );
        if one.is_ok() == two.is_ok() {
            return Err("应恰有一个提交成功".into());
        }
        let winner = gist::read_backup(pat, id).await?;
        let plaintext = unpack_vault(&winner.payload, &key)?;
        if plaintext != vault(if one.is_ok() { "A" } else { "B" }) {
            return Err("内容不匹配".into());
        }
        gist::write_backup(pat, id, winner, &big).await?;
        let got = gist::read_backup(pat, id).await?;
        if unpack_vault(&got.payload, &key)? != large {
            return Err("大文件不一致".into());
        }
        eprintln!("verified winner and >1 MiB encrypted backup");
        Ok(())
    }
    .await;
    let check: Value = client
        .get(&url)
        .bearer_auth(pat)
        .send()
        .await
        .ok()
        .unwrap()
        .json()
        .await
        .ok()
        .unwrap();
    assert!(owned(&check), "归属不明，已停止清理");
    let file = &check["files"][GIST_FILENAME];
    let matched = if file["truncated"] == true {
        if gist::read_backup(pat, id)
            .await
            .is_ok_and(|r| r.content == expected[3])
        {
            true
        } else {
            let link = reqwest::Url::parse(file["raw_url"].as_str().unwrap())
                .ok()
                .unwrap();
            assert!(
                link.scheme() == "https" && link.host_str() == Some("gist.githubusercontent.com")
            );
            let content = client
                .get(link)
                .send()
                .await
                .ok()
                .unwrap()
                .bytes()
                .await
                .ok()
                .unwrap();
            content.as_ref() == expected[3].as_bytes()
        }
    } else {
        expected
            .iter()
            .any(|s| file["content"].as_str() == Some(s.as_str()))
    };
    assert!(matched, "内容不明，已停止清理");
    assert_eq!(
        client
            .delete(&url)
            .bearer_auth(pat)
            .send()
            .await
            .ok()
            .unwrap()
            .status()
            .as_u16(),
        204
    );
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(pat)
            .send()
            .await
            .ok()
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    eprintln!("dedicated Gist deleted, readback 404");
    exercise.unwrap();
}
