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

### Installing another branch, tag or commit

`cargo install --git` builds the default branch (`master`). To try the
development branch instead:
```
cargo install --git https://github.com/sherpaman/tunnel-manager --branch dev --force
```
`--force` replaces a `tunnel-manager` already installed from another branch.
Use `--tag <tag>` or `--rev <commit-sha>` instead of `--branch` to pin a tag or
an exact commit. To go back to `master`, run the first command again with
`--force`.

### Installing from a local checkout

To test local changes, including branches that are not pushed yet, run this from
the repository root; it installs the working tree as it is, uncommitted changes
included:
```
cargo install --path . --force
```
To install a local branch without checking it out, point `--git` at the local
repository (this builds the branch's last commit, ignoring uncommitted changes):
```
cargo install --git /path/to/tunnel-manager --branch <branch> --force
```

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
- `src/settings/mod.rs`: Personal settings (pre-sets) in `~/.config/tunnel-manager/config.json`
- `src/tui.rs`: Terminal UI; `src/tui/settings_panel.rs` (F1 overlay) and `src/tui/bundle.rs` (`b` popup)

## TUI Guide

Start it with `tunnel-manager tui` (or `cargo run -- tui`). The screen shows the
tunnel list on the left (a green `●` means the tunnel is open, `○` closed; a
closed tunnel shown in **red** uses the same local port as an open tunnel, so it
cannot be opened until that tunnel is closed — `RemoteForward` tunnels bind on
the remote host and never clash locally), the
details or edit form on the top right, and a status panel on the bottom right.

Keys in normal mode:

| Key | Action |
| --- | --- |
| `↑` / `↓` | Move the selection |
| `PgUp` / `PgDn` | Jump 10 entries |
| `f` | Fuzzy search: type to filter the list (see below) |
| `esc` | Clear an applied search filter |
| `o` | Open the selected tunnel (SSH control master + forwarding) |
| `c` | Close the selected tunnel |
| `e` | Edit the selected tunnel (closed tunnels only) |
| `b` | Bundle: open or close all the tunnels of a pre-set by typing its code |
| `F1` | Settings (pre-set lists) |
| `q` | Quit |

In **search mode** (`f`) typing filters the list live, and `↑`/`↓`/`PgUp`/`PgDn`
move the selection within the filtered entries. `enter` applies the filter: it
stays on screen (`Filter: … (N of M shown)`) while the normal keys work again, so
`o`/`c`/`e` open, close and edit the filtered tunnels. `f` refines the applied
filter, `esc` clears it.

In **edit mode** use `tab`/`↑`/`↓` to move between fields and `enter` to apply a
field and move to the next one; on the last field `enter` saves the changes back
to `~/.ssh/config` (a `config.bak` backup is written first). `esc` cancels.
Invalid values are reported in the status panel and keep focus on the field.

The **status panel** (bottom right) doubles as a health monitor: select a tunnel
that defines `ServerAliveInterval` and it shows a live summary — `HEALTHY` /
`DEGRADED` / `DOWN`, connection uptime, time of the last check and the keepalive
settings. Open tunnels are verified every `ServerAliveInterval` seconds; closed
ones are not probed.

### Pre-sets (tunnel bundles)

A pre-set is a named list of tunnels that are opened or closed together.

- **Manage them** with `F1`: the settings panel lists the setting categories
  on the left (`Pre-set lists`) and their content on the right. Press `enter`
  to enter the list, then `n` to create a pre-set, `enter`/`e` to edit one and
  `d` to delete it (asks for confirmation). In the editor, `tab` moves between
  the code, name and tunnel list; on the tunnel list `a` adds a tunnel (type to
  filter) and `d` removes one; `enter` or `ctrl+s` saves, `esc` discards.
  A tunnel whose local port is already used by another tunnel of the same list
  cannot be added.
- **Codes**: each pre-set gets a code, by default the next free integer
  (`1`, `2`, ...). Codes can be edited and must be unique.
- **Use them** with `b`: the popup lists the pre-sets with their codes; typing
  a code opens all of its tunnels at once (when one code is a prefix of
  another, e.g. `1` and `10`, press `enter` to pick the shorter one). Use
  `↑`/`↓` + `enter` to pick one from the list instead. The action bar at the
  top of the popup switches between **Open all** and **Close all** (`tab`, or
  `←`/`→`): in close mode the same code closes every open tunnel of the
  pre-set. A pre-set shown in **yellow** contains a tunnel whose local port is
  held by another open tunnel: that tunnel is skipped when opening, the others
  are opened. Already open tunnels are left alone.

Pre-sets (and future personal settings) are stored in
`~/.config/tunnel-manager/config.json`; the previous version is kept as
`config.json.bak` on every save:
```json
{
  "presets": [
    { "code": "1", "name": "Work", "tunnels": ["db-prod", "redis"] }
  ]
}
```

## License
MIT
