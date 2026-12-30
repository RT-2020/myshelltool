//! Bounded, synthetic SFTP file tree used only by the explicit loopback profile.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, MutexGuard},
};

use russh_sftp::{
    protocol::{
        Attrs, Data, ExtendedReply, File, FileAttributes, Handle, Name, OpenFlags, Packet, Status,
        StatusCode, Version,
    },
    server::Handler,
};

const HOME: &str = "/demo";
const UPLOAD_TEST_DIRECTORY: &str = "/demo/transfer-lab";
const MAX_ENTRIES: usize = 128;
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

const FALLBACK_MTIME: u32 = 1_766_000_000;

#[derive(Clone)]
pub(super) struct MemoryFs(
    Arc<Mutex<BTreeMap<String, Node>>>,
    Option<RenameReply>,
    u32,
    #[cfg(test)] Option<TransferProbe>,
);

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TransferProbe {
    pub(crate) trace: Arc<Mutex<TransferTrace>>,
    pub(crate) uncertain: Arc<tokio::sync::watch::Sender<Vec<String>>>,
    pub(crate) hold_uncertain: Arc<tokio::sync::watch::Sender<bool>>,
}

#[cfg(test)]
impl Default for TransferProbe {
    fn default() -> Self {
        Self {
            trace: Default::default(),
            uncertain: Arc::new(tokio::sync::watch::channel(Vec::new()).0),
            hold_uncertain: Arc::new(tokio::sync::watch::channel(false).0),
        }
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TransferTrace {
    pub(crate) opened: Vec<(String, bool)>,
    pub(crate) chunks: Vec<(String, bool)>,
    pub(crate) peak: usize,
    pub(crate) read_peak: usize,
    pub(crate) write_peak: usize,
    reads: usize,
    writes: usize,
}

#[cfg(test)]
impl TransferProbe {
    fn opened(&self, path: &str, write: bool) {
        let mut trace = self.trace.lock().unwrap();
        trace.opened.push((path.to_owned(), write));
        if write {
            trace.writes += 1;
            trace.write_peak = trace.write_peak.max(trace.writes);
        } else {
            trace.reads += 1;
            trace.read_peak = trace.read_peak.max(trace.reads);
        }
        trace.peak = trace.peak.max(trace.reads + trace.writes);
    }

    fn closed(&self, write: bool) {
        let mut trace = self.trace.lock().unwrap();
        if write {
            trace.writes -= 1
        } else {
            trace.reads -= 1
        }
    }

    fn transferred(&self, path: &str, write: bool) {
        self.trace
            .lock()
            .unwrap()
            .chunks
            .push((path.to_owned(), write));
    }

    async fn unacknowledged_commit(&self, path: &str) {
        let mut release = self.hold_uncertain.subscribe();
        self.uncertain
            .send_modify(|paths| paths.push(path.to_owned()));
        let _ = release.wait_for(|held| !*held).await;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RenameReply {
    #[cfg(any(test, feature = "test-support"))]
    Success,
    #[cfg(any(test, feature = "test-support"))]
    Denied,
    #[cfg(test)]
    MissingAcknowledgement,
}

enum Node {
    Directory,
    Bytes(Vec<u8>, u32),
    Symlink,
    Metric,
}

enum OpenHandle {
    Directory { path: String, sent: bool },
    File { path: String, writable: bool },
}

pub(super) struct MemorySession {
    files: MemoryFs,
    handles: BTreeMap<String, OpenHandle>,
    next_handle: usize,
    samples: u64,
}

impl Default for MemoryFs {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryFs {
    pub(super) fn new() -> Self {
        Self(
            Arc::new(Mutex::new(BTreeMap::from([
                ("/".into(), Node::Directory),
                (HOME.into(), Node::Directory),
                ("/demo/示例".into(), Node::Directory),
                ("/demo/跳过的链接".into(), Node::Symlink),
                ("/proc".into(), Node::Directory),
                ("/proc/self".into(), Node::Directory),
                ("/proc/self/mountinfo".into(), Node::Metric),
                ("/volume".into(), Node::Directory),
                ("/unavailable".into(), Node::Directory),
                ("/proc/net".into(), Node::Directory),
                ("/proc/stat".into(), Node::Metric),
                ("/proc/meminfo".into(), Node::Metric),
                ("/proc/net/dev".into(), Node::Metric),
                ("/proc/net/route".into(), Node::Metric),
                ("/proc/diskstats".into(), Node::Metric),
                (
                    "/demo/hello.txt".into(),
                    Node::Bytes("SSH 回环示例文件\n".as_bytes().to_vec(), 0o600),
                ),
            ]))),
            None,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|elapsed| u32::try_from(elapsed.as_secs()).ok())
                .unwrap_or(FALLBACK_MTIME),
            #[cfg(test)]
            None,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn editor_rename(mut self, reject: Option<RenameReply>) -> Self {
        self.1 = reject;
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn add_upload_test_directory(&self) -> std::io::Result<()> {
        let mut files = self
            .lock()
            .map_err(|_| std::io::Error::other("无法创建回环传输测试目录"))?;
        files.insert(UPLOAD_TEST_DIRECTORY.into(), Node::Directory);
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn observe_transfers(mut self, probe: Option<TransferProbe>) -> Self {
        self.3 = probe;
        self
    }

    pub(super) fn open_session(&self) -> MemorySession {
        MemorySession {
            files: self.clone(),
            handles: BTreeMap::new(),
            next_handle: 0,
            samples: 0,
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, BTreeMap<String, Node>>, StatusCode> {
        self.0.lock().map_err(|_| StatusCode::Failure)
    }
}

impl MemorySession {
    fn handle(&mut self, id: u32, open: OpenHandle) -> Result<Handle, StatusCode> {
        if self.handles.len() >= MAX_ENTRIES {
            return Err(StatusCode::Failure);
        }
        let handle = self.next_handle.to_string();
        self.next_handle += 1;
        #[cfg(test)]
        if let (Some(probe), OpenHandle::File { path, writable }) = (&self.files.3, &open) {
            probe.opened(path, *writable);
        }
        self.handles.insert(handle.clone(), open);
        Ok(Handle { id, handle })
    }

    fn metadata(&self, id: u32, path: &str) -> Result<Attrs, StatusCode> {
        let files = self.files.lock()?;
        let node = files.get(path).ok_or(StatusCode::NoSuchFile)?;
        Ok(Attrs {
            id,
            attrs: node.attributes(path, self.files.2),
        })
    }
}

impl Node {
    fn attributes(&self, path: &str, mtime: u32) -> FileAttributes {
        let mut attrs = FileAttributes::empty();
        match self {
            Node::Directory => {
                attrs.permissions = Some(
                    if path
                        .rsplit('/')
                        .next()
                        .is_some_and(|name| name.starts_with("myshelltool-task-"))
                    {
                        0o040700
                    } else {
                        0o040755
                    },
                );
                attrs.uid = Some(1000);
                attrs.gid = Some(1000);
                attrs.mtime = Some(mtime);
            }
            Node::Bytes(data, mode) => {
                attrs.permissions = Some(0o100000 | mode);
                attrs.uid = Some(1000);
                attrs.gid = Some(1000);
                attrs.mtime = Some(mtime);
                attrs.size = Some(data.len() as u64);
            }
            Node::Symlink => attrs.permissions = Some(0o120777),
            Node::Metric => {
                // procfs reports zero length and generates bytes on reads.
                attrs.permissions = Some(0o100444);
                attrs.size = Some(0);
            }
        }
        attrs
    }
}

impl Handler for MemorySession {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Result<Version, StatusCode> {
        let mut version = Version::new();
        version
            .extensions
            .insert(russh_sftp::extensions::STATVFS.into(), "2".into());
        if self.files.1.is_some() {
            version
                .extensions
                .insert("posix-rename@openssh.com".into(), "1".into());
        }
        Ok(version)
    }

    async fn extended(
        &mut self,
        id: u32,
        request: String,
        data: Vec<u8>,
    ) -> Result<Packet, StatusCode> {
        if request == russh_sftp::extensions::STATVFS {
            let path: String =
                russh_sftp::de::from_bytes(&mut data.into()).map_err(|_| StatusCode::BadMessage)?;
            if path == "/unavailable" {
                return Err(StatusCode::OpUnsupported);
            }
            if !self
                .metadata(id, &canonical(&path)?)?
                .attrs
                .file_type()
                .is_dir()
            {
                return Err(StatusCode::Failure);
            }
            let volume = path == "/volume";
            let upload_test = path == UPLOAD_TEST_DIRECTORY
                || path
                    .strip_prefix(UPLOAD_TEST_DIRECTORY)
                    .is_some_and(|rest| rest.starts_with('/'));
            let stat = russh_sftp::extensions::Statvfs {
                block_size: 4096,
                fragment_size: 512,
                blocks: if upload_test {
                    16_384
                } else if volume {
                    200
                } else {
                    100
                },
                blocks_free: if upload_test { 8192 } else { 30 },
                blocks_avail: if upload_test { 8192 } else { 20 },
                inodes: 50,
                inodes_free: 12,
                inodes_avail: 12,
                fs_id: if upload_test {
                    3
                } else if volume {
                    2
                } else {
                    1
                },
                flags: 0,
                name_max: 255,
            };
            let data = russh_sftp::ser::to_bytes(&stat)
                .map_err(|_| StatusCode::Failure)?
                .to_vec();
            return Ok(ExtendedReply { id, data }.into());
        }
        if request != "posix-rename@openssh.com" || self.files.1.is_none() {
            return Err(StatusCode::OpUnsupported);
        }
        #[cfg(any(test, feature = "test-support"))]
        if self.files.1 == Some(RenameReply::Denied) {
            return Err(StatusCode::PermissionDenied);
        }
        let (source, target): (String, String) =
            russh_sftp::de::from_bytes(&mut data.into()).map_err(|_| StatusCode::BadMessage)?;
        let source = canonical(&source)?;
        let target = canonical(&target)?;
        let mut files = self.files.lock()?;
        if !matches!(files.get(&target), Some(Node::Bytes(..)))
            || !matches!(files.get(&source), Some(Node::Bytes(..)))
        {
            return Err(StatusCode::Failure);
        }
        let staged = files.remove(&source).ok_or(StatusCode::NoSuchFile)?;
        files.insert(target, staged);
        #[cfg(test)]
        if self.files.1 == Some(RenameReply::MissingAcknowledgement) {
            // The rename happened. Return a packet without an authoritative
            // status so the client must reconcile instead of assuming failure.
            return Ok(ExtendedReply {
                id,
                data: Vec::new(),
            }
            .into());
        }
        Ok(success(id).into())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusCode> {
        let name = canonical(&path)?;
        let attrs = self.metadata(id, &name)?.attrs;
        Ok(Name {
            id,
            files: vec![File::new(name, attrs)],
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        self.metadata(id, &canonical(&path)?)
    }

    async fn readlink(&mut self, id: u32, path: String) -> Result<Name, StatusCode> {
        let entry = self.metadata(id, &canonical(&path)?)?;
        if !entry.attrs.file_type().is_symlink() {
            return Err(StatusCode::Failure);
        }
        Ok(Name {
            id,
            files: vec![File::new("/demo/示例", FileAttributes::empty())],
        })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, StatusCode> {
        let Some(OpenHandle::File { path, .. }) = self.handles.get(&handle) else {
            return Err(StatusCode::Failure);
        };
        self.metadata(id, path)
    }

    async fn fsetstat(
        &mut self,
        id: u32,
        handle: String,
        attrs: FileAttributes,
    ) -> Result<Status, StatusCode> {
        let Some(OpenHandle::File { path, .. }) = self.handles.get(&handle) else {
            return Err(StatusCode::Failure);
        };
        let current = self.metadata(id, path)?.attrs;
        if attrs.permissions.is_some_and(|mode| mode & 0o7777 > 0o777)
            || attrs.uid.is_some_and(|uid| Some(uid) != current.uid)
            || attrs.gid.is_some_and(|gid| Some(gid) != current.gid)
        {
            return Err(StatusCode::PermissionDenied);
        }
        if let Some(mode) = attrs.permissions {
            let mut files = self.files.lock()?;
            let Some(Node::Bytes(_, permissions)) = files.get_mut(path) else {
                return Err(StatusCode::Failure);
            };
            *permissions = mode & 0o777;
        }
        Ok(success(id))
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        let path = canonical(&filename)?;
        let writable = flags.contains(OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE);
        {
            let mut files = self.files.lock()?;
            if writable {
                require_new(&files, &path)?;
                files.insert(path.clone(), Node::Bytes(Vec::new(), 0o600));
            } else if flags.bits() != OpenFlags::READ.bits()
                || !matches!(files.get(&path), Some(Node::Bytes(..) | Node::Metric))
            {
                return Err(StatusCode::NoSuchFile);
            }
        }
        self.handle(id, OpenHandle::File { path, writable })
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, StatusCode> {
        let path = canonical(&path)?;
        if !self.metadata(id, &path)?.attrs.is_dir() {
            return Err(StatusCode::Failure);
        }
        self.handle(id, OpenHandle::Directory { path, sent: false })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, StatusCode> {
        let Some(OpenHandle::Directory { path, sent }) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        if std::mem::replace(sent, true) {
            return Err(StatusCode::Eof);
        }
        let files = self.files.lock()?;
        let entries = files
            .iter()
            .filter(|(name, _)| parent(name) == Some(path.as_str()))
            .filter_map(|(path, node)| {
                path.rsplit_once('/').map(|(_, name)| {
                    File::new(name.to_owned(), node.attributes(path, self.files.2))
                })
            })
            .collect();
        Ok(Name { id, files: entries })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, StatusCode> {
        let _open = self.handles.remove(&handle).ok_or(StatusCode::Failure)?;
        #[cfg(test)]
        if let (Some(probe), OpenHandle::File { writable, .. }) = (&self.files.3, _open) {
            probe.closed(writable);
        }
        Ok(success(id))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        limit: u32,
    ) -> Result<Data, StatusCode> {
        let Some(OpenHandle::File { path, .. }) = self.handles.get(&handle) else {
            return Err(StatusCode::Failure);
        };
        let files = self.files.lock()?;
        let sample;
        let bytes: &[u8] = match files.get(path) {
            Some(Node::Bytes(bytes, _)) => bytes,
            Some(Node::Metric) => {
                if path == "/proc/stat" && offset == 0 {
                    self.samples += 1;
                }
                sample = mock_proc_file(path, self.samples).ok_or(StatusCode::NoSuchFile)?;
                sample.as_bytes()
            }
            _ => return Err(StatusCode::NoSuchFile),
        };
        let start = usize::try_from(offset).map_err(|_| StatusCode::Eof)?;
        if start >= bytes.len() {
            return Err(StatusCode::Eof);
        }
        let count = (limit as usize).min(bytes.len() - start);
        #[cfg(test)]
        if let Some(probe) = &self.files.3 {
            probe.transferred(path, false);
        }
        Ok(Data {
            id,
            data: bytes[start..start + count].to_vec(),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        chunk: Vec<u8>,
    ) -> Result<Status, StatusCode> {
        let Some(OpenHandle::File {
            path,
            writable: true,
        }) = self.handles.get(&handle)
        else {
            return Err(StatusCode::PermissionDenied);
        };
        let mut files = self.files.lock()?;
        let Some(Node::Bytes(bytes, _)) = files.get_mut(path) else {
            return Err(StatusCode::NoSuchFile);
        };
        let start = usize::try_from(offset).map_err(|_| StatusCode::Failure)?;
        let end = start
            .checked_add(chunk.len())
            .filter(|end| *end <= MAX_FILE_BYTES)
            .ok_or(StatusCode::Failure)?;
        if end > bytes.len() {
            bytes.resize(end, 0);
        }
        bytes[start..end].copy_from_slice(&chunk);
        #[cfg(test)]
        if let Some(probe) = &self.files.3 {
            probe.transferred(path, true);
        }
        Ok(success(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _: FileAttributes,
    ) -> Result<Status, StatusCode> {
        let path = canonical(&path)?;
        let mut files = self.files.lock()?;
        require_new(&files, &path)?;
        files.insert(path, Node::Directory);
        Ok(success(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
        let path = canonical(&path)?;
        let mut files = self.files.lock()?;
        match files.get(&path) {
            None => return Err(StatusCode::NoSuchFile),
            Some(Node::Directory) if path != "/" => {}
            _ => return Err(StatusCode::Failure),
        }
        let prefix = format!("{path}/");
        if files.keys().any(|child| child.starts_with(&prefix)) {
            return Err(StatusCode::Failure);
        }
        files.remove(&path);
        Ok(success(id))
    }

    async fn rename(&mut self, id: u32, old: String, new: String) -> Result<Status, StatusCode> {
        let old = canonical(&old)?;
        let new = canonical(&new)?;
        #[cfg(test)]
        if self.files.3.is_some() && new.ends_with("/denied.txt") {
            return Err(StatusCode::PermissionDenied);
        }
        #[cfg(test)]
        if self.files.3.is_some() && new.ends_with("/raced.txt") {
            // Simulate another writer publishing after the client's last LSTAT.
            self.files
                .lock()?
                .entry(new.clone())
                .or_insert_with(|| Node::Bytes(b"concurrent original".to_vec(), 0o600));
        }
        self.rename_entry(&old, &new)?;
        #[cfg(test)]
        if let Some(probe) = &self.files.3
            && new.ends_with("/uncertain.txt")
        {
            probe.unacknowledged_commit(&new).await;
            return Err(StatusCode::ConnectionLost);
        }
        Ok(success(id))
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, StatusCode> {
        let filename = canonical(&filename)?;
        let mut files = self.files.lock()?;
        if !matches!(files.get(&filename), Some(Node::Bytes(..))) {
            return Err(StatusCode::NoSuchFile);
        }
        files.remove(&filename);
        Ok(success(id))
    }
}

impl MemorySession {
    fn rename_entry(&self, old: &str, new: &str) -> Result<(), StatusCode> {
        let mut files = self.files.lock()?;
        if files.contains_key(new)
            || !matches!(
                parent(new).and_then(|parent| files.get(parent)),
                Some(Node::Directory)
            )
        {
            return Err(StatusCode::Failure);
        }
        if !matches!(files.get(old), Some(Node::Bytes(..) | Node::Directory)) || old == "/" {
            return Err(StatusCode::NoSuchFile);
        }
        let prefix = format!("{old}/");
        if new.starts_with(&prefix) {
            return Err(StatusCode::Failure);
        }
        let moves: Vec<_> = files
            .keys()
            .filter(|path| *path == old || path.starts_with(&prefix))
            .map(|path| (path.clone(), format!("{new}{}", &path[old.len()..])))
            .collect();
        if moves.iter().any(|(_, new)| files.contains_key(new)) {
            return Err(StatusCode::Failure);
        }
        for (previous, next) in moves {
            let node = files.remove(&previous).ok_or(StatusCode::NoSuchFile)?;
            files.insert(next, node);
        }
        Ok(())
    }
}

#[cfg(test)]
impl Drop for MemorySession {
    fn drop(&mut self) {
        if let Some(probe) = &self.files.3 {
            for open in self.handles.values() {
                if let OpenHandle::File { writable, .. } = open {
                    probe.closed(*writable);
                }
            }
        }
    }
}

fn canonical(path: &str) -> Result<String, StatusCode> {
    if path.len() > 1024 || path.contains('\0') {
        return Err(StatusCode::BadMessage);
    }
    let mut parts = if path.starts_with('/') {
        Vec::new()
    } else {
        vec!["demo"]
    };
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    Ok(format!("/{}", parts.join("/")))
}

fn parent(path: &str) -> Option<&str> {
    let (parent, name) = path.rsplit_once('/')?;
    if name.is_empty() {
        return None;
    }
    Some(if parent.is_empty() { "/" } else { parent })
}

fn require_new(files: &BTreeMap<String, Node>, path: &str) -> Result<(), StatusCode> {
    if files.len() >= MAX_ENTRIES || files.contains_key(path) {
        return Err(StatusCode::Failure);
    }
    if !matches!(
        parent(path).and_then(|parent| files.get(parent)),
        Some(Node::Directory)
    ) {
        return Err(StatusCode::NoSuchFile);
    }
    Ok(())
}

fn success(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: String::new(),
        language_tag: String::new(),
    }
}

fn mock_proc_file(path: &str, sample: u64) -> Option<String> {
    Some(match path {
        "/proc/stat" => {
            let user = 100 + 20 * sample;
            let idle = 400 + 40 * sample;
            format!("cpu {user} 0 50 {idle} 0 0 0 0 0 0\ncpu0 {user} 0 50 {idle} 0 0 0 0 0 0\n")
        }
        "/proc/meminfo" => "MemTotal: 1048576 kB\nMemAvailable: 786432 kB\n".into(),
        "/proc/net/dev" => {
            let received = 10_000 + 150 * sample;
            let sent = 18_000 + 280 * sample;
            format!("Inter-| Receive | Transmit\n face |bytes packets errs drop fifo frame compressed multicast|bytes packets errs drop fifo colls carrier compressed\neth0: {received} 0 0 0 0 0 0 0 {sent} 0 0 0 0 0 0 0\n")
        }
        "/proc/net/route" => "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\neth0\t00000000\t0100007F\t0003\t0\t0\t0\t00000000\t0\t0\t0\n".into(),
        "/proc/self/mountinfo" => "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n2 1 8:2 / /volume rw - xfs /dev/sda2 rw\n3 1 0:2 / /network rw - nfs example:/fake rw\n4 1 8:3 / /unavailable rw - ext4 /dev/sda3 rw\n".into(),
        "/proc/diskstats" => {
            let read = 1000 + 24 * sample;
            let written = 1600 + 34 * sample;
            format!("8 0 sda 25 0 {read} 0 30 0 {written} 0 0 0 0\n")
        }
        _ => return None,
    })
}
