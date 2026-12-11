//! F1 overlay: settings categories in a left column, the selected
//! category's editor on the right. The only category today is the pre-set
//! lists, which can be created, modified and deleted here. Changes are
//! saved to ~/.config/tunnel-manager/config.json as soon as they are made.

use super::bundle::{BundleMode, member_style, preset_line};
use super::{TunnelInfo, center_offset, centered_rect, port_conflict};
use crate::config::Tunnel;
use crate::settings::{Preset, Settings, port_collision};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::path::PathBuf;

const CATEGORIES: [&str; 1] = ["Pre-set lists"];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Focus {
    Categories,
    Content,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Field {
    Code,
    Name,
    Tunnels,
}

#[derive(Debug, PartialEq)]
pub enum PanelOutcome {
    Stay,
    Close,
}

/// Tunnel chooser shown while adding a tunnel to the edited preset.
#[derive(Default)]
struct Picker {
    query: String,
    /// Position in the filtered candidate list.
    selected: usize,
}

struct PresetEditor {
    /// Index of the preset being edited, None for a new one.
    index: Option<usize>,
    draft: Preset,
    field: Field,
    tunnel_sel: usize,
    picker: Option<Picker>,
    error: Option<String>,
}

pub struct SettingsPanel {
    path: PathBuf,
    category: usize,
    focus: Focus,
    preset_sel: usize,
    editor: Option<PresetEditor>,
    confirm_delete: bool,
    /// Feedback line: Ok is informational, Err is shown in red.
    message: Option<Result<String, String>>,
    matcher: SkimMatcherV2,
}

fn is_typing(key: &KeyEvent) -> bool {
    matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
}

fn lookup<'a>(tunnels: &'a [TunnelInfo], name: &str) -> Option<&'a Tunnel> {
    tunnels.iter().find(|t| t.tunnel.name == name).map(|t| &t.tunnel)
}

/// "member 'b' and 'a' share local port N", for the first pair of members of
/// `preset` bound to the same local port. Ports can change in ~/.ssh/config
/// after a tunnel was added, so this is re-checked on save.
fn internal_collision(preset: &Preset, tunnels: &[TunnelInfo]) -> Option<String> {
    let mut seen: Vec<&Tunnel> = Vec::new();
    for name in &preset.tunnels {
        let Some(t) = lookup(tunnels, name) else {
            continue;
        };
        if let Some(other) = port_collision(&seen, t) {
            return Some(format!(
                "'{}' and '{}' both use local port {}",
                other.name,
                t.name,
                t.local_port.unwrap_or_default()
            ));
        }
        seen.push(t);
    }
    None
}

fn port_label(t: &Tunnel) -> String {
    match (t.local_port, t.is_remote_forward) {
        (Some(p), false) => format!(":{}", p),
        (Some(p), true) => format!("remote :{}", p),
        (None, _) => "remote fwd".to_string(),
    }
}

impl PresetEditor {
    /// Indices (into `tunnels`) of tunnels not yet in the draft whose name
    /// fuzzy-matches the picker query.
    fn candidates(&self, tunnels: &[TunnelInfo], matcher: &SkimMatcherV2) -> Vec<usize> {
        let query = self.picker.as_ref().map(|p| p.query.as_str()).unwrap_or("");
        tunnels
            .iter()
            .enumerate()
            .filter(|(_, t)| !self.draft.tunnels.contains(&t.tunnel.name))
            .filter(|(_, t)| query.is_empty() || matcher.fuzzy_match(&t.tunnel.name, query).is_some())
            .map(|(i, _)| i)
            .collect()
    }

    fn members<'a>(&self, tunnels: &'a [TunnelInfo]) -> Vec<&'a Tunnel> {
        self.draft
            .tunnels
            .iter()
            .filter_map(|n| lookup(tunnels, n))
            .collect()
    }

    /// Add `candidate` to the draft unless its local port collides with a
    /// tunnel already in the list.
    fn add_tunnel(&mut self, candidate: &Tunnel, tunnels: &[TunnelInfo]) -> Result<(), String> {
        if let Some(other) = port_collision(&self.members(tunnels), candidate) {
            return Err(format!(
                "Local port {} of '{}' is already used by '{}' in this list",
                candidate.local_port.unwrap_or_default(),
                candidate.name,
                other.name
            ));
        }
        self.draft.tunnels.push(candidate.name.clone());
        self.tunnel_sel = self.draft.tunnels.len() - 1;
        Ok(())
    }
}

impl SettingsPanel {
    pub fn new(path: PathBuf) -> Self {
        SettingsPanel {
            path,
            category: 0,
            focus: Focus::Categories,
            preset_sel: 0,
            editor: None,
            confirm_delete: false,
            message: None,
            matcher: SkimMatcherV2::default(),
        }
    }

    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        settings: &mut Settings,
        tunnels: &[TunnelInfo],
    ) -> PanelOutcome {
        if self.editor.is_some() {
            // F1 is ignored while editing so unsaved changes aren't lost.
            self.editor_key(key, settings, tunnels);
            return PanelOutcome::Stay;
        }
        if key.code == KeyCode::F(1) {
            return PanelOutcome::Close;
        }
        if self.confirm_delete {
            self.confirm_delete = false;
            if key.code == KeyCode::Char('y') {
                self.delete_selected(settings);
            } else {
                self.message = Some(Ok("Delete cancelled".to_string()));
            }
            return PanelOutcome::Stay;
        }
        let count = settings.presets.len();
        match self.focus {
            Focus::Categories => match key.code {
                KeyCode::Esc => return PanelOutcome::Close,
                KeyCode::Up => self.category = self.category.saturating_sub(1),
                KeyCode::Down => self.category = (self.category + 1).min(CATEGORIES.len() - 1),
                KeyCode::Enter | KeyCode::Right | KeyCode::Tab => self.focus = Focus::Content,
                _ => {}
            },
            Focus::Content => match key.code {
                KeyCode::Esc | KeyCode::Left | KeyCode::BackTab => self.focus = Focus::Categories,
                KeyCode::Up => self.preset_sel = self.preset_sel.saturating_sub(1),
                KeyCode::Down => self.preset_sel = (self.preset_sel + 1).min(count.saturating_sub(1)),
                KeyCode::Char('n') | KeyCode::Insert => {
                    self.message = None;
                    self.editor = Some(PresetEditor {
                        index: None,
                        draft: Preset {
                            code: settings.next_code(),
                            ..Default::default()
                        },
                        field: Field::Name,
                        tunnel_sel: 0,
                        picker: None,
                        error: None,
                    });
                }
                KeyCode::Enter | KeyCode::Char('e') if self.preset_sel < count => {
                    self.message = None;
                    self.editor = Some(PresetEditor {
                        index: Some(self.preset_sel),
                        draft: settings.presets[self.preset_sel].clone(),
                        field: Field::Tunnels,
                        tunnel_sel: 0,
                        picker: None,
                        error: None,
                    });
                }
                KeyCode::Char('d') | KeyCode::Delete if self.preset_sel < count => {
                    self.confirm_delete = true;
                }
                _ => {}
            },
        }
        PanelOutcome::Stay
    }

    fn editor_key(&mut self, key: KeyEvent, settings: &mut Settings, tunnels: &[TunnelInfo]) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        if let Some(picker) = ed.picker.as_mut() {
            match key.code {
                KeyCode::Esc => {
                    ed.picker = None;
                    ed.error = None;
                }
                KeyCode::Up => picker.selected = picker.selected.saturating_sub(1),
                KeyCode::Down => picker.selected += 1, // clamped below
                KeyCode::Backspace => {
                    picker.query.pop();
                    picker.selected = 0;
                    ed.error = None;
                }
                KeyCode::Char(c) if is_typing(&key) => {
                    picker.query.push(c);
                    picker.selected = 0;
                    ed.error = None;
                }
                KeyCode::Enter => {
                    let cands = ed.candidates(tunnels, &self.matcher);
                    let sel = ed.picker.as_ref().map(|p| p.selected).unwrap_or(0);
                    if let Some(&i) = cands.get(sel) {
                        match ed.add_tunnel(&tunnels[i].tunnel, tunnels) {
                            Ok(()) => {
                                ed.picker = None;
                                ed.error = None;
                            }
                            Err(e) => ed.error = Some(e),
                        }
                    }
                }
                _ => {}
            }
            let n = ed.candidates(tunnels, &self.matcher).len();
            if let Some(p) = ed.picker.as_mut() {
                p.selected = p.selected.min(n.saturating_sub(1));
            }
            return;
        }

        if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.save_editor(settings, tunnels);
            return;
        }
        let count = ed.draft.tunnels.len();
        match (ed.field, key.code) {
            (_, KeyCode::Esc) => {
                self.editor = None;
                self.message = Some(Ok("Changes discarded".to_string()));
                return;
            }
            (Field::Code, KeyCode::Tab | KeyCode::Enter | KeyCode::Down) => ed.field = Field::Name,
            (Field::Name, KeyCode::Tab | KeyCode::Enter | KeyCode::Down) => {
                ed.field = Field::Tunnels
            }
            (Field::Tunnels, KeyCode::Tab) => ed.field = Field::Code,
            (Field::Code, KeyCode::BackTab) => ed.field = Field::Tunnels,
            (Field::Name, KeyCode::BackTab | KeyCode::Up) => ed.field = Field::Code,
            (Field::Tunnels, KeyCode::BackTab) => ed.field = Field::Name,
            (Field::Code, KeyCode::Char(c)) if is_typing(&key) => ed.draft.code.push(c),
            (Field::Name, KeyCode::Char(c)) if is_typing(&key) => ed.draft.name.push(c),
            (Field::Code, KeyCode::Backspace) => {
                ed.draft.code.pop();
            }
            (Field::Name, KeyCode::Backspace) => {
                ed.draft.name.pop();
            }
            (Field::Tunnels, KeyCode::Up) => {
                if ed.tunnel_sel == 0 {
                    ed.field = Field::Name;
                } else {
                    ed.tunnel_sel -= 1;
                }
            }
            (Field::Tunnels, KeyCode::Down) => {
                ed.tunnel_sel = (ed.tunnel_sel + 1).min(count.saturating_sub(1));
            }
            (Field::Tunnels, KeyCode::Char('a') | KeyCode::Insert) => {
                ed.picker = Some(Picker::default());
            }
            (Field::Tunnels, KeyCode::Char('d') | KeyCode::Delete) if ed.tunnel_sel < count => {
                ed.draft.tunnels.remove(ed.tunnel_sel);
                ed.tunnel_sel = ed.tunnel_sel.min(ed.draft.tunnels.len().saturating_sub(1));
            }
            (Field::Tunnels, KeyCode::Enter) => {
                self.save_editor(settings, tunnels);
                return;
            }
            _ => return,
        }
        ed.error = None;
    }

    /// Validate the draft, store it and write the settings file. The
    /// in-memory settings only change once the file was written.
    fn save_editor(&mut self, settings: &mut Settings, tunnels: &[TunnelInfo]) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let mut draft = ed.draft.clone();
        draft.name = draft.name.trim().to_string();
        if let Some(e) = internal_collision(&draft, tunnels) {
            ed.error = Some(e);
            return;
        }
        let mut next = settings.clone();
        let saved = next
            .upsert(draft, ed.index)
            .and_then(|i| next.save_to(&self.path).map(|_| i));
        match saved {
            Ok(i) => {
                let p = &next.presets[i];
                self.message = Some(Ok(format!("Saved pre-set [{}] {}", p.code, p.name)));
                *settings = next;
                self.preset_sel = i;
                self.editor = None;
            }
            Err(e) => ed.error = Some(e),
        }
    }

    fn delete_selected(&mut self, settings: &mut Settings) {
        if self.preset_sel >= settings.presets.len() {
            return;
        }
        let mut next = settings.clone();
        let removed = next.presets.remove(self.preset_sel);
        match next.save_to(&self.path) {
            Ok(()) => {
                *settings = next;
                self.preset_sel = self
                    .preset_sel
                    .min(settings.presets.len().saturating_sub(1));
                self.message = Some(Ok(format!(
                    "Deleted pre-set [{}] {}",
                    removed.code, removed.name
                )));
            }
            Err(e) => self.message = Some(Err(e)),
        }
    }

    pub fn render(&self, f: &mut Frame, settings: &Settings, tunnels: &[TunnelInfo]) {
        let area = centered_rect(80, 75, f.size());
        f.render_widget(Clear, area);
        let outer = Block::default()
            .borders(Borders::ALL)
            .title(" Settings ")
            .border_style(Style::default().fg(Color::Cyan));
        let inner = outer.inner(area);
        f.render_widget(outer, area);
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(inner);
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(20), Constraint::Min(1)])
            .split(rows[0]);

        let border = |focused: bool| {
            Style::default().fg(if focused { Color::Yellow } else { Color::DarkGray })
        };
        let in_content = self.focus == Focus::Content || self.editor.is_some();

        // Left column: settings categories
        let cats: Vec<Line> = CATEGORIES
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if i == self.category {
                    Line::styled(format!("> {}", c), Style::default().add_modifier(Modifier::BOLD))
                } else {
                    Line::from(format!("  {}", c))
                }
            })
            .collect();
        f.render_widget(
            Paragraph::new(cats).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border(!in_content)),
            ),
            cols[0],
        );

        // Right column: the selected category (pre-set lists)
        let right_block = |title: String| {
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .border_style(border(in_content))
        };
        match &self.editor {
            Some(ed) if ed.picker.is_some() => {
                let block = right_block(format!(" Add tunnel to '{}' ", ed.draft.name));
                let body = block.inner(cols[1]);
                f.render_widget(block, cols[1]);
                self.render_picker(f, body, ed, tunnels);
            }
            Some(ed) => {
                let title = match ed.index {
                    Some(_) => format!(" Edit pre-set [{}] ", ed.draft.code),
                    None => " New pre-set ".to_string(),
                };
                let block = right_block(title);
                let body = block.inner(cols[1]);
                f.render_widget(block, cols[1]);
                render_editor(f, body, ed, tunnels);
            }
            None => {
                let block = right_block(" Pre-set lists ".to_string());
                let body = block.inner(cols[1]);
                f.render_widget(block, cols[1]);
                self.render_presets(f, body, settings, tunnels);
            }
        }

        let hints = match &self.editor {
            Some(ed) if ed.picker.is_some() => {
                "type to filter   ↑↓: select   enter: add   esc: back"
            }
            Some(ed) if ed.field == Field::Tunnels => {
                "↑↓: select   a: add tunnel   d: remove   enter/ctrl+s: save   tab: field   esc: cancel"
            }
            Some(_) => "type to edit   tab/enter/↑↓: field   ctrl+s: save   esc: cancel",
            None if self.focus == Focus::Categories => "↑↓: select   enter/→: open   esc/F1: close",
            None => "↑↓: select   n: new   enter/e: edit   d: delete   ←/esc: back   F1: close",
        };
        f.render_widget(
            Paragraph::new(hints).style(Style::default().fg(Color::DarkGray)),
            rows[1],
        );

        let status = if let Some(e) = self.editor.as_ref().and_then(|ed| ed.error.as_ref()) {
            Line::styled(format!("Error: {}", e), Style::default().fg(Color::Red))
        } else if self.confirm_delete
            && let Some(p) = settings.presets.get(self.preset_sel)
        {
            Line::styled(
                format!("Delete pre-set [{}] {}?  y: yes   any other key: no", p.code, p.name),
                Style::default().fg(Color::Yellow),
            )
        } else {
            match &self.message {
                Some(Ok(m)) => Line::styled(m.clone(), Style::default().fg(Color::Green)),
                Some(Err(e)) => Line::styled(format!("Error: {}", e), Style::default().fg(Color::Red)),
                None => Line::from(format!("File: {}", self.path.display()))
                    .style(Style::default().fg(Color::DarkGray)),
            }
        };
        f.render_widget(Paragraph::new(status), rows[2]);
    }

    fn render_presets(&self, f: &mut Frame, area: Rect, settings: &Settings, tunnels: &[TunnelInfo]) {
        if settings.presets.is_empty() {
            f.render_widget(
                Paragraph::new("No pre-set lists yet: press n to create one.")
                    .style(Style::default().fg(Color::DarkGray)),
                area,
            );
            return;
        }
        let name_width = settings
            .presets
            .iter()
            .map(|p| p.name.chars().count())
            .max()
            .unwrap_or(0)
            .min(24);
        let height = area.height as usize;
        let offset = center_offset(self.preset_sel, settings.presets.len(), height);
        let lines: Vec<Line> = settings
            .presets
            .iter()
            .enumerate()
            .skip(offset)
            .take(height)
            .map(|(i, p)| {
                let selected = self.focus == Focus::Content && i == self.preset_sel;
                preset_line(p, tunnels, selected, name_width, BundleMode::Open)
            })
            .collect();
        f.render_widget(Paragraph::new(lines), area);
    }

    fn render_picker(&self, f: &mut Frame, area: Rect, ed: &PresetEditor, tunnels: &[TunnelInfo]) {
        let picker = ed.picker.as_ref().expect("picker open");
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(2), Constraint::Min(1)])
            .split(area);
        f.render_widget(
            Paragraph::new(format!("Filter: {}_", picker.query)),
            rows[0],
        );
        let cands = ed.candidates(tunnels, &self.matcher);
        if cands.is_empty() {
            f.render_widget(
                Paragraph::new("No matching tunnels").style(Style::default().fg(Color::DarkGray)),
                rows[1],
            );
            return;
        }
        let members = ed.members(tunnels);
        let width = cands
            .iter()
            .map(|&i| tunnels[i].tunnel.name.chars().count())
            .max()
            .unwrap_or(0)
            .min(30);
        let height = rows[1].height as usize;
        let offset = center_offset(picker.selected, cands.len(), height);
        let lines: Vec<Line> = cands
            .iter()
            .enumerate()
            .skip(offset)
            .take(height)
            .map(|(pos, &i)| {
                let t = &tunnels[i].tunnel;
                let selected = pos == picker.selected;
                let prefix = if selected { "> " } else { "  " };
                let text = format!("{}{:<w$}  {}", prefix, t.name, port_label(t), w = width);
                let line = match port_collision(&members, t) {
                    Some(other) => Line::from(vec![
                        Span::raw(text),
                        Span::raw(format!("  port used by '{}' in this list", other.name)),
                    ])
                    .style(Style::default().fg(Color::Red)),
                    None => Line::from(text),
                };
                if selected {
                    line.patch_style(Style::default().add_modifier(Modifier::BOLD))
                } else {
                    line
                }
            })
            .collect();
        f.render_widget(Paragraph::new(lines), rows[1]);
    }
}

fn render_editor(f: &mut Frame, area: Rect, ed: &PresetEditor, tunnels: &[TunnelInfo]) {
    let field_line = |label: &str, value: &str, field: Field| {
        let focused = ed.field == field;
        let prefix = if focused { "> " } else { "  " };
        // Text cursor only on the editable text fields.
        let cursor = if focused && field != Field::Tunnels { "_" } else { "" };
        let style = if focused {
            Style::default().fg(Color::Yellow)
        } else {
            Style::default()
        };
        Line::styled(format!("{}{:<8}: {}{}", prefix, label, value, cursor), style)
    };
    let mut head = vec![
        field_line("Code", &ed.draft.code, Field::Code),
        field_line("Name", &ed.draft.name, Field::Name),
        field_line("Tunnels", "", Field::Tunnels),
    ];
    head.truncate(area.height as usize);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(head.len() as u16), Constraint::Min(0)])
        .split(area);
    f.render_widget(Paragraph::new(head), rows[0]);

    if ed.draft.tunnels.is_empty() {
        f.render_widget(
            Paragraph::new("    (none: press a to add a tunnel)")
                .style(Style::default().fg(Color::DarkGray)),
            rows[1],
        );
        return;
    }
    let width = ed
        .draft
        .tunnels
        .iter()
        .map(|n| n.chars().count())
        .max()
        .unwrap_or(0)
        .min(30);
    let height = rows[1].height as usize;
    let offset = center_offset(ed.tunnel_sel, ed.draft.tunnels.len(), height);
    let lines: Vec<Line> = ed
        .draft
        .tunnels
        .iter()
        .enumerate()
        .skip(offset)
        .take(height)
        .map(|(i, name)| {
            let selected = ed.field == Field::Tunnels && i == ed.tunnel_sel;
            let prefix = if selected { "  > " } else { "    " };
            let (port, note) = match lookup(tunnels, name) {
                None => (String::new(), "not found in ~/.ssh/config".to_string()),
                Some(t) => {
                    let note = match port_conflict(tunnels, name) {
                        Some(o) => format!("port in use by open tunnel '{}'", o.tunnel.name),
                        None => String::new(),
                    };
                    (port_label(t), note)
                }
            };
            let mut style = member_style(tunnels, name);
            if selected {
                style = style.add_modifier(Modifier::BOLD);
            }
            Line::styled(
                format!("{}{:<w$}  {:<10}  {}", prefix, name, port, note, w = width),
                style,
            )
        })
        .collect();
    f.render_widget(Paragraph::new(lines), rows[1]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ti(name: &str, port: Option<u16>) -> TunnelInfo {
        TunnelInfo {
            tunnel: Tunnel {
                name: name.to_string(),
                local_port: port,
                ..Default::default()
            },
            active: false,
            health: None,
            next_check: None,
        }
    }

    fn sample() -> Vec<TunnelInfo> {
        vec![
            ti("db", Some(5432)),
            ti("db-staging", Some(5432)),
            ti("web", Some(8080)),
            ti("remote", None),
        ]
    }

    fn scratch_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tunnel-manager-panel-{}-{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("config.json")
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_str(p: &mut SettingsPanel, s: &mut Settings, t: &[TunnelInfo], text: &str) {
        for c in text.chars() {
            p.handle_key(key(KeyCode::Char(c)), s, t);
        }
    }

    #[test]
    fn test_add_tunnel_rejects_local_port_collision() {
        let tunnels = sample();
        let mut ed = PresetEditor {
            index: None,
            draft: Preset::default(),
            field: Field::Tunnels,
            tunnel_sel: 0,
            picker: None,
            error: None,
        };
        ed.add_tunnel(&tunnels[0].tunnel, &tunnels).unwrap();
        let err = ed.add_tunnel(&tunnels[1].tunnel, &tunnels).unwrap_err();
        assert!(err.contains("5432") && err.contains("'db'"), "{}", err);
        ed.add_tunnel(&tunnels[2].tunnel, &tunnels).unwrap();
        ed.add_tunnel(&tunnels[3].tunnel, &tunnels).unwrap();
        assert_eq!(ed.draft.tunnels, vec!["db", "web", "remote"]);
        assert_eq!(ed.tunnel_sel, 2);
    }

    #[test]
    fn test_candidates_exclude_members_and_follow_filter() {
        let tunnels = sample();
        let matcher = SkimMatcherV2::default();
        let mut ed = PresetEditor {
            index: None,
            draft: Preset {
                tunnels: vec!["web".to_string()],
                ..Default::default()
            },
            field: Field::Tunnels,
            tunnel_sel: 0,
            picker: Some(Picker::default()),
            error: None,
        };
        assert_eq!(ed.candidates(&tunnels, &matcher), vec![0, 1, 3]);
        ed.picker.as_mut().unwrap().query = "stag".to_string();
        assert_eq!(ed.candidates(&tunnels, &matcher), vec![1]);
    }

    #[test]
    fn test_internal_collision_detects_changed_ports() {
        let tunnels = sample();
        let p = Preset {
            code: "1".to_string(),
            name: "x".to_string(),
            tunnels: vec!["db".to_string(), "web".to_string(), "db-staging".to_string()],
        };
        let msg = internal_collision(&p, &tunnels).unwrap();
        assert!(msg.contains("'db' and 'db-staging'"), "{}", msg);
        let ok = Preset {
            tunnels: vec!["db".to_string(), "web".to_string(), "ghost".to_string()],
            ..p
        };
        assert!(internal_collision(&ok, &tunnels).is_none());
    }

    #[test]
    fn test_create_edit_delete_flow_persists() {
        let tunnels = sample();
        let path = scratch_path("flow");
        let mut s = Settings::default();
        let mut p = SettingsPanel::new(path.clone());

        // categories -> pre-set lists -> new pre-set (code defaults to "1")
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Char('n')), &mut s, &tunnels);
        assert_eq!(p.editor.as_ref().unwrap().draft.code, "1");
        type_str(&mut p, &mut s, &tunnels, "Work");
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels); // -> Tunnels
        p.handle_key(key(KeyCode::Char('a')), &mut s, &tunnels); // picker
        type_str(&mut p, &mut s, &tunnels, "web");
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels); // add web
        p.handle_key(key(KeyCode::Char('a')), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels); // add first: db
        p.handle_key(key(KeyCode::Char('a')), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels); // db-staging: collides
        assert!(p.editor.as_ref().unwrap().error.is_some());
        p.handle_key(key(KeyCode::Esc), &mut s, &tunnels); // close picker
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels); // save
        assert!(p.editor.is_none(), "{:?}", p.editor.as_ref().map(|e| &e.error));
        assert_eq!(s.presets.len(), 1);
        assert_eq!(s.presets[0].name, "Work");
        assert_eq!(s.presets[0].tunnels, vec!["web", "db"]);
        assert_eq!(Settings::load_from(&path).unwrap(), s);

        // second pre-set gets the next progressive code
        p.handle_key(key(KeyCode::Char('n')), &mut s, &tunnels);
        assert_eq!(p.editor.as_ref().unwrap().draft.code, "2");
        p.handle_key(key(KeyCode::Esc), &mut s, &tunnels);
        assert_eq!(s.presets.len(), 1);

        // edit: remove the first tunnel, rename, save
        p.handle_key(key(KeyCode::Char('e')), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Char('d')), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Up), &mut s, &tunnels); // -> Name
        type_str(&mut p, &mut s, &tunnels, "!");
        p.handle_key(
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            &mut s,
            &tunnels,
        );
        assert_eq!(s.presets[0].name, "Work!");
        assert_eq!(s.presets[0].tunnels, vec!["db"]);

        // delete needs confirmation
        p.handle_key(key(KeyCode::Char('d')), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Char('n')), &mut s, &tunnels);
        assert_eq!(s.presets.len(), 1);
        p.handle_key(key(KeyCode::Char('d')), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Char('y')), &mut s, &tunnels);
        assert!(s.presets.is_empty());
        assert_eq!(Settings::load_from(&path).unwrap(), s);

        // back to categories, then close
        assert_eq!(p.handle_key(key(KeyCode::Esc), &mut s, &tunnels), PanelOutcome::Stay);
        assert_eq!(p.handle_key(key(KeyCode::Esc), &mut s, &tunnels), PanelOutcome::Close);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn test_save_rejects_duplicate_code() {
        let tunnels = sample();
        let path = scratch_path("dup");
        let mut s = Settings {
            presets: vec![Preset {
                code: "1".to_string(),
                name: "Work".to_string(),
                tunnels: vec![],
            }],
        };
        let mut p = SettingsPanel::new(path.clone());
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Char('n')), &mut s, &tunnels);
        type_str(&mut p, &mut s, &tunnels, "Home");
        p.handle_key(key(KeyCode::Up), &mut s, &tunnels); // -> Code ("2")
        p.handle_key(key(KeyCode::Backspace), &mut s, &tunnels);
        type_str(&mut p, &mut s, &tunnels, "1");
        p.handle_key(
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            &mut s,
            &tunnels,
        );
        let err = p.editor.as_ref().unwrap().error.clone().unwrap();
        assert!(err.contains("already used"), "{}", err);
        assert_eq!(s.presets.len(), 1);
        assert!(!path.exists(), "nothing saved on validation failure");
    }

    fn ctrl_s() -> KeyEvent {
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)
    }

    fn work() -> Settings {
        Settings {
            presets: vec![Preset {
                code: "1".to_string(),
                name: "Work".to_string(),
                tunnels: vec!["db".to_string(), "ghost".to_string()],
            }],
        }
    }

    /// A settings path that cannot be written: its parent is a regular file.
    fn unwritable_path(name: &str) -> PathBuf {
        let blocker = scratch_path(name);
        std::fs::create_dir_all(blocker.parent().unwrap()).unwrap();
        std::fs::write(&blocker, "not a directory").unwrap();
        blocker.join("config.json")
    }

    #[test]
    fn test_f1_closes_except_while_editing() {
        let tunnels = sample();
        let mut s = Settings::default();
        let mut p = SettingsPanel::new(scratch_path("f1"));
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Char('n')), &mut s, &tunnels);
        // unsaved edits are protected from an accidental F1
        assert_eq!(p.handle_key(key(KeyCode::F(1)), &mut s, &tunnels), PanelOutcome::Stay);
        assert!(p.editor.is_some());
        p.handle_key(key(KeyCode::Esc), &mut s, &tunnels);
        assert_eq!(p.handle_key(key(KeyCode::F(1)), &mut s, &tunnels), PanelOutcome::Close);
    }

    #[test]
    fn test_failed_write_keeps_settings_and_editor() {
        let tunnels = sample();
        let path = unwritable_path("unwritable-save");
        let mut s = Settings::default();
        let mut p = SettingsPanel::new(path.clone());
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Char('n')), &mut s, &tunnels);
        type_str(&mut p, &mut s, &tunnels, "Work");
        p.handle_key(ctrl_s(), &mut s, &tunnels);
        let ed = p.editor.as_ref().expect("editor stays open");
        assert!(ed.error.as_deref().unwrap().contains("Failed to create"), "{:?}", ed.error);
        assert!(s.presets.is_empty(), "memory only changes once the file is written");
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn test_failed_delete_keeps_the_preset() {
        let tunnels = sample();
        let path = unwritable_path("unwritable-delete");
        let mut s = work();
        let mut p = SettingsPanel::new(path.clone());
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Delete), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Char('y')), &mut s, &tunnels);
        assert_eq!(s, work());
        assert!(matches!(p.message, Some(Err(_))));
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn test_editor_field_cycling() {
        let tunnels = sample();
        let mut s = work();
        let mut p = SettingsPanel::new(scratch_path("fields"));
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels); // edit -> Tunnels
        let field = |p: &SettingsPanel| p.editor.as_ref().unwrap().field;
        assert_eq!(field(&p), Field::Tunnels);
        p.handle_key(key(KeyCode::Tab), &mut s, &tunnels);
        assert_eq!(field(&p), Field::Code);
        p.handle_key(key(KeyCode::BackTab), &mut s, &tunnels);
        assert_eq!(field(&p), Field::Tunnels);
        p.handle_key(key(KeyCode::BackTab), &mut s, &tunnels);
        assert_eq!(field(&p), Field::Name);
        // typing only edits the focused text field
        type_str(&mut p, &mut s, &tunnels, "ad");
        assert_eq!(p.editor.as_ref().unwrap().draft.name, "Workad");
        assert_eq!(p.editor.as_ref().unwrap().draft.tunnels.len(), 2);
        // Down from the tunnel list's last entry stays put; Up from the first
        // goes back to the name
        p.handle_key(key(KeyCode::Down), &mut s, &tunnels);
        for _ in 0..5 {
            p.handle_key(key(KeyCode::Down), &mut s, &tunnels);
        }
        assert_eq!(p.editor.as_ref().unwrap().tunnel_sel, 1);
        p.handle_key(key(KeyCode::Up), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Up), &mut s, &tunnels);
        assert_eq!(field(&p), Field::Name);
        // esc discards
        p.handle_key(key(KeyCode::Esc), &mut s, &tunnels);
        assert!(p.editor.is_none());
        assert_eq!(s, work());
    }

    #[test]
    fn test_picker_navigation_is_clamped() {
        let tunnels = sample();
        let mut s = Settings::default();
        let mut p = SettingsPanel::new(scratch_path("picker"));
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Char('n')), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels); // -> Tunnels
        p.handle_key(key(KeyCode::Char('a')), &mut s, &tunnels);
        let sel = |p: &SettingsPanel| p.editor.as_ref().unwrap().picker.as_ref().unwrap().selected;
        for _ in 0..10 {
            p.handle_key(key(KeyCode::Down), &mut s, &tunnels);
        }
        assert_eq!(sel(&p), tunnels.len() - 1);
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels); // adds "remote"
        assert_eq!(p.editor.as_ref().unwrap().draft.tunnels, vec!["remote"]);
        // filter with no match: enter is a no-op
        p.handle_key(key(KeyCode::Char('a')), &mut s, &tunnels);
        type_str(&mut p, &mut s, &tunnels, "zzz");
        assert_eq!(sel(&p), 0);
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels);
        assert!(p.editor.as_ref().unwrap().picker.is_some());
        p.handle_key(key(KeyCode::Esc), &mut s, &tunnels);
        assert!(p.editor.as_ref().unwrap().picker.is_none());
        assert_eq!(p.editor.as_ref().unwrap().draft.tunnels, vec!["remote"]);
    }

    #[test]
    fn test_port_label() {
        let mut t = ti("x", Some(8080)).tunnel;
        assert_eq!(port_label(&t), ":8080");
        t.is_remote_forward = true;
        assert_eq!(port_label(&t), "remote :8080");
        t.local_port = None;
        assert_eq!(port_label(&t), "remote fwd");
    }

    fn render_text(p: &SettingsPanel, s: &Settings, tunnels: &[TunnelInfo]) -> String {
        use crate::tui::{buffer_rows, render_buffer};
        buffer_rows(&render_buffer(120, 30, |f| p.render(f, s, tunnels))).join("\n")
    }

    #[test]
    fn test_render_views() {
        use crate::tui::{fg_of, render_buffer};
        let mut tunnels = sample();
        tunnels[1].active = true; // db-staging holds 5432: "db" is blocked
        let mut s = work();
        let mut p = SettingsPanel::new(scratch_path("render"));

        let text = render_text(&p, &s, &tunnels);
        assert!(text.contains("Pre-set lists") && text.contains("[1] Work"), "{}", text);
        assert!(text.contains("esc/F1: close"), "{}", text);

        // list view: the pre-set with a blocked member is yellow
        p.handle_key(key(KeyCode::Enter), &mut s, &tunnels);
        let buf = render_buffer(120, 30, |f| p.render(f, &s, &tunnels));
        assert_eq!(fg_of(&buf, "[1] Work"), Some(Color::Yellow));

        // delete confirmation prompt
        p.handle_key(key(KeyCode::Char('d')), &mut s, &tunnels);
        assert!(render_text(&p, &s, &tunnels).contains("Delete pre-set [1] Work?"));
        p.handle_key(key(KeyCode::Esc), &mut s, &tunnels);

        // editor: members with their state
        p.handle_key(key(KeyCode::Char('e')), &mut s, &tunnels);
        let text = render_text(&p, &s, &tunnels);
        assert!(text.contains("Edit pre-set [1]"), "{}", text);
        assert!(text.contains("port in use by open tunnel 'db-staging'"), "{}", text);
        assert!(text.contains("not found in ~/.ssh/config"), "{}", text);

        // picker: candidates colliding with a member are flagged
        p.handle_key(key(KeyCode::Char('a')), &mut s, &tunnels);
        let buf = render_buffer(120, 30, |f| p.render(f, &s, &tunnels));
        let text = crate::tui::buffer_rows(&buf).join("\n");
        assert!(text.contains("Add tunnel to 'Work'"), "{}", text);
        assert!(text.contains("port used by 'db' in this list"), "{}", text);
        assert_eq!(fg_of(&buf, "db-staging"), Some(Color::Red));

        // tiny terminals must not panic in any view
        for (w, h) in [(1, 1), (12, 5), (30, 8)] {
            render_buffer(w, h, |f| p.render(f, &s, &tunnels));
        }
        p.handle_key(key(KeyCode::Esc), &mut s, &tunnels);
        p.handle_key(key(KeyCode::Esc), &mut s, &tunnels);
        for (w, h) in [(1, 1), (12, 5), (30, 8)] {
            render_buffer(w, h, |f| p.render(f, &s, &tunnels));
        }
    }
}
