//! Windows DNS-SD browser. Its results can prefill settings but carry no trust.
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, SyncSender},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        DNS_ERROR_RCODE_NAME_ERROR, DNS_INFO_NO_RECORDS, DNS_REQUEST_PENDING,
        ERROR_BUFFER_OVERFLOW, ERROR_CANCELLED, ERROR_NO_DATA, ERROR_SUCCESS,
    },
    NetworkManagement::{Dns::*, IpHelper::*, Ndis::IfOperStatusUp},
    Networking::WinSock::{AF_INET, SOCKADDR_IN},
};

const SERVICE: &str = "_mst-relay._tcp.local";
const MAX_SERVICES: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Interface {
    pub index: u32,
    pub name: String,
    networks: Vec<(Ipv4Addr, u8)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub instance: String,
    pub address: Ipv4Addr,
    pub port: u16,
    pub seen: Instant,
    pub expires: Instant,
}

#[derive(Default)]
pub struct BrowseResult {
    pub candidates: Vec<Candidate>,
    pub withdrawn: Vec<String>,
    pub unknown_version: bool,
}

impl Interface {
    fn contains(&self, remote: Ipv4Addr) -> bool {
        usable_address(remote)
            && self.networks.iter().any(|(local, prefix)| {
                let mask = u32::MAX << (32 - u32::from(*prefix));
                (u32::from(*local) & mask) == (u32::from(remote) & mask)
            })
    }
}

fn usable_address(address: Ipv4Addr) -> bool {
    !address.is_unspecified()
        && !address.is_loopback()
        && !address.is_multicast()
        && !address.is_broadcast()
}

pub fn interfaces() -> Result<Vec<Interface>, String> {
    let mut size = 16_384u32;
    for _ in 0..3 {
        // The API writes aligned C structures and linked records into this buffer.
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let start = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        let result = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET),
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                std::ptr::null(),
                start,
                &mut size,
            )
        };
        match result {
            ERROR_BUFFER_OVERFLOW if size <= 1_048_576 => continue,
            ERROR_NO_DATA => return Ok(Vec::new()),
            ERROR_SUCCESS => {
                let mut current = start;
                let mut found = Vec::new();
                for _ in 0..512 {
                    let Some(adapter) = (unsafe { current.as_ref() }) else {
                        break;
                    };
                    current = adapter.Next;
                    let index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };
                    if index == 0
                        || adapter.OperStatus != IfOperStatusUp
                        || adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK
                        || unsafe { adapter.Anonymous2.Flags } & IP_ADAPTER_NO_MULTICAST != 0
                    {
                        continue;
                    }
                    let Some(name) = utf16(adapter.FriendlyName, 255) else {
                        continue;
                    };
                    let mut unicast = adapter.FirstUnicastAddress;
                    let mut networks = Vec::new();
                    for _ in 0..128 {
                        let Some(item) = (unsafe { unicast.as_ref() }) else {
                            break;
                        };
                        unicast = item.Next;
                        if item.Address.iSockaddrLength < size_of::<SOCKADDR_IN>() as i32 {
                            continue;
                        }
                        let Some(address) =
                            (unsafe { item.Address.lpSockaddr.cast::<SOCKADDR_IN>().as_ref() })
                        else {
                            continue;
                        };
                        if address.sin_family != AF_INET
                            || !(1..=32).contains(&item.OnLinkPrefixLength)
                        {
                            continue;
                        }
                        let ip =
                            Ipv4Addr::from(unsafe { address.sin_addr.S_un.S_addr }.to_ne_bytes());
                        if usable_address(ip) {
                            networks.push((ip, item.OnLinkPrefixLength));
                        }
                    }
                    if !networks.is_empty() {
                        networks.sort_unstable();
                        networks.dedup();
                        found.push(Interface {
                            index,
                            name,
                            networks,
                        });
                    }
                }
                found.sort_by(|a, b| a.name.cmp(&b.name).then(a.index.cmp(&b.index)));
                return Ok(found);
            }
            _ => break,
        }
    }
    Err("无法读取 Windows 网络接口。".into())
}

// The caller supplies pointers owned by Windows for the lifetime of its result.
fn utf16(value: *const u16, limit: usize) -> Option<String> {
    if value.is_null() {
        return None;
    }
    for len in 0..=limit {
        if unsafe { *value.add(len) } == 0 {
            let value =
                String::from_utf16(unsafe { std::slice::from_raw_parts(value, len) }).ok()?;
            return (!value.is_empty() && !value.chars().any(char::is_control)).then_some(value);
        }
    }
    None
}

fn instance_name(full: &str) -> Option<&str> {
    let value = full.trim_end_matches('.');
    let split = value.len().checked_sub(SERVICE.len() + 1)?;
    let base = value.get(..split)?;
    (value.len() <= 255
        && (1..=63).contains(&base.len())
        && !base.chars().any(char::is_control)
        && value.as_bytes().get(split) == Some(&b'.')
        && value.get(split + 1..)?.eq_ignore_ascii_case(SERVICE))
    .then_some(base)
}

enum Event {
    Pointer(String, u32),
    Resolved(String, Option<Resolved>),
    BrowseError,
}

struct Resolved {
    address: Ipv4Addr,
    port: u16,
    interface: u32,
    version_ok: bool,
}

struct Callback {
    name: String,
    wide: Box<[u16]>,
    sender: SyncSender<Event>,
}

type Callbacks = Mutex<HashMap<usize, Arc<Callback>>>;
static CALLBACKS: OnceLock<Callbacks> = OnceLock::new();
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

fn with_callbacks<T>(f: impl FnOnce(&mut HashMap<usize, Arc<Callback>>) -> T) -> T {
    let mut callbacks = CALLBACKS
        .get_or_init(Callbacks::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    f(&mut callbacks)
}

struct Request {
    key: usize,
    cancel: Box<DNS_SERVICE_CANCEL>,
    browse: bool,
}

impl Request {
    fn start(
        interface: u32,
        name: String,
        browse: bool,
        sender: SyncSender<Event>,
    ) -> Result<Self, String> {
        // An opaque key lets late callbacks free their results without touching dropped UI state.
        let key = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let callback = Arc::new(Callback {
            wide: name.encode_utf16().chain(Some(0)).collect(),
            name,
            sender,
        });
        with_callbacks(|items| items.insert(key, callback.clone()));
        let mut cancel = Box::new(DNS_SERVICE_CANCEL::default());
        let status = if browse {
            let request = DNS_SERVICE_BROWSE_REQUEST {
                Version: DNS_QUERY_REQUEST_VERSION1 as u32,
                InterfaceIndex: interface,
                QueryName: callback.wide.as_ptr(),
                pQueryContext: key as *mut c_void,
                Anonymous: DNS_SERVICE_BROWSE_REQUEST_0 {
                    pBrowseCallback: Some(on_browse),
                },
            };
            unsafe { DnsServiceBrowse(&request, &mut *cancel) }
        } else {
            let request = DNS_SERVICE_RESOLVE_REQUEST {
                Version: DNS_QUERY_REQUEST_VERSION1 as u32,
                InterfaceIndex: interface,
                QueryName: callback.wide.as_ptr().cast_mut(),
                pQueryContext: key as *mut c_void,
                pResolveCompletionCallback: Some(on_resolve),
            };
            unsafe { DnsServiceResolve(&request, &mut *cancel) }
        };
        if status != DNS_REQUEST_PENDING {
            with_callbacks(|items| items.remove(&key));
            return Err(format!("Windows DNS-SD 请求失败（{status}）。"));
        }
        Ok(Self {
            key,
            cancel,
            browse,
        })
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        let active = with_callbacks(|items| items.contains_key(&self.key));
        if !active {
            return;
        }
        // Cancellation can invoke the callback on this thread.
        let status = unsafe {
            if self.browse {
                DnsServiceBrowseCancel(&*self.cancel)
            } else {
                DnsServiceResolveCancel(&*self.cancel)
            }
        };
        // Browse delivers ERROR_CANCELLED after a successful cancel, including
        // when delivery is asynchronous. Resolve does not promise that callback.
        if !self.browse || status != ERROR_SUCCESS as i32 {
            with_callbacks(|items| items.remove(&self.key));
        }
    }
}

unsafe extern "system" fn on_browse(status: u32, context: *const c_void, list: *const DNS_RECORDW) {
    let key = context as usize;
    let callback = with_callbacks(|items| {
        if status == ERROR_CANCELLED {
            items.remove(&key)
        } else {
            items.get(&key).cloned()
        }
    });
    if let Some(callback) = callback {
        if status == ERROR_SUCCESS {
            let mut record = list;
            for _ in 0..256 {
                let Some(value) = (unsafe { record.as_ref() }) else {
                    break;
                };
                record = value.pNext;
                if value.wType == DNS_TYPE_PTR
                    && utf16(value.pName, 255).is_some_and(|name| {
                        name.trim_end_matches('.').eq_ignore_ascii_case(SERVICE)
                    })
                    && let Some(name) = utf16(unsafe { value.Data.PTR.pNameHost }, 255)
                    && instance_name(&name).is_some()
                {
                    let _ = callback.sender.try_send(Event::Pointer(
                        name.trim_end_matches('.').to_owned(),
                        value.dwTtl,
                    ));
                }
            }
        } else if ![
            ERROR_CANCELLED,
            ERROR_NO_DATA,
            DNS_ERROR_RCODE_NAME_ERROR,
            DNS_INFO_NO_RECORDS as u32,
        ]
        .contains(&status)
        {
            let _ = callback.sender.try_send(Event::BrowseError);
        }
    }
    if !list.is_null() {
        unsafe { DnsFree(list.cast(), DnsFreeRecordList) };
    }
}

unsafe extern "system" fn on_resolve(
    status: u32,
    context: *const c_void,
    info: *const DNS_SERVICE_INSTANCE,
) {
    if let Some(callback) = with_callbacks(|items| items.remove(&(context as usize))) {
        let result = if status == ERROR_SUCCESS {
            unsafe { info.as_ref() }.and_then(|value| {
                let name = utf16(value.pszInstanceName, 255)?;
                if !callback
                    .name
                    .eq_ignore_ascii_case(name.trim_end_matches('.'))
                    || value.wPort == 0
                {
                    return None;
                }
                let ip = unsafe { value.ip4Address.as_ref() }?;
                let version_ok = value.dwPropertyCount == 1
                    && !value.keys.is_null()
                    && !value.values.is_null()
                    && utf16(unsafe { *value.keys }, 40).as_deref() == Some("v")
                    && utf16(unsafe { *value.values }, 16).as_deref() == Some("1");
                Some(Resolved {
                    address: Ipv4Addr::from(ip.to_ne_bytes()),
                    port: value.wPort,
                    interface: value.dwInterfaceIndex,
                    version_ok,
                })
            })
        } else {
            None
        };
        let _ = callback
            .sender
            .try_send(Event::Resolved(callback.name.clone(), result));
    }
    if !info.is_null() {
        unsafe { DnsServiceFreeInstance(info) };
    }
}

pub fn browse(interface: &Interface, stop: &AtomicBool) -> Result<BrowseResult, String> {
    if !interfaces()?.contains(interface) {
        return Err("所选网络接口已变化，请重新选择。".into());
    }
    let (sender, events) = mpsc::sync_channel(256);
    let _browse = Request::start(interface.index, format!("{SERVICE}."), true, sender.clone())?;
    let mut requested = HashSet::new();
    let mut pending = HashMap::new();
    let mut expirations = HashMap::new();
    let mut result = BrowseResult::default();
    let end = Instant::now() + Duration::from_secs(5);
    while !stop.load(Ordering::Relaxed) && Instant::now() < end {
        let Ok(event) = events.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };
        match event {
            Event::Pointer(name, 0) => {
                pending.remove(&name);
                expirations.remove(&name);
                requested.remove(&name);
                if let Some(label) = instance_name(&name) {
                    result
                        .candidates
                        .retain(|current| !current.instance.eq_ignore_ascii_case(label));
                    if result.withdrawn.len() < MAX_SERVICES {
                        result.withdrawn.push(label.to_owned());
                    }
                }
            }
            Event::Pointer(name, ttl) => {
                if requested.len() < MAX_SERVICES && requested.insert(name.clone()) {
                    expirations.insert(
                        name.clone(),
                        Instant::now() + Duration::from_secs(u64::from(ttl.min(120))),
                    );
                    if let Ok(request) =
                        Request::start(interface.index, name.clone(), false, sender.clone())
                    {
                        pending.insert(name, request);
                    }
                }
            }
            Event::Resolved(name, data) => {
                pending.remove(&name);
                if let Some(data) = data
                    && let Some(expires) = expirations.remove(&name)
                    && let Some(instance) = instance_name(&name)
                    && data.interface == interface.index
                    && interface.contains(data.address)
                {
                    if data.version_ok {
                        result.candidates.push(Candidate {
                            instance: instance.to_owned(),
                            address: data.address,
                            port: data.port,
                            seen: Instant::now(),
                            expires,
                        });
                    } else {
                        result.unknown_version = true;
                    }
                }
            }
            Event::BrowseError => {
                return Err("Windows 无法浏览局域网服务。可重试或手动填写。".into());
            }
        }
    }
    if !stop.load(Ordering::Relaxed) && !interfaces()?.contains(interface) {
        return Err("所选网络接口已变化，请重新选择。".into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_a_matching_service_type_and_ipv4_link() {
        let interface = Interface {
            index: 3,
            name: "LAN".into(),
            networks: vec![(Ipv4Addr::new(192, 0, 2, 10), 24)],
        };
        assert!(interface.contains(Ipv4Addr::new(192, 0, 2, 12)));
        assert!(!interface.contains(Ipv4Addr::new(192, 0, 3, 12)));
        assert!(!interface.contains(Ipv4Addr::LOCALHOST));
        assert_eq!(
            instance_name("Office._mst-relay._tcp.local."),
            Some("Office")
        );
        assert!(instance_name("Office._mst-relay._tcp.local.evil.").is_none());
    }
}
