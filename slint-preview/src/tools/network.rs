//! Network: ping, packet loss and jitter to an address, and which servers apps are talking to.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One ping: the round trip in milliseconds, or None when no reply came.
pub type Reply = Option<u32>;

#[derive(Default)]
pub struct Pinger {
    pub target: String,
    pub results: Vec<Reply>,
    pub error: Option<String>,
    /// While Game Boost has a game: ping that game's server instead of `target` (the overlay's pinger).
    pub follow_game: bool,
    /// The game server being pinged now ("151.80.22.44:50200").
    pub server: Option<String>,
}

/// A server the user chose on the Network page ("Use in the overlay"), until its connection closes.
pub static PINNED: Mutex<Option<String>> = Mutex::new(None);
/// The server the overlay's ping follows right now, for the Network page.
static OVERLAY_SERVER: Mutex<Option<String>> = Mutex::new(None);
static RESET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn overlay_server() -> Option<String> {
    PINNED.lock().unwrap().clone().or_else(|| OVERLAY_SERVER.lock().unwrap().clone())
}

/// Look for the server again on the next ping (after pinning or unpinning).
pub fn forget_choice() {
    RESET.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub type Shared = Arc<Mutex<Pinger>>;

/// Pings the shared target once a second while `running` says so.
pub fn start(shared: Shared, running: Arc<std::sync::atomic::AtomicBool>) {
    let mut finder = Finder::default();
    std::thread::spawn(move || loop {
        if !running.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(400));
            continue;
        }
        let (mut target, follow) = {
            let s = shared.lock().unwrap();
            (s.target.clone(), s.follow_game)
        };
        // The game's own server, while a game is being played.
        let game = crate::boost::GAME_PID.load(std::sync::atomic::Ordering::Relaxed);
        if RESET.swap(false, std::sync::atomic::Ordering::Relaxed) {
            finder.found_at = None;
        }
        let server = if !follow {
            None
        } else if PINNED.lock().unwrap().is_some() {
            pinned_server(&mut finder)
        } else if game != 0 {
            game_server(game, &mut finder)
        } else {
            None
        };
        *OVERLAY_SERVER.lock().unwrap() = server.as_ref().map(|c| format!("{}:{}", c.ip, c.port));
        let (reply, error) = match &server {
            Some(c) => {
                target = format!("{}:{}", c.ip, c.port);
                (server_rtt(c, &mut finder), None)
            }
            None => match resolve(&target) {
                Some(ip) => (ping(ip), None),
                None => (None, Some(format!("Couldn't find \"{target}\".")),),
            },
        };
        {
            let mut s = shared.lock().unwrap();
            let now_server = server.as_ref().map(|c| format!("{}:{}", c.ip, c.port));
            if s.server != now_server {
                // A different server: start counting again.
                s.results.clear();
                s.server = now_server;
            }
            if s.server.is_some() || s.target == target {
                s.results.push(reply);
                let n = s.results.len();
                if n > 60 {
                    s.results.drain(..n - 60);
                }
                s.error = error;
            }
        }
        std::thread::sleep(Duration::from_millis(if reply.is_some() { 1000 } else { 600 }));
    });
}

fn resolve(target: &str) -> Option<Ipv4Addr> {
    if let Ok(ip) = target.trim().parse() {
        return Some(ip);
    }
    use std::net::ToSocketAddrs;
    (target.trim(), 0).to_socket_addrs().ok()?.find_map(|a| match a.ip() {
        std::net::IpAddr::V4(v) => Some(v),
        _ => None,
    })
}

fn ping(ip: Ipv4Addr) -> Reply {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::NetworkManagement::IpHelper::*;
        let Ok(h) = IcmpCreateFile() else { return None };
        let data = [0x47u8; 32];
        let mut buf = vec![0u8; std::mem::size_of::<ICMP_ECHO_REPLY>() + data.len() + 8];
        let n = IcmpSendEcho(h, u32::from_le_bytes(ip.octets()), data.as_ptr() as *const _, data.len() as u16, None, buf.as_mut_ptr() as *mut _, buf.len() as u32, 1000);
        let _ = IcmpCloseHandle(h);
        if n == 0 {
            return None;
        }
        let r = &*(buf.as_ptr() as *const ICMP_ECHO_REPLY);
        (r.Status == 0).then_some(r.RoundTripTime)
    }
    #[cfg(not(windows))]
    {
        let _ = ip;
        Some(18 + (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_millis() % 9))
    }
}

pub struct Stats {
    pub avg: f32,
    pub min: u32,
    pub max: u32,
    pub jitter: f32,
    pub loss: f32,
}

pub fn stats(r: &[Reply]) -> Option<Stats> {
    let ok: Vec<u32> = r.iter().flatten().copied().collect();
    if r.is_empty() {
        return None;
    }
    let loss = (r.len() - ok.len()) as f32 * 100.0 / r.len() as f32;
    if ok.is_empty() {
        return Some(Stats { avg: 0.0, min: 0, max: 0, jitter: 0.0, loss });
    }
    let avg = ok.iter().sum::<u32>() as f32 / ok.len() as f32;
    let jitter = if ok.len() > 1 { ok.windows(2).map(|w| (w[1] as f32 - w[0] as f32).abs()).sum::<f32>() / (ok.len() - 1) as f32 } else { 0.0 };
    Some(Stats { avg, min: *ok.iter().min().unwrap(), max: *ok.iter().max().unwrap(), jitter, loss })
}

pub fn advice(r: &[Reply]) -> String {
    if r.len() < 5 {
        return "Measuring…".into();
    }
    let Some(s) = stats(r) else { return String::new() };
    if s.loss >= 100.0 {
        "No replies. The address may block pings, or the connection is down.".into()
    } else if s.loss >= 2.0 {
        "Packets are being lost. Expect rubber-banding: try a cable instead of Wi-Fi, or restart the router.".into()
    } else if s.avg > 100.0 {
        "High ping. Choose a closer game server region if the game allows it.".into()
    } else if s.jitter > 15.0 {
        "Ping is unstable (jitter). Usually Wi-Fi or something else downloading on the network.".into()
    } else if s.avg < 40.0 {
        "Great connection for online games.".into()
    } else {
        "Fine for most online games.".into()
    }
}

/// An app's open connection to a server on the internet.
#[derive(Clone, Debug, PartialEq)]
pub struct Connection {
    pub app: String,
    pub remote: String,
    pub port: u16,
}

/// Established TCP connections to public addresses, grouped by app.
pub fn connections(names: &dyn Fn(u32) -> Option<String>) -> Vec<Connection> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::NetworkManagement::IpHelper::*;
        use windows::Win32::Networking::WinSock::AF_INET;
        let mut size = 0u32;
        let _ = GetExtendedTcpTable(None, &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_CONNECTIONS, 0);
        let mut buf = vec![0u8; size as usize + 1024];
        if GetExtendedTcpTable(Some(buf.as_mut_ptr() as *mut _), &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_CONNECTIONS, 0) != 0 {
            return Vec::new();
        }
        let table = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
        let rows = std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize);
        let mut out: Vec<Connection> = Vec::new();
        for r in rows {
            if r.dwState != MIB_TCP_STATE_ESTAB.0 as u32 {
                continue;
            }
            let ip = Ipv4Addr::from(u32::from_be(r.dwRemoteAddr));
            if ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
                continue;
            }
            let port = u16::from_be(r.dwRemotePort as u16);
            let app = names(r.dwOwningPid).unwrap_or_else(|| format!("Process {}", r.dwOwningPid));
            let c = Connection { app, remote: ip.to_string(), port };
            if !out.contains(&c) {
                out.push(c);
            }
        }
        out.sort_by(|a, b| a.app.to_lowercase().cmp(&b.app.to_lowercase()).then(a.remote.cmp(&b.remote)));
        out
    }
    #[cfg(not(windows))]
    {
        let _ = names;
        vec![Connection { app: "steam".into(), remote: "155.133.248.34".into(), port: 27019 }, Connection { app: "Discord".into(), remote: "162.159.135.234".into(), port: 443 }]
    }
}

// ---------------------------------------------------------------- The game's server

/// A connection of the game's to a server.
#[derive(Clone, Debug, PartialEq)]
pub struct GameConn {
    pub ip: Ipv4Addr,
    pub port: u16,
    local: (u32, u32),
    remote: (u32, u32),
}

/// What the search remembers between pings.
#[derive(Default)]
pub struct Finder {
    pid: u32,
    family: Vec<u32>,
    found_at: Option<std::time::Instant>,
    chosen: Option<GameConn>,
    /// How many round trips Windows had measured on the chosen connection last time.
    count_rtt: u32,
}

/// Ports that are web traffic (launchers, stores, stats, anti-cheat), never the game server.
fn web_port(p: u16) -> bool {
    matches!(p, 80 | 443 | 8080 | 8443)
}

/// The game and its helper processes (FiveM's game runs in a child process, for example).
fn family(pid: u32) -> Vec<u32> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind};
    let Ok(mut sys) = sysinfo::System::new_with_specifics(RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing())) else { return vec![pid] };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let name = |p: u32| sys.process(sysinfo::Pid::from_u32(p)).map(|x| x.name().to_string_lossy().to_lowercase()).unwrap_or_default();
    let stem = |n: &str| n.split(['_', '.', ' ', '-']).next().unwrap_or("").to_string();
    let mine = stem(&name(pid));
    let mut out = vec![pid];
    // Its parent too, when it's the same program family (FiveM.exe for FiveM_…_GTAProcess.exe).
    if let Some(parent) = sys.process(sysinfo::Pid::from_u32(pid)).and_then(|p| p.parent()).map(|p| p.as_u32()) {
        if !mine.is_empty() && stem(&name(parent)) == mine {
            out.push(parent);
        }
    }
    // And everything started from those.
    let mut i = 0;
    while i < out.len() {
        let parent = out[i];
        for (child, p) in sys.processes() {
            if p.parent().map(|x| x.as_u32()) == Some(parent) && !out.contains(&child.as_u32()) {
                out.push(child.as_u32());
            }
        }
        i += 1;
    }
    out
}

/// The pinned server, while its connection is open (any program's). Unpinned when it closes.
fn pinned_server(f: &mut Finder) -> Option<GameConn> {
    if f.found_at.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) && f.pid == u32::MAX {
        return f.chosen.clone();
    }
    let want = PINNED.lock().unwrap().clone()?;
    let pick = game_conns(&[]).into_iter().find(|c| format!("{}:{}", c.ip, c.port) == want);
    if pick.is_none() {
        *PINNED.lock().unwrap() = None;
    }
    if pick != f.chosen {
        f.count_rtt = 0;
    }
    *f = Finder { pid: u32::MAX, found_at: Some(std::time::Instant::now()), chosen: pick, count_rtt: f.count_rtt, family: Vec::new() };
    f.chosen.clone()
}

/// Finds the game's server among its connections: a pinned one first, then the busiest connection
/// that isn't web traffic. Looked up again every few seconds.
fn game_server(pid: u32, f: &mut Finder) -> Option<GameConn> {
    if f.pid != pid {
        *f = Finder { pid, family: family(pid), ..Default::default() };
    }
    if f.found_at.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
        return f.chosen.clone();
    }
    f.found_at = Some(std::time::Instant::now());
    let conns = game_conns(&f.family);
    let pinned = PINNED.lock().unwrap().clone();
    let pick = if let Some(p) = pinned.as_deref().and_then(|p| conns.iter().find(|c| format!("{}:{}", c.ip, c.port) == p)) {
        Some(p.clone())
    } else {
        let mut games: Vec<(GameConn, u64)> = conns.into_iter().filter(|c| !web_port(c.port)).map(|c| {
            let bytes = data_in(&c);
            (c, bytes)
        }).collect();
        // The busiest; on a tie, the one already chosen (so it doesn't flip back and forth).
        games.sort_by_key(|(c, b)| (std::cmp::Reverse(*b), Some(c) != f.chosen.as_ref()));
        games.into_iter().next().map(|(c, _)| c)
    };
    if pick != f.chosen {
        f.count_rtt = 0;
    }
    f.chosen = pick;
    f.chosen.clone()
}

/// The round trip to the game's server: Windows' own measurement on the game's connection while it
/// has fresh ones, else a normal ping, else the time to open a connection to the same port.
fn server_rtt(c: &GameConn, f: &mut Finder) -> Reply {
    if let Some((count, sample)) = path_rtt(c) {
        if count != f.count_rtt && sample > 0 {
            f.count_rtt = count;
            return Some(sample);
        }
    }
    ping(c.ip).or_else(|| connect_time(c.ip, c.port))
}

fn connect_time(ip: Ipv4Addr, port: u16) -> Reply {
    let start = std::time::Instant::now();
    let addr = std::net::SocketAddr::from((ip, port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(1000)).ok()?;
    Some(start.elapsed().as_millis() as u32)
}

#[cfg(windows)]
fn game_conns(pids: &[u32]) -> Vec<GameConn> {
    use windows::Win32::NetworkManagement::IpHelper::*;
    use windows::Win32::Networking::WinSock::AF_INET;
    unsafe {
        let mut size = 0u32;
        let _ = GetExtendedTcpTable(None, &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_CONNECTIONS, 0);
        let mut buf = vec![0u8; size as usize + 1024];
        if GetExtendedTcpTable(Some(buf.as_mut_ptr() as *mut _), &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_CONNECTIONS, 0) != 0 {
            return Vec::new();
        }
        let table = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
        let rows = std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize);
        rows.iter()
            .filter(|r| r.dwState == MIB_TCP_STATE_ESTAB.0 as u32 && (pids.is_empty() || pids.contains(&r.dwOwningPid)))
            .filter_map(|r| {
                let ip = Ipv4Addr::from(u32::from_be(r.dwRemoteAddr));
                if ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
                    return None;
                }
                Some(GameConn { ip, port: u16::from_be(r.dwRemotePort as u16), local: (r.dwLocalAddr, r.dwLocalPort), remote: (r.dwRemoteAddr, r.dwRemotePort) })
            })
            .collect()
    }
}

#[cfg(windows)]
fn row(c: &GameConn) -> windows::Win32::NetworkManagement::IpHelper::MIB_TCPROW_LH {
    use windows::Win32::NetworkManagement::IpHelper::*;
    MIB_TCPROW_LH {
        Anonymous: MIB_TCPROW_LH_0 { dwState: MIB_TCP_STATE_ESTAB.0 as u32 },
        dwLocalAddr: c.local.0,
        dwLocalPort: c.local.1,
        dwRemoteAddr: c.remote.0,
        dwRemotePort: c.remote.1,
    }
}

/// Bytes the game has received on the connection (Windows starts counting the first time it's asked).
#[cfg(windows)]
fn data_in(c: &GameConn) -> u64 {
    use windows::Win32::NetworkManagement::IpHelper::*;
    unsafe {
        let r = row(c);
        let on = TCP_ESTATS_DATA_RW_v0 { EnableCollection: true };
        let rw = std::slice::from_raw_parts(&on as *const _ as *const u8, std::mem::size_of::<TCP_ESTATS_DATA_RW_v0>());
        let _ = SetPerTcpConnectionEStats(&r, TcpConnectionEstatsData, rw, 0, 0);
        let mut rod = TCP_ESTATS_DATA_ROD_v0::default();
        let out = std::slice::from_raw_parts_mut(&mut rod as *mut _ as *mut u8, std::mem::size_of::<TCP_ESTATS_DATA_ROD_v0>());
        if GetPerTcpConnectionEStats(&r, TcpConnectionEstatsData, None, 0, None, 0, Some(out), 0) == 0 {
            rod.DataBytesIn
        } else {
            0
        }
    }
}

/// Windows' own round-trip measurements on the connection: (how many so far, the latest in ms).
#[cfg(windows)]
fn path_rtt(c: &GameConn) -> Option<(u32, u32)> {
    use windows::Win32::NetworkManagement::IpHelper::*;
    unsafe {
        let r = row(c);
        let on = TCP_ESTATS_PATH_RW_v0 { EnableCollection: true };
        let rw = std::slice::from_raw_parts(&on as *const _ as *const u8, std::mem::size_of::<TCP_ESTATS_PATH_RW_v0>());
        let _ = SetPerTcpConnectionEStats(&r, TcpConnectionEstatsPath, rw, 0, 0);
        let mut rod = TCP_ESTATS_PATH_ROD_v0::default();
        let out = std::slice::from_raw_parts_mut(&mut rod as *mut _ as *mut u8, std::mem::size_of::<TCP_ESTATS_PATH_ROD_v0>());
        (GetPerTcpConnectionEStats(&r, TcpConnectionEstatsPath, None, 0, None, 0, Some(out), 0) == 0).then_some((rod.CountRtt, rod.SampleRtt))
    }
}

#[cfg(not(windows))]
fn game_conns(_pids: &[u32]) -> Vec<GameConn> {
    vec![
        GameConn { ip: Ipv4Addr::new(96, 16, 88, 134), port: 443, local: (0, 0), remote: (0, 0) },
        GameConn { ip: Ipv4Addr::new(151, 80, 22, 44), port: 50200, local: (0, 0), remote: (0, 0) },
    ]
}
#[cfg(not(windows))]
fn data_in(c: &GameConn) -> u64 {
    c.port as u64
}
#[cfg(not(windows))]
fn path_rtt(_c: &GameConn) -> Option<(u32, u32)> {
    None
}
