//! Application state and its pure update function (no I/O, no clock: time is counted in ticks),
//! so every behaviour can be unit-tested with synthetic messages.

use crate::{
    adb::Device,
    fmt,
    settings::{RouteMode, Settings},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use pdanet_linux::{
    config::Cidr,
    events::{ipv4_from_phone_int, Event, StatsSnapshot},
};
use std::{collections::VecDeque, net::Ipv4Addr};

pub const TICKS_PER_SEC: u64 = 4;
const RETRY_TICKS: u64 = 3 * TICKS_PER_SEC;
const DEVICE_REFRESH_TICKS: u64 = 5 * TICKS_PER_SEC;
const LOG_LIMIT: usize = 200;
const HISTORY: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Starting,
    Running,
    Stopping,
    /// The tunnel is down but the user wants it up: retry at this tick.
    Waiting { retry_at: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartInfo {
    pub serial: String,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Dns,
    Mtu,
    Routes,
}

impl Field {
    pub fn prompt(self) -> &'static str {
        match self {
            Field::Dns => "DNS server (empty = none)",
            Field::Mtu => "MTU (576-9000)",
            Field::Routes => "Ranges to route, comma separated (e.g. 8.8.8.0/24, 203.0.113.5/32)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub field: Field,
    pub buffer: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Msg {
    Key(KeyEvent),
    Tick,
    Redraw,
    Devices(Result<Vec<Device>, String>),
    Started(Result<StartInfo, String>),
    Daemon(Event),
    Log(String),
    Exited { code: Option<i32> },
    SudoRefreshed(bool),
}

/// Side effects requested by `update`; the runtime in `main.rs` executes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cmd {
    RefreshDevices,
    Connect { serial: String, settings: Settings },
    Disconnect,
    SaveSettings(Settings),
    Reauth,
    Quit,
}

pub struct App {
    pub tick: u64,
    pub phase: Phase,
    /// What the user asked for; decides whether a dropped tunnel is retried.
    pub want_connected: bool,
    pub quitting: bool,
    pub settings: Settings,
    pub devices: Vec<Device>,
    pub selected: usize,
    pub adb_error: Option<String>,
    pub link: Option<StartInfo>,
    pub stats: StatsSnapshot,
    pub down_rate: f64,
    pub up_rate: f64,
    pub down_history: VecDeque<u64>,
    pub up_history: VecDeque<u64>,
    pub operator: Option<String>,
    pub phone_addr: Option<Ipv4Addr>,
    pub connected_at: Option<u64>,
    pub failures: u32,
    pub last_error: Option<String>,
    pub needs_sudo: bool,
    pub log: VecDeque<String>,
    pub input: Option<Input>,
    last_stats_tick: Option<u64>,
    last_serial: Option<String>,
}

impl App {
    pub fn new(settings: Settings) -> App {
        App {
            tick: 0,
            phase: Phase::Idle,
            want_connected: false,
            quitting: false,
            settings,
            devices: Vec::new(),
            selected: 0,
            adb_error: None,
            link: None,
            stats: StatsSnapshot::default(),
            down_rate: 0.0,
            up_rate: 0.0,
            down_history: VecDeque::new(),
            up_history: VecDeque::new(),
            operator: None,
            phone_addr: None,
            connected_at: None,
            failures: 0,
            last_error: None,
            needs_sudo: false,
            log: VecDeque::new(),
            input: None,
            last_stats_tick: None,
            last_serial: None,
        }
    }

    pub fn current_device(&self) -> Option<&Device> {
        self.devices.get(self.selected)
    }

    pub fn uptime_secs(&self) -> Option<u64> {
        Some((self.tick - self.connected_at?) / TICKS_PER_SEC)
    }

    fn note(&mut self, text: impl Into<String>) {
        let secs = self.tick / TICKS_PER_SEC;
        self.log.push_back(format!("{} {}", fmt::duration(secs), text.into()));
        while self.log.len() > LOG_LIMIT {
            self.log.pop_front();
        }
    }

    pub fn update(&mut self, msg: Msg) -> Vec<Cmd> {
        match msg {
            Msg::Key(key) => self.on_key(key),
            Msg::Tick => self.on_tick(),
            Msg::Redraw => vec![],
            Msg::Devices(result) => {
                self.on_devices(result);
                vec![]
            }
            Msg::Started(result) => self.on_started(result),
            Msg::Daemon(event) => {
                self.on_event(event);
                vec![]
            }
            Msg::Log(line) => {
                if line.contains("password is required") || line.contains("terminal is required") {
                    self.needs_sudo = true;
                }
                if let Some(reason) = line.strip_prefix("error: ") {
                    self.last_error = Some(reason.to_owned());
                }
                self.note(line);
                vec![]
            }
            Msg::Exited { code } => self.on_exited(code),
            Msg::SudoRefreshed(ok) => {
                self.needs_sudo = !ok;
                self.note(if ok { "sudo credentials refreshed" } else { "sudo authentication failed" });
                vec![]
            }
        }
    }

    // ---- messages -------------------------------------------------------------------------

    fn on_tick(&mut self) -> Vec<Cmd> {
        self.tick += 1;
        let mut cmds = Vec::new();
        if let Phase::Waiting { retry_at } = self.phase {
            if self.tick >= retry_at {
                match self.last_serial.clone() {
                    Some(serial) => cmds.extend(self.start_attempt(serial)),
                    None => self.phase = Phase::Idle,
                }
            }
        }
        if matches!(self.phase, Phase::Idle | Phase::Waiting { .. }) && self.tick % DEVICE_REFRESH_TICKS == 0 {
            cmds.push(Cmd::RefreshDevices);
        }
        cmds
    }

    fn on_devices(&mut self, result: Result<Vec<Device>, String>) {
        match result {
            Ok(devices) => {
                let previous = self.current_device().map(|d| d.serial.clone());
                self.devices = devices;
                self.selected = previous
                    .and_then(|serial| self.devices.iter().position(|d| d.serial == serial))
                    .unwrap_or(0);
                self.adb_error = None;
            }
            Err(error) => {
                self.devices.clear();
                self.adb_error = Some(error);
            }
        }
    }

    fn on_started(&mut self, result: Result<StartInfo, String>) -> Vec<Cmd> {
        match result {
            Ok(info) => {
                self.note(format!("adb forward tcp:{} -> phone:8739, starting the tunnel", info.port));
                self.link = Some(info);
                vec![]
            }
            Err(error) => {
                self.note(format!("could not start: {error}"));
                self.last_error = Some(error);
                self.link = None;
                self.after_stop()
            }
        }
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Connected { .. } => {
                self.phase = Phase::Running;
                self.connected_at = Some(self.tick);
                self.failures = 0;
                self.last_error = None;
                self.needs_sudo = false;
                self.stats = StatsSnapshot::default();
                self.last_stats_tick = None;
                self.down_history.clear();
                self.up_history.clear();
                self.down_rate = 0.0;
                self.up_rate = 0.0;
                self.note("tunnel is up");
            }
            Event::Phone { kind: 31, subtype: 4, text, .. } if !text.is_empty() => self.operator = Some(text),
            Event::Phone { kind: 30, subtype: 2, extra, .. } => self.phone_addr = Some(ipv4_from_phone_int(extra)),
            Event::Phone { kind: 29, text, .. } => self.note(format!("phone: {text}")),
            Event::Phone { .. } => {}
            Event::Stats(stats) => {
                let seconds = self.last_stats_tick.map(|t| (self.tick - t).max(1) as f64 / TICKS_PER_SEC as f64);
                let rate = |now: u64, before: u64| seconds.map_or(0.0, |s| now.saturating_sub(before) as f64 / s);
                self.down_rate = rate(stats.down_bytes, self.stats.down_bytes);
                self.up_rate = rate(stats.up_bytes, self.stats.up_bytes);
                push_history(&mut self.down_history, self.down_rate as u64);
                push_history(&mut self.up_history, self.up_rate as u64);
                self.stats = stats;
                self.last_stats_tick = Some(self.tick);
            }
            Event::Stopped { reason } => self.note(format!("tunnel stopped: {reason}")),
        }
    }

    fn on_exited(&mut self, code: Option<i32>) -> Vec<Cmd> {
        self.link = None;
        self.connected_at = None;
        self.down_rate = 0.0;
        self.up_rate = 0.0;
        if !self.quitting {
            let code = code.map_or("signal".to_owned(), |c| c.to_string());
            self.note(format!("daemon exited (code {code})"));
        }
        self.after_stop()
    }

    /// Shared tail of "the tunnel is not running any more": quit, retry or go idle.
    fn after_stop(&mut self) -> Vec<Cmd> {
        if self.quitting {
            self.phase = Phase::Idle;
            return vec![Cmd::Quit];
        }
        let was_stopping = self.phase == Phase::Stopping;
        if self.want_connected && !was_stopping {
            self.failures += 1;
            if self.settings.auto_reconnect {
                self.phase = Phase::Waiting { retry_at: self.tick + RETRY_TICKS };
                return vec![];
            }
            self.want_connected = false;
        }
        self.phase = Phase::Idle;
        vec![]
    }

    // ---- keys -----------------------------------------------------------------------------

    fn on_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        if self.input.is_some() {
            return self.on_input_key(key);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => self.request_quit(),
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Char('c') => self.connect(),
            KeyCode::Char('d') => self.disconnect(),
            KeyCode::Char('r') => vec![Cmd::RefreshDevices],
            KeyCode::Char('p') => vec![Cmd::Reauth],
            KeyCode::Char('t') => self.toggle_route_mode(),
            KeyCode::Char('a') => {
                self.settings.auto_reconnect = !self.settings.auto_reconnect;
                vec![Cmd::SaveSettings(self.settings.clone())]
            }
            KeyCode::Char('n') => self.open_input(Field::Dns),
            KeyCode::Char('m') => self.open_input(Field::Mtu),
            KeyCode::Char('o') => self.open_input(Field::Routes),
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                vec![]
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(self.devices.len().saturating_sub(1));
                vec![]
            }
            _ => vec![],
        }
    }

    fn connect(&mut self) -> Vec<Cmd> {
        if !matches!(self.phase, Phase::Idle | Phase::Waiting { .. }) {
            return vec![];
        }
        if self.settings.route_mode == RouteMode::Custom && self.settings.custom_routes.is_empty() {
            self.note("custom route mode needs at least one range: press o");
            return vec![];
        }
        let Some(device) = self.current_device().cloned() else {
            self.note("no phone found: plug it in, enable USB debugging, then press r");
            return vec![Cmd::RefreshDevices];
        };
        if let Some(hint) = device.hint() {
            self.note(format!("{}: {hint}", device.label()));
            return vec![Cmd::RefreshDevices];
        }
        self.want_connected = true;
        self.failures = 0;
        self.start_attempt(device.serial)
    }

    fn start_attempt(&mut self, serial: String) -> Vec<Cmd> {
        self.phase = Phase::Starting;
        self.last_serial = Some(serial.clone());
        vec![Cmd::Connect { serial, settings: self.settings.clone() }]
    }

    fn disconnect(&mut self) -> Vec<Cmd> {
        self.want_connected = false;
        match self.phase {
            Phase::Running | Phase::Starting => {
                self.phase = Phase::Stopping;
                vec![Cmd::Disconnect]
            }
            Phase::Waiting { .. } => {
                self.phase = Phase::Idle;
                vec![]
            }
            _ => vec![],
        }
    }

    fn request_quit(&mut self) -> Vec<Cmd> {
        self.want_connected = false;
        self.quitting = true;
        match self.phase {
            Phase::Running | Phase::Starting | Phase::Stopping => {
                self.phase = Phase::Stopping;
                vec![Cmd::Disconnect]
            }
            _ => vec![Cmd::Quit],
        }
    }

    fn toggle_route_mode(&mut self) -> Vec<Cmd> {
        self.settings.route_mode = match self.settings.route_mode {
            RouteMode::All => RouteMode::Custom,
            RouteMode::Custom => RouteMode::All,
        };
        self.warn_if_running();
        if self.settings.route_mode == RouteMode::Custom && self.settings.custom_routes.is_empty() {
            return self.open_input(Field::Routes);
        }
        vec![Cmd::SaveSettings(self.settings.clone())]
    }

    fn warn_if_running(&mut self) {
        if self.phase != Phase::Idle {
            self.note("settings apply the next time the tunnel starts");
        }
    }

    // ---- text input -------------------------------------------------------------------------

    fn open_input(&mut self, field: Field) -> Vec<Cmd> {
        let buffer = match field {
            Field::Dns => self.settings.dns.map(|d| d.to_string()).unwrap_or_default(),
            Field::Mtu => self.settings.mtu.to_string(),
            Field::Routes => self.settings.custom_routes.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(", "),
        };
        self.input = Some(Input { field, buffer, error: None });
        vec![]
    }

    fn on_input_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.input = None,
            KeyCode::Enter => return self.apply_input(),
            KeyCode::Backspace => {
                if let Some(input) = self.input.as_mut() {
                    input.buffer.pop();
                    input.error = None;
                }
            }
            KeyCode::Char(c) if !ctrl => {
                if let Some(input) = self.input.as_mut() {
                    input.buffer.push(c);
                    input.error = None;
                }
            }
            _ => {}
        }
        vec![]
    }

    fn apply_input(&mut self) -> Vec<Cmd> {
        let Some(input) = self.input.take() else { return vec![] };
        let text = input.buffer.trim();
        let outcome: Result<(), String> = match input.field {
            Field::Dns if text.is_empty() => {
                self.settings.dns = None;
                Ok(())
            }
            Field::Dns => text
                .parse::<Ipv4Addr>()
                .map(|dns| self.settings.dns = Some(dns))
                .map_err(|_| format!("`{text}` is not an IPv4 address")),
            Field::Mtu => text
                .parse::<u32>()
                .ok()
                .filter(|mtu| (576..=9000).contains(mtu))
                .map(|mtu| self.settings.mtu = mtu)
                .ok_or_else(|| "MTU must be a number between 576 and 9000".to_owned()),
            Field::Routes => text
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::parse::<Cidr>)
                .collect::<Result<Vec<_>, _>>()
                .and_then(|routes| if routes.is_empty() { Err("add at least one range".to_owned()) } else { Ok(routes) })
                .map(|routes| self.settings.custom_routes = routes),
        };
        match outcome {
            Ok(()) => {
                self.warn_if_running();
                vec![Cmd::SaveSettings(self.settings.clone())]
            }
            Err(error) => {
                self.input = Some(Input { error: Some(error), ..input });
                vec![]
            }
        }
    }
}

fn push_history(history: &mut VecDeque<u64>, value: u64) {
    history.push_back(value);
    while history.len() > HISTORY {
        history.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventKind;

    fn key(c: char) -> Msg {
        Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
    }

    fn code(code: KeyCode) -> Msg {
        Msg::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn phone() -> Device {
        Device { serial: "SER1".into(), state: "device".into(), model: Some("PPA_LX2".into()) }
    }

    fn app_with_phone() -> App {
        let mut app = App::new(Settings::default());
        app.update(Msg::Devices(Ok(vec![phone()])));
        app
    }

    fn connected_app() -> App {
        let mut app = app_with_phone();
        app.update(key('c'));
        app.update(Msg::Started(Ok(StartInfo { serial: "SER1".into(), port: 4000 })));
        app.update(Msg::Daemon(Event::Connected { tun: "pdanet0".into(), routes: 2 }));
        app
    }

    fn stats(down: u64, up: u64) -> Event {
        Event::Stats(StatsSnapshot { up_bytes: up, down_bytes: down, ..Default::default() })
    }

    #[test]
    fn connect_flow() {
        let mut app = app_with_phone();
        let cmds = app.update(key('c'));
        assert!(matches!(cmds.as_slice(), [Cmd::Connect { serial, .. }] if serial == "SER1"));
        assert_eq!(app.phase, Phase::Starting);
        app.update(Msg::Started(Ok(StartInfo { serial: "SER1".into(), port: 4000 })));
        assert_eq!(app.phase, Phase::Starting, "not connected until the daemon says so");
        app.update(Msg::Daemon(Event::Connected { tun: "pdanet0".into(), routes: 2 }));
        assert_eq!(app.phase, Phase::Running);
    }

    #[test]
    fn connect_without_phone_asks_for_refresh() {
        let mut app = App::new(Settings::default());
        assert_eq!(app.update(key('c')), vec![Cmd::RefreshDevices]);
        assert_eq!(app.phase, Phase::Idle);
        assert!(app.log.back().unwrap().contains("no phone found"));
    }

    #[test]
    fn unauthorized_phone_is_not_connected() {
        let mut app = App::new(Settings::default());
        app.update(Msg::Devices(Ok(vec![Device { state: "unauthorized".into(), ..phone() }])));
        assert_eq!(app.update(key('c')), vec![Cmd::RefreshDevices]);
        assert!(app.log.back().unwrap().contains("USB debugging"));
    }

    #[test]
    fn disconnect_goes_idle_without_retry() {
        let mut app = connected_app();
        assert_eq!(app.update(key('d')), vec![Cmd::Disconnect]);
        assert_eq!(app.phase, Phase::Stopping);
        assert!(app.update(Msg::Exited { code: Some(0) }).is_empty());
        assert_eq!(app.phase, Phase::Idle);
        assert!(!app.want_connected);
    }

    #[test]
    fn dropped_tunnel_is_retried_after_three_seconds() {
        let mut app = connected_app();
        app.update(Msg::Exited { code: Some(1) });
        let Phase::Waiting { retry_at } = app.phase else { panic!("{:?}", app.phase) };
        let mut retried = Vec::new();
        for _ in 0..(RETRY_TICKS + 1) {
            retried.extend(app.update(Msg::Tick));
        }
        assert_eq!(app.tick, retry_at + 1);
        assert!(retried.iter().any(|c| matches!(c, Cmd::Connect { serial, .. } if serial == "SER1")), "{retried:?}");
        assert_eq!(app.phase, Phase::Starting);
    }

    #[test]
    fn no_retry_when_auto_reconnect_is_off() {
        let mut app = connected_app();
        app.update(key('a'));
        assert!(!app.settings.auto_reconnect);
        app.update(Msg::Exited { code: Some(1) });
        assert_eq!(app.phase, Phase::Idle);
        assert!(!app.want_connected);
    }

    #[test]
    fn failed_start_waits_and_cancel_stops_waiting() {
        let mut app = app_with_phone();
        app.update(key('c'));
        app.update(Msg::Started(Err("adb forward failed".into())));
        assert!(matches!(app.phase, Phase::Waiting { .. }));
        assert_eq!(app.failures, 1);
        app.update(key('d'));
        assert_eq!(app.phase, Phase::Idle);
    }

    #[test]
    fn quit_stops_the_tunnel_first() {
        let mut app = connected_app();
        assert_eq!(app.update(key('q')), vec![Cmd::Disconnect]);
        assert_eq!(app.update(Msg::Exited { code: Some(0) }), vec![Cmd::Quit]);
        let mut idle = App::new(Settings::default());
        assert_eq!(idle.update(key('q')), vec![Cmd::Quit]);
    }

    #[test]
    fn ctrl_c_quits_too() {
        let mut app = App::new(Settings::default());
        let ctrl_c = Msg::Key(KeyEvent::new_with_kind(KeyCode::Char('c'), KeyModifiers::CONTROL, KeyEventKind::Press));
        assert_eq!(app.update(ctrl_c), vec![Cmd::Quit]);
    }

    #[test]
    fn rates_come_from_consecutive_stats_events() {
        let mut app = connected_app();
        app.update(Msg::Daemon(stats(0, 0)));
        for _ in 0..TICKS_PER_SEC {
            app.update(Msg::Tick);
        }
        app.update(Msg::Daemon(stats(2048, 512)));
        assert_eq!(app.down_rate, 2048.0);
        assert_eq!(app.up_rate, 512.0);
        assert_eq!(app.down_history.back(), Some(&2048));
    }

    #[test]
    fn phone_messages_fill_in_operator_and_address() {
        let mut app = connected_app();
        app.update(Msg::Daemon(Event::Phone { kind: 31, subtype: 4, flags: 0, extra: 0, text: "IR-MCI".into() }));
        app.update(Msg::Daemon(Event::Phone { kind: 30, subtype: 2, flags: 5320, extra: 1482697500, text: String::new() }));
        assert_eq!(app.operator.as_deref(), Some("IR-MCI"));
        assert_eq!(app.phone_addr, Some(Ipv4Addr::new(28, 43, 96, 88)));
    }

    #[test]
    fn sudo_problems_are_detected_from_the_log() {
        let mut app = app_with_phone();
        app.update(Msg::Log("sudo: a password is required".into()));
        assert!(app.needs_sudo);
        assert_eq!(app.update(key('p')), vec![Cmd::Reauth]);
        app.update(Msg::SudoRefreshed(true));
        assert!(!app.needs_sudo);
    }

    #[test]
    fn editing_dns() {
        let mut app = App::new(Settings::default());
        app.update(key('n'));
        assert_eq!(app.input.as_ref().unwrap().buffer, "1.1.1.1");
        for _ in 0..7 {
            app.update(code(KeyCode::Backspace));
        }
        for c in "8.8.4.4".chars() {
            app.update(key(c));
        }
        let cmds = app.update(code(KeyCode::Enter));
        assert_eq!(app.settings.dns, Some(Ipv4Addr::new(8, 8, 4, 4)));
        assert!(matches!(cmds.as_slice(), [Cmd::SaveSettings(_)]));
        assert!(app.input.is_none());
    }

    #[test]
    fn invalid_input_keeps_the_editor_open_with_an_error() {
        let mut app = App::new(Settings::default());
        app.update(key('m'));
        for _ in 0..4 {
            app.update(code(KeyCode::Backspace));
        }
        app.update(key('9'));
        assert!(app.update(code(KeyCode::Enter)).is_empty());
        assert!(app.input.as_ref().unwrap().error.is_some());
        assert_eq!(app.settings.mtu, 1400);
        app.update(code(KeyCode::Esc));
        assert!(app.input.is_none());
    }

    #[test]
    fn custom_route_mode_needs_ranges() {
        let mut app = app_with_phone();
        app.update(key('t'));
        assert_eq!(app.settings.route_mode, RouteMode::Custom);
        assert_eq!(app.input.as_ref().map(|i| i.field), Some(Field::Routes), "asks for ranges right away");
        app.update(code(KeyCode::Esc));
        assert!(app.update(key('c')).is_empty(), "cannot connect with no ranges");
        app.update(key('o'));
        for c in "8.8.8.0/24, 1.1.1.1/32".chars() {
            app.update(key(c));
        }
        app.update(code(KeyCode::Enter));
        assert_eq!(app.settings.custom_routes.len(), 2);
        assert!(matches!(app.update(key('c')).as_slice(), [Cmd::Connect { .. }]));
    }

    #[test]
    fn idle_app_refreshes_devices_periodically() {
        let mut app = App::new(Settings::default());
        let mut refreshes = 0;
        for _ in 0..(DEVICE_REFRESH_TICKS * 2) {
            refreshes += app.update(Msg::Tick).iter().filter(|c| **c == Cmd::RefreshDevices).count();
        }
        assert_eq!(refreshes, 2);
    }

    #[test]
    fn selection_survives_a_refresh() {
        let mut app = App::new(Settings::default());
        let other = Device { serial: "SER2".into(), ..phone() };
        app.update(Msg::Devices(Ok(vec![phone(), other.clone()])));
        app.update(code(KeyCode::Down));
        assert_eq!(app.current_device(), Some(&other));
        app.update(Msg::Devices(Ok(vec![other.clone(), phone()])));
        assert_eq!(app.current_device(), Some(&other));
        app.update(Msg::Devices(Err("adb not found".into())));
        assert!(app.devices.is_empty() && app.adb_error.is_some());
    }
}
