//! DNS: which servers the PC asks for addresses, how fast each one answers from here, and
//! switching between them (or back to the router's).

use crate::tweaks::win::{powershell, run, system_tool};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    pub servers: [&'static str; 2],
    pub note: &'static str,
}

pub const PROVIDERS: [Provider; 4] = [
    Provider { id: "cloudflare", name: "Cloudflare", servers: ["1.1.1.1", "1.0.0.1"], note: "Fast almost everywhere; doesn't sell what you look up." },
    Provider { id: "google", name: "Google", servers: ["8.8.8.8", "8.8.4.4"], note: "Reliable and fast." },
    Provider { id: "quad9", name: "Quad9", servers: ["9.9.9.9", "149.112.112.112"], note: "Blocks known malware sites." },
    Provider { id: "adguard", name: "AdGuard", servers: ["94.140.14.14", "94.140.15.15"], note: "Blocks most ads and trackers for every app." },
];

#[derive(Clone, Debug, Default)]
pub struct Adapter {
    pub index: u32,
    pub name: String,
    pub servers: Vec<String>,
}

/// The network adapters that are connected, with the DNS servers each uses.
pub fn adapters() -> Vec<Adapter> {
    if !cfg!(windows) {
        return vec![Adapter { index: 12, name: "Ethernet".into(), servers: vec!["192.168.1.1".into()] }];
    }
    let o = powershell(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-NetAdapter | Where-Object { $_.Status -eq 'Up' -and -not $_.Virtual } | ForEach-Object { $s = (Get-DnsClientServerAddress -InterfaceIndex $_.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue).ServerAddresses -join ','; [string]$_.ifIndex + '|' + $_.Name + '|' + $s }",
        Duration::from_secs(30),
    );
    o.text
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.trim().splitn(3, '|').collect();
            (f.len() == 3).then(|| Adapter { index: f[0].parse().unwrap_or(0), name: f[1].into(), servers: f[2].split(',').filter(|s| !s.is_empty()).map(str::to_string).collect() })
        })
        .filter(|a| a.index > 0)
        .collect()
}

/// Which provider these servers belong to, if any.
pub fn provider_of(servers: &[String]) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| servers.first().is_some_and(|s| p.servers.contains(&s.as_str())))
}

/// Points every connected adapter at a provider's servers, or back to automatic (None).
pub fn set(adapters: &[Adapter], provider: Option<&Provider>) -> Result<(), String> {
    if !cfg!(windows) {
        return Ok(());
    }
    let mut script = String::from("$ErrorActionPreference='Stop'; ");
    for a in adapters {
        match provider {
            Some(p) => script.push_str(&format!("Set-DnsClientServerAddress -InterfaceIndex {} -ServerAddresses ('{}','{}'); ", a.index, p.servers[0], p.servers[1])),
            None => script.push_str(&format!("Set-DnsClientServerAddress -InterfaceIndex {} -ResetServerAddresses; ", a.index)),
        }
    }
    script.push_str("Clear-DnsClientCache");
    let o = powershell(&script, Duration::from_secs(30));
    if o.ok {
        Ok(())
    } else {
        Err(o.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Windows didn't change the DNS servers.").to_string())
    }
}

pub fn flush() -> Result<(), String> {
    if !cfg!(windows) {
        return Ok(());
    }
    let o = run(&system_tool("ipconfig.exe"), &["/flushdns"], Duration::from_secs(15));
    if o.ok {
        Ok(())
    } else {
        Err("Windows couldn't empty the DNS cache.".into())
    }
}

/// A plain DNS question for a name's address.
fn query(id: u16, name: &str) -> Vec<u8> {
    let mut q = vec![(id >> 8) as u8, id as u8, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for part in name.split('.') {
        q.push(part.len() as u8);
        q.extend(part.as_bytes());
    }
    q.extend([0, 0, 1, 0, 1]);
    q
}

/// How long a server takes to answer, in ms: the best of a few names (None if it never answers).
pub fn lookup_time(server: &str) -> Option<f32> {
    let addr: SocketAddr = format!("{server}:53").parse().ok()?;
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    let mut best: Option<f32> = None;
    for (i, name) in ["www.google.com", "store.steampowered.com", "www.epicgames.com", "www.microsoft.com"].iter().enumerate() {
        let id = 0x4b00 + i as u16;
        let q = query(id, name);
        let start = Instant::now();
        if sock.send_to(&q, addr).is_err() {
            continue;
        }
        let mut buf = [0u8; 512];
        while let Ok((n, _)) = sock.recv_from(&mut buf) {
            if n >= 2 && u16::from_be_bytes([buf[0], buf[1]]) == id {
                let ms = start.elapsed().as_secs_f32() * 1000.0;
                best = Some(best.map_or(ms, |b: f32| b.min(ms)));
                break;
            }
        }
    }
    best
}
