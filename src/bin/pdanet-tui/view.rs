//! Rendering. Reads `App`, never changes it.

use crate::{
    app::{App, Phase, TICKS_PER_SEC},
    fmt,
    settings::RouteMode,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Sparkline},
    Frame,
};

const DIM: Style = Style::new().fg(Color::DarkGray);
const KEY: Style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);

fn panel(title: &str) -> Block<'static> {
    Block::default().borders(Borders::ALL).title(format!(" {title} "))
}

pub fn draw(frame: &mut Frame, app: &App) {
    let [header, phone, traffic, settings, log, footer] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(4),
        Constraint::Length(6),
        Constraint::Length(6),
        Constraint::Min(2),
        Constraint::Length(2),
    ])
    .areas(frame.area());
    draw_header(frame, header, app);
    draw_phone(frame, phone, app);
    draw_traffic(frame, traffic, app);
    draw_settings(frame, settings, app);
    draw_log(frame, log, app);
    draw_footer(frame, footer, app);
}

fn badge(app: &App) -> (String, Color) {
    match app.phase {
        Phase::Idle => ("○ IDLE".into(), Color::Gray),
        Phase::Starting => ("◌ STARTING…".into(), Color::Yellow),
        Phase::Running => ("● CONNECTED".into(), Color::Green),
        Phase::Stopping => ("◌ STOPPING…".into(), Color::Yellow),
        Phase::Waiting { retry_at } => {
            let secs = retry_at.saturating_sub(app.tick).div_ceil(TICKS_PER_SEC);
            (format!("◌ WAITING FOR PHONE (retry in {secs}s)"), Color::Yellow)
        }
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let (text, color) = badge(app);
    let mut spans = vec![Span::styled(text, Style::new().fg(color).add_modifier(Modifier::BOLD))];
    if let Some(secs) = app.uptime_secs() {
        spans.push(Span::raw(format!("   uptime {}", fmt::duration(secs))));
    }
    if let Some(link) = &app.link {
        spans.push(Span::styled(format!("   adb forward :{}", link.port), DIM));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).block(panel("PdaNet+ for Linux")), area);
}

fn draw_phone(frame: &mut Frame, area: Rect, app: &App) {
    let first = match (app.current_device(), &app.adb_error) {
        (_, Some(error)) => Line::styled(error.clone(), Style::new().fg(Color::Red)),
        (None, None) => Line::styled("no phone found: plug it in and enable USB debugging", Style::new().fg(Color::Red)),
        (Some(device), None) => {
            let mut spans = vec![Span::raw(device.label()), Span::raw("  "), Span::styled(device.state.clone(), DIM)];
            if app.devices.len() > 1 {
                spans.push(Span::styled(format!("  ({} of {}, ↑/↓ to switch)", app.selected + 1, app.devices.len()), DIM));
            }
            Line::from(spans)
        }
    };
    let second = if let Some(hint) = app.current_device().and_then(|d| d.hint()) {
        Line::styled(hint, Style::new().fg(Color::Yellow))
    } else if app.phase == Phase::Running {
        let operator = app.operator.as_deref().unwrap_or("?");
        let address = app.phone_addr.map_or("?".to_owned(), |a| a.to_string());
        Line::raw(format!("operator {operator}   phone address {address}"))
    } else if let (Some(error), Phase::Waiting { .. }) = (&app.last_error, app.phase) {
        Line::styled(format!("{error}"), Style::new().fg(Color::Yellow))
    } else {
        Line::styled("On the phone: open PdaNet+ and tap \"Activate USB Mode\", then press c", DIM)
    };
    frame.render_widget(Paragraph::new(vec![first, second]).block(panel("Phone")), area);
}

fn draw_traffic(frame: &mut Frame, area: Rect, app: &App) {
    let block = panel("Traffic");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [text, down, up] = Layout::vertical([Constraint::Length(2), Constraint::Length(1), Constraint::Length(1)]).areas(inner);
    let s = &app.stats;
    let mut lines = vec![Line::from(vec![
        Span::styled(format!("↓ {}", fmt::rate(app.down_rate)), Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)),
        Span::raw("   "),
        Span::styled(format!("↑ {}", fmt::rate(app.up_rate)), Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD)),
        Span::raw(format!(
            "     total ↓ {} ({} pkts)  ↑ {} ({} pkts)",
            fmt::bytes(s.down_bytes),
            s.down_packets,
            fmt::bytes(s.up_bytes),
            s.up_packets
        )),
    ])];
    if !s.not_sent.is_empty() {
        let items: Vec<String> = s.not_sent.iter().map(|(label, n)| format!("{label} {n}")).collect();
        lines.push(Line::styled(format!("not sent: {}", items.join(", ")), DIM));
    }
    frame.render_widget(Paragraph::new(lines), text);
    sparkline(frame, down, "↓", &app.down_history, Color::Green);
    sparkline(frame, up, "↑", &app.up_history, Color::Blue);
}

fn sparkline(frame: &mut Frame, area: Rect, label: &str, history: &std::collections::VecDeque<u64>, color: Color) {
    let [label_area, graph] = Layout::horizontal([Constraint::Length(2), Constraint::Min(1)]).areas(area);
    frame.render_widget(Paragraph::new(label), label_area);
    let width = usize::from(graph.width);
    let data: Vec<u64> = history.iter().skip(history.len().saturating_sub(width)).copied().collect();
    frame.render_widget(Sparkline::default().data(&data).style(Style::new().fg(color)), graph);
}

fn setting_line(key: &str, name: &str, value: String) -> Line<'static> {
    Line::from(vec![Span::styled(format!("[{key}] "), KEY), Span::raw(format!("{name:<11}")), Span::raw(value)])
}

fn draw_settings(frame: &mut Frame, area: Rect, app: &App) {
    let st = &app.settings;
    let route = match st.route_mode {
        RouteMode::All => "all traffic goes through the phone".to_owned(),
        RouteMode::Custom => {
            let ranges: Vec<String> = st.custom_routes.iter().map(|r| r.to_string()).collect();
            format!("only {}   (o edits)", if ranges.is_empty() { "(no ranges yet)".to_owned() } else { ranges.join(", ") })
        }
    };
    let lines = vec![
        setting_line("t", "Route", route),
        setting_line("n", "DNS", st.dns.map_or("(not set)".to_owned(), |d| d.to_string())),
        setting_line("m", "MTU", st.mtu.to_string()),
        setting_line("a", "Reconnect", if st.auto_reconnect { "automatically".to_owned() } else { "off".to_owned() }),
    ];
    frame.render_widget(Paragraph::new(lines).block(panel("Settings (apply on next connect)")), area);
}

fn draw_log(frame: &mut Frame, area: Rect, app: &App) {
    let block = panel("Log");
    let height = usize::from(block.inner(area).height);
    let lines: Vec<Line> = app
        .log
        .iter()
        .skip(app.log.len().saturating_sub(height))
        .map(|text| {
            let bad = ["error", "failed", "could not", "cannot"].iter().any(|w| text.contains(w));
            Line::styled(text.clone(), if bad { Style::new().fg(Color::Red) } else { Style::new() })
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::default().borders(Borders::TOP);
    let line = if let Some(input) = &app.input {
        let mut spans = vec![Span::styled(format!("{}: ", input.field.prompt()), KEY), Span::raw(format!("{}█", input.buffer))];
        match &input.error {
            Some(error) => spans.push(Span::styled(format!("   {error}"), Style::new().fg(Color::Red))),
            None => spans.push(Span::styled("   Enter apply, Esc cancel", DIM)),
        }
        Line::from(spans)
    } else if app.needs_sudo {
        Line::from(vec![Span::styled("sudo needs your password: press ", Style::new().fg(Color::Yellow)), Span::styled("p", KEY)])
    } else {
        let main = match app.phase {
            Phase::Idle | Phase::Waiting { .. } => "c start  r phones  ",
            Phase::Running | Phase::Starting => "d stop  ",
            Phase::Stopping => "",
        };
        Line::from(vec![Span::styled(format!("{main}t route  n dns  m mtu  o ranges  a auto  p sudo  q quit"), KEY)])
    };
    frame.render_widget(Paragraph::new(line).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        adb::Device,
        app::{Msg, StartInfo},
        settings::Settings,
    };
    use pdanet_linux::events::{Event, StatsSnapshot};
    use ratatui::{backend::TestBackend, Terminal};

    fn render(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        buffer
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn running_app() -> App {
        let mut app = App::new(Settings::default());
        app.update(Msg::Devices(Ok(vec![Device { serial: "SER1".into(), state: "device".into(), model: Some("PPA_LX2".into()) }])));
        app.update(Msg::Key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('c'),
            crossterm::event::KeyModifiers::NONE,
        )));
        app.update(Msg::Started(Ok(StartInfo { serial: "SER1".into(), port: 4000 })));
        app.update(Msg::Daemon(Event::Connected { tun: "pdanet0".into(), routes: 2 }));
        app.update(Msg::Daemon(Event::Phone { kind: 31, subtype: 4, flags: 0, extra: 0, text: "IR-MCI".into() }));
        app.update(Msg::Daemon(Event::Stats(StatsSnapshot {
            up_packets: 10,
            up_bytes: 2048,
            down_packets: 20,
            down_bytes: 5 * 1024 * 1024,
            not_sent: vec![("multicast/broadcast".into(), 3)],
        })));
        app
    }

    #[test]
    fn idle_screen_guides_the_user() {
        let app = App::new(Settings::default());
        let screen = render(&app, 100, 30);
        assert!(screen.contains("IDLE"), "{screen}");
        assert!(screen.contains("no phone found"), "{screen}");
        assert!(screen.contains("c start"), "{screen}");
    }

    #[test]
    fn connected_screen_shows_the_essentials() {
        let screen = render(&running_app(), 100, 30);
        for needle in ["CONNECTED", "PPA_LX2 (SER1)", "operator IR-MCI", "5.0 MB", "multicast/broadcast 3", "1.1.1.1", "d stop"] {
            assert!(screen.contains(needle), "missing {needle:?} in:\n{screen}");
        }
    }

    #[test]
    fn fits_a_24_row_terminal() {
        let mut app = running_app();
        for i in 0..40 {
            app.update(Msg::Log(format!("line {i}")));
        }
        let screen = render(&app, 80, 24);
        assert!(screen.contains("line 39"), "latest log line must stay visible:\n{screen}");
        assert!(screen.contains("quit"), "{screen}");
    }

    #[test]
    fn input_prompt_replaces_the_key_hints() {
        let mut app = App::new(Settings::default());
        app.update(Msg::Key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('n'),
            crossterm::event::KeyModifiers::NONE,
        )));
        let screen = render(&app, 100, 30);
        assert!(screen.contains("DNS server") && screen.contains("1.1.1.1█"), "{screen}");
    }
}
