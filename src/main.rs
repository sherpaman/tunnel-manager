mod config;
mod manager;
mod settings;
mod tui;

use clap::{Parser, Subcommand};
use config::Tunnel;
use tui::{TunnelInfo, run_tui};

#[derive(Parser)]
#[command(name = "tunnel-manager")]
#[command(about = "Manage SSH tunnels from ~/.ssh/config", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// List available tunnels from config
    List,
    /// Open a tunnel
    Open { name: String },
    /// Close a tunnel
    Close { name: String },
    /// Open TUI interface
    Tui,
}

impl Default for Commands {
    fn default() -> Self {
        Commands::Tui
    }
}

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Commands::List => match Tunnel::parse_ssh_config() {
            Ok(tunnels) => {
                let active = Tunnel::list_active();
                println!("Tunnels:");
                for t in tunnels {
                    let status = if active.contains(&t.name) { "[ACTIVE]" } else { "[ ]" };
                    println!(
                        "{} {}: :{} -> {}:{}",
                        status,
                        t.name,
                        t.local_port.map(|p| p.to_string()).as_deref().unwrap_or("?"),
                        t.remote_forward.as_deref().unwrap_or("?"),
                        t.remote_port.map(|p| p.to_string()).as_deref().unwrap_or("?"),
                    );
                }
            }
            Err(e) => eprintln!("Error reading config: {}", e),
        },
        Commands::Open { name } => match Tunnel::parse_ssh_config() {
            Ok(tunnels) => {
                if let Some(tunnel) = tunnels.iter().find(|t| t.name == name) {
                    match tunnel.open_tunnel() {
                        Ok(_) => println!("Done"),
                        Err(e) => eprintln!("Error: {}", e),
                    }
                } else {
                    eprintln!("Tunnel {} not found in config", name);
                }
            }
            Err(e) => eprintln!("Error reading config: {}", e),
        },
        Commands::Close { name } => {
            let tunnel = Tunnel {
                name,
                ..Default::default()
            };
            match tunnel.close_tunnel() {
                Ok(_) => println!("Done"),
                Err(e) => eprintln!("Error: {}", e),
            }
        }
        Commands::Tui => match Tunnel::parse_ssh_config() {
            Ok(tunnels) => {
                let active = Tunnel::list_active();
                let tunnel_infos: Vec<TunnelInfo> = tunnels
                    .into_iter()
                    .map(|t| {
                        let is_active = active.contains(&t.name);
                        TunnelInfo {
                            tunnel: t,
                            active: is_active,
                            health: None,
                            next_check: None,
                        }
                    })
                    .collect();
                let _ = run_tui(tunnel_infos);
            }
            Err(e) => eprintln!("Error: {}", e),
        },
    }
}

#[test]
fn test_is_active_false_for_nonexistent() {
    let tunnel = Tunnel {
        name: "definitely_nonexistent_tunnel".to_string(),
        ..Default::default()
    };
    assert!(!tunnel.is_active());
}

#[test]
fn test_open_and_close_tunnel() {
    // This test assumes you have a Host test-tunnel in your ~/.ssh/config
    let tunnels = Tunnel::parse_ssh_config().expect("Failed to parse config");
    let tunnel = tunnels.first().expect("No tunnels in config");
    // Try to close first in case it's open
    let _ = tunnel.close_tunnel();
    assert!(!tunnel.is_active());
    // Open
    let open_result = tunnel.open_tunnel();
    assert!(open_result.is_ok(), "Failed to open: {:?}", open_result);
    assert!(tunnel.is_active());
    // Close
    let close_result = tunnel.close_tunnel();
    assert!(close_result.is_ok(), "Failed to close: {:?}", close_result);
    assert!(!tunnel.is_active());
}

#[test]
fn test_verify_open_while_tunnel_is_open() {
    // Same assumption as test_open_and_close_tunnel: a Host in ~/.ssh/config.
    // Use the last tunnel so the parallel test on the first one doesn't clash.
    let tunnels = Tunnel::parse_ssh_config().expect("Failed to parse config");
    let tunnel = tunnels.last().expect("No tunnels in config");
    let _ = tunnel.close_tunnel();
    assert!(tunnel.verify_open().detail.contains("control socket missing"));
    tunnel.open_tunnel().expect("Failed to open");
    let health = tunnel.verify_open();
    assert!(health.open, "control master should be running: {}", health.detail);
    if tunnel.local_port.is_some() {
        assert!(health.forward_ok, "forward port should listen: {}", health.detail);
    }
    assert!(tunnel.connection_time().is_some());
    tunnel.close_tunnel().expect("Failed to close");
    assert!(!tunnel.verify_open().open);
}

#[test]
fn test_list_active() {
    let active = Tunnel::list_active();
    assert!(active.is_empty() || active.iter().all(|n| !n.is_empty()));
}

#[test]
fn test_parse_ssh_config() {
    let tunnels = Tunnel::parse_ssh_config();
    assert!(tunnels.is_ok());
    let tunnels = tunnels.unwrap();
    for t in tunnels {
        assert!(!t.name.is_empty());
        assert!(t.local_port.is_some() || t.remote_forward.is_some());
    }
}

#[test]
fn test_is_active_stale_socket_removed() {
    use std::path::PathBuf;
    let name = "test-stale-socket-cleanup";
    let socket = PathBuf::from(format!("/tmp/tunnel-manager-{}.sock", name));
    std::fs::write(&socket, b"").unwrap();
    assert!(socket.exists());
    let tunnel = Tunnel {
        name: name.to_string(),
        ..Default::default()
    };
    assert!(!tunnel.is_active());
    assert!(!socket.exists(), "stale socket must be removed");
}

#[test]
fn test_list_active_cleans_stale_sockets() {
    use std::path::PathBuf;
    let name = "test-stale-list-cleanup";
    let socket = PathBuf::from(format!("/tmp/tunnel-manager-{}.sock", name));
    std::fs::write(&socket, b"").unwrap();
    assert!(socket.exists());
    let active = Tunnel::list_active();
    assert!(!active.contains(&name.to_string()));
    assert!(!socket.exists(), "stale socket must be removed by list_active");
}

#[test]
fn test_close_tunnel_no_socket_returns_error() {
    let tunnel = Tunnel {
        name: "definitely_nonexistent_tunnel".to_string(),
        ..Default::default()
    };
    assert!(tunnel.close_tunnel().is_err());
}

#[test]
fn test_open_tunnel_bad_host_returns_error() {
    let tunnel = Tunnel {
        name: "definitely_nonexistent_tunnel_host_xyz".to_string(),
        ..Default::default()
    };
    assert!(tunnel.open_tunnel().is_err());
}

#[test]
fn test_display_info_used_in_context() {
    // Verify display_info integrates with parse_ssh_config output without panicking
    if let Ok(tunnels) = Tunnel::parse_ssh_config() {
        for t in &tunnels {
            let info = t.display_info();
            assert!(!info.is_empty());
            assert!(info.contains("Local Port"));
            assert!(info.contains("Ident. Only"));
        }
    }
}
