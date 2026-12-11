mod bundle;
mod settings_panel;

use crate::config::{Health, Tunnel};
use crate::settings::Settings;
use bundle::{BundleOutcome, BundlePopup, run_preset};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};
use settings_panel::{PanelOutcome, SettingsPanel};
use std::io;
use std::time::{Duration, Instant, SystemTime};

/// Number of rows the list jumps when PageUp/PageDown is pressed.
const PAGE_JUMP: usize = 10;

/// Editable form fields, in display order. Indices map to getters/setters below.
const FIELD_LABELS: [&str; 10] = [
    "Local Port",
    "Remote Host",
    "Remote Port",
    "User",
    "Hostname",
    "SSH Port",
    "IdentFile",
    "Ident. Only",
    "Alive Intvl",
    "Alive Max",
];

pub struct TunnelInfo {
    pub tunnel: Tunnel,
    pub active: bool,
    /// Last health verification, populated for tunnels with a
    /// ServerAliveInterval while the TUI runs.
    pub health: Option<Health>,
    /// Deadline for this tunnel's next health check (checked every
    /// ServerAliveInterval seconds while it is open; None means due now).
    pub next_check: Option<Instant>,
}

struct EditState {
    field: usize,
    input: String,
    working: Tunnel,
    error: Option<String>,
}

fn field_value(t: &Tunnel, i: usize) -> String {
    match i {
        0 => t.local_port.map(|p| p.to_string()).unwrap_or_default(),
        1 => t.remote_forward.clone().unwrap_or_default(),
        2 => t.remote_port.map(|p| p.to_string()).unwrap_or_default(),
        3 => t.user.clone().unwrap_or_default(),
        4 => t.hostname.clone().unwrap_or_default(),
        5 => t.port.map(|p| p.to_string()).unwrap_or_default(),
        6 => t.identity_file.clone().unwrap_or_default(),
        7 => if t.identities_only { "yes" } else { "no" }.to_string(),
        8 => t.server_alive_interval.map(|v| v.to_string()).unwrap_or_default(),
        _ => t.server_alive_count_max.map(|v| v.to_string()).unwrap_or_default(),
    }
}

fn opt_string(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn apply_field(t: &mut Tunnel, i: usize, input: &str) -> Result<(), String> {
    let s = input.trim();
    match i {
        0 => {
            t.local_port = if s.is_empty() {
                None
            } else {
                Some(
                    s.parse::<u16>()
                        .map_err(|_| "Local Port must be a port number (0-65535)")?,
                )
            }
        }
        1 => t.remote_forward = opt_string(s),
        2 => {
            t.remote_port = if s.is_empty() {
                None
            } else {
                Some(
                    s.parse::<u16>()
                        .map_err(|_| "Remote Port must be a port number (0-65535)")?,
                )
            }
        }
        3 => t.user = opt_string(s),
        4 => t.hostname = opt_string(s),
        5 => {
            t.port = if s.is_empty() {
                None
            } else {
                Some(
                    s.parse::<u16>()
                        .map_err(|_| "SSH Port must be a port number (0-65535)")?,
                )
            }
        }
        6 => t.identity_file = opt_string(s),
        7 => {
            if s.eq_ignore_ascii_case("yes") {
                t.identities_only = true;
            } else if s.is_empty() || s.eq_ignore_ascii_case("no") {
                t.identities_only = false;
            } else {
                return Err("Ident. Only must be 'yes' or 'no'".to_string());
            }
        }
        8 => {
            t.server_alive_interval = if s.is_empty() {
                None
            } else {
                Some(
                    s.parse::<u32>()
                        .map_err(|_| "Alive Intvl must be a number of seconds (e.g. 60)")?,
                )
            }
        }
        _ => {
            t.server_alive_count_max = if s.is_empty() {
                None
            } else {
                Some(
                    s.parse::<u32>()
                        .map_err(|_| "Alive Max must be a number of missed probes (e.g. 3)")?,
                )
            }
        }
    }
    Ok(())
}

/// Health label and color for the keepalive status summary panel.
fn health_status(ti: &TunnelInfo) -> (&'static str, Color) {
    match &ti.health {
        Some(h) if !h.open => ("DOWN", Color::Red),
        Some(h) if h.forward_ok => ("HEALTHY", Color::Green),
        Some(_) => ("DEGRADED", Color::Yellow),
        None if ti.active => ("VERIFYING", Color::Yellow),
        None => ("CLOSED", Color::Gray),
    }
}

/// Next health-check deadline for a keepalive tunnel: a check runs every
/// ServerAliveInterval seconds, mirroring ssh's own probe cadence. None
/// when keepalive is not configured.
fn next_check_deadline(t: &Tunnel, now: Instant) -> Option<Instant> {
    t.server_alive_interval
        .map(|secs| now + Duration::from_secs(secs as u64))
}

/// Format a duration as "HH:MM:SS", prefixed with "Nd " when a day or more.
fn format_elapsed(d: Duration) -> String {
    let total = d.as_secs();
    let (days, rem) = (total / 86_400, total % 86_400);
    let (h, rem) = (rem / 3_600, rem % 3_600);
    let (m, s) = (rem / 60, rem % 60);
    if days > 0 {
        format!("{}d {:02}:{:02}:{:02}", days, h, m, s)
    } else {
        format!("{:02}:{:02}:{:02}", h, m, s)
    }
}

/// Validate the current field's input, then move to field +/- `delta`.
/// On validation failure the error is shown and focus stays put.
fn move_field(es: &mut EditState, delta: i32) {
    if let Err(e) = apply_field(&mut es.working, es.field, &es.input) {
        es.error = Some(e);
        return;
    }
    let next = es.field as i32 + delta;
    if next < 0 || next as usize >= FIELD_LABELS.len() {
        return;
    }
    es.field = next as usize;
    es.input = field_value(&es.working, es.field);
    es.error = None;
}

/// Tunnel indices whose name fuzzy-matches `query` (all tunnels on empty query).
fn filtered_indices(tunnels: &[TunnelInfo], query: &str, matcher: &SkimMatcherV2) -> Vec<usize> {
    tunnels
        .iter()
        .enumerate()
        .filter(|(_, t)| query.is_empty() || matcher.fuzzy_match(&t.tunnel.name, query).is_some())
        .map(|(i, _)| i)
        .collect()
}

/// Move `selected` +/- `steps` positions within the filtered (visible) list,
/// clamped at both ends. `selected` and the return value are absolute indices.
fn move_selection(filtered: &[usize], selected: usize, steps: i32) -> usize {
    if filtered.is_empty() {
        return 0;
    }
    let pos = filtered.iter().position(|&i| i == selected).unwrap_or(0);
    let next = (pos as i32 + steps).clamp(0, filtered.len() as i32 - 1) as usize;
    filtered[next]
}

/// Fuzzy-search state: `query` filters the tunnel list whenever it is
/// non-empty; `typing` means keystrokes edit the query.
#[derive(Debug, Default)]
struct Search {
    typing: bool,
    query: String,
}

impl Search {
    /// The filter is on screen: being typed, or applied and kept.
    fn active(&self) -> bool {
        self.typing || !self.query.is_empty()
    }

    /// Key handling while typing the query. Text edits the query; the
    /// navigation keys move the selection within the `filtered` list; enter
    /// keeps the filter and hands the keyboard back to normal mode, so
    /// o/c/e/... act on the filtered entries; esc drops the filter. Returns
    /// the new selection (an absolute index).
    fn typing_key(&mut self, key: KeyEvent, filtered: &[usize], selected: usize) -> usize {
        match key.code {
            KeyCode::Esc => {
                self.typing = false;
                self.query.clear();
            }
            KeyCode::Enter => self.typing = false,
            KeyCode::Backspace => {
                self.query.pop();
            }
            KeyCode::Down => return move_selection(filtered, selected, 1),
            KeyCode::Up => return move_selection(filtered, selected, -1),
            KeyCode::PageDown => return move_selection(filtered, selected, PAGE_JUMP as i32),
            KeyCode::PageUp => return move_selection(filtered, selected, -(PAGE_JUMP as i32)),
            KeyCode::Char(c) if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                self.query.push(c);
            }
            _ => {}
        }
        selected
    }
}

/// Scroll offset (in filtered coordinates) for a `height`-row panel showing
/// `total` items, keeping the selected item as vertically centered as
/// possible: clamped at the list's start/end so no blank rows appear.
fn center_offset(selected: usize, total: usize, height: usize) -> usize {
    if total == 0 || height == 0 {
        return 0;
    }
    selected.saturating_sub(height / 2).min(total.saturating_sub(height))
}

/// A `pct_x`% x `pct_y`% rectangle centered in `area`, for overlay panels.
fn centered_rect(pct_x: u16, pct_y: u16, area: Rect) -> Rect {
    let width = (area.width as u32 * pct_x.min(100) as u32 / 100) as u16;
    let height = (area.height as u32 * pct_y.min(100) as u32 / 100) as u16;
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

/// The open tunnel already bound to the local port of the closed tunnel
/// `name`: opening `name` would fail, so the TUI shows it in red and refuses
/// to open it. None when `name` is open, unknown or has no local port.
fn port_conflict<'a>(tunnels: &'a [TunnelInfo], name: &str) -> Option<&'a TunnelInfo> {
    let ti = tunnels.iter().find(|t| t.tunnel.name == name)?;
    if ti.active {
        return None;
    }
    let port = ti.tunnel.local_bind_port()?;
    tunnels
        .iter()
        .find(|o| o.active && o.tunnel.name != name && o.tunnel.local_bind_port() == Some(port))
}

/// Why `name` cannot be opened right now, for the status panel.
fn port_conflict_msg(tunnels: &[TunnelInfo], name: &str) -> Option<String> {
    port_conflict(tunnels, name).map(|other| {
        format!(
            "Cannot open '{}': local port {} is in use by open tunnel '{}'",
            name,
            other.tunnel.local_port.unwrap_or_default(),
            other.tunnel.name
        )
    })
}

/// Open `ti`'s tunnel and verify it right away, so the status summary has
/// data before the next poll.
fn open_info(ti: &mut TunnelInfo) -> Result<(), String> {
    ti.tunnel.open_tunnel()?;
    let health = ti.tunnel.verify_open();
    ti.next_check = next_check_deadline(&ti.tunnel, Instant::now());
    ti.active = health.open;
    ti.health = Some(health);
    Ok(())
}

/// Close `ti`'s tunnel and drop its health state (closed tunnels are not probed).
fn close_info(ti: &mut TunnelInfo) -> Result<(), String> {
    ti.tunnel.close_tunnel()?;
    ti.active = false;
    ti.health = None;
    ti.next_check = None;
    Ok(())
}

/// Apply the pending field, persist the working copy to ~/.ssh/config and
/// refresh the tunnel list. Returns true when the edit was saved.
fn save_edit(tunnels: &mut Vec<TunnelInfo>, selected: &mut usize, es: &mut EditState) -> bool {
    if let Err(e) = apply_field(&mut es.working, es.field, &es.input) {
        es.error = Some(e);
        return false;
    }
    let name = es.working.name.clone();
    let original = tunnels[*selected].tunnel.clone();
    if let Err(e) = original.save_updates(&es.working) {
        es.error = Some(e);
        return false;
    }
    // Re-parse: block ranges go stale once the file changed. Keep the active
    // flags, health samples and check schedules we already know without
    // re-probing every socket.
    match Tunnel::parse_ssh_config() {
        Ok(fresh) => {
            let prev: Vec<(String, bool, Option<Health>, Option<Instant>)> = tunnels
                .iter()
                .map(|ti| {
                    (
                        ti.tunnel.name.clone(),
                        ti.active,
                        ti.health.clone(),
                        ti.next_check,
                    )
                })
                .collect();
            *tunnels = fresh
                .into_iter()
                .map(|t| {
                    let (active, health, next_check) = prev
                        .iter()
                        .find(|(n, ..)| *n == t.name)
                        .map(|(_, a, h, nc)| (*a, h.clone(), *nc))
                        .unwrap_or((false, None, None));
                    TunnelInfo {
                        active,
                        health,
                        next_check,
                        tunnel: t,
                    }
                })
                .collect();
            if !tunnels.is_empty() {
                *selected = tunnels
                    .iter()
                    .position(|ti| ti.tunnel.name == name)
                    .unwrap_or(0)
                    .min(tunnels.len() - 1);
            }
            true
        }
        Err(e) => {
            es.error = Some(format!("Saved, but failed to reload config: {}", e));
            false
        }
    }
}

pub fn run_tui(mut tunnels: Vec<TunnelInfo>) -> io::Result<()> {
    use crossterm::execute;
    use crossterm::terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    };
    use ratatui::Terminal;
    use ratatui::backend::CrosstermBackend;
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(&mut stdout);
    let mut terminal = Terminal::new(backend)?;
    let mut selected = 0;
    let mut quit = false;
    let mut status_msg = String::new();
    let mut edit: Option<EditState> = None;
    let mut search = Search::default();
    let matcher = SkimMatcherV2::default();
    // Personal settings (pre-sets) from ~/.config/tunnel-manager/config.json,
    // edited in the F1 overlay and used by the "b" bundle popup.
    let settings_path = Settings::path();
    let mut settings = match Settings::load_from(&settings_path) {
        Ok(s) => s,
        Err(e) => {
            status_msg = format!("{} (starting with empty settings)", e);
            Settings::default()
        }
    };
    let mut settings_ui: Option<SettingsPanel> = None;
    let mut bundle_ui: Option<BundlePopup> = None;

    while !quit {
        // Verify open tunnels that configure a keepalive interval, each on
        // its own ServerAliveInterval cadence, feeding the status summary
        // in the bottom-right panel. Closed tunnels are never probed.
        let now = Instant::now();
        for ti in tunnels.iter_mut() {
            if !ti.active || ti.tunnel.server_alive_interval.is_none() {
                continue;
            }
            if let Some(due) = ti.next_check
                && due > now
            {
                continue;
            }
            ti.next_check = next_check_deadline(&ti.tunnel, now);
            let health = ti.tunnel.verify_open();
            // A failed check closes the tunnel, which also stops its checks.
            ti.active = health.open;
            ti.health = Some(health);
        }
        // Update filtered indices based on search query
        let filtered: Vec<usize> = filtered_indices(&tunnels, &search.query, &matcher);

        // Keep the selection inside the visible (filtered) list
        if filtered.is_empty() {
            selected = 0;
        } else if !filtered.contains(&selected) {
            selected = filtered[0];
        }
        // The selected tunnel, None when the filter hides every tunnel.
        let current: Option<usize> = (!filtered.is_empty()).then_some(selected);

        terminal.draw(|f| {
            let size = f.size();
            // Top rows: key bindings, plus a search bar while a filter is
            // being typed or applied
            let top_constraints: Vec<Constraint> = if search.active() {
                vec![
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Min(0),
                ]
            } else {
                vec![Constraint::Length(1), Constraint::Min(0)]
            };
            let top_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints(top_constraints)
                .split(size);
            let keybinds_text = if settings_ui.is_some() {
                "Settings   (esc/F1 to close)".to_string()
            } else if bundle_ui.is_some() {
                "Pre-sets: type a code   (esc to cancel)".to_string()
            } else if search.typing {
                "type to filter   ↑/↓ PgUp/PgDn: move   enter: apply, then o/c/e act on the list   esc: clear"
                    .to_string()
            } else if edit.is_some() {
                "tab/↑↓: field   enter: next/save   esc: cancel".to_string()
            } else if search.active() {
                "↑/↓ PgUp/PgDn: move   f: filter   esc: clear filter   e: edit   o: open   c: close   b: bundle   F1: settings   q: quit"
                    .to_string()
            } else {
                "↑/↓: move   PgUp/PgDn: jump   f: search   e: edit   o: open   c: close   b: bundle   F1: settings   q: quit"
                    .to_string()
            };
            let keybinds = Paragraph::new(keybinds_text).block(Block::default());
            f.render_widget(keybinds, top_chunks[0]);
            if search.active() {
                let label = Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD);
                let bar = if search.typing {
                    Line::from(vec![
                        Span::styled("Search: ", label),
                        Span::raw(format!("{}_", search.query)),
                    ])
                } else {
                    Line::from(vec![
                        Span::styled("Filter: ", label),
                        Span::raw(search.query.clone()),
                        Span::styled(
                            format!("   ({} of {} shown)", filtered.len(), tunnels.len()),
                            Style::default().fg(Color::DarkGray),
                        ),
                    ])
                };
                f.render_widget(Paragraph::new(bar), top_chunks[1]);
            }

            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(30), Constraint::Percentage(70)])
                .split(top_chunks[if search.active() { 2 } else { 1 }]);
            // Left: tunnel list (scrollable, filtered by the search query)
            let tunnel_items: Vec<ListItem> = filtered
                .iter()
                .map(|&i| {
                    let t = &tunnels[i];
                    let style = if t.active {
                        Style::default().fg(Color::Green)
                    } else if port_conflict(&tunnels, &t.tunnel.name).is_some() {
                        // Its local port is held by an open tunnel: can't open
                        let red = Style::default().fg(Color::Red);
                        if i == selected {
                            red.add_modifier(Modifier::BOLD)
                        } else {
                            red
                        }
                    } else if i == selected {
                        Style::default().fg(Color::Gray)
                    } else {
                        Style::default().fg(Color::DarkGray)
                    };
                    let marker = if t.active { "●" } else { "○" };
                    let mut text = format!("{} {}", marker, t.tunnel.name);
                    if i == selected {
                        text = format!("> {}", text);
                    }
                    ListItem::new(text).style(style)
                })
                .collect();
            // Visible window (in filtered coordinates): keep the selection as
            // close to the vertical center of the panel as possible, pinning
            // the window to the list's start/end near the extremes.
            let list_height = chunks[0].height.saturating_sub(2) as usize;
            let total = tunnel_items.len();
            let selected_in_filtered = filtered
                .iter()
                .position(|&idx| idx == selected)
                .unwrap_or(0);
            let scroll_offset = center_offset(selected_in_filtered, total, list_height);
            let end = (scroll_offset + list_height).min(total);
            let visible_items = tunnel_items[scroll_offset.min(total)..end].to_vec();
            let tunnels_list = List::new(visible_items)
                .block(Block::default().borders(Borders::ALL).title("Tunnels"));
            f.render_widget(tunnels_list, chunks[0]);
            // Right: vertical split
            let right_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
                .split(chunks[1]);
            // Top right: tunnel details, or the edit form while editing
            if let Some(es) = &edit {
                let mut lines: Vec<Line> = Vec::new();
                for (i, label) in FIELD_LABELS.iter().enumerate() {
                    let value = if i == es.field {
                        es.input.clone()
                    } else {
                        field_value(&es.working, i)
                    };
                    let prefix = if i == es.field { ">" } else { " " };
                    let style = if i == es.field {
                        Style::default().fg(Color::Yellow)
                    } else {
                        Style::default()
                    };
                    lines.push(Line::styled(
                        format!("{} {:11}: {}", prefix, label, value),
                        style,
                    ));
                }
                let form = Paragraph::new(lines).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!("Edit {}", es.working.name)),
                );
                f.render_widget(form, right_chunks[0]);
            } else if let Some(t) = current.map(|i| &tunnels[i]) {
                let status = match port_conflict(&tunnels, &t.tunnel.name) {
                    _ if t.active => "ACTIVE".to_string(),
                    Some(other) => format!(
                        "BLOCKED (local port in use by open tunnel '{}')",
                        other.tunnel.name
                    ),
                    None => "INACTIVE".to_string(),
                };
                let details = format!("Status     : {}\n{}", status, t.tunnel.display_info());
                let details_widget = Paragraph::new(details)
                    .block(Block::default().borders(Borders::ALL).title("Details"));
                f.render_widget(details_widget, right_chunks[0]);
            }
            // Bottom right: keepalive status summary for the selected tunnel,
            // doubling as edit help / action feedback / placeholder.
            let bottom_lines: Vec<Line> = if let Some(es) = &edit {
                match &es.error {
                    Some(e) => vec![Line::styled(
                        format!("Error: {}", e),
                        Style::default().fg(Color::Red),
                    )],
                    None => vec![Line::from("enter: apply field and move on   esc: cancel edit")],
                }
            } else if let Some(ti) = current
                .map(|i| &tunnels[i])
                .filter(|ti| ti.tunnel.server_alive_interval.is_some())
            {
                let (label, color) = health_status(ti);
                let mut lines = vec![
                    Line::from(format!("Tunnel   : {}", ti.tunnel.name)),
                    Line::styled(format!("Status   : {}", label), Style::default().fg(color)),
                ];
                if let Some(ct) = ti.tunnel.connection_time()
                    && let Ok(up) = SystemTime::now().duration_since(ct)
                {
                    lines.push(Line::from(format!("Connected: for {}", format_elapsed(up))));
                }
                if let Some(h) = &ti.health {
                    if let Ok(since) = h.checked_at.elapsed() {
                        lines.push(Line::from(format!("Last chk : {} ago", format_elapsed(since))));
                    }
                    lines.push(Line::from(format!("Detail   : {}", h.detail)));
                }
                lines.push(Line::from(format!(
                    "KeepAlive: probe every {}s, drop after {} missed",
                    ti.tunnel.server_alive_interval.unwrap_or(0),
                    ti.tunnel
                        .effective_alive_count_max()
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "default".to_string()),
                )));
                if !status_msg.is_empty() {
                    lines.push(Line::from(""));
                    lines.push(Line::from(format!("Last     : {}", status_msg)));
                }
                lines
            } else if status_msg.is_empty() {
                vec![Line::from("[Future features here]")]
            } else {
                vec![Line::from(status_msg.clone())]
            };
            let placeholder = Paragraph::new(bottom_lines)
                .wrap(Wrap { trim: true })
                .block(Block::default().borders(Borders::ALL).title("Status"));
            f.render_widget(placeholder, right_chunks[1]);
            // Overlays are drawn last, on top of the main screen.
            if let Some(panel) = &settings_ui {
                panel.render(f, &settings, &tunnels);
            }
            if let Some(popup) = &bundle_ui {
                popup.render(f, &settings, &tunnels);
            }
        })?;
        if event::poll(std::time::Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if let Some(panel) = settings_ui.as_mut() {
                    // Settings overlay (F1) owns the keyboard while open
                    if panel.handle_key(key, &mut settings, &tunnels) == PanelOutcome::Close {
                        settings_ui = None;
                    }
                } else if let Some(popup) = bundle_ui.as_mut() {
                    // Bundle popup (b): a code opens/closes a whole pre-set
                    match popup.handle_key(key, &settings) {
                        BundleOutcome::Stay => {}
                        BundleOutcome::Cancel => bundle_ui = None,
                        BundleOutcome::Run(i, mode) => {
                            bundle_ui = None;
                            status_msg = run_preset(&mut tunnels, &settings.presets[i], mode);
                        }
                    }
                } else if let Some(es) = edit.as_mut() {
                    // Edit mode: text input + field navigation
                    let mut clear_edit = false;
                    match key.code {
                        KeyCode::Esc => {
                            status_msg = "Edit cancelled".to_string();
                            clear_edit = true;
                        }
                        KeyCode::Tab | KeyCode::Down => move_field(es, 1),
                        KeyCode::Up => move_field(es, -1),
                        KeyCode::Enter => {
                            if es.field + 1 < FIELD_LABELS.len() {
                                move_field(es, 1);
                            } else if save_edit(&mut tunnels, &mut selected, es) {
                                status_msg = format!("Updated '{}'", es.working.name);
                                clear_edit = true;
                            }
                        }
                        KeyCode::Char(c)
                            if matches!(
                                key.modifiers,
                                KeyModifiers::NONE | KeyModifiers::SHIFT
                            ) =>
                        {
                            es.input.push(c);
                            es.error = None;
                        }
                        KeyCode::Backspace => {
                            es.input.pop();
                            es.error = None;
                        }
                        _ => {}
                    }
                    if clear_edit {
                        edit = None;
                    }
                } else if search.typing {
                    // Search mode: typing edits the query and the list filters
                    // live; arrows/PgUp/PgDn browse the filtered list.
                    selected = search.typing_key(key, &filtered, selected);
                } else {
                    // Normal mode
                    match key.code {
                        KeyCode::Char('q') => quit = true,
                        KeyCode::Down => {
                            selected = move_selection(&filtered, selected, 1);
                        }
                        KeyCode::Up => {
                            selected = move_selection(&filtered, selected, -1);
                        }
                        KeyCode::PageDown => {
                            selected = move_selection(&filtered, selected, PAGE_JUMP as i32);
                        }
                        KeyCode::PageUp => {
                            selected = move_selection(&filtered, selected, -(PAGE_JUMP as i32));
                        }
                        // Resume typing, keeping the applied filter (if any)
                        KeyCode::Char('f') => search.typing = true,
                        KeyCode::Esc => search.query.clear(),
                        KeyCode::F(1) => {
                            settings_ui = Some(SettingsPanel::new(settings_path.clone()));
                        }
                        KeyCode::Char('b') => {
                            if settings.presets.is_empty() {
                                status_msg =
                                    "No pre-sets defined: press F1 to create one".to_string();
                            } else {
                                bundle_ui = Some(BundlePopup::new());
                            }
                        }
                        KeyCode::Char('e') => {
                            if current.is_none() {
                                status_msg = "No tunnel selected".to_string();
                            } else if tunnels[selected].active {
                                status_msg = format!(
                                    "'{}' is active — close it before editing",
                                    tunnels[selected].tunnel.name
                                );
                            } else {
                                let t = tunnels[selected].tunnel.clone();
                                edit = Some(EditState {
                                    field: 0,
                                    input: field_value(&t, 0),
                                    working: t,
                                    error: None,
                                });
                            }
                        }
                        KeyCode::Char('o') => {
                            if current.is_none() {
                                status_msg = "No tunnel selected".to_string();
                            } else {
                                let name = tunnels[selected].tunnel.name.clone();
                                let was_active = tunnels[selected].active;
                                if was_active {
                                    status_msg = format!("Tunnel '{}' already active", name);
                                } else if let Some(msg) = port_conflict_msg(&tunnels, &name) {
                                    status_msg = msg;
                                } else {
                                    match open_info(&mut tunnels[selected]) {
                                        Ok(()) => {
                                            status_msg = format!("Opened tunnel '{}'", name);
                                        }
                                        Err(e) => {
                                            status_msg = format!("Failed to open '{}': {}", name, e)
                                        }
                                    }
                                }
                            }
                        }
                        KeyCode::Char('c') => {
                            if current.is_none() {
                                status_msg = "No tunnel selected".to_string();
                            } else {
                                let name = tunnels[selected].tunnel.name.clone();
                                let was_active = tunnels[selected].active;
                                if !was_active {
                                    status_msg = format!("Tunnel '{}' not active", name);
                                } else {
                                    match close_info(&mut tunnels[selected]) {
                                        Ok(()) => {
                                            status_msg = format!("Closed tunnel '{}'", name);
                                        }
                                        Err(e) => {
                                            status_msg =
                                                format!("Failed to close '{}': {}", name, e)
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    disable_raw_mode()?;
    drop(terminal); // Explicitly drop terminal before reusing stdout
    execute!(stdout, LeaveAlternateScreen)?;
    Ok(())
}

/// Test support: draw with `draw` on a `width` x `height` in-memory terminal
/// and return the resulting buffer, for render tests of the TUI panels.
#[cfg(test)]
fn render_buffer(width: u16, height: u16, draw: impl FnOnce(&mut Frame)) -> ratatui::buffer::Buffer {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    term.draw(draw).unwrap();
    term.backend().buffer().clone()
}

/// Test support: the buffer's rows as strings (one cell per char).
#[cfg(test)]
fn buffer_rows(buf: &ratatui::buffer::Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf.get(x, y).symbol()).collect())
        .collect()
}

/// Test support: foreground color of the first cell of `text` in `buf`.
#[cfg(test)]
fn fg_of(buf: &ratatui::buffer::Buffer, text: &str) -> Option<Color> {
    buffer_rows(buf).iter().enumerate().find_map(|(y, row)| {
        let byte = row.find(text)?;
        let x = row[..byte].chars().count() as u16;
        Some(buf.get(x, y as u16).fg)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- overlay geometry ---

    #[test]
    fn test_centered_rect() {
        let area = Rect::new(0, 0, 100, 40);
        assert_eq!(centered_rect(80, 50, area), Rect::new(10, 10, 80, 20));
        // offset areas stay inside their parent
        let inner = Rect::new(5, 3, 20, 10);
        let r = centered_rect(50, 50, inner);
        assert_eq!(r, Rect::new(10, 5, 10, 5));
        // percentages are capped at 100 and tiny areas never underflow
        assert_eq!(centered_rect(200, 200, inner), inner);
        assert_eq!(centered_rect(70, 60, Rect::new(0, 0, 1, 1)).width, 0);
    }

    // --- open/close helpers keep state on failure ---

    #[test]
    fn test_close_info_failure_leaves_state_untouched() {
        // no control socket: ssh -O exit fails without touching the network
        let mut ti = info("definitely_nonexistent_tunnel_close_info");
        ti.active = true;
        ti.next_check = Some(Instant::now());
        assert!(close_info(&mut ti).is_err());
        assert!(ti.active);
        assert!(ti.next_check.is_some());
    }

    #[test]
    fn test_open_info_failure_leaves_state_untouched() {
        let mut ti = info("definitely_nonexistent_tunnel_host_open_info");
        assert!(open_info(&mut ti).is_err());
        assert!(!ti.active);
        assert!(ti.health.is_none());
        assert!(ti.next_check.is_none());
    }

    fn editing_tunnel() -> EditState {
        let t = Tunnel {
            name: "x".to_string(),
            local_port: Some(8080),
            remote_forward: Some("remote".to_string()),
            remote_port: Some(80),
            user: Some("alice".to_string()),
            identities_only: true,
            ..Default::default()
        };
        EditState {
            field: 0,
            input: field_value(&t, 0),
            working: t,
            error: None,
        }
    }

    #[test]
    fn test_field_value_round_trips_empty_as_none() {
        let mut t = Tunnel::default();
        for i in 0..FIELD_LABELS.len() {
            if i == 7 {
                // boolean field renders as yes/no instead of empty
                assert_eq!(field_value(&t, i), "no");
            } else {
                assert_eq!(field_value(&t, i), "");
            }
            apply_field(&mut t, i, "").unwrap();
        }
        assert_eq!(t, Tunnel::default());
    }

    #[test]
    fn test_apply_field_validates_ports() {
        let mut t = Tunnel::default();
        assert!(apply_field(&mut t, 0, "abc").is_err());
        assert!(apply_field(&mut t, 0, "70000").is_err());
        apply_field(&mut t, 0, "8080").unwrap();
        assert_eq!(t.local_port, Some(8080));
        assert!(apply_field(&mut t, 2, "x").is_err());
        assert!(apply_field(&mut t, 5, "22").is_ok());
        assert_eq!(t.port, Some(22));
    }

    #[test]
    fn test_apply_field_identities_only() {
        let mut t = Tunnel::default();
        apply_field(&mut t, 7, "YES").unwrap();
        assert!(t.identities_only);
        apply_field(&mut t, 7, "no").unwrap();
        assert!(!t.identities_only);
        assert!(apply_field(&mut t, 7, "maybe").is_err());
    }

    #[test]
    fn test_apply_field_server_alive_options() {
        let mut t = Tunnel::default();
        assert!(apply_field(&mut t, 8, "abc").is_err());
        apply_field(&mut t, 8, "60").unwrap();
        assert_eq!(t.server_alive_interval, Some(60));
        apply_field(&mut t, 9, "3").unwrap();
        assert_eq!(t.server_alive_count_max, Some(3));
        // empty input clears back to "not configured"
        apply_field(&mut t, 8, "").unwrap();
        apply_field(&mut t, 9, "").unwrap();
        assert_eq!(t, Tunnel::default());
    }

    #[test]
    fn test_move_field_applies_input_and_prefills_next() {
        let mut es = editing_tunnel();
        es.input = "9090".to_string();
        move_field(&mut es, 1);
        assert_eq!(es.field, 1);
        assert_eq!(es.working.local_port, Some(9090));
        assert_eq!(es.input, "remote");
    }

    #[test]
    fn test_move_field_stays_on_invalid_input() {
        let mut es = editing_tunnel();
        es.input = "not-a-port".to_string();
        move_field(&mut es, 1);
        assert_eq!(es.field, 0);
        assert!(es.error.is_some());
        assert_eq!(es.working.local_port, Some(8080));
    }

    #[test]
    fn test_move_field_clamps_at_bounds() {
        let mut es = editing_tunnel();
        move_field(&mut es, -1);
        assert_eq!(es.field, 0);
        es.field = FIELD_LABELS.len() - 1;
        es.input = "3".to_string();
        move_field(&mut es, 1);
        assert_eq!(es.field, FIELD_LABELS.len() - 1);
    }

    fn info(name: &str) -> TunnelInfo {
        TunnelInfo {
            tunnel: Tunnel {
                name: name.to_string(),
                ..Default::default()
            },
            active: false,
            health: None,
            next_check: None,
        }
    }

    fn sample() -> Vec<TunnelInfo> {
        vec![info("alpha"), info("bravo"), info("charlie")]
    }

    // --- fuzzy filtering ---

    #[test]
    fn test_filtered_indices_empty_query_keeps_order() {
        let matcher = SkimMatcherV2::default();
        assert_eq!(filtered_indices(&sample(), "", &matcher), vec![0, 1, 2]);
    }

    #[test]
    fn test_filtered_indices_matches_and_excludes() {
        let matcher = SkimMatcherV2::default();
        assert_eq!(filtered_indices(&sample(), "ch", &matcher), vec![2]);
        assert!(filtered_indices(&sample(), "zzz", &matcher).is_empty());
    }

    #[test]
    fn test_filtered_indices_fuzzy_subsequence() {
        let matcher = SkimMatcherV2::default();
        // "ao" is a non-contiguous subsequence of "bravo" (b-r-a-v-o),
        // but "alpha" has no 'o' and "charlie" has neither 'a' then 'o'
        assert_eq!(filtered_indices(&sample(), "ao", &matcher), vec![1]);
    }

    // --- filtered navigation ---

    #[test]
    fn test_move_selection_clamps_at_ends() {
        let filtered = vec![0, 1, 2];
        assert_eq!(move_selection(&filtered, 0, -1), 0);
        assert_eq!(move_selection(&filtered, 2, 1), 2);
        assert_eq!(move_selection(&filtered, 1, -100), 0);
        assert_eq!(move_selection(&filtered, 1, 100), 2);
    }

    #[test]
    fn test_move_selection_skips_hidden_entries() {
        // only indices 0 and 5 are visible
        let filtered = vec![0, 5];
        assert_eq!(move_selection(&filtered, 0, 1), 5);
        assert_eq!(move_selection(&filtered, 5, -1), 0);
    }

    #[test]
    fn test_move_selection_page_jump_within_filter() {
        let filtered: Vec<usize> = (0..30).step_by(2).collect(); // evens only
        assert_eq!(move_selection(&filtered, 0, PAGE_JUMP as i32), 20);
        assert_eq!(move_selection(&filtered, 20, -(PAGE_JUMP as i32)), 0);
    }

    #[test]
    fn test_move_selection_empty_filter_returns_zero() {
        assert_eq!(move_selection(&[], 7, 1), 0);
    }

    // --- search mode ---

    fn press(search: &mut Search, filtered: &[usize], selected: usize, code: KeyCode) -> usize {
        search.typing_key(KeyEvent::new(code, KeyModifiers::NONE), filtered, selected)
    }

    #[test]
    fn test_search_typing_navigates_filtered_list() {
        let mut search = Search {
            typing: true,
            query: "a".to_string(),
        };
        let filtered: Vec<usize> = (0..30).step_by(3).collect(); // 0, 3, ..., 27
        let mut sel = press(&mut search, &filtered, 0, KeyCode::Down);
        assert_eq!(sel, 3);
        sel = press(&mut search, &filtered, sel, KeyCode::Up);
        assert_eq!(sel, 0);
        sel = press(&mut search, &filtered, sel, KeyCode::PageDown);
        assert_eq!(sel, 27); // clamped to the last match
        sel = press(&mut search, &filtered, sel, KeyCode::PageUp);
        assert_eq!(sel, 0);
        // navigation leaves the query and typing mode untouched
        assert!(search.typing);
        assert_eq!(search.query, "a");
    }

    #[test]
    fn test_search_typing_edits_query() {
        let mut search = Search {
            typing: true,
            query: String::new(),
        };
        // letters that are commands in normal mode are query text here
        for c in ['o', 'c', 'e', 'q'] {
            press(&mut search, &[], 0, KeyCode::Char(c));
        }
        assert_eq!(search.query, "oceq");
        press(&mut search, &[], 0, KeyCode::Backspace);
        assert_eq!(search.query, "oce");
        assert!(search.typing);
    }

    #[test]
    fn test_search_enter_keeps_filter_esc_drops_it() {
        let mut search = Search {
            typing: true,
            query: "db".to_string(),
        };
        assert_eq!(press(&mut search, &[4, 7], 7, KeyCode::Enter), 7);
        assert!(!search.typing);
        assert_eq!(search.query, "db");
        assert!(search.active(), "applied filter stays on screen");

        search.typing = true;
        press(&mut search, &[4, 7], 7, KeyCode::Esc);
        assert!(!search.typing);
        assert!(search.query.is_empty());
        assert!(!search.active());
    }

    // --- centered scrolling ---

    #[test]
    fn test_center_offset_keeps_selection_centered() {
        // 10-row panel, 30 items: mid-list selections sit mid-window
        assert_eq!(center_offset(15, 30, 10), 10);
        assert_eq!(center_offset(20, 30, 10), 15);
        // selection lands at the exact center for even heights
        let off = center_offset(15, 30, 10);
        assert_eq!(15 - off, 10 / 2);
    }

    #[test]
    fn test_center_offset_pins_to_list_ends() {
        // near the top: window pinned to the list start, selection walks down
        assert_eq!(center_offset(0, 30, 10), 0);
        assert_eq!(center_offset(3, 30, 10), 0);
        assert_eq!(center_offset(5, 30, 10), 0);
        // near the bottom: window pinned to the list end, selection at bottom
        assert_eq!(center_offset(29, 30, 10), 20);
        assert_eq!(center_offset(25, 30, 10), 20);
        // window never scrolls past the list, selection stays visible
        assert!(center_offset(29, 30, 10) + 10 >= 30);
        assert!(center_offset(0, 30, 10) <= 0);
    }

    #[test]
    fn test_center_offset_degenerate_cases() {
        assert_eq!(center_offset(0, 0, 10), 0);
        assert_eq!(center_offset(2, 5, 0), 0);
        // list shorter than the panel: no scrolling at all
        assert_eq!(center_offset(4, 5, 10), 0);
    }

    // --- local port conflicts with open tunnels ---

    fn with_port(name: &str, port: u16, active: bool) -> TunnelInfo {
        let mut ti = info(name);
        ti.tunnel.local_port = Some(port);
        ti.active = active;
        ti
    }

    #[test]
    fn test_port_conflict_blocks_closed_tunnels_on_held_ports() {
        let tunnels = vec![
            with_port("db", 5432, false),
            with_port("db-staging", 5432, true),
            with_port("web", 8080, false),
            info("no-forward"),
        ];
        let other = port_conflict(&tunnels, "db").expect("db is blocked");
        assert_eq!(other.tunnel.name, "db-staging");
        let msg = port_conflict_msg(&tunnels, "db").unwrap();
        assert!(msg.contains("5432") && msg.contains("'db-staging'"), "{}", msg);
        // open tunnels, free ports, tunnels without a port, unknown names
        assert!(port_conflict(&tunnels, "db-staging").is_none());
        assert!(port_conflict_msg(&tunnels, "web").is_none());
        assert!(port_conflict(&tunnels, "no-forward").is_none());
        assert!(port_conflict(&tunnels, "ghost").is_none());
    }

    #[test]
    fn test_port_conflict_clears_when_holder_closes() {
        let mut tunnels = vec![with_port("a", 9000, false), with_port("b", 9000, true)];
        assert!(port_conflict(&tunnels, "a").is_some());
        tunnels[1].active = false;
        assert!(port_conflict(&tunnels, "a").is_none());
        assert!(port_conflict(&tunnels, "b").is_none());
    }

    #[test]
    fn test_port_conflict_ignores_remote_forwards() {
        // RemoteForward 5432 binds on the remote host: no local clash
        let mut remote = with_port("remote-db", 5432, true);
        remote.tunnel.is_remote_forward = true;
        let tunnels = vec![with_port("db", 5432, false), remote];
        assert!(port_conflict(&tunnels, "db").is_none());

        let mut remote = with_port("remote-db", 5432, false);
        remote.tunnel.is_remote_forward = true;
        let tunnels = vec![with_port("db", 5432, true), remote];
        assert!(port_conflict(&tunnels, "remote-db").is_none());
    }

    // --- health summary ---

    #[test]
    fn test_health_status_transitions() {
        let mut ti = info("alpha");
        assert_eq!(health_status(&ti).0, "CLOSED");

        ti.active = true;
        assert_eq!(health_status(&ti).0, "VERIFYING");

        ti.health = Some(Health {
            open: true,
            forward_ok: true,
            checked_at: SystemTime::now(),
            detail: "forward port 8080 accepting connections".to_string(),
        });
        assert_eq!(health_status(&ti).0, "HEALTHY");

        ti.health.as_mut().unwrap().forward_ok = false;
        assert_eq!(health_status(&ti).0, "DEGRADED");

        ti.health.as_mut().unwrap().open = false;
        assert_eq!(health_status(&ti).0, "DOWN");
    }

    #[test]
    fn test_next_check_deadline_follows_interval() {
        let now = Instant::now();
        let mut t = Tunnel::default();
        // no keepalive configured: no scheduled checks
        assert_eq!(next_check_deadline(&t, now), None);
        // otherwise check cadence mirrors ServerAliveInterval
        t.server_alive_interval = Some(30);
        assert_eq!(
            next_check_deadline(&t, now),
            Some(now + Duration::from_secs(30))
        );
    }

    #[test]
    fn test_format_elapsed() {
        assert_eq!(format_elapsed(Duration::from_secs(45)), "00:00:45");
        assert_eq!(format_elapsed(Duration::from_secs(3_723)), "01:02:03");
        assert_eq!(format_elapsed(Duration::from_secs(90_061)), "1d 01:01:01");
    }
}
