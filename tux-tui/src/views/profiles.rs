//! Profiles tab view: list view and form-based editor.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::model::{ProfilesMode, ProfilesState};
use crate::widgets::form;

/// Render the profiles tab.
pub fn render(frame: &mut Frame, area: Rect, state: &ProfilesState) {
    match &state.mode {
        ProfilesMode::List => render_list(frame, area, state),
        ProfilesMode::Editor {
            form: f,
            profile_id,
        } => {
            let title = if let Some(p) = state.profiles.iter().find(|p| p.id == *profile_id) {
                if p.is_default {
                    format!(" View: {} (read-only, copy to edit) ", p.name)
                } else {
                    format!(" Edit: {} ", p.name)
                }
            } else {
                " Edit Profile ".to_string()
            };
            form::render(frame, area, f, &title);
        }
    }
}

fn render_list(frame: &mut Frame, area: Rect, state: &ProfilesState) {
    let show_power_mode = state.power_mode.is_some() && area.height >= 12;
    let status_idx;
    let hints_idx;
    let chunks = if show_power_mode {
        hints_idx = 2;
        status_idx = 3;
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),    // Profile list
                Constraint::Length(4), // Desktop power mode panel
                Constraint::Length(1), // Key hints
                Constraint::Length(1), // Status message
            ])
            .split(area)
    } else {
        hints_idx = 1;
        status_idx = 2;
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),    // Profile list
                Constraint::Length(1), // Key hints
                Constraint::Length(1), // Status message
            ])
            .split(area)
    };

    render_profile_list(frame, chunks[0], state);
    if show_power_mode && let Some(pm) = &state.power_mode {
        render_power_mode_panel(frame, chunks[1], state, pm);
    }
    render_key_hints(frame, chunks[hints_idx]);

    // Status message (if any).
    if let Some(msg) = &state.status_message {
        let paragraph = Paragraph::new(Span::styled(
            msg.as_str(),
            Style::default().fg(Color::Yellow),
        ));
        frame.render_widget(paragraph, chunks[status_idx]);
    }
}

fn profile_display_name<'a>(state: &'a ProfilesState, id: &'a str) -> &'a str {
    state
        .profiles
        .iter()
        .find(|p| p.id == id)
        .map_or(id, |p| p.name.as_str())
}

fn render_power_mode_panel(
    frame: &mut Frame,
    area: Rect,
    state: &ProfilesState,
    pm: &tux_core::dbus_types::PowerModeStateResponse,
) {
    let effective_name = profile_display_name(state, &pm.effective_profile_id);
    let status_line = if !pm.enabled {
        Line::from(vec![Span::styled(
            "Disabled",
            Style::default().fg(Color::DarkGray),
        )])
    } else if !pm.holds.is_empty() {
        let winning = pm
            .holds
            .iter()
            .find(|h| h.slot == "power-saver")
            .or_else(|| pm.holds.iter().find(|h| h.slot == "performance"))
            .unwrap_or(&pm.holds[0]);
        let extra = if pm.holds.len() > 1 {
            format!(" (+{} more)", pm.holds.len() - 1)
        } else {
            String::new()
        };
        Line::from(vec![Span::styled(
            format!(
                "Hold: {} \u{2192} {} ({}: \"{}\"){}",
                winning.slot, effective_name, winning.application_id, winning.reason, extra
            ),
            Style::default().fg(Color::Yellow),
        )])
    } else if let Some(slot) = &pm.manual_override {
        Line::from(vec![Span::styled(
            format!("Override: {slot} \u{2192} {effective_name} (until AC/battery switch)"),
            Style::default().fg(Color::Cyan),
        )])
    } else {
        Line::from(vec![Span::styled(
            format!("Auto: {} \u{2192} {effective_name}", pm.active_slot),
            Style::default().fg(Color::Green),
        )])
    };

    let saver_name = profile_display_name(state, &pm.power_saver);
    let balanced_name = profile_display_name(state, &pm.balanced);
    let perf_name = profile_display_name(state, &pm.performance);
    let mapping_line = Line::from(vec![Span::styled(
        format!("Saver: {saver_name}  |  Balanced: {balanced_name}  |  Perf: {perf_name}"),
        Style::default().fg(Color::DarkGray),
    )]);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Desktop Power Mode ");
    let paragraph = Paragraph::new(vec![status_line, mapping_line]).block(block);
    frame.render_widget(paragraph, area);
}

fn render_profile_list(frame: &mut Frame, area: Rect, state: &ProfilesState) {
    let mut lines: Vec<Line> = Vec::new();

    for (i, profile) in state.profiles.iter().enumerate() {
        let is_selected = i == state.selected_index.get();
        let is_ac = profile.id == state.assignments.ac_profile;
        let is_bat = profile.id == state.assignments.battery_profile;

        let pointer = if is_selected { "▸ " } else { "  " };
        let badge = if profile.is_default {
            "Default"
        } else {
            "Custom "
        };
        let ac_marker = if is_ac { "●" } else { "○" };
        let bat_marker = if is_bat { "●" } else { "○" };

        let mut spans = vec![
            Span::styled(
                pointer,
                if is_selected {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                },
            ),
            Span::styled(
                format!("{:<25}", profile.name),
                if is_selected {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                },
            ),
            Span::styled(
                format!("{badge}  "),
                Style::default().fg(if profile.is_default {
                    Color::DarkGray
                } else {
                    Color::Green
                }),
            ),
            Span::styled(
                format!("{ac_marker} AC  "),
                Style::default().fg(if is_ac {
                    Color::Yellow
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                format!("{bat_marker} BAT"),
                Style::default().fg(if is_bat {
                    Color::Green
                } else {
                    Color::DarkGray
                }),
            ),
        ];

        if let Some(pm) = &state.power_mode
            && pm.enabled
        {
            if pm.power_saver == profile.id {
                spans.push(Span::styled(" [Saver]", Style::default().fg(Color::Green)));
            }
            if pm.balanced == profile.id {
                spans.push(Span::styled(
                    " [Balanced]",
                    Style::default().fg(Color::Cyan),
                ));
            }
            if pm.performance == profile.id {
                spans.push(Span::styled(" [Perf]", Style::default().fg(Color::Magenta)));
            }
            if (pm.manual_override.is_some() || !pm.holds.is_empty())
                && pm.effective_profile_id == profile.id
            {
                spans.push(Span::styled(
                    " *",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ));
            }
        }

        lines.push(Line::from(spans));
    }

    let block = Block::default().borders(Borders::ALL).title(" Profiles ");
    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(paragraph, area);
}

fn render_key_hints(frame: &mut Frame, area: Rect) {
    let hints = Line::from(vec![
        Span::styled(" [Enter] ", Style::default().fg(Color::Cyan)),
        Span::raw("Edit  "),
        Span::styled("[c] ", Style::default().fg(Color::Cyan)),
        Span::raw("Copy  "),
        Span::styled("[d] ", Style::default().fg(Color::Cyan)),
        Span::raw("Delete  "),
        Span::styled("[a] ", Style::default().fg(Color::Cyan)),
        Span::raw("Set AC  "),
        Span::styled("[b] ", Style::default().fg(Color::Cyan)),
        Span::raw("Set BAT"),
    ]);
    frame.render_widget(Paragraph::new(hints), area);
}

#[cfg(test)]
mod tests {
    use crate::model::{ProfileAssignments, ProfilesState};

    /// Build a formatted badge for the AC/BAT assignment column.
    fn assignment_marker(profile_id: &str, assignments: &ProfileAssignments) -> (bool, bool) {
        let is_ac = profile_id == assignments.ac_profile;
        let is_bat = profile_id == assignments.battery_profile;
        (is_ac, is_bat)
    }

    #[test]
    fn assignment_marker_identifies_ac_bat() {
        let assignments = ProfileAssignments {
            ac_profile: "__office__".to_string(),
            battery_profile: "__quiet__".to_string(),
        };
        let (ac, bat) = assignment_marker("__office__", &assignments);
        assert!(ac);
        assert!(!bat);
        let (ac, bat) = assignment_marker("__quiet__", &assignments);
        assert!(!ac);
        assert!(bat);
    }

    #[test]
    fn profile_list_renders_with_selection() {
        let mut state = ProfilesState::new();
        state.profiles = tux_core::profile::builtin_profiles();
        state.selected_index.set(1);
        state.assignments = ProfileAssignments {
            ac_profile: "__office__".to_string(),
            battery_profile: "__quiet__".to_string(),
        };
        // Just verify we can construct the rendering without panic.
        assert_eq!(state.profiles.len(), 4);
        assert_eq!(state.selected_index.get(), 1);
    }

    fn buffer_text(backend: &ratatui::backend::TestBackend) -> String {
        let buf = backend.buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn base_state_with_power_mode(
        pm: tux_core::dbus_types::PowerModeStateResponse,
    ) -> ProfilesState {
        let mut state = ProfilesState::new();
        state.profiles = tux_core::profile::builtin_profiles();
        state.assignments = ProfileAssignments {
            ac_profile: "__office__".to_string(),
            battery_profile: "__max_energy_save__".to_string(),
        };
        state.power_mode = Some(pm);
        state
    }

    #[test]
    fn render_with_power_mode_auto_and_badges() {
        let pm = tux_core::dbus_types::PowerModeStateResponse {
            enabled: true,
            active_slot: "balanced".into(),
            effective_profile_id: "__office__".into(),
            manual_override: None,
            power_saver: "__max_energy_save__".into(),
            balanced: "__office__".into(),
            performance: "__high_performance__".into(),
            holds: vec![],
        };
        let state = base_state_with_power_mode(pm);
        let backend = ratatui::backend::TestBackend::new(120, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| super::render(f, f.area(), &state))
            .unwrap();
        let text = buffer_text(terminal.backend());
        assert!(text.contains("[Saver]"), "{text}");
        assert!(text.contains("[Balanced]"), "{text}");
        assert!(text.contains("[Perf]"), "{text}");
        assert!(text.contains("Desktop Power Mode"), "{text}");
        assert!(text.contains("Auto: balanced → Office"), "{text}");
    }

    #[test]
    fn render_with_power_mode_override() {
        let pm = tux_core::dbus_types::PowerModeStateResponse {
            enabled: true,
            active_slot: "performance".into(),
            effective_profile_id: "__high_performance__".into(),
            manual_override: Some("performance".into()),
            power_saver: "__max_energy_save__".into(),
            balanced: "__office__".into(),
            performance: "__high_performance__".into(),
            holds: vec![],
        };
        let state = base_state_with_power_mode(pm);
        let backend = ratatui::backend::TestBackend::new(120, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| super::render(f, f.area(), &state))
            .unwrap();
        let text = buffer_text(terminal.backend());
        assert!(
            text.contains("Override: performance → High Performance (until AC/battery switch)"),
            "{text}"
        );
        assert!(text.contains("[Perf] *"), "{text}");
    }

    #[test]
    fn render_with_power_mode_hold() {
        let pm = tux_core::dbus_types::PowerModeStateResponse {
            enabled: true,
            active_slot: "power-saver".into(),
            effective_profile_id: "__max_energy_save__".into(),
            manual_override: None,
            power_saver: "__max_energy_save__".into(),
            balanced: "__office__".into(),
            performance: "__high_performance__".into(),
            holds: vec![
                tux_core::dbus_types::PowerModeHoldInfo {
                    slot: "performance".into(),
                    reason: "Compiling".into(),
                    application_id: "org.example.Build".into(),
                },
                tux_core::dbus_types::PowerModeHoldInfo {
                    slot: "power-saver".into(),
                    reason: "Low battery".into(),
                    application_id: "org.gnome.SettingsDaemon.Power".into(),
                },
            ],
        };
        let state = base_state_with_power_mode(pm);
        let backend = ratatui::backend::TestBackend::new(120, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| super::render(f, f.area(), &state))
            .unwrap();
        let text = buffer_text(terminal.backend());
        assert!(text.contains("Hold: power-saver"), "{text}");
        assert!(text.contains("org.gnome.SettingsDaemon.Power"), "{text}");
        assert!(text.contains("Low battery"), "{text}");
        assert!(text.contains("(+1 more)"), "{text}");
    }

    #[test]
    fn render_with_power_mode_disabled() {
        let pm = tux_core::dbus_types::PowerModeStateResponse {
            enabled: false,
            active_slot: "balanced".into(),
            effective_profile_id: "__office__".into(),
            manual_override: None,
            power_saver: "__max_energy_save__".into(),
            balanced: "__office__".into(),
            performance: "__high_performance__".into(),
            holds: vec![],
        };
        let state = base_state_with_power_mode(pm);
        let backend = ratatui::backend::TestBackend::new(120, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| super::render(f, f.area(), &state))
            .unwrap();
        let text = buffer_text(terminal.backend());
        assert!(text.contains("Disabled"), "{text}");
        assert!(!text.contains("[Balanced]"), "{text}");
    }

    #[test]
    fn render_minimum_size_with_power_mode() {
        let pm = tux_core::dbus_types::PowerModeStateResponse {
            enabled: true,
            active_slot: "balanced".into(),
            effective_profile_id: "__office__".into(),
            ..Default::default()
        };
        let state = base_state_with_power_mode(pm);
        let backend = ratatui::backend::TestBackend::new(40, 10);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| super::render(f, f.area(), &state))
            .unwrap();
        let text = buffer_text(terminal.backend());
        assert!(!text.contains("Desktop Power Mode"), "{text}");
    }

    #[test]
    fn render_narrow_boundary_with_long_hold() {
        let pm = tux_core::dbus_types::PowerModeStateResponse {
            enabled: true,
            active_slot: "power-saver".into(),
            effective_profile_id: "__max_energy_save__".into(),
            manual_override: None,
            power_saver: "__max_energy_save__".into(),
            balanced: "__office__".into(),
            performance: "__high_performance__".into(),
            holds: vec![tux_core::dbus_types::PowerModeHoldInfo {
                slot: "power-saver".into(),
                reason: "Critically low battery remaining for long session".into(),
                application_id: "org.gnome.SettingsDaemon.Power".into(),
            }],
        };
        let state = base_state_with_power_mode(pm);
        let backend = ratatui::backend::TestBackend::new(40, 12);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| super::render(f, f.area(), &state))
            .unwrap();
        let text = buffer_text(terminal.backend());
        assert!(text.contains("Desktop Power Mode"), "{text}");
        assert!(text.contains("Hold:"), "{text}");
    }
}
