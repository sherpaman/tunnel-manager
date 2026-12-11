//! "b" (bundle) popup: lists the pre-sets with their codes; typing a code
//! opens (or, after tab, closes) every tunnel of that pre-set.

use super::{TunnelInfo, center_offset, centered_rect, close_info, open_info, port_conflict};
use crate::settings::{CodeMatch, Preset, Settings};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BundleMode {
    Open,
    Close,
}

#[derive(Debug, PartialEq)]
pub enum BundleOutcome {
    Stay,
    Cancel,
    /// Run the preset at this index in the given mode.
    Run(usize, BundleMode),
}

pub struct BundlePopup {
    typed: String,
    selected: usize,
    mode: BundleMode,
    error: Option<String>,
}

/// True when some tunnel of `preset` cannot be opened because an open
/// tunnel holds its local port.
pub fn has_conflict(tunnels: &[TunnelInfo], preset: &Preset) -> bool {
    preset
        .tunnels
        .iter()
        .any(|n| port_conflict(tunnels, n).is_some())
}

/// Style of a preset member: green when open, yellow when blocked by a port
/// conflict, red when missing from ~/.ssh/config, gray otherwise.
pub fn member_style(tunnels: &[TunnelInfo], name: &str) -> Style {
    match tunnels.iter().find(|t| t.tunnel.name == name) {
        None => Style::default().fg(Color::Red),
        Some(t) if t.active => Style::default().fg(Color::Green),
        Some(_) if port_conflict(tunnels, name).is_some() => Style::default().fg(Color::Yellow),
        Some(_) => Style::default().fg(Color::Gray),
    }
}

/// One preset as a list row: "> [code] name   member, member, ...". The
/// code and name are colored for `mode`: when opening, yellow if a member
/// conflicts and green if all are open already; when closing, green if some
/// member is open and dimmed if there is nothing to close.
pub fn preset_line<'a>(
    preset: &'a Preset,
    tunnels: &[TunnelInfo],
    selected: bool,
    name_width: usize,
    mode: BundleMode,
) -> Line<'a> {
    let is_open = |n: &String| tunnels.iter().any(|t| t.active && &t.tunnel.name == n);
    let all_open = !preset.tunnels.is_empty() && preset.tunnels.iter().all(is_open);
    let any_open = preset.tunnels.iter().any(is_open);
    let mut head = match mode {
        BundleMode::Open if has_conflict(tunnels, preset) => Style::default().fg(Color::Yellow),
        BundleMode::Open if all_open => Style::default().fg(Color::Green),
        BundleMode::Close if any_open => Style::default().fg(Color::Green),
        BundleMode::Close => Style::default().fg(Color::DarkGray),
        BundleMode::Open => Style::default(),
    };
    if selected {
        head = head.add_modifier(Modifier::BOLD);
    }
    let mut spans = vec![
        Span::styled(if selected { "> " } else { "  " }, head),
        Span::styled(format!("[{}] ", preset.code), head),
        Span::styled(format!("{:<w$}  ", preset.name, w = name_width), head),
    ];
    if preset.tunnels.is_empty() {
        spans.push(Span::styled("(no tunnels)", Style::default().fg(Color::DarkGray)));
    }
    for (i, name) in preset.tunnels.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(", "));
        }
        spans.push(Span::styled(name.as_str(), member_style(tunnels, name)));
    }
    Line::from(spans)
}

/// Collapse a (possibly multi-line) ssh error into one status-panel line.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Open or close every tunnel of `preset`, updating `tunnels` in place.
/// When opening, tunnels already open are left alone and tunnels whose local
/// port is held by another open tunnel are skipped. Returns a summary for
/// the status panel.
pub fn run_preset(tunnels: &mut [TunnelInfo], preset: &Preset, mode: BundleMode) -> String {
    let mut done = 0;
    let mut unchanged = 0;
    let mut missing: Vec<&str> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for name in &preset.tunnels {
        let Some(i) = tunnels.iter().position(|t| &t.tunnel.name == name) else {
            missing.push(name);
            continue;
        };
        let result = match mode {
            BundleMode::Open => {
                if tunnels[i].active {
                    unchanged += 1;
                    continue;
                }
                // Re-checked per tunnel: one opened earlier in this loop may
                // now hold the port.
                if let Some(other) = port_conflict(tunnels, name) {
                    conflicts.push(format!(
                        "{} (port {} held by '{}')",
                        name,
                        other.tunnel.local_port.unwrap_or_default(),
                        other.tunnel.name
                    ));
                    continue;
                }
                open_info(&mut tunnels[i])
            }
            BundleMode::Close => {
                if !tunnels[i].active {
                    unchanged += 1;
                    continue;
                }
                close_info(&mut tunnels[i])
            }
        };
        match result {
            Ok(()) => done += 1,
            Err(e) => failed.push(format!("{}: {}", name, one_line(&e))),
        }
    }
    let (verb, already) = match mode {
        BundleMode::Open => ("opened", "already open"),
        BundleMode::Close => ("closed", "already closed"),
    };
    let mut parts = vec![format!(
        "Pre-set [{}] {}: {} {}",
        preset.code, preset.name, verb, done
    )];
    if unchanged > 0 {
        parts.push(format!("{} {}", unchanged, already));
    }
    if !conflicts.is_empty() {
        parts.push(format!("skipped, port in use: {}", conflicts.join(", ")));
    }
    if !missing.is_empty() {
        parts.push(format!("not in ~/.ssh/config: {}", missing.join(", ")));
    }
    if !failed.is_empty() {
        parts.push(format!("failed: {}", failed.join("; ")));
    }
    parts.join(" · ")
}

impl BundlePopup {
    pub fn new() -> Self {
        BundlePopup {
            typed: String::new(),
            selected: 0,
            mode: BundleMode::Open,
            error: None,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, settings: &Settings) -> BundleOutcome {
        let count = settings.presets.len();
        match key.code {
            KeyCode::Esc => return BundleOutcome::Cancel,
            KeyCode::Tab | KeyCode::BackTab => {
                self.mode = match self.mode {
                    BundleMode::Open => BundleMode::Close,
                    BundleMode::Close => BundleMode::Open,
                };
            }
            // The action bar reads "Open  Close": left/right pick a side.
            KeyCode::Left => self.mode = BundleMode::Open,
            KeyCode::Right => self.mode = BundleMode::Close,
            KeyCode::Up => {
                self.typed.clear();
                self.error = None;
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Down => {
                self.typed.clear();
                self.error = None;
                self.selected = (self.selected + 1).min(count.saturating_sub(1));
            }
            KeyCode::Backspace => {
                self.typed.pop();
                self.error = None;
            }
            KeyCode::Enter => {
                if self.typed.is_empty() {
                    if self.selected < count {
                        return BundleOutcome::Run(self.selected, self.mode);
                    }
                } else {
                    match settings.match_code(&self.typed) {
                        CodeMatch::Exact(i) | CodeMatch::Ambiguous(i) => {
                            return BundleOutcome::Run(i, self.mode);
                        }
                        _ => {
                            self.error = Some(format!("No pre-set has code '{}'", self.typed));
                        }
                    }
                }
            }
            KeyCode::Char(c) if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                let typed = format!("{}{}", self.typed, c);
                match settings.match_code(&typed) {
                    CodeMatch::Exact(i) => {
                        self.typed = typed;
                        self.selected = i;
                        return BundleOutcome::Run(i, self.mode);
                    }
                    CodeMatch::Ambiguous(i) | CodeMatch::Partial(i) => {
                        self.typed = typed;
                        self.selected = i;
                        self.error = None;
                    }
                    CodeMatch::None => {
                        self.error = Some(format!("No pre-set code starts with '{}'", typed));
                    }
                }
            }
            _ => {}
        }
        BundleOutcome::Stay
    }

    pub fn render(&self, f: &mut Frame, settings: &Settings, tunnels: &[TunnelInfo]) {
        // Details for the selected preset: what closing will do, or why
        // some tunnels will be skipped when opening.
        let mut details: Vec<Line> = Vec::new();
        if self.mode == BundleMode::Close
            && let Some(p) = settings.presets.get(self.selected)
        {
            let open: Vec<&str> = p
                .tunnels
                .iter()
                .filter(|n| tunnels.iter().any(|t| t.active && &t.tunnel.name == *n))
                .map(String::as_str)
                .collect();
            details.push(if open.is_empty() {
                Line::styled(
                    "No tunnel of this pre-set is open",
                    Style::default().fg(Color::DarkGray),
                )
            } else {
                Line::from(format!("Will close: {}", open.join(", ")))
            });
        }
        if self.mode == BundleMode::Open
            && let Some(p) = settings.presets.get(self.selected)
        {
            for name in &p.tunnels {
                if let Some(other) = port_conflict(tunnels, name) {
                    details.push(Line::styled(
                        format!(
                            "{}: local port {} in use by open tunnel '{}' (will be skipped)",
                            name,
                            other.tunnel.local_port.unwrap_or_default(),
                            other.tunnel.name
                        ),
                        Style::default().fg(Color::Yellow),
                    ));
                } else if !tunnels.iter().any(|t| &t.tunnel.name == name) {
                    details.push(Line::styled(
                        format!("{}: not found in ~/.ssh/config (will be skipped)", name),
                        Style::default().fg(Color::Red),
                    ));
                }
            }
        }
        details.truncate(4);

        // Sized to its content (action bar + list + details + input + hints
        // + borders), within 70% x 60% of the screen.
        let max = centered_rect(70, 60, f.size());
        let wanted = (settings.presets.len() + details.len() + 7) as u16;
        let height = wanted.min(max.height);
        let area = Rect {
            y: max.y + (max.height - height) / 2,
            height,
            ..max
        };
        f.render_widget(Clear, area);
        let (title, border) = match self.mode {
            BundleMode::Open => (" Open pre-set ", Color::Cyan),
            BundleMode::Close => (" Close pre-set ", Color::Magenta),
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .title(title)
            .border_style(Style::default().fg(border));
        let inner = block.inner(area);
        f.render_widget(block, area);

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(details.len() as u16),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(inner);

        // Action bar: both actions visible, the active one highlighted.
        let action = |label: &'static str, m: BundleMode| {
            if m == self.mode {
                Span::styled(
                    label,
                    Style::default()
                        .fg(Color::Black)
                        .bg(border)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled(label, Style::default().fg(Color::DarkGray))
            }
        };
        let bar = Line::from(vec![
            Span::raw("Action: "),
            action(" Open all ", BundleMode::Open),
            Span::raw("  "),
            action(" Close all ", BundleMode::Close),
            Span::styled("   tab/←→: switch", Style::default().fg(Color::DarkGray)),
        ]);
        f.render_widget(Paragraph::new(bar), rows[0]);

        let name_width = settings
            .presets
            .iter()
            .map(|p| p.name.chars().count())
            .max()
            .unwrap_or(0)
            .min(24);
        let height = rows[1].height as usize;
        let total = settings.presets.len();
        let offset = center_offset(self.selected, total, height);
        let lines: Vec<Line> = settings
            .presets
            .iter()
            .enumerate()
            .skip(offset)
            .take(height)
            .map(|(i, p)| preset_line(p, tunnels, i == self.selected, name_width, self.mode))
            .collect();
        f.render_widget(Paragraph::new(lines), rows[1]);
        f.render_widget(Paragraph::new(details), rows[2]);

        let input = match (&self.error, settings.match_code(&self.typed)) {
            (Some(e), _) => Line::styled(
                format!("Code: {}_   {}", self.typed, e),
                Style::default().fg(Color::Red),
            ),
            (None, CodeMatch::Ambiguous(i)) => Line::from(format!(
                "Code: {}_   enter: run [{}] {}, or keep typing",
                self.typed, settings.presets[i].code, settings.presets[i].name
            )),
            _ => Line::from(format!("Code: {}_", self.typed)),
        };
        f.render_widget(Paragraph::new(input), rows[3]);
        let verb = match self.mode {
            BundleMode::Open => "open",
            BundleMode::Close => "close",
        };
        let hints = format!(
            "type code: {} its tunnels   ↑↓ enter: {} selected   esc: cancel",
            verb, verb
        );
        f.render_widget(
            Paragraph::new(hints).style(Style::default().fg(Color::DarkGray)),
            rows[4],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Tunnel;

    fn ti(name: &str, port: Option<u16>, active: bool) -> TunnelInfo {
        TunnelInfo {
            tunnel: Tunnel {
                name: name.to_string(),
                local_port: port,
                ..Default::default()
            },
            active,
            health: None,
            next_check: None,
        }
    }

    fn preset(code: &str, tunnels: &[&str]) -> Preset {
        Preset {
            code: code.to_string(),
            name: format!("P{}", code),
            tunnels: tunnels.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn settings(codes: &[&str]) -> Settings {
        Settings {
            presets: codes.iter().map(|c| preset(c, &[])).collect(),
        }
    }

    fn press(popup: &mut BundlePopup, s: &Settings, code: KeyCode) -> BundleOutcome {
        popup.handle_key(KeyEvent::new(code, KeyModifiers::NONE), s)
    }

    #[test]
    fn test_port_conflict_only_against_other_open_tunnels() {
        let tunnels = vec![
            ti("db", Some(5432), false),
            ti("db-staging", Some(5432), true),
            ti("web", Some(8080), false),
            ti("remote", None, false),
        ];
        assert_eq!(
            port_conflict(&tunnels, "db").map(|t| t.tunnel.name.as_str()),
            Some("db-staging")
        );
        // open tunnels and free ports are fine
        assert!(port_conflict(&tunnels, "db-staging").is_none());
        assert!(port_conflict(&tunnels, "web").is_none());
        assert!(port_conflict(&tunnels, "remote").is_none());
        assert!(port_conflict(&tunnels, "unknown").is_none());

        assert!(has_conflict(&tunnels, &preset("1", &["web", "db"])));
        assert!(!has_conflict(&tunnels, &preset("2", &["web", "db-staging"])));
    }

    #[test]
    fn test_unique_code_runs_immediately() {
        let s = settings(&["1", "2"]);
        let mut p = BundlePopup::new();
        assert_eq!(press(&mut p, &s, KeyCode::Char('2')), BundleOutcome::Run(1, BundleMode::Open));
    }

    #[test]
    fn test_ambiguous_code_waits_for_enter_or_more_digits() {
        let s = settings(&["1", "10", "2"]);
        let mut p = BundlePopup::new();
        assert_eq!(press(&mut p, &s, KeyCode::Char('1')), BundleOutcome::Stay);
        assert_eq!(press(&mut p, &s, KeyCode::Enter), BundleOutcome::Run(0, BundleMode::Open));

        let mut p = BundlePopup::new();
        press(&mut p, &s, KeyCode::Char('1'));
        assert_eq!(press(&mut p, &s, KeyCode::Char('0')), BundleOutcome::Run(1, BundleMode::Open));
    }

    #[test]
    fn test_unknown_code_is_rejected() {
        let s = settings(&["1"]);
        let mut p = BundlePopup::new();
        assert_eq!(press(&mut p, &s, KeyCode::Char('9')), BundleOutcome::Stay);
        assert!(p.typed.is_empty());
        assert!(p.error.is_some());
        // the bad key does not block a valid one afterwards
        assert_eq!(press(&mut p, &s, KeyCode::Char('1')), BundleOutcome::Run(0, BundleMode::Open));
    }

    #[test]
    fn test_tab_switches_to_close_and_arrows_select() {
        let s = settings(&["1", "2", "3"]);
        let mut p = BundlePopup::new();
        press(&mut p, &s, KeyCode::Tab);
        press(&mut p, &s, KeyCode::Down);
        press(&mut p, &s, KeyCode::Down);
        press(&mut p, &s, KeyCode::Down);
        assert_eq!(press(&mut p, &s, KeyCode::Enter), BundleOutcome::Run(2, BundleMode::Close));
        assert_eq!(press(&mut p, &s, KeyCode::Esc), BundleOutcome::Cancel);
    }

    #[test]
    fn test_left_right_pick_action_then_code_runs_it() {
        let s = settings(&["1", "2"]);
        let mut p = BundlePopup::new();
        press(&mut p, &s, KeyCode::Right);
        press(&mut p, &s, KeyCode::Right); // stays on close
        assert_eq!(press(&mut p, &s, KeyCode::Char('2')), BundleOutcome::Run(1, BundleMode::Close));
        let mut p = BundlePopup::new();
        press(&mut p, &s, KeyCode::Right);
        press(&mut p, &s, KeyCode::Left);
        assert_eq!(press(&mut p, &s, KeyCode::Char('1')), BundleOutcome::Run(0, BundleMode::Open));
    }

    #[test]
    fn test_run_preset_skips_open_conflicting_and_missing() {
        // No ssh is spawned: every member is either open, blocked or unknown.
        let mut tunnels = vec![
            ti("web", Some(8080), true),
            ti("db", Some(5432), false),
            ti("db-staging", Some(5432), true),
        ];
        let p = preset("1", &["web", "db", "ghost"]);
        let msg = run_preset(&mut tunnels, &p, BundleMode::Open);
        assert!(msg.contains("opened 0"), "{}", msg);
        assert!(msg.contains("1 already open"), "{}", msg);
        assert!(msg.contains("db (port 5432 held by 'db-staging')"), "{}", msg);
        assert!(msg.contains("not in ~/.ssh/config: ghost"), "{}", msg);
        assert!(!tunnels[1].active);
    }

    #[test]
    fn test_run_preset_close_leaves_closed_tunnels_alone() {
        let mut tunnels = vec![ti("web", Some(8080), false)];
        let msg = run_preset(&mut tunnels, &preset("1", &["web"]), BundleMode::Close);
        assert!(msg.contains("closed 0"), "{}", msg);
        assert!(msg.contains("1 already closed"), "{}", msg);
    }

    #[test]
    fn test_one_line_collapses_whitespace() {
        assert_eq!(one_line("SSH failed [x]:\n  boom\n"), "SSH failed [x]: boom");
    }

    #[test]
    fn test_partial_code_needs_a_full_match_on_enter() {
        let s = Settings {
            presets: vec![preset("db", &[]), preset("web", &[])],
        };
        let mut p = BundlePopup::new();
        assert_eq!(press(&mut p, &s, KeyCode::Char('w')), BundleOutcome::Stay);
        assert_eq!(p.selected, 1, "partial match selects the candidate");
        assert_eq!(press(&mut p, &s, KeyCode::Enter), BundleOutcome::Stay);
        assert!(p.error.as_deref().unwrap().contains("'w'"));
        press(&mut p, &s, KeyCode::Backspace);
        assert!(p.typed.is_empty() && p.error.is_none());
        // with nothing typed, enter runs the highlighted pre-set
        assert_eq!(press(&mut p, &s, KeyCode::Enter), BundleOutcome::Run(1, BundleMode::Open));
    }

    #[test]
    fn test_run_preset_reports_failures() {
        // believed open, but there is no control socket: close fails locally
        let mut tunnels = vec![ti("definitely_nonexistent_tunnel_bundle", Some(1), true)];
        let p = preset("1", &["definitely_nonexistent_tunnel_bundle"]);
        let msg = run_preset(&mut tunnels, &p, BundleMode::Close);
        assert!(msg.contains("closed 0"), "{}", msg);
        assert!(msg.contains("failed: definitely_nonexistent_tunnel_bundle:"), "{}", msg);
        assert!(!msg.contains('\n'), "status line must be one line: {}", msg);
        assert!(tunnels[0].active, "state unchanged on failure");
    }

    #[test]
    fn test_member_style_colors() {
        let tunnels = vec![
            ti("open", Some(1), true),
            ti("blocked", Some(1), false),
            ti("free", Some(2), false),
        ];
        assert_eq!(member_style(&tunnels, "open").fg, Some(Color::Green));
        assert_eq!(member_style(&tunnels, "blocked").fg, Some(Color::Yellow));
        assert_eq!(member_style(&tunnels, "free").fg, Some(Color::Gray));
        assert_eq!(member_style(&tunnels, "ghost").fg, Some(Color::Red));
    }

    #[test]
    fn test_preset_line_highlight_per_mode() {
        let tunnels = vec![
            ti("db", Some(5432), false),
            ti("db-staging", Some(5432), true),
            ti("web", Some(8080), true),
            ti("cache", Some(6379), false),
        ];
        let head = |p: &Preset, mode| preset_line(p, &tunnels, false, 4, mode).spans[1].style.fg;
        let blocked = preset("1", &["db", "web"]);
        let all_open = preset("2", &["web", "db-staging"]);
        let none_open = preset("3", &["cache"]);
        // opening: yellow when a member collides with an open tunnel
        assert_eq!(head(&blocked, BundleMode::Open), Some(Color::Yellow));
        assert_eq!(head(&all_open, BundleMode::Open), Some(Color::Green));
        assert_eq!(head(&none_open, BundleMode::Open), None);
        // closing: green when there is something to close, dimmed otherwise
        assert_eq!(head(&blocked, BundleMode::Close), Some(Color::Green));
        assert_eq!(head(&none_open, BundleMode::Close), Some(Color::DarkGray));
        // selection marker and bold
        let line = preset_line(&blocked, &tunnels, true, 4, BundleMode::Open);
        assert_eq!(line.spans[0].content, "> ");
        assert!(line.spans[1].style.add_modifier.contains(Modifier::BOLD));
        assert!(preset_line(&preset("4", &[]), &tunnels, false, 4, BundleMode::Open)
            .to_string()
            .contains("(no tunnels)"));
    }

    #[test]
    fn test_render_open_mode_shows_conflicts_in_yellow() {
        use crate::tui::{buffer_rows, fg_of, render_buffer};
        let tunnels = vec![ti("db", Some(5432), false), ti("db-staging", Some(5432), true)];
        let s = Settings {
            presets: vec![preset("1", &["db-staging"]), preset("2", &["db", "ghost"])],
        };
        let mut p = BundlePopup::new();
        press(&mut p, &s, KeyCode::Down);
        let buf = render_buffer(100, 30, |f| p.render(f, &s, &tunnels));
        let text = buffer_rows(&buf).join("\n");
        assert!(text.contains("Open pre-set"), "{}", text);
        assert!(text.contains("[1] P1") && text.contains("> [2] P2"), "{}", text);
        assert!(text.contains("db: local port 5432 in use by open tunnel 'db-staging'"), "{}", text);
        assert!(text.contains("ghost: not found in ~/.ssh/config"), "{}", text);
        assert_eq!(fg_of(&buf, "[2] P2"), Some(Color::Yellow));
        assert_eq!(fg_of(&buf, "[1] P1"), Some(Color::Green));
    }

    #[test]
    fn test_render_close_mode_lists_what_will_close() {
        use crate::tui::{buffer_rows, render_buffer};
        let tunnels = vec![ti("db", Some(5432), true), ti("web", Some(80), false)];
        let s = Settings {
            presets: vec![preset("1", &["db", "web"]), preset("2", &["web"])],
        };
        let mut p = BundlePopup::new();
        press(&mut p, &s, KeyCode::Tab);
        let text = buffer_rows(&render_buffer(100, 30, |f| p.render(f, &s, &tunnels))).join("\n");
        assert!(text.contains("Close pre-set") && text.contains("Will close: db"), "{}", text);
        press(&mut p, &s, KeyCode::Down);
        let text = buffer_rows(&render_buffer(100, 30, |f| p.render(f, &s, &tunnels))).join("\n");
        assert!(text.contains("No tunnel of this pre-set is open"), "{}", text);
    }

    #[test]
    fn test_render_survives_small_terminals_and_long_lists() {
        use crate::tui::{buffer_rows, render_buffer};
        let tunnels = vec![ti("db", Some(5432), false)];
        let codes: Vec<String> = (1..=40).map(|i| i.to_string()).collect();
        let s = Settings {
            presets: codes.iter().map(|c| preset(c, &["db"])).collect(),
        };
        let mut p = BundlePopup::new();
        for _ in 0..30 {
            press(&mut p, &s, KeyCode::Down);
        }
        // the selection stays visible while scrolling a long list
        let text = buffer_rows(&render_buffer(100, 30, |f| p.render(f, &s, &tunnels))).join("\n");
        assert!(text.contains("> [31] P31"), "{}", text);
        for (w, h) in [(1, 1), (10, 4), (20, 8)] {
            render_buffer(w, h, |f| p.render(f, &s, &tunnels));
        }
    }
}
