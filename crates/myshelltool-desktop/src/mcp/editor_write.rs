//! One GUI-created document lease. A successful receipt only comes from Save.

use serde_json::{Map, Value};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use zeroize::Zeroizing;

pub(crate) const MAX_BYTES: usize = 32 * 1024;
pub(crate) const LEASE: Duration = Duration::from_secs(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Waiting,
    DraftOnly,
    DraftNotSaved,
    Saved(u64),
    Refused,
    Stale,
    Failed,
    Unconfirmed,
}

impl State {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Waiting | Self::DraftOnly)
    }
}

pub(crate) struct Job {
    pub content: Zeroizing<String>,
    pub intent: Zeroizing<String>,
    deadline: Instant,
    state: watch::Sender<State>,
    current: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl Job {
    #[cfg(feature = "desktop")]
    pub fn authorization_current(&self) -> bool {
        !self.state().is_terminal()
            && self.deadline > Instant::now()
            && self.current.as_ref().is_none_or(|check| check())
            && !self.state().is_terminal()
    }

    #[cfg(feature = "desktop")]
    pub fn scope_current(&self) -> bool {
        self.state() == State::DraftOnly
            && self.authorization_current()
            && self.state() == State::DraftOnly
    }
    pub fn state(&self) -> State {
        *self.state.borrow()
    }

    pub fn transition(&self, next: State) -> bool {
        self.state.send_if_modified(|current| {
            if current.is_terminal() {
                return false;
            }
            if self.deadline <= Instant::now() {
                *current = if *current == State::DraftOnly {
                    State::DraftNotSaved
                } else {
                    State::Stale
                };
                return true;
            }
            if matches!(next, State::DraftOnly) && *current != State::Waiting {
                return false;
            }
            if matches!(next, State::Saved(_)) && *current != State::DraftOnly {
                return false;
            }
            *current = if next == State::Stale && *current == State::DraftOnly {
                State::DraftNotSaved
            } else {
                next
            };
            true
        }) && self.state() == next
    }

    pub async fn wait(&self) -> State {
        let mut rx = self.state.subscribe();
        tokio::select! { biased;
            result = rx.wait_for(|state| state.is_terminal()) => result.map(|state| *state).unwrap_or(State::Unconfirmed),
            _ = tokio::time::sleep_until(self.deadline.into()) => {
                self.transition(State::Stale);
                self.state()
            },
        }
    }
}

struct Lease {
    ticket: u128,
    asset: String,
    path: String,
    deadline: Instant,
    job: Option<Arc<Job>>,
}

#[derive(Default)]
pub(crate) struct Broker(Mutex<Option<Lease>>);

impl Broker {
    #[cfg(any(feature = "desktop", test))]
    pub fn arm(&self, asset: String, path: String) -> Option<u128> {
        let mut lease = self.0.lock().ok()?;
        if let Some(job) = lease.as_ref().and_then(|old| old.job.as_ref()) {
            job.transition(State::Stale);
        }
        let ticket = rand::random();
        *lease = Some(Lease {
            ticket,
            asset,
            path,
            deadline: Instant::now() + LEASE,
            job: None,
        });
        Some(ticket)
    }

    pub fn revoke(&self) {
        if let Ok(mut lease) = self.0.lock()
            && let Some(job) = lease.take().and_then(|lease| lease.job)
        {
            job.transition(State::Stale);
        }
    }

    #[cfg(any(feature = "desktop", test))]
    pub fn retire(&self, ticket: u128, result: State) {
        if let Ok(mut lease) = self.0.lock()
            && lease.as_ref().is_some_and(|lease| lease.ticket == ticket)
            && let Some(job) = lease.take().and_then(|lease| lease.job)
        {
            job.transition(result);
        }
    }

    #[cfg(any(feature = "desktop", test))]
    pub fn job(&self, ticket: u128) -> Option<Arc<Job>> {
        self.0
            .lock()
            .ok()?
            .as_ref()
            .filter(|lease| lease.ticket == ticket && lease.deadline > Instant::now())?
            .job
            .clone()
    }

    #[cfg(test)]
    pub fn submit(&self, args: Map<String, Value>) -> Result<Arc<Job>, &'static str> {
        self.submit_guarded(args, None)
    }

    pub fn submit_guarded(
        &self,
        mut args: Map<String, Value>,
        current: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    ) -> Result<Arc<Job>, &'static str> {
        let text = |args: &mut Map<String, Value>, key: &str| match args.remove(key) {
            Some(Value::String(value)) => Some(Zeroizing::new(value)),
            _ => None,
        };
        let asset = text(&mut args, "asset_id")
            .filter(|v| super::approval::valid_asset_id(v))
            .ok_or("需要本次会话的资产编号。")?;
        let path = text(&mut args, "path")
            .filter(|v| ordinary_path(v))
            .ok_or("路径必须是原生编辑器已选中的普通文本文件。")?;
        let content = text(&mut args, "content")
            .filter(|v| ordinary_text(v))
            .ok_or("建议内容超过上限或包含不可审阅内容。")?;
        let intent = text(&mut args, "intent")
            .filter(|v| {
                !v.trim().is_empty()
                    && v.len() <= 512
                    && !v.chars().any(super::unsafe_display_char)
                    && myshelltool_core::redact_output(v) == **v
            })
            .ok_or("需要可安全展示的操作意图。")?;
        if !args.is_empty() {
            return Err("只接受 asset_id、path、content、intent。");
        }
        let mut lease = self.0.lock().map_err(|_| "编辑器授权不可用。")?;
        let lease = lease
            .as_mut()
            .filter(|lease| {
                lease.asset == **asset
                    && lease.path == **path
                    && lease.deadline > Instant::now()
                    && lease.job.is_none()
            })
            .ok_or("请先在已打开的原生编辑器开启本次建议，路径和会话都须吻合。")?;
        let (state, _) = watch::channel(State::Waiting);
        let job = Arc::new(Job {
            content,
            intent,
            deadline: lease.deadline,
            state,
            current,
        });
        lease.job = Some(job.clone());
        Ok(job)
    }
}

pub(crate) fn ordinary_path(path: &str) -> bool {
    super::shareable_path(path)
        && path_allowed_by_components(path)
        && path.rsplit_once('.').is_some_and(|(_, ext)| {
            ext.eq_ignore_ascii_case("txt") || ext.eq_ignore_ascii_case("md")
        })
}

fn path_allowed_by_components(path: &str) -> bool {
    !path.split('/').filter(|v| !v.is_empty()).any(|part| {
        let name = part.to_ascii_lowercase();
        matches!(
            name.as_str(),
            "etc"
                | "usr"
                | "var"
                | "root"
                | "dev"
                | "proc"
                | "sys"
                | "boot"
                | "run"
                | "bin"
                | "sbin"
                | "opt"
                | "lib"
                | "lib64"
                | "conf"
                | "config"
                | "configs"
                | "configuration"
                | "secrets"
                | "credentials"
        ) || name.split(['.', '-', '_', ' ']).any(|word| {
            matches!(
                word,
                "password"
                    | "passwords"
                    | "passphrase"
                    | "secret"
                    | "secrets"
                    | "key"
                    | "token"
                    | "credential"
                    | "credentials"
                    | "config"
            )
        })
    })
}

pub(crate) fn ordinary_text(text: &str) -> bool {
    if text.len() > MAX_BYTES
        || !super::preview::shareable_text(text)
        || text.contains(['\t', '\u{feff}'])
    {
        return false;
    }
    text.lines().all(|line| {
        let line = line.trim_start().to_ascii_lowercase();
        ![
            "#!",
            "```",
            "~~~",
            "<?",
            "<script",
            "[",
            "$ ",
            "sudo ",
            "ssh ",
            "bash ",
            "sh ",
            "cmd ",
            "powershell ",
            "pwsh ",
            "curl ",
            "wget ",
            "exec ",
            "export ",
            "set ",
            "chmod ",
            "rm ",
        ]
        .iter()
        .any(|p| line.starts_with(p))
            && !line.split_once('=').is_some_and(|(key, _)| {
                !key.is_empty()
                    && key.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
                    })
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn editor_write_requires_exact_once_only_authorization_and_never_reports_draft_as_saved()
    {
        let broker = Broker::default();
        let asset = "a".repeat(32);
        let offer = |path: &str, content: &str| {
            json!({"asset_id":asset,"path":path,"content":content,"intent":"review prose"})
                .as_object()
                .unwrap()
                .clone()
        };
        let path = "/demo/readme.txt";
        assert!(broker.submit(offer(path, "Revised prose.\n")).is_err());
        let id = broker.arm(asset.clone(), path.into()).unwrap();
        for rejected in [
            offer("/demo/other.txt", "Revised prose.\n"),
            offer(path, "password=example\n"),
            offer(path, "#!/bin/sh\n"),
            offer(path, "```sh\n"),
            offer(path, "type=value\n"),
        ] {
            assert!(broker.submit(rejected).is_err());
        }
        let job = broker.submit(offer(path, "Revised prose.\n")).unwrap();
        assert!(Arc::ptr_eq(&job, &broker.job(id).unwrap()));
        assert!(!job.transition(State::Saved(15)));
        assert!(job.transition(State::DraftOnly));
        assert!(
            tokio::time::timeout(Duration::from_millis(15), job.wait())
                .await
                .is_err()
        );
        assert!(broker.submit(offer(path, "Other prose.\n")).is_err());
        broker.revoke();
        assert!(!job.transition(State::Saved(15)));
        assert_eq!(job.wait().await, State::DraftNotSaved);
    }

    #[test]
    fn editor_write_policy_rejects_control_paths_and_non_documents() {
        for path in [
            "/demo/.hidden.txt",
            "/etc/hosts.txt",
            "/home/name/credentials/notes.md",
            "/home/name/config.txt",
            "/demo/script.ps1",
            "/demo/app.yaml",
            "/demo/../demo/readme.txt",
        ] {
            assert!(!ordinary_path(path), "unexpected document type");
        }
        assert!(ordinary_path("/demo/readme.txt"));
        assert!(ordinary_text("A line of ordinary prose.\n"));
    }
}
