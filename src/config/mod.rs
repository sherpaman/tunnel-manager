use regex::Regex;
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tunnel {
    pub name: String,
    /// Line span (start..=end, 0-based) of this Host block in ~/.ssh/config.
    /// Used to write edits back without touching the rest of the file.
    pub block_range: (usize, usize),
    pub local_port: Option<u16>,
    pub remote_forward: Option<String>,
    pub remote_port: Option<u16>,
    /// The forward is a RemoteForward: `local_port` then holds the port
    /// bound on the remote host, not on this machine.
    pub is_remote_forward: bool,
    pub user: Option<String>,
    pub hostname: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub identities_only: bool,
    /// SSH keepalive: seconds between keepalive probes (ServerAliveInterval).
    /// A configured value of 0 is stored as None (it disables probes in ssh).
    pub server_alive_interval: Option<u32>,
    /// SSH keepalive: probes lost before the connection drops (ServerAliveCountMax).
    /// ssh defaults it to 3 when a ServerAliveInterval is set; parsing
    /// materializes that default into this field so the struct always shows
    /// the effective value.
    pub server_alive_count_max: Option<u32>,
}

/// Result of `Tunnel::verify_open`.
#[derive(Debug, Clone, PartialEq)]
pub struct Health {
    /// The SSH control master backing the tunnel is running.
    pub open: bool,
    /// The local forwarded port accepts TCP connections (always true for
    /// remote-forward-only tunnels, which have no local port to probe).
    pub forward_ok: bool,
    /// When this check ran.
    pub checked_at: SystemTime,
    /// Human-readable detail for the status panel.
    pub detail: String,
}

impl Tunnel {
    /// ssh's built-in default for ServerAliveCountMax, applied whenever a
    /// ServerAliveInterval is configured (see ssh_config(5)).
    pub const DEFAULT_ALIVE_COUNT_MAX: u32 = 3;

    fn socket_path(&self) -> PathBuf {
        PathBuf::from(format!("/tmp/tunnel-manager-{}.sock", self.name))
    }

    /// Parse a LocalForward/RemoteForward value into (local_port, remote_host, remote_port).
    /// Format: "[bind_addr:]local_port remote_host:remote_port"
    fn parse_forward(raw: &str) -> (Option<u16>, Option<String>, Option<u16>) {
        let parts: Vec<&str> = raw.splitn(2, ' ').collect();
        if parts.len() != 2 {
            return (None, None, None);
        }
        let local_port = if let Some((_, p)) = parts[0].rsplit_once(':') {
            p.parse().ok()
        } else {
            parts[0].parse().ok()
        };
        let (remote_forward, remote_port) = if let Some((host, port)) = parts[1].rsplit_once(':') {
            (Some(host.to_string()), port.parse().ok())
        } else {
            (Some(parts[1].to_string()), None)
        };
        (local_port, remote_forward, remote_port)
    }

    /// Port bound on this machine while the tunnel is open (its LocalForward
    /// port). RemoteForward tunnels bind on the remote host, so they cannot
    /// collide with other tunnels locally.
    pub fn local_bind_port(&self) -> Option<u16> {
        if self.is_remote_forward {
            None
        } else {
            self.local_port
        }
    }

    /// ServerAliveCountMax in effect: ssh defaults it to 3 when keepalive
    /// probes are enabled (i.e. a ServerAliveInterval is configured).
    pub fn effective_alive_count_max(&self) -> Option<u32> {
        self.server_alive_interval
            .map(|_| self.server_alive_count_max.unwrap_or(Self::DEFAULT_ALIVE_COUNT_MAX))
    }

    pub fn display_info(&self) -> String {
        format!(
            "Local Port : {}\nRemote Host: {}\nRemote Port: {}\nUser       : {}\nHostname   : {}\nSSH Port   : {}\nIdentFile  : {}\nIdent. Only: {}\nAlive Intvl: {}\nAlive Max  : {}",
            self.local_port.map(|p| p.to_string()).as_deref().unwrap_or("-"),
            self.remote_forward.as_deref().unwrap_or("-"),
            self.remote_port.map(|p| p.to_string()).as_deref().unwrap_or("-"),
            self.user.as_deref().unwrap_or("-"),
            self.hostname.as_deref().unwrap_or("-"),
            self.port.map(|p| p.to_string()).as_deref().unwrap_or("-"),
            self.identity_file.as_deref().unwrap_or("-"),
            if self.identities_only { "yes" } else { "no" },
            self.server_alive_interval.map(|v| v.to_string()).as_deref().unwrap_or("-"),
            self.effective_alive_count_max().map(|v| v.to_string()).as_deref().unwrap_or("-"),
        )
    }

    pub fn open_tunnel(&self) -> Result<(), String> {
        if self.is_active() {
            return Err(format!("Tunnel {} already running", self.name));
        }
        let socket = self.socket_path();
        let output = Command::new("ssh")
            .arg("-N")
            .arg("-f")
            .arg("-M")
            .arg("-S")
            .arg(&socket)
            .arg("-o ExitOnForwardFailure=yes")
            .arg(&self.name)
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(format!(
                "SSH failed to open tunnel [{}]:\n{}",
                self.name,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(())
    }

    pub fn close_tunnel(&self) -> Result<(), String> {
        let socket = self.socket_path();
        let output = Command::new("ssh")
            .arg("-S")
            .arg(&socket)
            .arg("-O")
            .arg("exit")
            .arg(&self.name)
            .output()
            .map_err(|e| e.to_string())?;
        if output.status.success() {
            let _ = fs::remove_file(socket);
            Ok(())
        } else {
            Err(format!(
                "Failed to close tunnel {}: {}",
                self.name,
                String::from_utf8_lossy(&output.stderr)
            ))
        }
    }

    /// Probe the control socket with `ssh -O check`. On failure, remove the
    /// stale socket so a later open does not trip over it.
    fn master_check(&self) -> Result<(), String> {
        let socket = self.socket_path();
        if !socket.exists() {
            return Err("control socket missing".to_string());
        }
        let output = Command::new("ssh")
            .arg("-S")
            .arg(&socket)
            .arg("-O")
            .arg("check")
            .arg(&self.name)
            .output();
        match output {
            Ok(out) if out.status.success() => Ok(()),
            Ok(out) => {
                let _ = fs::remove_file(&socket);
                Err(format!(
                    "control master not running: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ))
            }
            Err(e) => {
                let _ = fs::remove_file(&socket);
                Err(format!("failed to probe {}: {}", self.name, e))
            }
        }
    }

    pub fn is_active(&self) -> bool {
        self.master_check().is_ok()
    }

    /// Verify the tunnel is open: the SSH control master must be running and,
    /// when a local forward is configured, the local port must be accepting
    /// connections. Remote-forward-only tunnels have no local port to probe.
    pub fn verify_open(&self) -> Health {
        let checked_at = SystemTime::now();
        match self.master_check() {
            Err(e) => Health {
                open: false,
                forward_ok: false,
                checked_at,
                detail: e,
            },
            Ok(()) => match self.local_port {
                Some(port) => {
                    let addr = SocketAddr::from(([127, 0, 0, 1], port));
                    match TcpStream::connect_timeout(&addr, Duration::from_millis(300)) {
                        Ok(_) => Health {
                            open: true,
                            forward_ok: true,
                            checked_at,
                            detail: format!("forward port {} accepting connections", port),
                        },
                        Err(e) => Health {
                            open: true,
                            forward_ok: false,
                            checked_at,
                            detail: format!(
                                "forward port {} not accepting connections: {}",
                                port, e
                            ),
                        },
                    }
                }
                None => Health {
                    open: true,
                    forward_ok: true,
                    checked_at,
                    detail: "remote forward only: no local port to probe".to_string(),
                },
            },
        }
    }

    /// When the tunnel was opened: the control socket is created by the SSH
    /// master at connect time, so its modification time is the connection time.
    pub fn connection_time(&self) -> Option<SystemTime> {
        fs::metadata(self.socket_path())
            .ok()
            .and_then(|m| m.modified().ok())
    }

    pub fn list_active() -> Vec<String> {
        let mut active = Vec::new();
        if let Ok(entries) = fs::read_dir("/tmp") {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(file_name) = path.file_name().and_then(|s| s.to_str()) {
                    if file_name.starts_with("tunnel-manager-") && file_name.ends_with(".sock") {
                        let name = file_name
                            .strip_prefix("tunnel-manager-")
                            .and_then(|s| s.strip_suffix(".sock"))
                            .unwrap_or("");
                        if !name.is_empty() {
                            let output = Command::new("ssh")
                                .arg("-S")
                                .arg(&path)
                                .arg("-O")
                                .arg("check")
                                .arg(name)
                                .output();
                            match output {
                                Ok(out) => {
                                    if out.status.success() {
                                        active.push(name.to_string());
                                    } else {
                                        let _ = fs::remove_file(&path);
                                    }
                                }
                                Err(_) => {
                                    let _ = fs::remove_file(&path);
                                }
                            }
                        }
                    }
                }
            }
        }
        active
    }

    fn ssh_config_path() -> PathBuf {
        let home = std::env::var("HOME").expect("HOME not set");
        PathBuf::from(home).join(".ssh/config")
    }

    pub fn parse_ssh_config() -> Result<Vec<Tunnel>, std::io::Error> {
        let path = Self::ssh_config_path();
        let content = fs::read_to_string(path)?;
        Ok(Self::parse_content(&content))
    }

    fn parse_content(content: &str) -> Vec<Tunnel> {
        let mut tunnels = Vec::new();
        let mut current: Option<Tunnel> = None;

        let host_re = Regex::new(r"(?i)^Host\s+(.+)$").unwrap();
        let user_re = Regex::new(r"(?i)^User\s+(.+)$").unwrap();
        let hostname_re = Regex::new(r"(?i)^Hostname\s+(.+)$").unwrap();
        let port_re = Regex::new(r"(?i)^Port\s+(\d+)$").unwrap();
        let identity_file_re = Regex::new(r"(?i)^IdentityFile\s+(.+)$").unwrap();
        let identities_only_re = Regex::new(r"(?i)^IdentitiesOnly\s+(.+)$").unwrap();
        let forward_re = Regex::new(r"(?i)^(LocalForward|RemoteForward)\s+(.+)$").unwrap();
        let alive_interval_re = Regex::new(r"(?i)^ServerAliveInterval\s+(\d+)$").unwrap();
        let alive_count_max_re = Regex::new(r"(?i)^ServerAliveCountMax\s+(\d+)$").unwrap();

        // Only hosts that carry at least one forward count as tunnels.
        let flush = |tunnels: &mut Vec<Tunnel>, current: &Option<Tunnel>| {
            if let Some(t) = current
                && (t.local_port.is_some() || t.remote_forward.is_some())
            {
                let mut t = t.clone();
                // Materialize ssh's default ServerAliveCountMax when probes
                // are enabled but the count was left unset.
                if t.server_alive_interval.is_some() && t.server_alive_count_max.is_none() {
                    t.server_alive_count_max = Some(Self::DEFAULT_ALIVE_COUNT_MAX);
                }
                tunnels.push(t);
            }
        };

        for (i, raw) in content.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            if let Some(cap) = host_re.captures(line) {
                flush(&mut tunnels, &current);
                current = Some(Tunnel {
                    name: cap[1].trim().to_string(),
                    block_range: (i, i),
                    ..Default::default()
                });
            } else if let Some(t) = current.as_mut() {
                if let Some(cap) = user_re.captures(line) {
                    t.user = Some(cap[1].trim().to_string());
                    t.block_range.1 = i;
                } else if let Some(cap) = hostname_re.captures(line) {
                    t.hostname = Some(cap[1].trim().to_string());
                    t.block_range.1 = i;
                } else if let Some(cap) = port_re.captures(line) {
                    t.port = cap[1].parse::<u16>().ok();
                    t.block_range.1 = i;
                } else if let Some(cap) = identity_file_re.captures(line) {
                    t.identity_file = Some(cap[1].trim().to_string());
                    t.block_range.1 = i;
                } else if let Some(cap) = identities_only_re.captures(line) {
                    t.identities_only = cap[1].trim().eq_ignore_ascii_case("yes");
                    t.block_range.1 = i;
                } else if let Some(cap) = forward_re.captures(line) {
                    let (lp, rf, rp) = Self::parse_forward(cap[2].trim());
                    t.is_remote_forward = cap[1].eq_ignore_ascii_case("RemoteForward");
                    t.local_port = lp;
                    t.remote_forward = rf;
                    t.remote_port = rp;
                    t.block_range.1 = i;
                } else if let Some(cap) = alive_interval_re.captures(line) {
                    // 0 disables keepalive probes in ssh: treat it as unset.
                    t.server_alive_interval = cap[1].parse::<u32>().ok().filter(|v| *v > 0);
                    t.block_range.1 = i;
                } else if let Some(cap) = alive_count_max_re.captures(line) {
                    t.server_alive_count_max = cap[1].parse::<u32>().ok();
                    t.block_range.1 = i;
                }
            }
        }
        flush(&mut tunnels, &current);
        tunnels
    }

    /// Canonical directive keyword for a trimmed config line, if it's one we manage.
    fn directive_keyword(trimmed: &str) -> Option<&'static str> {
        let (kw, rest) = trimmed.split_once(char::is_whitespace)?;
        if rest.trim().is_empty() {
            return None;
        }
        match kw.to_ascii_lowercase().as_str() {
            "host" => Some("Host"),
            "user" => Some("User"),
            "hostname" => Some("HostName"),
            "port" => Some("Port"),
            "identityfile" => Some("IdentityFile"),
            "identitiesonly" => Some("IdentitiesOnly"),
            "localforward" => Some("LocalForward"),
            "remoteforward" => Some("RemoteForward"),
            "serveraliveinterval" => Some("ServerAliveInterval"),
            "serveralivecountmax" => Some("ServerAliveCountMax"),
            _ => None,
        }
    }

    /// Rewrite the Host block at `range` to reflect `updated`, keeping every other
    /// line (comments, unknown directives, other hosts) untouched.
    /// Directive lines are edited in place; new directives are appended at the end
    /// of the block; directives cleared in `updated` are removed.
    pub fn rewrite_block(
        content: &str,
        range: (usize, usize),
        original: &Tunnel,
        updated: &Tunnel,
    ) -> String {
        let lines: Vec<&str> = content.lines().collect();
        let (start, end) = range;
        if start >= lines.len() || updated.name != original.name {
            return content.to_string();
        }
        let end = end.min(lines.len() - 1);

        // Locate every known directive inside the block, with its leading indent.
        let mut found: Vec<(&'static str, usize, String)> = Vec::new();
        for (j, raw) in lines[start..=end].iter().enumerate() {
            let i = start + j;
            if let Some(kw) = Self::directive_keyword(raw.trim()) {
                let indent = raw[..raw.len() - raw.trim_start().len()].to_string();
                found.push((kw, i, indent));
            }
        }
        let indent_default = {
            let raw = lines[start];
            format!("{}    ", &raw[..raw.len() - raw.trim_start().len()])
        };
        let last_of = |kw: &str| -> Option<(usize, String)> {
            found
                .iter()
                .rev()
                .find(|(k, ..)| *k == kw)
                .map(|&(_, i, ref ind)| (i, ind.clone()))
        };

        let mut replaces: Vec<(usize, String)> = Vec::new();
        let mut removes: Vec<usize> = Vec::new();
        let mut appends: Vec<String> = Vec::new();

        let mut set_scalar = |kw: &'static str, old: &Option<String>, new: &Option<String>| {
            if old == new {
                return;
            }
            match last_of(kw) {
                Some((i, ind)) => match new {
                    Some(v) => replaces.push((i, format!("{}{} {}", ind, kw, v))),
                    None => removes.push(i),
                },
                None => {
                    if let Some(v) = new {
                        appends.push(format!("{}{} {}", indent_default, kw, v));
                    }
                }
            }
        };
        set_scalar("User", &original.user, &updated.user);
        set_scalar("HostName", &original.hostname, &updated.hostname);
        set_scalar(
            "IdentityFile",
            &original.identity_file,
            &updated.identity_file,
        );

        // Same edit policy as set_scalar, for integer directives.
        let mut set_numeric = |kw: &str, old: Option<u32>, new: Option<u32>| {
            if old == new {
                return;
            }
            match last_of(kw) {
                Some((i, ind)) => match new {
                    Some(v) => replaces.push((i, format!("{}{} {}", ind, kw, v))),
                    None => removes.push(i),
                },
                None => {
                    if let Some(v) = new {
                        appends.push(format!("{}{} {}", indent_default, kw, v));
                    }
                }
            }
        };
        set_numeric("Port", original.port.map(u32::from), updated.port.map(u32::from));
        set_numeric(
            "ServerAliveInterval",
            original.server_alive_interval,
            updated.server_alive_interval,
        );
        set_numeric(
            "ServerAliveCountMax",
            original.server_alive_count_max,
            updated.server_alive_count_max,
        );

        if updated.identities_only != original.identities_only {
            let val = if updated.identities_only { "yes" } else { "no" };
            match last_of("IdentitiesOnly") {
                Some((i, ind)) => replaces.push((i, format!("{}IdentitiesOnly {}", ind, val))),
                None => {
                    if updated.identities_only {
                        appends.push(format!("{}IdentitiesOnly yes", indent_default));
                    }
                }
            }
        }

        let old_fwd = (
            original.local_port,
            original.remote_forward.clone(),
            original.remote_port,
        );
        let new_fwd = (
            updated.local_port,
            updated.remote_forward.clone(),
            updated.remote_port,
        );
        if old_fwd != new_fwd {
            let remote_val = match (&updated.remote_forward, updated.remote_port) {
                (Some(h), Some(p)) => Some(format!("{}:{}", h, p)),
                (Some(h), None) => Some(h.clone()),
                (None, _) => None,
            };
            match last_of("LocalForward").or_else(|| last_of("RemoteForward")) {
                Some((i, ind)) => {
                    let kw = found.iter().find(|(_, li, _)| *li == i).unwrap().0;
                    match (updated.local_port, remote_val) {
                        (Some(lp), Some(r)) => {
                            replaces.push((i, format!("{}{} {} {}", ind, kw, lp, r)))
                        }
                        _ => removes.push(i),
                    }
                }
                None => {
                    if let (Some(lp), Some(r)) = (updated.local_port, remote_val) {
                        appends.push(format!("{}LocalForward {} {}", indent_default, lp, r));
                    }
                }
            }
        }

        let trailing_newline = content.ends_with('\n');
        let mut out: Vec<String> = Vec::with_capacity(lines.len() + appends.len());
        out.extend(lines[..start].iter().map(|l| l.to_string()));
        for (j, line) in lines[start..=end].iter().enumerate() {
            let i = start + j;
            if removes.contains(&i) {
                continue;
            }
            match replaces.iter().find(|(ri, _)| *ri == i) {
                Some((_, text)) => out.push(text.clone()),
                None => out.push(line.to_string()),
            }
            if i == end {
                out.extend(appends.iter().cloned());
            }
        }
        out.extend(lines[end + 1..].iter().map(|l| l.to_string()));
        let mut result = out.join("\n");
        if trailing_newline {
            result.push('\n');
        }
        result
    }

    /// Persist `updated` for this tunnel back into ~/.ssh/config, writing a
    /// backup of the original file first.
    pub fn save_updates(&self, updated: &Tunnel) -> Result<(), String> {
        if updated.name != self.name {
            return Err("Renaming tunnels is not supported".to_string());
        }
        if updated.local_port.is_none() && updated.remote_forward.is_none() {
            return Err("A tunnel needs a local port and/or a remote host".to_string());
        }
        let path = Self::ssh_config_path();
        let content = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read {}: {}", path.display(), e))?;
        let new_content = Self::rewrite_block(&content, self.block_range, self, updated);
        let bak = path.with_extension("config.bak");
        fs::write(&bak, &content).map_err(|e| format!("Failed to write backup: {}", e))?;
        fs::write(&path, &new_content)
            .map_err(|e| format!("Failed to write {}: {}", path.display(), e))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_tunnel(name: &str) -> Tunnel {
        Tunnel {
            name: name.to_string(),
            ..Default::default()
        }
    }

    // --- socket_path ---

    #[test]
    fn test_socket_path_format() {
        let t = make_tunnel("my-tunnel");
        let p = t.socket_path();
        assert_eq!(p, PathBuf::from("/tmp/tunnel-manager-my-tunnel.sock"));
    }

    // --- parse_forward ---

    #[test]
    fn test_parse_forward_basic() {
        let (lp, rf, rp) = Tunnel::parse_forward("8080 remote-host:80");
        assert_eq!(lp, Some(8080));
        assert_eq!(rf, Some("remote-host".to_string()));
        assert_eq!(rp, Some(80));
    }

    #[test]
    fn test_parse_forward_with_bind_addr() {
        let (lp, rf, rp) = Tunnel::parse_forward("127.0.0.1:8080 remote-host:80");
        assert_eq!(lp, Some(8080));
        assert_eq!(rf, Some("remote-host".to_string()));
        assert_eq!(rp, Some(80));
    }

    #[test]
    fn test_parse_forward_ip_remote() {
        let (lp, rf, rp) = Tunnel::parse_forward("9000 192.168.1.100:443");
        assert_eq!(lp, Some(9000));
        assert_eq!(rf, Some("192.168.1.100".to_string()));
        assert_eq!(rp, Some(443));
    }

    #[test]
    fn test_parse_forward_remote_no_port() {
        let (lp, rf, rp) = Tunnel::parse_forward("8080 remote-host");
        assert_eq!(lp, Some(8080));
        assert_eq!(rf, Some("remote-host".to_string()));
        assert_eq!(rp, None);
    }

    #[test]
    fn test_parse_forward_single_part() {
        let (lp, rf, rp) = Tunnel::parse_forward("8080");
        assert_eq!(lp, None);
        assert_eq!(rf, None);
        assert_eq!(rp, None);
    }

    #[test]
    fn test_parse_forward_empty() {
        let (lp, rf, rp) = Tunnel::parse_forward("");
        assert_eq!(lp, None);
        assert_eq!(rf, None);
        assert_eq!(rp, None);
    }

    // --- display_info ---

    #[test]
    fn test_display_info_all_fields() {
        let t = Tunnel {
            name: "test".to_string(),
            block_range: (0, 0),
            local_port: Some(8080),
            remote_forward: Some("remote-host".to_string()),
            remote_port: Some(80),
            is_remote_forward: false,
            user: Some("alice".to_string()),
            hostname: Some("example.com".to_string()),
            port: Some(22),
            identity_file: Some("~/.ssh/id_rsa".to_string()),
            identities_only: true,
            server_alive_interval: Some(60),
            server_alive_count_max: Some(3),
        };
        let info = t.display_info();
        assert!(info.contains("Local Port : 8080"));
        assert!(info.contains("Remote Host: remote-host"));
        assert!(info.contains("Remote Port: 80"));
        assert!(info.contains("User       : alice"));
        assert!(info.contains("Hostname   : example.com"));
        assert!(info.contains("SSH Port   : 22"));
        assert!(info.contains("IdentFile  : ~/.ssh/id_rsa"));
        assert!(info.contains("Ident. Only: yes"));
        assert!(info.contains("Alive Intvl: 60"));
        assert!(info.contains("Alive Max  : 3"));
    }

    #[test]
    fn test_display_info_none_fields_show_dash() {
        let t = make_tunnel("test");
        let info = t.display_info();
        assert!(info.contains("Local Port : -"));
        assert!(info.contains("Remote Host: -"));
        assert!(info.contains("Remote Port: -"));
        assert!(info.contains("User       : -"));
        assert!(info.contains("Hostname   : -"));
        assert!(info.contains("SSH Port   : -"));
        assert!(info.contains("IdentFile  : -"));
        assert!(info.contains("Ident. Only: no"));
        assert!(info.contains("Alive Intvl: -"));
        assert!(info.contains("Alive Max  : -"));
    }

    #[test]
    fn test_display_info_identities_only_false() {
        let mut t = make_tunnel("test");
        t.identities_only = false;
        assert!(t.display_info().contains("Ident. Only: no"));
    }

    // --- parse_content ---

    #[test]
    fn test_parse_content_full_tunnel() {
        let content = "\
Host my-tunnel
    LocalForward 8080 remote-host:80
    User alice
    HostName example.com
    Port 22
    IdentityFile ~/.ssh/id_rsa
    IdentitiesOnly yes
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels.len(), 1);
        let t = &tunnels[0];
        assert_eq!(t.name, "my-tunnel");
        assert_eq!(t.local_port, Some(8080));
        assert_eq!(t.remote_forward, Some("remote-host".to_string()));
        assert_eq!(t.remote_port, Some(80));
        assert_eq!(t.user, Some("alice".to_string()));
        assert_eq!(t.hostname, Some("example.com".to_string()));
        assert_eq!(t.port, Some(22));
        assert_eq!(t.identity_file, Some("~/.ssh/id_rsa".to_string()));
        assert!(t.identities_only);
    }

    #[test]
    fn test_parse_content_multiple_tunnels() {
        let content = "\
Host tunnel-a
    LocalForward 8080 host-a:80

Host tunnel-b
    LocalForward 9090 host-b:443
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels.len(), 2);
        assert_eq!(tunnels[0].name, "tunnel-a");
        assert_eq!(tunnels[0].local_port, Some(8080));
        assert_eq!(tunnels[1].name, "tunnel-b");
        assert_eq!(tunnels[1].local_port, Some(9090));
    }

    #[test]
    fn test_parse_content_host_without_forward_skipped() {
        let content = "\
Host plain-host
    HostName example.com
    User bob

Host tunnel-host
    LocalForward 8080 remote:80
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels.len(), 1);
        assert_eq!(tunnels[0].name, "tunnel-host");
    }

    #[test]
    fn test_parse_content_remote_forward() {
        let content = "\
Host my-tunnel
    RemoteForward 8080 localhost:80
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels.len(), 1);
        assert_eq!(tunnels[0].local_port, Some(8080));
        assert_eq!(tunnels[0].remote_forward, Some("localhost".to_string()));
        assert_eq!(tunnels[0].remote_port, Some(80));
    }

    #[test]
    fn test_parse_content_identities_only_no() {
        let content = "\
Host my-tunnel
    LocalForward 8080 remote:80
    IdentitiesOnly no
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels.len(), 1);
        assert!(!tunnels[0].identities_only);
    }

    #[test]
    fn test_parse_content_server_alive_directives() {
        let content = "\
Host my-tunnel
    LocalForward 8080 remote:80
    serveraliveinterval 60
    ServerAliveCountMax 3
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels.len(), 1);
        assert_eq!(tunnels[0].server_alive_interval, Some(60));
        assert_eq!(tunnels[0].server_alive_count_max, Some(3));
    }

    #[test]
    fn test_parse_content_server_alive_absent_is_none() {
        let content = "\
Host my-tunnel
    LocalForward 8080 remote:80
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels[0].server_alive_interval, None);
        assert_eq!(tunnels[0].server_alive_count_max, None);
    }

    #[test]
    fn test_parse_content_materializes_alive_count_max_default() {
        // ssh defaults ServerAliveCountMax to 3 when probes are enabled
        let content = "\
Host my-tunnel
    LocalForward 8080 remote:80
    ServerAliveInterval 60
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels[0].server_alive_interval, Some(60));
        assert_eq!(tunnels[0].server_alive_count_max, Some(3));
    }

    #[test]
    fn test_parse_content_alive_count_max_without_interval_stays_none() {
        // no probes are sent without an interval, so no default applies
        // (the parsed directive is kept, but the effective value is None)
        let content = "\
Host my-tunnel
    LocalForward 8080 remote:80
    ServerAliveCountMax 5
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels[0].server_alive_interval, None);
        assert_eq!(tunnels[0].effective_alive_count_max(), None);
    }

    #[test]
    fn test_parse_content_zero_interval_disables_keepalive() {
        // ssh treats ServerAliveInterval 0 as "off": store it as unset
        let content = "\
Host my-tunnel
    LocalForward 8080 remote:80
    ServerAliveInterval 0
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels[0].server_alive_interval, None);
        assert_eq!(tunnels[0].server_alive_count_max, None);
    }

    #[test]
    fn test_effective_alive_count_max() {
        let mut t = make_tunnel("test");
        assert_eq!(t.effective_alive_count_max(), None);
        t.server_alive_interval = Some(60);
        assert_eq!(t.effective_alive_count_max(), Some(3));
        t.server_alive_count_max = Some(8);
        assert_eq!(t.effective_alive_count_max(), Some(8));
    }

    #[test]
    fn test_parse_content_case_insensitive_keys() {
        let content = "\
HOST ci-tunnel
    LOCALFORWARD 8080 remote:80
    USER alice
    HOSTNAME example.com
    PORT 22
    IDENTITYFILE ~/.ssh/id_rsa
    IDENTITIESONLY YES
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels.len(), 1);
        let t = &tunnels[0];
        assert_eq!(t.user, Some("alice".to_string()));
        assert_eq!(t.hostname, Some("example.com".to_string()));
        assert_eq!(t.port, Some(22));
        assert!(t.identities_only);
    }

    #[test]
    fn test_parse_content_comments_and_blank_lines_ignored() {
        let content = "\
# This is a comment
Host my-tunnel

    # another comment
    LocalForward 8080 remote:80
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels.len(), 1);
        assert_eq!(tunnels[0].local_port, Some(8080));
    }

    #[test]
    fn test_parse_content_bind_address_in_local_forward() {
        let content = "\
Host my-tunnel
    LocalForward 127.0.0.1:8080 remote:80
";
        let tunnels = Tunnel::parse_content(content);
        assert_eq!(tunnels.len(), 1);
        assert_eq!(tunnels[0].local_port, Some(8080));
    }

    #[test]
    fn test_parse_content_empty() {
        let tunnels = Tunnel::parse_content("");
        assert!(tunnels.is_empty());
    }

    #[test]
    fn test_parse_ssh_config_missing_file() {
        // Temporarily point HOME to a nonexistent dir
        // We can't easily do this without unsafe env manipulation,
        // so just verify parse_ssh_config returns Ok or Err without panicking.
        // The real file test is covered by test_parse_ssh_config in main.rs.
        let _ = Tunnel::parse_ssh_config(); // must not panic
    }

    // --- block_range tracking ---

    fn sample_config() -> &'static str {
        "\
# global comment
Host alpha
    HostName example.com
    User alice
    ProxyJump bastion
    LocalForward 127.0.0.1:8080 remote-host:80
    Port 22
    IdentityFile ~/.ssh/id_rsa
    IdentitiesOnly no

Host beta
    RemoteForward 9090 localhost:80
"
    }

    #[test]
    fn test_parse_content_block_ranges() {
        let tunnels = Tunnel::parse_content(sample_config());
        assert_eq!(tunnels.len(), 2);
        // alpha: Host line at index 1 through IdentitiesOnly at index 8
        assert_eq!(tunnels[0].block_range, (1, 8));
        // beta: Host line at index 10 through RemoteForward at index 11
        assert_eq!(tunnels[1].block_range, (10, 11));
    }

    #[test]
    fn test_parse_content_records_forward_kind() {
        let tunnels = Tunnel::parse_content(sample_config());
        let alpha = &tunnels[0];
        assert!(!alpha.is_remote_forward);
        assert_eq!(alpha.local_bind_port(), Some(8080));
        // RemoteForward's port is bound on the remote host, not locally
        let beta = &tunnels[1];
        assert!(beta.is_remote_forward);
        assert_eq!(beta.local_port, Some(9090));
        assert_eq!(beta.local_bind_port(), None);
        // keyword match is case-insensitive like the rest of ssh_config
        let lower = Tunnel::parse_content("Host g\n    remoteforward 1 h:2\n");
        assert!(lower[0].is_remote_forward);
    }

    // --- rewrite_block ---

    fn sample_tunnel(name: &str) -> Tunnel {
        Tunnel::parse_content(sample_config())
            .into_iter()
            .find(|t| t.name == name)
            .unwrap()
    }

    #[test]
    fn test_rewrite_block_unchanged_is_identity() {
        let t = sample_tunnel("alpha");
        let out = Tunnel::rewrite_block(sample_config(), t.block_range, &t, &t.clone());
        assert_eq!(out, sample_config());
    }

    #[test]
    fn test_rewrite_block_edits_user_in_place_and_preserves_unknowns() {
        let t = sample_tunnel("alpha");
        let mut updated = t.clone();
        updated.user = Some("bob".to_string());
        let out = Tunnel::rewrite_block(sample_config(), t.block_range, &t, &updated);
        assert!(out.contains("\n    User bob\n"));
        assert!(!out.contains("alice"));
        // unknown directives, comments and other hosts untouched
        assert!(out.contains("ProxyJump bastion"));
        assert!(out.contains("# global comment"));
        assert!(out.contains("Host beta"));
        // exactly one User line in the file
        assert_eq!(
            out.lines().filter(|l| l.trim().starts_with("User")).count(),
            1
        );
    }

    #[test]
    fn test_rewrite_block_edits_forward_line() {
        let t = sample_tunnel("alpha");
        let mut updated = t.clone();
        updated.local_port = Some(8081);
        let out = Tunnel::rewrite_block(sample_config(), t.block_range, &t, &updated);
        assert!(out.contains("    LocalForward 8081 remote-host:80"));
        assert!(!out.contains("8080"));
    }

    #[test]
    fn test_rewrite_block_removes_cleared_directive() {
        let t = sample_tunnel("alpha");
        let mut updated = t.clone();
        updated.identity_file = None;
        let out = Tunnel::rewrite_block(sample_config(), t.block_range, &t, &updated);
        assert!(!out.contains("IdentityFile"));
        // still-parsed fields of the remaining host are intact
        assert!(out.contains("ProxyJump bastion"));
    }

    #[test]
    fn test_rewrite_block_toggles_identities_only_in_place() {
        let t = sample_tunnel("alpha");
        let mut updated = t.clone();
        updated.identities_only = true;
        let out = Tunnel::rewrite_block(sample_config(), t.block_range, &t, &updated);
        assert!(out.contains("    IdentitiesOnly yes"));
        assert!(!out.contains("IdentitiesOnly no"));
    }

    #[test]
    fn test_rewrite_block_appends_missing_directive() {
        let t = sample_tunnel("beta");
        let mut updated = t.clone();
        updated.identities_only = true;
        updated.user = Some("carol".to_string());
        let out = Tunnel::rewrite_block(sample_config(), t.block_range, &t, &updated);
        // appended inside beta's block, after its last directive
        assert!(out.contains("    IdentitiesOnly yes"));
        assert!(out.contains("    User carol"));
        assert!(out.ends_with("User carol\n") || out.ends_with("IdentitiesOnly yes\n"));
        // alpha untouched
        assert!(out.contains("    User alice"));
    }

    #[test]
    fn test_rewrite_block_rename_refused() {
        let t = sample_tunnel("alpha");
        let mut updated = t.clone();
        updated.name = "gamma".to_string();
        let out = Tunnel::rewrite_block(sample_config(), t.block_range, &t, &updated);
        assert_eq!(out, sample_config());
    }

    #[test]
    fn test_rewritten_content_reparses() {
        let t = sample_tunnel("alpha");
        let mut updated = t.clone();
        updated.user = Some("bob".to_string());
        updated.local_port = Some(9090);
        updated.identities_only = true;
        let out = Tunnel::rewrite_block(sample_config(), t.block_range, &t, &updated);
        let reparsed = Tunnel::parse_content(&out);
        assert_eq!(reparsed.len(), 2);
        let alpha = reparsed.iter().find(|x| x.name == "alpha").unwrap();
        assert_eq!(alpha.user.as_deref(), Some("bob"));
        assert_eq!(alpha.local_port, Some(9090));
        assert!(alpha.identities_only);
        let beta = reparsed.iter().find(|x| x.name == "beta").unwrap();
        assert_eq!(beta.local_port, Some(9090));
        assert_eq!(beta.remote_forward.as_deref(), Some("localhost"));
    }

    // --- ServerAlive directives in rewrite_block ---

    #[test]
    fn test_rewrite_block_appends_server_alive_directives() {
        let t = sample_tunnel("beta");
        let mut updated = t.clone();
        updated.server_alive_interval = Some(30);
        updated.server_alive_count_max = Some(2);
        let out = Tunnel::rewrite_block(sample_config(), t.block_range, &t, &updated);
        assert!(out.contains("    ServerAliveInterval 30"));
        assert!(out.contains("    ServerAliveCountMax 2"));
        let reparsed = Tunnel::parse_content(&out);
        let beta = reparsed.iter().find(|x| x.name == "beta").unwrap();
        assert_eq!(beta.server_alive_interval, Some(30));
        assert_eq!(beta.server_alive_count_max, Some(2));
    }

    #[test]
    fn test_rewrite_block_edits_and_clears_server_alive_directives() {
        let content = "\
Host keep-tunnel
    LocalForward 8080 remote:80
    ServerAliveInterval 60
    ServerAliveCountMax 3
";
        let t = Tunnel::parse_content(content).remove(0);
        assert_eq!(t.server_alive_interval, Some(60));
        assert_eq!(t.server_alive_count_max, Some(3));
        let mut updated = t.clone();
        updated.server_alive_interval = Some(15);
        updated.server_alive_count_max = None;
        let out = Tunnel::rewrite_block(content, t.block_range, &t, &updated);
        // edited in place, not duplicated; cleared one removed
        assert!(out.contains("    ServerAliveInterval 15"));
        assert_eq!(out.matches("ServerAliveInterval").count(), 1);
        assert!(!out.contains("ServerAliveCountMax"));
        let reparsed = Tunnel::parse_content(&out).remove(0);
        assert_eq!(reparsed.server_alive_interval, Some(15));
        // with probes still enabled, ssh's default re-materializes as 3
        assert_eq!(reparsed.server_alive_count_max, Some(3));
    }

    // --- verify_open / connection_time ---

    #[test]
    fn test_verify_open_nonexistent_tunnel_is_closed() {
        let t = Tunnel {
            name: "definitely_nonexistent_tunnel".to_string(),
            ..Default::default()
        };
        let h = t.verify_open();
        assert!(!h.open);
        assert!(!h.forward_ok);
        assert!(h.detail.contains("control socket missing"));
        assert!(t.connection_time().is_none());
    }

    #[test]
    fn test_verify_open_stale_socket_reports_closed_and_cleans_up() {
        use std::path::PathBuf;
        let name = "test-stale-verify-cleanup";
        let socket = PathBuf::from(format!("/tmp/tunnel-manager-{}.sock", name));
        std::fs::write(&socket, b"").unwrap();
        let t = Tunnel {
            name: name.to_string(),
            ..Default::default()
        };
        assert!(t.connection_time().is_some());
        let h = t.verify_open();
        assert!(!h.open);
        assert!(!socket.exists(), "stale socket must be removed");
    }
}
