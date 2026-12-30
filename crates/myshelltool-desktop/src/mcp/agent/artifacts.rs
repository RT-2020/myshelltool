//! Explicit temporary ownership only. The encrypted journal contains no file bodies or grants.
use super::*;
use crate::auth::{DpapiCodec, read_bounded, verify_entry};
use crate::files::{self, task_cleanup as fs};
use myshelltool_core::{SecretCodec, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::Map;
use std::time::Instant;
use zeroize::Zeroizing;

const STORE_LIMIT: u64 = 4 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(600);
type Args = Map<String, Value>;

pub(super) fn tools() -> Vec<(&'static str, &'static str, Value)> {
    let task = json!({"type":"object","additionalProperties":false,"properties":{
        "asset_id":{"type":"string"},"task_id":{"type":"string","pattern":"^[0-9a-f]{32}$"}
    },"required":["asset_id","task_id"]});
    vec![
        (
            "task_begin",
            "建立测试工作区，使用 task_id 和 purpose=temporary 创建临时文件。默认远端 /tmp，可选本机临时目录。交付文件请另存到工作区外。",
            json!({
                "type":"object","additionalProperties":false,"required":["asset_id"],
                "properties":{"asset_id":{"type":"string"},"remote_parent":{"type":"string","default":"/tmp"},"local":{"type":"boolean","default":false}}
            }),
        ),
        (
            "task_status",
            "查询本次工作区状态和待清理项数量。",
            task.clone(),
        ),
        (
            "task_finish",
            "结束本次工作区，只清理已登记且身份与版本仍然匹配的临时项。",
            task,
        ),
    ]
}

fn issue() -> Value {
    error(
        "cleanup_unverified",
        "临时记录或对象归属无法核实。已保留待核对项，未扩大清理范围。",
    )
}
fn invalid() -> Value {
    error(
        "invalid_task",
        "工作区、用途或任务参数无效。请使用本次 task_begin 的返回值。",
    )
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    tasks: HashMap<String, Task>,
    stages: Vec<Stage>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Stage {
    identity: String,
    local: bool,
    path: String,
    state: String,
}
#[derive(Clone, Serialize, Deserialize)]
struct Task {
    identity: String,
    roots: Vec<Root>,
    files: Vec<Entry>,
    review: bool,
    #[serde(default)]
    shells: u32,
}
#[derive(Clone, Serialize, Deserialize)]
struct Root {
    local: bool,
    path: String,
    proof: Option<fs::Directory>,
    marker: Option<(String, fs::Version)>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    local: bool,
    path: String,
    proof: Option<(fs::Version, u64, String)>,
}

struct Active {
    owner: [u8; 32],
    id: String,
    count: usize,
    last: Instant,
    closing: bool,
    cleaning: bool,
    due: bool,
}
#[derive(Default)]
struct State {
    journal: Journal,
    active: HashMap<String, Active>,
    damaged: bool,
    disk: Option<Vec<u8>>,
}
#[derive(Clone)]
pub(super) struct Store {
    path: PathBuf,
    state: Arc<Mutex<State>>,
}
impl Store {
    pub(super) fn end_session(&self, tag: &[u8]) {
        if let Ok(mut state) = self.state.lock() {
            for a in state.active.values_mut().filter(|a| &a.owner[..16] == tag) {
                a.closing = true;
                a.due = a.count == 0;
            }
        }
    }
    pub(super) fn summary(&self) -> Option<String> {
        let Ok(state) = self.state.try_lock() else {
            return None;
        };
        if state.damaged {
            return Some("临时记录无法核实，已暂停自动清理。".into());
        }
        let review = state
            .journal
            .tasks
            .values()
            .filter(|task| task.review)
            .count();
        let pending = state
            .journal
            .tasks
            .iter()
            .filter(|(key, task)| !task.review && state.active.get(*key).is_none_or(|a| a.closing))
            .count();
        let stages = state.journal.stages.len();
        (review+pending+stages>0).then(||format!("待清理工作区 {pending} · 进程退出待核对 {review} · 暂存记录 {stages}。重新访问获权资产后复核，无法确认的对象继续保留。"))
    }
    pub(super) fn details(&self) -> Vec<String> {
        let Ok(state) = self.state.try_lock() else {
            return vec![];
        };
        let mut entries = vec![];
        let location = |local| if local { "本机" } else { "远端" };
        for (key, task) in &state.journal.tasks {
            if !task.review && state.active.get(key).is_some_and(|a| !a.closing) {
                continue;
            }
            let why = if task.review {
                "进程退出待核实"
            } else {
                "归属、占用或连接待核实"
            };
            for root in &task.roots {
                entries.push(format!("{why} · {} · {}", location(root.local), root.path));
            }
        }
        for stage in &state.journal.stages {
            let why = if stage.state == "pending" {
                "暂存项待核实"
            } else {
                "暂存登记"
            };
            entries.push(format!(
                "{why} · {} · {}",
                location(stage.local),
                stage.path
            ));
        }
        entries.sort();
        entries
    }
    pub(super) fn open(profile: &Path) -> Self {
        let path = profile.join("native-mcp-temp.dpapi");
        let loaded = (|| {
            let Some(bytes) = read_bounded(&path, STORE_LIMIT).map_err(|_| ())? else {
                return Ok::<_, ()>((Journal::default(), None));
            };
            let raw = Zeroizing::new(DpapiCodec.decrypt(&bytes).map_err(|_| ())?);
            let mut journal: Journal = serde_json::from_slice(&raw).map_err(|_| ())?;
            if journal.tasks.iter().any(|(id, t)| {
                !super::super::approval::valid_asset_id(id)
                    || t.roots.iter().any(|r| !root_name(&r.path, id, r.local))
                    || t.files.iter().any(|e| !t.contains(e.local, &e.path))
            }) {
                return Err(());
            }
            for task in journal.tasks.values_mut() {
                if task.shells != 0 {
                    task.review = true;
                }
            }
            Ok((journal, Some(bytes)))
        })();
        let damaged = loaded.is_err();
        let (journal, disk) = loaded.unwrap_or_default();
        Self {
            path,
            state: Arc::new(Mutex::new(State {
                journal,
                disk,
                damaged,
                ..Default::default()
            })),
        }
    }
    fn verify(&self, state: &mut State) -> Reply<()> {
        if state.damaged
            || !matches!(read_bounded(&self.path,STORE_LIMIT),Ok(data) if data==state.disk)
        {
            state.damaged = true;
            return Err(issue());
        }
        Ok(())
    }
    fn write(&self, state: &mut State, next: Journal) -> Reply<()> {
        // One MCP listener holds the profile lock. Also reject stale workers after a service restart.
        static WRITERS: Mutex<()> = Mutex::new(());
        let _writer = WRITERS.lock().map_err(|_| issue())?;
        self.verify(state)?;
        let bytes = Zeroizing::new(serde_json::to_vec(&next).map_err(|_| issue())?);
        if bytes.len() > STORE_LIMIT as usize {
            return Err(issue());
        }
        let data = DpapiCodec.encrypt(&bytes).map_err(|_| issue())?;
        verify_entry(&self.path, false).map_err(|_| issue())?;
        if data.len() > STORE_LIMIT as usize
            || write_atomic(&self.path, &data).is_err()
            || !matches!(read_bounded(&self.path,STORE_LIMIT),Ok(Some(read)) if read==data)
        {
            state.damaged = true;
            return Err(issue());
        }
        state.disk = Some(data);
        state.journal = next;
        Ok(())
    }
    fn update(&self, mutate: impl FnOnce(&mut Journal) -> Reply<()>) -> Reply<()> {
        let mut state = self.state.lock().map_err(|_| issue())?;
        let mut next = state.journal.clone();
        mutate(&mut next)?;
        self.write(&mut state, next)
    }
}
fn root_name(path: &str, id: &str, local: bool) -> bool {
    let name = format!("myshelltool-task-{id}");
    if local {
        Path::new(path).file_name().and_then(|s| s.to_str()) == Some(&name)
    } else {
        path.rsplit('/').next() == Some(&name) && files::agent::valid_remote(path)
    }
}
impl Task {
    fn contains(&self, local: bool, path: &str) -> bool {
        self.roots.iter().any(|r| {
            if local != r.local || r.proof.is_none() {
                return false;
            }
            if local {
                let target = Path::new(path);
                target.parent() == Some(Path::new(&r.path))
                    && target
                        .file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|name| {
                            files::join_local_path(Path::new(&r.path), name)
                                .is_ok_and(|p| p == target)
                        })
            } else {
                path.rsplit_once('/').is_some_and(|(parent, name)| {
                    parent == r.path
                        && files::join_remote_path(parent, name).is_ok_and(|p| p == path)
                })
            }
        })
    }
}

pub(super) struct Use {
    key: String,
    identity: String,
    store: Store,
    shell: bool,
}
impl Use {
    pub(super) fn matches(&self, identity: &str) -> bool {
        self.identity == identity
    }
}
impl Drop for Use {
    fn drop(&mut self) {
        if self.shell {
            let _ = self.store.update(|journal| {
                let task = journal.tasks.get_mut(&self.key).ok_or_else(issue)?;
                task.shells = task.shells.checked_sub(1).ok_or_else(issue)?;
                Ok(())
            });
        }
        if let Ok(mut state) = self.store.state.lock()
            && let Some(active) = state.active.get_mut(&self.key)
        {
            active.count = active.count.saturating_sub(1);
            active.last = Instant::now();
            active.due = active.closing && active.count == 0;
        }
    }
}
impl Asset {
    pub(in crate::mcp) fn task_id(&self) -> Option<&str> {
        self.ctx.task.as_ref().map(|t| t.key.as_str())
    }
    pub(in crate::mcp) fn without_task(&self) -> Self {
        let mut copy = self.clone();
        copy.ctx.task = None;
        copy.ctx.temporary = false;
        copy
    }
    pub(in crate::mcp) fn temporary(&self) -> bool {
        self.ctx.temporary
    }
    pub(in crate::mcp) fn staged(&self, local: bool, path: &str, event: &str) -> Reply<()> {
        let store = &self.ctx.shared.artifacts;
        store.update(|journal| {
            let found = journal
                .stages
                .iter()
                .position(|s| s.local == local && s.path == path && s.identity == self.identity());
            match (event, found) {
                ("intent", None) if journal.stages.len() < 2048 => journal.stages.push(Stage {
                    identity: self.identity().to_owned(),
                    local,
                    path: path.to_owned(),
                    state: event.into(),
                }),
                ("cleaned" | "retained", Some(i)) => {
                    journal.stages.remove(i);
                }
                ("created" | "pending", Some(i)) => journal.stages[i].state = event.to_owned(),
                _ => return Err(issue()),
            }
            Ok(())
        })
    }
    pub(in crate::mcp) fn temporary_start(&self, local: bool, path: &str) -> Reply<()> {
        if !self.temporary() {
            return Ok(());
        }
        let task = self.ctx.task.as_ref().ok_or_else(invalid)?;
        task.store.update(|journal| {
            let record = journal.tasks.get_mut(&task.key).ok_or_else(invalid)?;
            if !record.contains(local, path)
                || record.review
                || record
                    .files
                    .iter()
                    .any(|e| e.local == local && e.path == path)
            {
                return Err(invalid());
            }
            record.files.push(Entry {
                local,
                path: path.to_owned(),
                proof: None,
            });
            Ok(())
        })
    }
    pub(in crate::mcp) async fn temporary_done(
        &self,
        local: bool,
        path: &str,
        bytes: u64,
        sha256: &str,
    ) -> Reply<()> {
        if !self.temporary() {
            return Ok(());
        }
        let task = self.ctx.task.as_ref().ok_or_else(invalid)?;
        let client = if local {
            None
        } else {
            Some(self.files().await?)
        };
        let version = fs::version(client.as_ref(), path, bytes, sha256)
            .await
            .map_err(|_| issue())?;
        task.store.update(|journal| {
            let record = journal.tasks.get_mut(&task.key).ok_or_else(invalid)?;
            let entry = record
                .files
                .iter_mut()
                .find(|e| e.local == local && e.path == path && e.proof.is_none())
                .ok_or_else(invalid)?;
            entry.proof = Some((version, bytes, sha256.to_owned()));
            Ok(())
        })
    }
}
impl Context {
    // Restart never initiates a connection. Revisit prior cleanup only after a new,
    // successful request against the exact saved identity and host key.
    pub(super) fn resume_pending(&self, asset: &Asset) {
        let store = &self.shared.artifacts;
        let Ok(mut state) = store.state.lock() else {
            return;
        };
        if state.damaged {
            return;
        }
        let due = state
            .journal
            .tasks
            .iter()
            .filter_map(|(key, t)| {
                if t.identity != asset.identity() || t.review || t.shells != 0 {
                    return None;
                }
                if let Some(a) = state.active.get(key)
                    && (!a.closing
                        || a.cleaning
                        || a.count != 0
                        || a.due
                        || a.last.elapsed() < Duration::from_secs(5))
                {
                    return None;
                }
                Some(key.clone())
            })
            .collect::<Vec<_>>();
        for key in due {
            let a = state.active.entry(key).or_insert_with(|| Active {
                id: asset.id.clone(),
                owner: rand::random(),
                last: Instant::now(),
                count: 0,
                closing: true,
                cleaning: false,
                due: true,
            });
            a.id = asset.id.clone();
            a.due = true;
        }
    }
    pub(in crate::mcp) fn keep_workspace_for_review(&self) {
        if let Some(task) = &self.task {
            if task
                .store
                .update(|j| {
                    j.tasks.get_mut(&task.key).ok_or_else(invalid)?.review = true;
                    Ok(())
                })
                .is_err()
                && let Ok(mut state) = task.store.state.lock()
            {
                state.damaged = true;
            }
        }
    }
    pub(super) fn associate(&mut self, name: &str, args: &mut Args) -> Reply<()> {
        let transfer = matches!(name, "sftp_upload" | "sftp_download" | "sftp_write_file");
        if transfer {
            self.temporary = match args.remove("purpose") {
                None => false,
                Some(Value::String(s)) if s == "deliverable" => false,
                Some(Value::String(s)) if s == "temporary" => true,
                _ => return Err(invalid()),
            };
        }
        let Some(key) = args.remove("task_id") else {
            return if self.temporary {
                Err(invalid())
            } else {
                Ok(())
            };
        };
        if !transfer && !matches!(name, "ssh_exec" | "ssh_exec_async" | "sftp_read_file") {
            return Err(invalid());
        }
        let key = key.as_str().ok_or_else(invalid)?;
        let asset = self.asset(
            args.get("asset_id")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?,
            false,
        )?;
        let store = self.shared.artifacts.clone();
        let shell = matches!(name, "ssh_exec" | "ssh_exec_async");
        {
            let mut state = store.state.lock().map_err(|_| issue())?;
            if state.damaged
                || state
                    .journal
                    .tasks
                    .get(key)
                    .is_none_or(|task| task.review || task.identity != asset.identity())
            {
                return Err(invalid());
            }
            if !state
                .active
                .get(key)
                .is_some_and(|a| a.owner == self.owner && !a.closing && a.id == asset.id)
            {
                return Err(invalid());
            }
            if shell {
                let mut next = state.journal.clone();
                let record = next.tasks.get_mut(key).ok_or_else(invalid)?;
                record.shells = record.shells.checked_add(1).ok_or_else(issue)?;
                store.write(&mut state, next)?;
            }
            state.active.get_mut(key).ok_or_else(invalid)?.count += 1;
        }
        self.task = Some(Arc::new(Use {
            key: key.to_owned(),
            identity: asset.identity().to_owned(),
            store,
            shell,
        }));
        Ok(())
    }
    pub(super) async fn workspace(&self, name: &str, mut args: Args) -> Reply<Value> {
        let id = args.remove("asset_id").ok_or_else(invalid)?;
        let id = id.as_str().ok_or_else(invalid)?;
        if name == "task_begin" {
            let local = match args.remove("local") {
                None => false,
                Some(Value::Bool(b)) => b,
                _ => return Err(invalid()),
            };
            let parent = match args.remove("remote_parent") {
                None => "/tmp".into(),
                Some(Value::String(s)) => s,
                _ => return Err(invalid()),
            };
            if !args.is_empty() || !files::agent::valid_remote(&parent) {
                return Err(invalid());
            }
            let asset = self.asset(id, local)?;
            return self.begin(asset, parent, local).await;
        }
        let Some(Value::String(key)) = args.remove("task_id") else {
            return Err(invalid());
        };
        if !args.is_empty() {
            return Err(invalid());
        }
        let local = {
            let state = self.shared.artifacts.state.lock().map_err(|_| issue())?;
            let task = state.journal.tasks.get(&key).ok_or_else(invalid)?;
            if state
                .active
                .get(&key)
                .is_none_or(|a| a.owner != self.owner || a.id != id)
            {
                return Err(denied());
            }
            task.roots.iter().any(|r| r.local)
        };
        let asset = self.asset(id, local)?;
        if name == "task_finish" {
            return self.shared.cleanup(asset, &key).await;
        }
        let state = self.shared.artifacts.state.lock().map_err(|_| issue())?;
        let task = state.journal.tasks.get(&key).ok_or_else(invalid)?;
        if task.identity != asset.identity() {
            return Err(denied());
        }
        let active = state.active.get(&key).ok_or_else(invalid)?;
        Ok(
            json!({"task_id":key,"active_calls":active.count,"temporary_files":task.files.len(),
            "status":if task.review{"unconfirmed"}else if active.closing{"cleanup_pending"}else{"active"}}),
        )
    }
    async fn begin(&self, asset: Asset, parent: String, local: bool) -> Reply<Value> {
        if self.strict() {
            asset
                .confirm(
                    "建立测试工作区",
                    &format!(
                        "在 {parent} 下新建本任务的远端目录{}。结束时仅清理已登记的临时文件。",
                        if local { "和本机临时目录" } else { "" }
                    ),
                )
                .await?;
        }
        let client = asset.files().await?;
        if client.canonicalize(&parent).await.map_err(|_| issue())? != parent {
            return Err(invalid());
        }
        let key = format!("{:032x}", rand::random::<u128>());
        let component = format!("myshelltool-task-{key}");
        let remote = files::join_remote_path(&parent, &component).map_err(|_| invalid())?;
        let mut roots = vec![Root {
            local: false,
            path: remote.clone(),
            proof: None,
            marker: None,
        }];
        let mut home = None;
        if local {
            let root = fs::local_root().await.map_err(|_| issue())?;
            let path =
                files::join_local_path(Path::new(&root), &component).map_err(|_| invalid())?;
            let path = path.to_str().ok_or_else(invalid)?.to_owned();
            roots.push(Root {
                local: true,
                path: path.clone(),
                proof: None,
                marker: None,
            });
            home = Some(path);
        }
        let store = &self.shared.artifacts;
        asset.audit("task_begin", "requested")?;
        {
            let mut state = store.state.lock().map_err(|_| issue())?;
            if state.journal.tasks.len() >= 128 || state.journal.tasks.contains_key(&key) {
                return Err(issue());
            }
            let mut next = state.journal.clone();
            next.tasks.insert(
                key.clone(),
                Task {
                    identity: asset.identity().into(),
                    roots: roots.clone(),
                    files: vec![],
                    review: false,
                    shells: 0,
                },
            );
            store.write(&mut state, next)?;
            state.active.insert(
                key.clone(),
                Active {
                    owner: self.owner,
                    id: asset.id.clone(),
                    count: 1,
                    last: Instant::now(),
                    closing: false,
                    cleaning: false,
                    due: false,
                },
            );
        }
        let creating = Use {
            key: key.clone(),
            identity: asset.identity().into(),
            store: store.clone(),
            shell: false,
        };
        let result = async {
            for (index, root) in roots.iter().enumerate() {
                if !asset.current() {
                    return Err(denied());
                }
                let source = (!root.local).then_some(&client);
                if root.local {
                    files::create_local_dir(Path::new(&root.path))
                        .await
                        .map_err(|_| issue())?;
                } else {
                    files::agent::create_workspace(&client, &root.path)
                        .await
                        .map_err(|_| issue())?;
                }
                let proof = fs::directory(source, &root.path)
                    .await
                    .map_err(|_| issue())?;
                let marker = if root.local {
                    None
                } else {
                    if !asset.current() {
                        return Err(denied());
                    }
                    let name = format!(".myshelltool-owner-{:032x}", rand::random::<u128>());
                    let version = fs::mark(&client, &root.path, &name)
                        .await
                        .map_err(|_| issue())?;
                    Some((name, version))
                };
                store.update(|j| {
                    let root = &mut j.tasks.get_mut(&key).ok_or_else(issue)?.roots[index];
                    root.proof = Some(proof);
                    root.marker = marker;
                    Ok(())
                })?;
            }
            if !asset.current() {
                return Err(denied());
            }
            asset.audit("task_begin", "completed")
        }
        .await;
        drop(creating);
        if let Err(error) = result {
            let _ = self.shared.cleanup(asset, &key).await;
            return Err(error);
        }
        asset.progress(&key, "task_begin", "active", 0, 0, None);
        Ok(
            json!({"task_id":key,"remote_directory":remote,"local_directory":home,"idle_seconds":IDLE.as_secs(),
                  "next_action":"为本任务临时上传或写入指定 task_id 和 purpose=temporary，文件放在工作区的直接子路径，命令也须传 task_id。交付物另存，结束后调用 task_finish。"}),
        )
    }
}
impl Shared {
    pub(super) async fn expire_tasks(self: &Arc<Self>) {
        let due = self.artifacts.state.lock().ok().and_then(|state| {
            state.active.iter().find_map(|(key, a)| {
                let task = state.journal.tasks.get(key)?;
                (a.count == 0
                    && !a.cleaning
                    && !task.review
                    && (a.due || (!a.closing && a.last.elapsed() >= IDLE)))
                    .then(|| {
                        (
                            key.clone(),
                            a.id.clone(),
                            a.owner,
                            task.roots.iter().any(|r| r.local),
                        )
                    })
            })
        });
        let Some((key, id, owner, local)) = due else {
            return;
        };
        let mode = self.policy.refresh();
        let Some(revision) = self.approvals.agent_revision(&id, local) else {
            if let Ok(mut state) = self.artifacts.state.lock()
                && let Some(a) = state.active.get_mut(&key)
            {
                a.due = false;
                a.closing = true;
            }
            return;
        };
        let ctx = Context {
            owner,
            shared: self.clone(),
            revision,
            mode: mode.mode,
            policy_revision: mode.revision(),
            task: None,
            temporary: false,
        };
        if let Ok(asset) = ctx.asset(&id, local) {
            let shared = self.clone();
            tokio::spawn(async move {
                let _ = shared.cleanup(asset, &key).await;
            });
        } else if let Ok(mut state) = self.artifacts.state.lock()
            && let Some(a) = state.active.get_mut(&key)
        {
            a.due = false;
            a.closing = true;
        }
    }

    async fn cleanup(&self, asset: Asset, key: &str) -> Reply<Value> {
        let store = &self.artifacts;
        let task = {
            let mut state = store.state.lock().map_err(|_| issue())?;
            let task = state
                .journal
                .tasks
                .get(key)
                .filter(|t| t.identity == asset.identity())
                .ok_or_else(invalid)?
                .clone();
            store.verify(&mut state)?;
            if task.review {
                return Err(issue());
            }
            let active = state.active.get_mut(key).ok_or_else(invalid)?;
            active.closing = true;
            if active.count != 0 || active.cleaning {
                return Ok(
                    json!({"task_id":key,"status":"cleanup_pending","active_calls":active.count}),
                );
            }
            if task.shells != 0 {
                return Err(issue());
            }
            active.cleaning = true;
            active.due = false;
            task
        };
        let mut guard = CleanupGuard {
            store: store.clone(),
            key: key.to_owned(),
        };
        let outcome = self.clean_entries(&asset, &task).await;
        let mut state = store.state.lock().map_err(|_| issue())?;
        let mut next = state.journal.clone();
        let (kept, remaining) = match outcome {
            Ok(report) => report,
            Err(e) => {
                asset.progress(key, "task_finish", "cleanup_pending", 0, 0, None);
                return Err(e);
            }
        };
        let count = kept.len();
        let complete = count == 0 && remaining.is_empty();
        if complete {
            next.tasks.remove(key);
        } else {
            let update = next.tasks.get_mut(key).ok_or_else(issue)?;
            update.files = kept;
            update.roots = remaining;
        }
        store.write(&mut state, next)?;
        if complete {
            state.active.remove(key);
            guard.key.clear();
        }
        let status = if complete {
            "completed"
        } else {
            "cleanup_pending"
        };
        let _ = asset.audit("task_finish", status);
        asset.progress(key, "task_finish", status, 0, 0, None);
        Ok(
            json!({"task_id":key,"status":status,"removed_or_absent":task.files.len()-count,
            "pending_files":count,"pending_directories":state.journal.tasks.get(key).map_or(0,|t|t.roots.len()),
            "message":if complete{"已核实本次受管临时项清理完成。"}else{"存在无法核实的对象、占用或未登记内容，已保留待核对。"}}),
        )
    }
    async fn clean_entries(&self, asset: &Asset, task: &Task) -> Reply<(Vec<Entry>, Vec<Root>)> {
        asset.audit("task_finish", "checking")?;
        let authorized = || {
            asset.current()
                && self
                    .artifacts
                    .state
                    .lock()
                    .is_ok_and(|mut s| self.artifacts.verify(&mut s).is_ok())
        };
        let remote = if task.roots.iter().any(|r| !r.local) {
            Some(asset.files().await?)
        } else {
            None
        };
        let mut kept = vec![];
        let mut remaining = vec![];
        for root in &task.roots {
            let client = if root.local { None } else { remote.as_ref() };
            let owned = task.files.iter().filter(|e| e.local == root.local);
            if !asset.current() {
                return Err(denied());
            }
            if fs::missing(client, &root.path).await == Ok(true) {
                continue;
            }
            let verified = async || {
                root.proof.is_some()
                    && fs::directory(client, &root.path).await.ok() == root.proof
                    && (root.local
                        || fs::verify_marker(client, &root.path, root.marker.as_ref()).await)
            };
            if !verified().await {
                kept.extend(owned.cloned());
                remaining.push(root.clone());
                continue;
            }
            for entry in owned {
                if fs::missing(client, &entry.path).await == Ok(true) {
                    continue;
                }
                let safe = async {
                    let (proof, bytes, digest) = entry.proof.as_ref()?;
                    if !task.contains(entry.local, &entry.path)
                        || !asset.path_free(&entry.path).await
                        || fs::version(client, &entry.path, *bytes, digest)
                            .await
                            .ok()
                            .as_ref()
                            != Some(proof)
                        || !verified().await
                    {
                        return None;
                    }
                    fs::remove_owned(client, &entry.path, false, authorized)
                        .await
                        .ok()
                }
                .await;
                if safe.is_none() {
                    kept.push(entry.clone());
                }
            }
            if kept.iter().any(|e| e.local == root.local)
                || !verified().await
                || (!root.local
                    && !fs::remove_marker(client, &root.path, root.marker.as_ref(), authorized)
                        .await)
                || fs::directory(client, &root.path).await.ok() != root.proof
                || fs::remove_owned(client, &root.path, true, authorized)
                    .await
                    .is_err()
            {
                remaining.push(root.clone());
            }
        }
        Ok((kept, remaining))
    }
}
struct CleanupGuard {
    store: Store,
    key: String,
}
impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if !self.key.is_empty()
            && let Ok(mut state) = self.store.state.lock()
            && let Some(active) = state.active.get_mut(&self.key)
        {
            active.cleaning = false;
            active.last = Instant::now();
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    const KEY: &str = "0123456789abcdef0123456789abcdef";
    struct Profile(PathBuf);
    impl Profile {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "myshelltool-artifacts-{:032x}",
                rand::random::<u128>()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join("native-mcp-temp.dpapi"));
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    fn example() -> Task {
        Task {
            identity: "synthetic-host".into(),
            review: false,
            shells: 0,
            files: vec![],
            roots: vec![Root {
                path: format!("/tmp/myshelltool-task-{KEY}"),
                local: false,
                proof: Some(fs::Directory::Remote(1000, 1000, 0o40700)),
                marker: None,
            }],
        }
    }
    #[test]
    fn temporary_registration_requires_verified_direct_child() {
        let mut t = example();
        let dir = t.roots[0].path.clone();
        assert!(t.contains(false, &format!("{dir}/test.log")));
        for other in [
            "-other/test.log",
            "/../test.log",
            "/sub/test.log",
            "/./test.log",
            "/",
        ] {
            assert!(!t.contains(false, &format!("{dir}{other}")));
        }
        assert!(!t.contains(true, &format!("{dir}/test.log")));
        t.roots[0].proof = None;
        assert!(!t.contains(false, &format!("{dir}/test.log")));
    }
    #[test]
    fn stale_writer_cannot_reset_recovery_and_unfinished_shell_stays_for_review() {
        let dir = Profile::new();
        let store = Store::open(&dir.0);
        let old = Store::open(&dir.0);
        store
            .update(|j| {
                let mut task = example();
                task.shells = 1;
                j.tasks.insert(KEY.into(), task);
                Ok(())
            })
            .unwrap();
        let bytes = std::fs::read(&store.path).unwrap();
        assert!(!bytes.windows(KEY.len()).any(|b| b == KEY.as_bytes()));
        assert!(old.update(|_| Ok(())).is_err());
        assert_eq!(bytes, std::fs::read(&store.path).unwrap());
        let recovered = Store::open(&dir.0);
        let state = recovered.state.lock().unwrap();
        assert!(state.journal.tasks[KEY].review);
        assert!(state.active.is_empty());
    }
    #[test]
    fn corrupted_journal_preserves_original_bytes() {
        let dir = Profile::new();
        let store = Store::open(&dir.0);
        std::fs::write(&store.path, b"test-corrupt").unwrap();
        assert!(store.update(|_| Ok(())).is_err());
        assert!(Store::open(&dir.0).update(|_| Ok(())).is_err());
        assert_eq!(std::fs::read(&store.path).unwrap(), b"test-corrupt");
    }
    #[test]
    fn confirmed_close_defers_cleanup_until_last_use_in_same_session() {
        let dir = Profile::new();
        let store = Store::open(&dir.0);
        store.state.lock().unwrap().active.insert(
            KEY.into(),
            Active {
                owner: [7; 32],
                id: "saved".into(),
                count: 1,
                last: Instant::now(),
                closing: false,
                cleaning: false,
                due: false,
            },
        );
        let lease = Arc::new(Use {
            key: KEY.into(),
            identity: "synthetic-host".into(),
            store: store.clone(),
            shell: false,
        });
        let job = lease.clone();
        store.end_session(&[1; 16]);
        assert!(!store.state.lock().unwrap().active[KEY].closing);
        store.end_session(&[7; 16]);
        drop(lease);
        assert!(!store.state.lock().unwrap().active[KEY].due);
        drop(job);
        assert!(store.state.lock().unwrap().active[KEY].due);
    }
}
