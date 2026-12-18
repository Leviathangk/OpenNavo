//! Own-user TCP/UDP sockets and listening ports via Darwin `libproc` (zero subprocesses, no sudo).
use super::types::*;

/// Map Darwin `TSI_S_*` TCP socket states into OpenNavo's compact connection state enum.
pub fn map_tcp_state(state: i32) -> ConnectionState {
    match state {
        1 => ConnectionState::Listen,      // TSI_S_LISTEN
        4 => ConnectionState::Established, // TSI_S_ESTABLISHED
        5 => ConnectionState::CloseWait,   // TSI_S_CLOSE_WAIT
        10 => ConnectionState::TimeWait,   // TSI_S_TIME_WAIT
        _ => ConnectionState::Other,
    }
}

fn state_rank(state: ConnectionState) -> u8 {
    match state {
        ConnectionState::Listen => 0,
        ConnectionState::Established => 1,
        ConnectionState::CloseWait => 2,
        ConnectionState::TimeWait => 3,
        ConnectionState::Other => 4,
    }
}

/// Deduplicate identical socket descriptors (e.g., dup'd fds in the same process) and sort deterministically.
pub fn normalize_connections(mut items: Vec<NetworkConnection>) -> Vec<NetworkConnection> {
    items.sort_by(|a, b| {
        state_rank(a.state)
            .cmp(&state_rank(b.state))
            .then(a.local_port.cmp(&b.local_port))
            .then(a.pid.cmp(&b.pid))
            .then(a.protocol.cmp(&b.protocol))
            .then(a.local_addr.cmp(&b.local_addr))
            .then(a.remote_port.cmp(&b.remote_port))
            .then(a.remote_addr.cmp(&b.remote_addr))
    });
    items.dedup_by(|a, b| {
        a.pid == b.pid
            && a.protocol == b.protocol
            && a.ipv6 == b.ipv6
            && a.local_addr == b.local_addr
            && a.local_port == b.local_port
            && a.remote_addr == b.remote_addr
            && a.remote_port == b.remote_port
            && a.state == b.state
    });
    items
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct OnSocketInfo {
    protocol: i32,
    ipv6: i32,
    tcp_state: i32,
    local_port: u16,
    remote_port: u16,
    local_addr: [u8; 46],
    remote_addr: [u8; 46],
}
#[cfg(target_os = "macos")]
const _: () = assert!(std::mem::size_of::<OnSocketInfo>() == 108);

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn on_monitor_socket_info(pid: i32, fd: i32, out: *mut OnSocketInfo) -> i32;
}

#[cfg(target_os = "macos")]
fn c_str_buf(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

#[cfg(target_os = "macos")]
type CachedConnections = (std::time::Instant, bool, Vec<NetworkConnection>);

#[cfg(target_os = "macos")]
pub fn list(icons: Option<&super::icons::IconResolver>) -> Vec<NetworkConnection> {
    use std::{
        sync::Mutex,
        time::{Duration, Instant},
    };
    static CACHE: Mutex<Option<CachedConnections>> = Mutex::new(None);
    let has_icons = icons.is_some();
    if let Ok(guard) = CACHE.lock()
        && let Some((at, cached_icons, items)) = guard.as_ref()
        && *cached_icons == has_icons
        && at.elapsed() < Duration::from_millis(1200)
    {
        return items.clone();
    }
    let fresh = scan_macos(icons);
    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some((Instant::now(), has_icons, fresh.clone()));
    }
    fresh
}

#[cfg(target_os = "macos")]
fn scan_macos(icons: Option<&super::icons::IconResolver>) -> Vec<NetworkConnection> {
    use libc::{
        PROC_PIDLISTFDS, PROC_PIDTBSDINFO, PROX_FDTYPE_SOCKET, proc_bsdinfo, proc_fdinfo,
        proc_listallpids, proc_pidinfo,
    };
    use std::collections::BTreeMap;

    let count = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    let mut pids = vec![0i32; count as usize + 256];
    let capacity = std::mem::size_of_val(pids.as_slice());
    let count = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), capacity as i32) };
    if count < 0 || count as usize > pids.len() {
        return Vec::new();
    }
    pids.truncate(count as usize);

    struct AppMeta {
        bundle_id: Option<String>,
        bundle_path: Option<String>,
        kind: ProcessKind,
        localized_name: Option<String>,
    }

    let own_uid = unsafe { libc::geteuid() };
    // Drain temporary Cocoa objects immediately: Tokio blocking threads have no CFRunLoop autorelease pool.
    let by_pid: BTreeMap<i32, AppMeta> = objc2::rc::autoreleasepool(|_| {
        let apps = objc2_app_kit::NSWorkspace::sharedWorkspace().runningApplications();
        apps.iter()
            .map(|a| {
                let app_path = a
                    .bundleURL()
                    .and_then(|u| u.path())
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty());
                let kind = if app_path
                    .as_deref()
                    .is_some_and(|p| p.starts_with("/System/Library/"))
                {
                    ProcessKind::System
                } else if a.activationPolicy()
                    == objc2_app_kit::NSApplicationActivationPolicy::Regular
                {
                    ProcessKind::App
                } else {
                    ProcessKind::Background
                };
                (
                    a.processIdentifier(),
                    AppMeta {
                        bundle_id: a.bundleIdentifier().map(|s| s.to_string()),
                        bundle_path: app_path,
                        kind,
                        localized_name: a.localizedName().map(|s| s.to_string()),
                    },
                )
            })
            .collect()
    });

    let fd_elem_size = std::mem::size_of::<proc_fdinfo>();
    // Reuse a single FD buffer across all processes, avoiding per-PID heap allocations and
    // skipping the initial size-probe syscall for the >98% of processes with < 256 FDs.
    let mut fds = vec![unsafe { std::mem::zeroed::<proc_fdinfo>() }; 256];
    let mut out = Vec::new();
    for &pid in &pids {
        if pid <= 0 {
            continue;
        }
        let mut bsd = unsafe { std::mem::zeroed::<proc_bsdinfo>() };
        let bsd_size = std::mem::size_of_val(&bsd) as i32;
        if unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDTBSDINFO,
                0,
                (&mut bsd as *mut proc_bsdinfo).cast(),
                bsd_size,
            )
        } != bsd_size
        {
            continue;
        }
        // Strictly inspect only own-user processes, matching OpenNavo's zero-privilege privacy model.
        if bsd.pbi_uid != own_uid {
            continue;
        }

        let buf_bytes = (fds.len() * fd_elem_size) as i32;
        let mut filled =
            unsafe { proc_pidinfo(pid, PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), buf_bytes) };
        if filled <= 0 {
            continue;
        }
        if filled >= buf_bytes {
            let needed = unsafe { proc_pidinfo(pid, PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
            if needed > buf_bytes {
                let fd_cap = (needed as usize / fd_elem_size).saturating_add(32);
                fds.resize(fd_cap, unsafe { std::mem::zeroed::<proc_fdinfo>() });
                filled = unsafe {
                    proc_pidinfo(
                        pid,
                        PROC_PIDLISTFDS,
                        0,
                        fds.as_mut_ptr().cast(),
                        (fds.len() * fd_elem_size) as i32,
                    )
                };
                if filled <= 0 {
                    continue;
                }
            }
        }
        let fd_count = (filled as usize / fd_elem_size).min(fds.len());
        if !fds[..fd_count]
            .iter()
            .any(|fd| fd.proc_fdtype == PROX_FDTYPE_SOCKET as u32)
        {
            continue;
        }

        let app = by_pid.get(&pid);
        let bundle_id = app.and_then(|a| a.bundle_id.clone());
        let bundle_path = app.and_then(|a| a.bundle_path.as_deref());
        let icon_path = icons.and_then(|resolver| {
            resolver.resolve(bundle_path, None).or_else(|| {
                let exec_path = super::procs::executable_path(pid);
                resolver.resolve(None, exec_path.as_deref())
            })
        });
        let kind = app.map(|a| a.kind).unwrap_or(ProcessKind::Background);
        let process_name = app
            .and_then(|a| a.localized_name.clone())
            .unwrap_or_else(|| {
                let chars = if bsd.pbi_name[0] != 0 {
                    &bsd.pbi_name[..]
                } else {
                    &bsd.pbi_comm[..]
                };
                String::from_utf8_lossy(
                    &chars
                        .iter()
                        .take_while(|&&v| v != 0)
                        .map(|&v| v as u8)
                        .collect::<Vec<_>>(),
                )
                .into_owned()
            });

        for fd in &fds[..fd_count] {
            if fd.proc_fdtype != PROX_FDTYPE_SOCKET as u32 {
                continue;
            }
            let mut info = unsafe { std::mem::zeroed::<OnSocketInfo>() };
            if unsafe { on_monitor_socket_info(pid, fd.proc_fd, &mut info) } != 1 {
                continue;
            }
            let protocol = if info.protocol == 0 {
                ConnectionProtocol::Tcp
            } else {
                ConnectionProtocol::Udp
            };
            let state = if protocol == ConnectionProtocol::Tcp && info.tcp_state >= 0 {
                map_tcp_state(info.tcp_state)
            } else {
                ConnectionState::Other
            };
            let local_addr = c_str_buf(&info.local_addr);
            let remote_raw = c_str_buf(&info.remote_addr);
            let remote_addr = (!remote_raw.is_empty()).then_some(remote_raw);

            out.push(NetworkConnection {
                pid: pid as u32,
                process_name: process_name.clone(),
                bundle_id: bundle_id.clone(),
                icon_path: icon_path.clone(),
                kind,
                protocol,
                ipv6: info.ipv6 != 0,
                local_addr,
                local_port: info.local_port,
                remote_addr,
                remote_port: (info.remote_port > 0).then_some(info.remote_port),
                state,
            });
        }
    }

    normalize_connections(out)
}

#[cfg(not(target_os = "macos"))]
pub fn list(_icons: Option<&super::icons::IconResolver>) -> Vec<NetworkConnection> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(
        pid: u32,
        port: u16,
        state: ConnectionState,
        protocol: ConnectionProtocol,
    ) -> NetworkConnection {
        NetworkConnection {
            pid,
            process_name: format!("proc-{pid}"),
            bundle_id: None,
            icon_path: None,
            kind: ProcessKind::Background,
            protocol,
            ipv6: false,
            local_addr: "127.0.0.1".into(),
            local_port: port,
            remote_addr: None,
            remote_port: None,
            state,
        }
    }

    #[test]
    fn maps_darwin_tcp_states() {
        assert_eq!(map_tcp_state(1), ConnectionState::Listen);
        assert_eq!(map_tcp_state(4), ConnectionState::Established);
        assert_eq!(map_tcp_state(5), ConnectionState::CloseWait);
        assert_eq!(map_tcp_state(10), ConnectionState::TimeWait);
        assert_eq!(map_tcp_state(0), ConnectionState::Other);
    }

    #[test]
    fn normalizes_sorts_listen_first_and_deduplicates_fds() {
        let input = vec![
            conn(
                20,
                51200,
                ConnectionState::Established,
                ConnectionProtocol::Tcp,
            ),
            conn(10, 8080, ConnectionState::Listen, ConnectionProtocol::Tcp),
            conn(10, 8080, ConnectionState::Listen, ConnectionProtocol::Tcp),
            conn(11, 5173, ConnectionState::Listen, ConnectionProtocol::Tcp),
            conn(30, 5353, ConnectionState::Other, ConnectionProtocol::Udp),
        ];
        let out = normalize_connections(input);
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].local_port, 5173);
        assert_eq!(out[1].local_port, 8080);
        assert_eq!(out[2].state, ConnectionState::Established);
        assert_eq!(out[3].protocol, ConnectionProtocol::Udp);
    }
}
