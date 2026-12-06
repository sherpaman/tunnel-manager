use crate::config::Tunnel;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph};
use std::io;

/// Number of rows the list jumps when PageUp/PageDown is pressed.
const PAGE_JUMP: usize = 10;

/// Editable form fields, in display order. Indices map to getters/setters below.
const FIELD_LABELS: [&str; 8] = [
    "Local Port",
    "Remote Host",
    "Remote Port",
    "User",
    "Hostname",
    "SSH Port",
    "IdentFile",
    "Ident. Only",
];

pub struct TunnelInfo {
    pub tunnel: Tunnel,
    pub active: bool,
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
        _ => if t.identities_only { "yes" } else { "no" }.to_string(),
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
        _ => {
            if s.eq_ignore_ascii_case("yes") {
                t.identities_only = true;
            } else if s.is_empty() || s.eq_ignore_ascii_case("no") {
                t.identities_only = false;
            } else {
                return Err("Ident. Only must be 'yes' or 'no'".to_string());
            }
        }
    }
    Ok(())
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
    // flags we already know without re-probing every socket.
    match Tunnel::parse_ssh_config() {
        Ok(fresh) => {
            let active_by_name: Vec<(String, bool)> = tunnels
                .iter()
                .map(|ti| (ti.tunnel.name.clone(), ti.active))
                .collect();
            *tunnels = fresh
                .into_iter()
                .map(|t| TunnelInfo {
                    active: active_by_name
                        .iter()
                        .find(|(n, _)| *n == t.name)
                        .map(|(_, a)| *a)
                        .unwrap_or(false),
                    tunnel: t,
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
    let mut scroll_offset = 0;
    let mut edit: Option<EditState> = None;
    while !quit {
        terminal.draw(|f| {
            let size = f.size();
            // Add a top row for key bindings
            let main_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(0)])
                .split(size);
            let keybinds = Paragraph::new(if edit.is_some() {
                "tab/↑↓: field   enter: next/save   esc: cancel"
            } else {
                "↑/↓: move   PgUp/PgDn: jump   e: edit   o: open   c: close   q: quit"
            })
            .block(Block::default());
            f.render_widget(keybinds, main_chunks[0]);

            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(30), Constraint::Percentage(70)])
                .split(main_chunks[1]);
            // Left: tunnel list (scrollable)
            let tunnel_items: Vec<ListItem> = tunnels
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let style = if t.active {
                        Style::default().fg(Color::Green)
                    } else {
                        Style::default().fg(Color::Gray)
                    };
                    let marker = if t.active { "●" } else { "○" };
                    let mut text = format!("{} {}", marker, t.tunnel.name);
                    if i == selected {
                        text = format!("> {}", text);
                    }
                    ListItem::new(text).style(style)
                })
                .collect();
            // Calculate visible window for scrolling
            let list_height = chunks[0].height.saturating_sub(2) as usize; // minus borders
            let total = tunnel_items.len();
            if selected < scroll_offset {
                scroll_offset = selected;
            } else if selected >= scroll_offset + list_height {
                scroll_offset = selected + 1 - list_height;
            }
            let end = (scroll_offset + list_height).min(total);
            let visible_items = tunnel_items[scroll_offset..end].to_vec();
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
            } else if let Some(t) = tunnels.get(selected) {
                let details = format!(
                    "Status     : {}\n{}",
                    if t.active { "ACTIVE" } else { "INACTIVE" },
                    t.tunnel.display_info(),
                );
                let details_widget = Paragraph::new(details)
                    .block(Block::default().borders(Borders::ALL).title("Details"));
                f.render_widget(details_widget, right_chunks[0]);
            }
            // Bottom right: status/placeholder (doubles as edit help/errors)
            let bottom_text = if let Some(es) = &edit {
                match &es.error {
                    Some(e) => format!("Error: {}", e),
                    None => "enter: apply field and move on   esc: cancel edit".to_string(),
                }
            } else if status_msg.is_empty() {
                "[Future features here]".to_string()
            } else {
                status_msg.clone()
            };
            let placeholder = Paragraph::new(bottom_text)
                .block(Block::default().borders(Borders::ALL).title("Placeholder"));
            f.render_widget(placeholder, right_chunks[1]);
        })?;
        if event::poll(std::time::Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                let mut clear_edit = false;
                if let Some(es) = edit.as_mut() {
                    // Edit mode: text input + field navigation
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
                } else {
                    // Normal mode
                    match key.code {
                        KeyCode::Char('q') => quit = true,
                        KeyCode::Down => {
                            if selected + 1 < tunnels.len() {
                                selected += 1;
                            }
                        }
                        KeyCode::Up => {
                            if selected > 0 {
                                selected -= 1;
                            }
                        }
                        KeyCode::PageDown => {
                            if !tunnels.is_empty() {
                                selected = (selected + PAGE_JUMP).min(tunnels.len() - 1);
                            }
                        }
                        KeyCode::PageUp => {
                            selected = selected.saturating_sub(PAGE_JUMP);
                        }
                        KeyCode::Char('e') => {
                            if tunnels.is_empty() {
                                status_msg = "No tunnels to edit".to_string();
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
                            let name = tunnels[selected].tunnel.name.clone();
                            let was_active = tunnels[selected].active;
                            if was_active {
                                status_msg = format!("Tunnel '{}' already active", name);
                            } else {
                                match tunnels[selected].tunnel.open_tunnel() {
                                    Ok(_) => {
                                        tunnels[selected].active = true;
                                        status_msg = format!("Opened tunnel '{}'", name);
                                    }
                                    Err(e) => {
                                        status_msg = format!("Failed to open '{}': {}", name, e)
                                    }
                                }
                            }
                        }
                        KeyCode::Char('c') => {
                            let name = tunnels[selected].tunnel.name.clone();
                            let was_active = tunnels[selected].active;
                            if !was_active {
                                status_msg = format!("Tunnel '{}' not active", name);
                            } else {
                                match tunnels[selected].tunnel.close_tunnel() {
                                    Ok(_) => {
                                        tunnels[selected].active = false;
                                        status_msg = format!("Closed tunnel '{}'", name);
                                    }
                                    Err(e) => {
                                        status_msg = format!("Failed to close '{}': {}", name, e)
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

#[cfg(test)]
mod tests {
    use super::*;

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
        for i in 0..FIELD_LABELS.len() - 1 {
            assert_eq!(field_value(&t, i), "");
            apply_field(&mut t, i, "").unwrap();
        }
        // boolean field renders as yes/no instead of empty
        assert_eq!(field_value(&t, 7), "no");
        apply_field(&mut t, 7, "").unwrap();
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
        es.input = "yes".to_string();
        move_field(&mut es, 1);
        assert_eq!(es.field, FIELD_LABELS.len() - 1);
    }
}
