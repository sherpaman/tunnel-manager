# Tunnel Manager

A command-line tool for managing SSH tunnels, written in Rust.

## Features
- Parses your `~/.ssh/config` to extract tunnel definitions (Host + LocalForward/RemoteForward)
- Manages the lifecycle of SSH tunnel processes (spawn, kill, list)
- TUI (Terminal User Interface) for interactive management
- CLI interface using `clap`

## Installation

Install directly from this repository with Cargo:
```
cargo install --git https://github.com/sherpaman/tunnel-manager
```
This builds a release binary and installs it as `tunnel-manager` in `~/.cargo/bin`
(make sure that directory is in your `PATH`). Once installed you can run it from
anywhere:
```
tunnel-manager tui
```

To install the latest development branch instead, add `--branch dev`.

## Getting Started

### Prerequisites
- Rust (https://rustup.rs/)
- SSH client installed

### Build
```
cargo build --release
```

### Run
```
cargo run -- [args]
```

### Test
```
cargo test
```

## Usage

- Start the CLI:
  ```
  cargo run --
  ```
- Use the TUI for interactive management (if available):
  ```
  cargo run -- tui
  ```
- List, start, and stop tunnels as defined in your `~/.ssh/config`.

## Project Structure
- `src/config/mod.rs`: Parses SSH config for tunnel definitions
- `src/manager/mod.rs`: Manages SSH tunnel processes
- `src/main.rs`: CLI entry point
- `src/tui.rs`: Terminal UI (if implemented)

## TUI Guide

Start it with `tunnel-manager tui` (or `cargo run -- tui`). The screen shows the
tunnel list on the left (a green `●` means the tunnel is open, `○` closed), the
details or edit form on the top right, and a status panel on the bottom right.

Keys in normal mode:

| Key | Action |
| --- | --- |
| `↑` / `↓` | Move the selection |
| `PgUp` / `PgDn` | Jump 10 entries |
| `f` | Fuzzy search: type to filter the list, `esc` to leave |
| `o` | Open the selected tunnel (SSH control master + forwarding) |
| `c` | Close the selected tunnel |
| `e` | Edit the selected tunnel (closed tunnels only) |
| `q` | Quit |

In **edit mode** use `tab`/`↑`/`↓` to move between fields and `enter` to apply a
field and move to the next one; on the last field `enter` saves the changes back
to `~/.ssh/config` (a `config.bak` backup is written first). `esc` cancels.
Invalid values are reported in the status panel and keep focus on the field.

The **status panel** (bottom right) doubles as a health monitor: select a tunnel
that defines `ServerAliveInterval` and it shows a live summary — `HEALTHY` /
`DEGRADED` / `DOWN`, connection uptime, time of the last check and the keepalive
settings. Open tunnels are verified every `ServerAliveInterval` seconds; closed
ones are not probed.

## License
MIT
