//! Gist 既有备份只走 Git 条件提交。临时裸库仅处理密文，不加载用户的 Git 配置或执行外部 Git。
use super::GIST_FILENAME;
use git2::{
    Cred, CredentialType, FetchOptions, Oid, PushOptions, RemoteCallbacks, RemoteRedirect,
    Repository,
};
use std::cell::Cell;
use std::sync::OnceLock;

const STALE: &str = "云端修订已变化，请重新拉取并核对改动";
const UNKNOWN: &str = "未确认云端提交结果。请先检查云端版本，不要重复推送";
const READ_ERROR: &str = "无法读取备份的 Git 修订，请检查网络和 GitHub 授权";
const LOCAL_BRANCH: &str = "refs/heads/sync";

fn auth<'a>(url: &'a str, pat: &'a str) -> RemoteCallbacks<'a> {
    let mut cb = RemoteCallbacks::new();
    let mut provided = false;
    cb.credentials(move |target, _, allowed| {
        if provided || target != url || !allowed.contains(CredentialType::USER_PASS_PLAINTEXT) {
            return Err(git2::Error::from_str("无法确认 GitHub 授权"));
        }
        provided = true;
        Cred::userpass_plaintext("x-access-token", pat)
    });
    cb
}

fn proxy(url: &str) -> git2::ProxyOptions<'static> {
    let mut options = git2::ProxyOptions::new();
    if let Ok(dst) = url.parse()
        && let Some(selected) =
            hyper_util::client::proxy::matcher::Matcher::from_system().intercept(&dst)
    {
        options.url(&selected.uri().to_string());
    }
    options
}

struct Snapshot {
    repo: Repository,
    _dir: tempfile::TempDir,
    url: String,
    branch: String,
    tip: Oid,
}

impl Snapshot {
    fn fetch(url: String, pat: &str, expected: &str) -> Result<Self, String> {
        static INIT: OnceLock<bool> = OnceLock::new();
        // SAFETY: 所有 libgit2 网络连接都从本入口创建。进程首次连接前设置一次，不在并发传输中改动。
        if !INIT.get_or_init(|| unsafe {
            git2::opts::set_server_connect_timeout_in_milliseconds(10_000).is_ok()
                && git2::opts::set_server_timeout_in_milliseconds(20_000).is_ok()
        }) {
            return Err("无法配置备份传输超时".into());
        }
        let dir = tempfile::tempdir().map_err(|_| "无法创建临时备份目录")?;
        let repo = Repository::init_bare(dir.path()).map_err(|_| "无法创建临时备份库")?;
        let config = git2::Config::open(&dir.path().join("config")).map_err(|_| READ_ERROR)?;
        repo.set_config(&config).map_err(|_| READ_ERROR)?;
        let (branch, tip) = {
            let mut remote = repo.remote_anonymous(&url).map_err(|_| READ_ERROR)?;
            let mut opts = FetchOptions::new();
            opts.remote_callbacks(auth(&url, pat))
                .follow_redirects(RemoteRedirect::None)
                .download_tags(git2::AutotagOption::None);
            if url.starts_with("https://") {
                opts.depth(1).proxy_options(proxy(&url));
            }
            remote
                .fetch(&["HEAD"], Some(&mut opts), None)
                .map_err(|e| format!("{READ_ERROR}（{:?}/{:?}）", e.class(), e.code()))?;
            let refs = remote.list().map_err(|_| READ_ERROR)?;
            let head = refs.iter().find(|r| r.name() == "HEAD").ok_or(READ_ERROR)?;
            let tip = head.oid();
            if tip.to_string() != expected {
                return Err(STALE.into());
            }
            let branch = head.symref_target().ok_or("无法确定云端默认分支")?;
            if !branch.starts_with("refs/heads/")
                || !git2::Reference::is_valid_name(branch)
                || !refs.iter().any(|r| r.name() == branch && r.oid() == tip)
            {
                return Err("无法核对云端默认分支".into());
            }
            (branch.to_owned(), tip)
        };
        Ok(Self {
            repo,
            _dir: dir,
            url,
            branch,
            tip,
        })
    }

    fn content(&self) -> Result<String, String> {
        let tree = self
            .repo
            .find_commit(self.tip)
            .and_then(|c| c.tree())
            .map_err(|_| READ_ERROR)?;
        let entry = tree.get_name(GIST_FILENAME).ok_or(READ_ERROR)?;
        if entry.filemode() != 0o100644 {
            return Err("备份文件类型异常".into());
        }
        let blob = self.repo.find_blob(entry.id()).map_err(|_| READ_ERROR)?;
        if blob.content().len() > super::MAX_PAYLOAD_BYTES {
            return Err("加密备份超过支持上限".into());
        }
        String::from_utf8(blob.content().to_vec()).map_err(|_| "备份文件编码异常".into())
    }

    fn push(&self, pat: &str, content: &str) -> Result<String, String> {
        let build = || -> Result<Oid, git2::Error> {
            let parent = self.repo.find_commit(self.tip)?;
            let mut entries = self.repo.treebuilder(Some(&parent.tree()?))?;
            entries.insert(GIST_FILENAME, self.repo.blob(content.as_bytes())?, 0o100644)?;
            let tree = self.repo.find_tree(entries.write()?)?;
            let signature = git2::Signature::now("myshelltool", "sync@myshelltool.invalid")?;
            self.repo.commit(
                Some(LOCAL_BRANCH),
                &signature,
                &signature,
                "Update encrypted backup",
                &tree,
                &[&parent],
            )
        };
        let next = build().map_err(|_| "无法生成加密备份提交")?;
        let mut remote = self
            .repo
            .remote_anonymous(&self.url)
            .map_err(|_| READ_ERROR)?;
        let stale = Cell::new(false);
        let confirmed = Cell::new(false);
        let mut cb = auth(&self.url, pat);
        cb.push_negotiation(|updates| {
            // libgit2 的 src 是远端通告的旧值，dst 是即将提交的新值。服务端再对旧值做原子比较。
            if updates.len() != 1
                || updates[0].src() != self.tip
                || updates[0].dst() != next
                || updates[0].dst_refname()? != self.branch
            {
                stale.set(true);
                return Err(git2::Error::from_str(STALE));
            }
            Ok(())
        });
        cb.push_update_reference(|name, failure| {
            if name == self.branch && failure.is_none() {
                confirmed.set(true);
            }
            Ok(())
        });
        let mut opts = PushOptions::new();
        opts.remote_callbacks(cb)
            .proxy_options(proxy(&self.url))
            .follow_redirects(RemoteRedirect::None);
        let result = remote.push(
            &[format!("{LOCAL_BRANCH}:{}", self.branch)],
            Some(&mut opts),
        );
        if stale.get() || matches!(&result, Err(e) if e.code() == git2::ErrorCode::NotFastForward) {
            return Err(STALE.into());
        }
        if let Err(e) = result {
            return Err(format!("{UNKNOWN}（{:?}/{:?}）", e.class(), e.code()));
        }
        if !confirmed.get() {
            return Err(UNKNOWN.into());
        }
        Ok(next.to_string())
    }
}

pub(super) async fn transfer(
    id: &str,
    pat: &str,
    revision: &str,
    update: Option<(String, String)>,
) -> Result<String, String> {
    if !super::valid_gist_id(id) {
        return Err("备份标识无效".into());
    }
    let url = format!("https://gist.github.com/{id}.git");
    let pat = zeroize::Zeroizing::new(pat.to_owned());
    let revision = revision.to_owned();
    tokio::task::spawn_blocking(move || {
        let base = Snapshot::fetch(url, &pat, &revision)?;
        let current = base.content()?;
        match update {
            None => Ok(current),
            Some((expected, next)) if expected == current => base.push(&pat, &next),
            Some(_) => Err(STALE.into()),
        }
    })
    .await
    .map_err(|_| UNKNOWN.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_clients_cannot_replace_a_newer_commit() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init_bare(dir.path()).unwrap();
        repo.set_head("refs/heads/fixture").unwrap();
        let mut entries = repo.treebuilder(None).unwrap();
        entries
            .insert(GIST_FILENAME, repo.blob(b"initial").unwrap(), 0o100644)
            .unwrap();
        entries
            .insert("other", repo.blob(b"keep").unwrap(), 0o100644)
            .unwrap();
        let tree = repo.find_tree(entries.write().unwrap()).unwrap();
        let sig = git2::Signature::now("test", "test@example.invalid").unwrap();
        let rev = repo
            .commit(Some("HEAD"), &sig, &sig, "base", &tree, &[])
            .unwrap()
            .to_string();
        let local = dir.path().to_str().unwrap().to_owned();
        let a = Snapshot::fetch(local.clone(), "", &rev).unwrap();
        let b = Snapshot::fetch(local.clone(), "", &rev).unwrap();
        let next = a.push("", "first").unwrap();
        assert!(b.push("", "second").is_err());
        assert!(Snapshot::fetch(local.clone(), "", &rev).is_err());
        let latest = Snapshot::fetch(local, "", &next).unwrap();
        assert_eq!(latest.content().unwrap(), "first");
        assert!(
            repo.head()
                .unwrap()
                .peel_to_tree()
                .unwrap()
                .get_name("other")
                .is_some()
        );
    }
}
