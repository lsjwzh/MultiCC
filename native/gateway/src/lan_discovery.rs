//! LAN mDNS / Bonjour `_multicc._tcp` service advertisement for `--no-node`
//! standalone mode (zero external mDNS Cargo dependencies).
//!
//! Contract (aligned with `app/lib/services/lan_discovery_service.dart` and the
//! retired `lifecycle/discovery.rs`):
//! * Service type: `_multicc._tcp` in domain `local.`
//! * Instance name: `MultiCC <short-hostname>` (UTF-8 truncated to <= 63 bytes)
//! * TXT records: `pv=1`, `product=multicc` (never carries credentials)
//! * Disabled when `MULTICC_LAN_DISCOVERY` is falsy (`0`/`false`/`off`/`no`),
//!   when `port == 0`, when `!app.allow_remote`, when bound to loopback, or
//!   when no usable access token / server shutting down.
//!
//! Platform backends:
//! * macOS: `/usr/bin/dns-sd -R <instance> _multicc._tcp local <port> pv=1 product=multicc`
//! * Linux: `avahi-publish-service <instance> _multicc._tcp <port> pv=1 product=multicc`
//! * Fallback (other OSes or missing/stopped system daemon): lightweight pure
//!   Rust IPv4 multicast `224.0.0.251:5353` mDNS responder answering PTR/SRV/TXT/A.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket as StdUdpSocket};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use multicc_core::network_policy::{is_loopback_host, resolve_network_policy};
use serde_json::{Map, Value};
use tokio::net::UdpSocket;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::app::App;

const SERVICE_TYPE: &str = "_multicc._tcp";
const SERVICE_DOMAIN: &str = "local";
const SERVICE_FQDN: &str = "_multicc._tcp.local";
const SERVICES_META_FQDN: &str = "_services._dns-sd._udp.local";
const TXT_RECORDS: [&str; 2] = ["pv=1", "product=multicc"];

const MDNS_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;
const MDNS_TTL_SECS: u32 = 120;

const DNS_TYPE_A: u16 = 1;
const DNS_TYPE_PTR: u16 = 12;
const DNS_TYPE_TXT: u16 = 16;
const DNS_TYPE_SRV: u16 = 33;
const DNS_TYPE_ANY: u16 = 255;

const DNS_CLASS_IN: u16 = 1;
const DNS_CLASS_CACHE_FLUSH: u16 = 0x8001;
const DNS_CLASS_ANY: u16 = 255;

fn log(message: &str) {
    use std::io::Write;
    let _ = writeln!(io::stderr(), "[multicc-gateway/lan-discovery] {message}");
}

enum Backend {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Child { program: &'static str, child: Child },
    UdpResponder {
        stop_tx: Option<oneshot::Sender<()>>,
        task: JoinHandle<()>,
    },
}

/// Active LAN mDNS / Bonjour advertisement handle.
///
/// Dropping the handle aborts any background responder task and kills the
/// spawned `dns-sd` / `avahi-publish-service` child (`kill_on_drop(true)`).
/// Call [`Self::stop`] for a graceful shutdown (including an mDNS goodbye
/// packet for the pure-Rust responder).
pub struct LanDiscoveryHandle {
    backend: Option<Backend>,
}

impl LanDiscoveryHandle {
    /// Gracefully stop advertising `_multicc._tcp` on the local network.
    pub async fn stop(mut self) {
        let Some(backend) = self.backend.take() else {
            return;
        };
        match backend {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Backend::Child { program, mut child } => {
                terminate_child(&mut child).await;
                log(&format!("stopped ({program})"));
            }
            Backend::UdpResponder { stop_tx, task } => {
                if let Some(tx) = stop_tx {
                    let _ = tx.send(());
                }
                if tokio::time::timeout(Duration::from_secs(2), task)
                    .await
                    .is_err()
                {
                    log("responder stop timed out");
                } else {
                    log("stopped (udp-mdns)");
                }
            }
        }
    }
}

impl Drop for LanDiscoveryHandle {
    fn drop(&mut self) {
        let Some(backend) = self.backend.take() else {
            return;
        };
        match backend {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Backend::Child { mut child, .. } => {
                let _ = child.start_kill();
            }
            Backend::UdpResponder { stop_tx, task } => {
                if let Some(tx) = stop_tx {
                    let _ = tx.send(());
                }
                task.abort();
            }
        }
    }
}

/// Start LAN mDNS / Bonjour `_multicc._tcp` advertisement if eligible.
///
/// Derives the bind host from the current network policy environment. Callers
/// that already know the effective bind host (e.g. `daemon::serve` with
/// `ephemeral_loopback`) may call [`start_with_host`] directly.
pub async fn start(app: Arc<App>, port: u16) -> Option<LanDiscoveryHandle> {
    let bind_host = resolve_bind_host_from_env();
    start_with_host(app, &bind_host, port).await
}

/// Start LAN mDNS / Bonjour `_multicc._tcp` advertisement for an explicit
/// `bind_host` and `port`.
pub async fn start_with_host(
    app: Arc<App>,
    bind_host: &str,
    port: u16,
) -> Option<LanDiscoveryHandle> {
    if is_disabled_by_env(std::env::var("MULTICC_LAN_DISCOVERY").ok().as_deref()) {
        return None;
    }
    if let Some(reason) = ineligibility_reason(
        bind_host,
        port,
        app.allow_remote,
        read_auth_eligibility(&app).await,
    ) {
        log(&format!("disabled ({reason})"));
        return None;
    }

    let hostname = system_hostname();
    let instance = format_instance_name(&hostname);

    #[cfg(target_os = "macos")]
    {
        if let Some(handle) = try_spawn_macos_dns_sd(&instance, port).await {
            log(&format!(
                "published {SERVICE_TYPE} as \"{instance}\" on port {port} (dns-sd)"
            ));
            return Some(handle);
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(handle) = try_spawn_linux_avahi(&instance, port).await {
            log(&format!(
                "published {SERVICE_TYPE} as \"{instance}\" on port {port} (avahi-publish-service)"
            ));
            return Some(handle);
        }
    }

    match start_udp_mdns_responder(&hostname, &instance, bind_host, port) {
        Ok(handle) => {
            log(&format!(
                "published {SERVICE_TYPE} as \"{instance}\" on port {port} (udp-mdns)"
            ));
            Some(handle)
        }
        Err(error) => {
            log(&format!("fallback UDP mDNS responder unavailable: {error}"));
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthState {
    Ready,
    ShuttingDown,
    MissingToken,
}

async fn read_auth_eligibility(app: &App) -> AuthState {
    match app.auth.snapshot().await {
        Ok(snapshot) if snapshot.shutting_down => AuthState::ShuttingDown,
        Ok(snapshot) if !snapshot.secret.trim().is_empty() => AuthState::Ready,
        _ => AuthState::MissingToken,
    }
}

fn resolve_bind_host_from_env() -> String {
    let env: Map<String, Value> = std::env::vars()
        .map(|(key, value)| (key, Value::String(value)))
        .collect();
    resolve_network_policy(&env)
        .map(|policy| policy.host)
        .unwrap_or_else(|_| "127.0.0.1".to_owned())
}

fn is_disabled_by_env(raw: Option<&str>) -> bool {
    raw.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

fn parse_ip_host(host: &str) -> Option<IpAddr> {
    let trimmed = host.trim();
    if let Some((v6, zone)) = trimmed.split_once('%') {
        if !zone.is_empty()
            && zone
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'-'))
        {
            return v6.parse().ok().map(IpAddr::V6);
        }
        return None;
    }
    trimmed.parse().ok()
}

fn is_loopback_bind(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() || is_loopback_host(trimmed) {
        return true;
    }
    match parse_ip_host(trimmed) {
        Some(IpAddr::V4(addr)) => addr.is_loopback(),
        Some(IpAddr::V6(addr)) => {
            addr.is_loopback() || addr.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        None => false,
    }
}

fn ineligibility_reason(
    bind_host: &str,
    port: u16,
    allow_remote: bool,
    auth: AuthState,
) -> Option<&'static str> {
    if auth == AuthState::ShuttingDown {
        return Some("shutting_down");
    }
    if is_loopback_bind(bind_host) {
        return Some("loopback_bind");
    }
    if !allow_remote {
        return Some("remote_not_allowed");
    }
    if auth == AuthState::MissingToken {
        return Some("missing_access_token");
    }
    if port == 0 {
        return Some("invalid_port");
    }
    None
}

fn system_hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
        if rc == 0 {
            let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(text) = std::str::from_utf8(&buf[..len]) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_owned();
                }
            }
        }
    }
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    "Server".to_owned()
}

fn short_hostname(raw: &str) -> String {
    raw.trim()
        .split('.')
        .next()
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .unwrap_or("Server")
        .to_owned()
}

fn format_instance_name(hostname: &str) -> String {
    let short = short_hostname(hostname);
    let mut label = format!("MultiCC {short}");
    if label.len() > 63 {
        let mut end = 63;
        while !label.is_char_boundary(end) {
            end -= 1;
        }
        label.truncate(end);
    }
    label
}

fn mdns_host_label(hostname: &str) -> String {
    let short = short_hostname(hostname);
    let mut cleaned: String = short
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while cleaned.contains("--") {
        cleaned = cleaned.replace("--", "-");
    }
    let cleaned = cleaned.trim_matches('-');
    if cleaned.is_empty() {
        "multicc".to_owned()
    } else if cleaned.len() > 63 {
        cleaned[..63].trim_end_matches('-').to_owned()
    } else {
        cleaned.to_owned()
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn terminate_child(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok()) {
        unsafe {
            let _ = libc::kill(pid, libc::SIGTERM);
        }
    }
    if tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
    }
}

#[cfg(target_os = "macos")]
async fn try_spawn_macos_dns_sd(instance: &str, port: u16) -> Option<LanDiscoveryHandle> {
    let mut cmd = Command::new("/usr/bin/dns-sd");
    cmd.arg("-R")
        .arg(instance)
        .arg(SERVICE_TYPE)
        .arg(SERVICE_DOMAIN)
        .arg(port.to_string())
        .args(TXT_RECORDS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            log(&format!("dns-sd spawn failed, falling back: {error}"));
            return None;
        }
    };
    tokio::time::sleep(Duration::from_millis(120)).await;
    if let Ok(Some(status)) = child.try_wait() {
        log(&format!(
            "dns-sd exited early ({status}), falling back to UDP mDNS"
        ));
        return None;
    }
    Some(LanDiscoveryHandle {
        backend: Some(Backend::Child {
            program: "dns-sd",
            child,
        }),
    })
}

#[cfg(target_os = "linux")]
async fn try_spawn_linux_avahi(instance: &str, port: u16) -> Option<LanDiscoveryHandle> {
    let mut cmd = Command::new("avahi-publish-service");
    cmd.arg(instance)
        .arg(SERVICE_TYPE)
        .arg(port.to_string())
        .args(TXT_RECORDS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => return None,
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    if let Ok(Some(status)) = child.try_wait() {
        log(&format!(
            "avahi-publish-service exited early ({status}), falling back to UDP mDNS"
        ));
        return None;
    }
    Some(LanDiscoveryHandle {
        backend: Some(Backend::Child {
            program: "avahi-publish-service",
            child,
        }),
    })
}

// ── Cross-platform pure-Rust UDP multicast mDNS responder ────────────────────

#[cfg(unix)]
fn bind_mdns_socket() -> io::Result<StdUdpSocket> {
    use std::os::unix::io::FromRawFd;

    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let enable: libc::c_int = 1;
    let set_opt = |opt: libc::c_int| unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            opt,
            (&enable as *const libc::c_int).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if set_opt(libc::SO_REUSEADDR) < 0 {
        let error = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(error);
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "ios"
    ))]
    {
        let _ = set_opt(libc::SO_REUSEPORT);
    }
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "ios"))]
    {
        addr.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
    }
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_port = MDNS_PORT.to_be();
    addr.sin_addr = libc::in_addr {
        s_addr: u32::from(Ipv4Addr::UNSPECIFIED).to_be(),
    };
    let rc = unsafe {
        libc::bind(
            fd,
            (&addr as *const libc::sockaddr_in).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        let error = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(error);
    }
    Ok(unsafe { StdUdpSocket::from_raw_fd(fd) })
}

#[cfg(not(unix))]
fn bind_mdns_socket() -> io::Result<StdUdpSocket> {
    StdUdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MDNS_PORT))
}

fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    if ip.is_loopback() || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
        return false;
    }
    // Exclude link-local 169.254.0.0/16.
    !(octets[0] == 169 && octets[1] == 254)
}

fn ipv4_rank(ip: Ipv4Addr) -> u8 {
    let [a, b, ..] = ip.octets();
    let private = a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168);
    if private {
        0
    } else {
        1
    }
}

fn collect_advertised_ipv4(bind_host: &str) -> Vec<Ipv4Addr> {
    let trimmed = bind_host.trim();
    if trimmed != "0.0.0.0" && trimmed != "::" {
        if let Some(IpAddr::V4(ip)) = parse_ip_host(trimmed) {
            return if is_usable_lan_ipv4(ip) {
                vec![ip]
            } else {
                Vec::new()
            };
        }
    }
    let mut addrs = Vec::new();
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for iface in interfaces {
            if iface.is_loopback() {
                continue;
            }
            if let IpAddr::V4(ip) = iface.ip() {
                if is_usable_lan_ipv4(ip) && !addrs.contains(&ip) {
                    addrs.push(ip);
                }
            }
        }
    }
    addrs.sort_by_key(|ip| (ipv4_rank(*ip), ip.octets()));
    addrs
}

struct MdnsServiceInfo {
    instance: String,
    host_label: String,
    bind_host: String,
    port: u16,
}

impl MdnsServiceInfo {
    fn instance_fqdn_lower(&self) -> String {
        format!("{}.{SERVICE_FQDN}", self.instance.to_ascii_lowercase())
    }

    fn host_fqdn_lower(&self) -> String {
        format!("{}.{SERVICE_DOMAIN}", self.host_label.to_ascii_lowercase())
    }

    fn build_full_response(&self, ttl: u32, ips: &[Ipv4Addr]) -> Vec<u8> {
        let mut answers = Vec::new();
        let mut additionals = Vec::new();
        push_ptr_rr(
            &mut answers,
            &["_multicc", "_tcp", SERVICE_DOMAIN],
            &[&self.instance, "_multicc", "_tcp", SERVICE_DOMAIN],
            ttl,
        );
        push_srv_rr(
            &mut additionals,
            &[&self.instance, "_multicc", "_tcp", SERVICE_DOMAIN],
            &[&self.host_label, SERVICE_DOMAIN],
            self.port,
            ttl,
        );
        push_txt_rr(
            &mut additionals,
            &[&self.instance, "_multicc", "_tcp", SERVICE_DOMAIN],
            &TXT_RECORDS,
            ttl,
        );
        for &ip in ips {
            push_a_rr(
                &mut additionals,
                &[&self.host_label, SERVICE_DOMAIN],
                ip,
                ttl,
            );
        }
        build_dns_response(&answers, 1, &additionals, 2 + ips.len() as u16)
    }

    fn answer_query(&self, packet: &[u8], ips: &[Ipv4Addr]) -> Option<(Vec<u8>, bool)> {
        if packet.len() < 12 {
            return None;
        }
        let flags = u16::from_be_bytes([packet[2], packet[3]]);
        // Only answer queries (QR == 0).
        if (flags & 0x8000) != 0 {
            return None;
        }
        let qdcount = u16::from_be_bytes([packet[4], packet[5]]);
        if qdcount == 0 {
            return None;
        }

        let instance_fqdn = self.instance_fqdn_lower();
        let host_fqdn = self.host_fqdn_lower();

        let mut want_meta = false;
        let mut want_ptr = false;
        let mut want_srv = false;
        let mut want_txt = false;
        let mut want_a = false;
        let mut unicast = false;

        let mut offset = 12usize;
        for _ in 0..qdcount.min(32) {
            let (name, next) = decode_dns_name(packet, offset)?;
            if next + 4 > packet.len() {
                return None;
            }
            let qtype = u16::from_be_bytes([packet[next], packet[next + 1]]);
            let qclass_raw = u16::from_be_bytes([packet[next + 2], packet[next + 3]]);
            offset = next + 4;

            let qclass = qclass_raw & 0x7FFF;
            if qclass != DNS_CLASS_IN && qclass != DNS_CLASS_ANY {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            let matched =
                if lower == SERVICES_META_FQDN && matches!(qtype, DNS_TYPE_PTR | DNS_TYPE_ANY) {
                    want_meta = true;
                    true
                } else if lower == SERVICE_FQDN && matches!(qtype, DNS_TYPE_PTR | DNS_TYPE_ANY) {
                    want_ptr = true;
                    true
                } else if lower == instance_fqdn {
                    if matches!(qtype, DNS_TYPE_SRV | DNS_TYPE_ANY) {
                        want_srv = true;
                    }
                    if matches!(qtype, DNS_TYPE_TXT | DNS_TYPE_ANY) {
                        want_txt = true;
                    }
                    want_srv || want_txt
                } else if lower == host_fqdn && matches!(qtype, DNS_TYPE_A | DNS_TYPE_ANY) {
                    want_a = true;
                    true
                } else {
                    false
                };
            if matched && (qclass_raw & 0x8000) != 0 {
                unicast = true;
            }
        }

        if !(want_meta || want_ptr || want_srv || want_txt || want_a) {
            return None;
        }

        let mut answers = Vec::new();
        let mut ancount = 0u16;
        let mut additionals = Vec::new();
        let mut arcount = 0u16;

        if want_meta {
            push_ptr_rr(
                &mut answers,
                &["_services", "_dns-sd", "_udp", SERVICE_DOMAIN],
                &["_multicc", "_tcp", SERVICE_DOMAIN],
                MDNS_TTL_SECS,
            );
            ancount += 1;
        }
        if want_ptr {
            push_ptr_rr(
                &mut answers,
                &["_multicc", "_tcp", SERVICE_DOMAIN],
                &[&self.instance, "_multicc", "_tcp", SERVICE_DOMAIN],
                MDNS_TTL_SECS,
            );
            ancount += 1;
        }
        if want_srv {
            push_srv_rr(
                &mut answers,
                &[&self.instance, "_multicc", "_tcp", SERVICE_DOMAIN],
                &[&self.host_label, SERVICE_DOMAIN],
                self.port,
                MDNS_TTL_SECS,
            );
            ancount += 1;
        }
        if want_txt {
            push_txt_rr(
                &mut answers,
                &[&self.instance, "_multicc", "_tcp", SERVICE_DOMAIN],
                &TXT_RECORDS,
                MDNS_TTL_SECS,
            );
            ancount += 1;
        }
        if want_a {
            for &ip in ips {
                push_a_rr(
                    &mut answers,
                    &[&self.host_label, SERVICE_DOMAIN],
                    ip,
                    MDNS_TTL_SECS,
                );
                ancount += 1;
            }
        }

        // Include companion SRV / TXT / A records as additionals when answering
        // PTR or instance queries so resolvers do not need extra round-trips.
        if want_ptr && !want_srv {
            push_srv_rr(
                &mut additionals,
                &[&self.instance, "_multicc", "_tcp", SERVICE_DOMAIN],
                &[&self.host_label, SERVICE_DOMAIN],
                self.port,
                MDNS_TTL_SECS,
            );
            arcount += 1;
        }
        if (want_ptr || want_srv) && !want_txt {
            push_txt_rr(
                &mut additionals,
                &[&self.instance, "_multicc", "_tcp", SERVICE_DOMAIN],
                &TXT_RECORDS,
                MDNS_TTL_SECS,
            );
            arcount += 1;
        }
        if (want_ptr || want_srv || want_txt) && !want_a {
            for &ip in ips {
                push_a_rr(
                    &mut additionals,
                    &[&self.host_label, SERVICE_DOMAIN],
                    ip,
                    MDNS_TTL_SECS,
                );
                arcount += 1;
            }
        }

        Some((
            build_dns_response(&answers, ancount, &additionals, arcount),
            unicast,
        ))
    }
}

fn start_udp_mdns_responder(
    hostname: &str,
    instance: &str,
    bind_host: &str,
    port: u16,
) -> io::Result<LanDiscoveryHandle> {
    let std_socket = bind_mdns_socket()?;
    std_socket.set_nonblocking(true)?;
    std_socket.join_multicast_v4(&MDNS_MULTICAST_V4, &Ipv4Addr::UNSPECIFIED)?;
    let _ = std_socket.set_multicast_loop_v4(true);
    let _ = std_socket.set_multicast_ttl_v4(255);
    let socket = UdpSocket::from_std(std_socket)?;

    let info = MdnsServiceInfo {
        instance: instance.to_owned(),
        host_label: mdns_host_label(hostname),
        bind_host: bind_host.to_owned(),
        port,
    };
    let (stop_tx, mut stop_rx) = oneshot::channel();
    let multicast_dest = SocketAddr::V4(SocketAddrV4::new(MDNS_MULTICAST_V4, MDNS_PORT));

    let task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        // Unsolicited startup announcement (RFC 6762 §8.3: announce twice, 1s apart).
        let ips = collect_advertised_ipv4(&info.bind_host);
        if !ips.is_empty() {
            let announcement = info.build_full_response(MDNS_TTL_SECS, &ips);
            let _ = socket.send_to(&announcement, multicast_dest).await;
        }
        let mut second_announce = Box::pin(tokio::time::sleep(Duration::from_secs(1)));
        let mut announced_second = false;

        loop {
            tokio::select! {
                _ = &mut stop_rx => {
                    let ips = collect_advertised_ipv4(&info.bind_host);
                    if !ips.is_empty() {
                        let goodbye = info.build_full_response(0, &ips);
                        let _ = socket.send_to(&goodbye, multicast_dest).await;
                    }
                    break;
                }
                _ = &mut second_announce, if !announced_second => {
                    announced_second = true;
                    let ips = collect_advertised_ipv4(&info.bind_host);
                    if !ips.is_empty() {
                        let announcement = info.build_full_response(MDNS_TTL_SECS, &ips);
                        let _ = socket.send_to(&announcement, multicast_dest).await;
                    }
                }
                received = socket.recv_from(&mut buf) => {
                    let Ok((len, peer)) = received else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let ips = collect_advertised_ipv4(&info.bind_host);
                    if ips.is_empty() {
                        continue;
                    }
                    if let Some((response, unicast)) = info.answer_query(&buf[..len], &ips) {
                        let dest = if unicast { peer } else { multicast_dest };
                        let _ = socket.send_to(&response, dest).await;
                    }
                }
            }
        }
    });

    Ok(LanDiscoveryHandle {
        backend: Some(Backend::UdpResponder {
            stop_tx: Some(stop_tx),
            task,
        }),
    })
}

fn encode_dns_labels(out: &mut Vec<u8>, labels: &[&str]) {
    for label in labels {
        let bytes = label.as_bytes();
        let len = bytes.len().min(63);
        out.push(len as u8);
        out.extend_from_slice(&bytes[..len]);
    }
    out.push(0);
}

fn decode_dns_name(packet: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut pos = start;
    let mut end_pos = None;
    let mut jumps = 0u8;

    loop {
        let &len = packet.get(pos)?;
        if len == 0 {
            let final_pos = end_pos.unwrap_or(pos + 1);
            return Some((labels.join("."), final_pos));
        }
        if (len & 0xC0) == 0xC0 {
            let &second = packet.get(pos + 1)?;
            let target = (((len & 0x3F) as usize) << 8) | (second as usize);
            if target >= packet.len() || jumps >= 16 {
                return None;
            }
            if end_pos.is_none() {
                end_pos = Some(pos + 2);
            }
            pos = target;
            jumps += 1;
            continue;
        }
        if len > 63 {
            return None;
        }
        let next = pos + 1 + (len as usize);
        let slice = packet.get(pos + 1..next)?;
        labels.push(String::from_utf8_lossy(slice).into_owned());
        pos = next;
        if labels.len() > 64 {
            return None;
        }
    }
}

fn push_rr_header(
    out: &mut Vec<u8>,
    name: &[&str],
    rr_type: u16,
    rr_class: u16,
    ttl: u32,
    rdata_len: u16,
) {
    encode_dns_labels(out, name);
    out.extend_from_slice(&rr_type.to_be_bytes());
    out.extend_from_slice(&rr_class.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&rdata_len.to_be_bytes());
}

fn push_ptr_rr(out: &mut Vec<u8>, name: &[&str], target: &[&str], ttl: u32) {
    let mut rdata = Vec::new();
    encode_dns_labels(&mut rdata, target);
    push_rr_header(
        out,
        name,
        DNS_TYPE_PTR,
        DNS_CLASS_IN,
        ttl,
        rdata.len() as u16,
    );
    out.extend_from_slice(&rdata);
}

fn push_srv_rr(out: &mut Vec<u8>, name: &[&str], target: &[&str], port: u16, ttl: u32) {
    let mut rdata = Vec::new();
    rdata.extend_from_slice(&0u16.to_be_bytes()); // priority
    rdata.extend_from_slice(&0u16.to_be_bytes()); // weight
    rdata.extend_from_slice(&port.to_be_bytes());
    encode_dns_labels(&mut rdata, target);
    push_rr_header(
        out,
        name,
        DNS_TYPE_SRV,
        DNS_CLASS_CACHE_FLUSH,
        ttl,
        rdata.len() as u16,
    );
    out.extend_from_slice(&rdata);
}

fn push_txt_rr(out: &mut Vec<u8>, name: &[&str], entries: &[&str], ttl: u32) {
    let mut rdata = Vec::new();
    for entry in entries {
        let bytes = entry.as_bytes();
        let len = bytes.len().min(255);
        rdata.push(len as u8);
        rdata.extend_from_slice(&bytes[..len]);
    }
    if rdata.is_empty() {
        rdata.push(0);
    }
    push_rr_header(
        out,
        name,
        DNS_TYPE_TXT,
        DNS_CLASS_CACHE_FLUSH,
        ttl,
        rdata.len() as u16,
    );
    out.extend_from_slice(&rdata);
}

fn push_a_rr(out: &mut Vec<u8>, name: &[&str], ip: Ipv4Addr, ttl: u32) {
    push_rr_header(out, name, DNS_TYPE_A, DNS_CLASS_CACHE_FLUSH, ttl, 4);
    out.extend_from_slice(&ip.octets());
}

fn build_dns_response(answers: &[u8], ancount: u16, additionals: &[u8], arcount: u16) -> Vec<u8> {
    let mut packet = Vec::with_capacity(12 + answers.len() + additionals.len());
    packet.extend_from_slice(&0u16.to_be_bytes()); // ID = 0
    packet.extend_from_slice(&0x8400u16.to_be_bytes()); // QR=1, AA=1
    packet.extend_from_slice(&0u16.to_be_bytes()); // QDCOUNT = 0
    packet.extend_from_slice(&ancount.to_be_bytes());
    packet.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT = 0
    packet.extend_from_slice(&arcount.to_be_bytes());
    packet.extend_from_slice(answers);
    packet.extend_from_slice(additionals);
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_query(labels: &[&str], qtype: u16, qclass: u16) -> Vec<u8> {
        let mut packet = Vec::new();
        packet.extend_from_slice(&0u16.to_be_bytes());
        packet.extend_from_slice(&0u16.to_be_bytes()); // QR=0 query
        packet.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
        packet.extend_from_slice(&0u16.to_be_bytes());
        packet.extend_from_slice(&0u16.to_be_bytes());
        packet.extend_from_slice(&0u16.to_be_bytes());
        encode_dns_labels(&mut packet, labels);
        packet.extend_from_slice(&qtype.to_be_bytes());
        packet.extend_from_slice(&qclass.to_be_bytes());
        packet
    }

    #[test]
    fn instance_name_matches_discovery_contract() {
        assert_eq!(
            format_instance_name("MacBook-Pro.local"),
            "MultiCC MacBook-Pro"
        );
        assert_eq!(format_instance_name("   "), "MultiCC Server");
        let long = "a".repeat(100);
        let formatted = format_instance_name(&long);
        assert!(formatted.len() <= 63);
        assert!(formatted.starts_with("MultiCC "));
    }

    #[test]
    fn eligibility_checks_loopback_remote_token_and_port() {
        assert_eq!(
            ineligibility_reason("127.0.0.1", 3000, true, AuthState::Ready),
            Some("loopback_bind")
        );
        assert_eq!(
            ineligibility_reason("::1%lo0", 3000, true, AuthState::Ready),
            Some("loopback_bind")
        );
        assert_eq!(
            ineligibility_reason("::ffff:127.0.0.1", 3000, true, AuthState::Ready),
            Some("loopback_bind")
        );
        assert_eq!(
            ineligibility_reason("0.0.0.0", 3000, false, AuthState::Ready),
            Some("remote_not_allowed")
        );
        assert_eq!(
            ineligibility_reason("0.0.0.0", 3000, true, AuthState::MissingToken),
            Some("missing_access_token")
        );
        assert_eq!(
            ineligibility_reason("0.0.0.0", 3000, true, AuthState::ShuttingDown),
            Some("shutting_down")
        );
        assert_eq!(
            ineligibility_reason("0.0.0.0", 0, true, AuthState::Ready),
            Some("invalid_port")
        );
        assert_eq!(
            ineligibility_reason("0.0.0.0", 3000, true, AuthState::Ready),
            None
        );
    }

    #[test]
    fn disabled_env_parsing_recognizes_falsy_values() {
        assert!(is_disabled_by_env(Some("0")));
        assert!(is_disabled_by_env(Some("FALSE")));
        assert!(is_disabled_by_env(Some(" off ")));
        assert!(is_disabled_by_env(Some("no")));
        assert!(!is_disabled_by_env(Some("1")));
        assert!(!is_disabled_by_env(None));
    }

    #[test]
    fn mdns_responder_answers_ptr_query_with_srv_txt_and_a() {
        let info = MdnsServiceInfo {
            instance: "MultiCC DevBox".into(),
            host_label: "devbox".into(),
            bind_host: "0.0.0.0".into(),
            port: 3456,
        };
        let ips = [Ipv4Addr::new(192, 168, 1, 42)];
        let query = build_query(
            &["_multicc", "_tcp", "local"],
            DNS_TYPE_PTR,
            DNS_CLASS_IN | 0x8000,
        );
        let (response, unicast) = info.answer_query(&query, &ips).expect("PTR match");
        assert!(unicast);
        // Header flags: QR=1, AA=1 (0x8400), ANCOUNT=1, ARCOUNT=3 (SRV + TXT + A).
        assert_eq!(u16::from_be_bytes([response[2], response[3]]), 0x8400);
        assert_eq!(u16::from_be_bytes([response[6], response[7]]), 1);
        assert_eq!(u16::from_be_bytes([response[10], response[11]]), 3);

        // Verify TXT payload carries pv=1 and product=multicc.
        assert!(response.windows(4).any(|w| w == b"pv=1"));
        assert!(response.windows(15).any(|w| w == b"product=multicc"));
        // Verify IPv4 address bytes are present.
        assert!(response.windows(4).any(|w| w == [192, 168, 1, 42]));
    }
}
