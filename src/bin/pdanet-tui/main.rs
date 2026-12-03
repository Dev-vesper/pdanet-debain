//! pdanet-tui: interactive terminal front end for the pdanet-linux daemon.
//!
//! Runs as the normal user (so `adb` uses the user's own USB-debugging key) and starts the
//! daemon through sudo only for the tunnel itself.

mod adb;
mod app;
mod fmt;
mod settings;
mod supervisor;
mod view;

use app::{App, Cmd, Msg, StartInfo};
use crossterm::event::{self, Event as TermEvent, KeyEventKind};
use ratatui::DefaultTerminal;
use std::{
    path::PathBuf,
    process::{Command, ExitCode, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    thread,
    time::Duration,
};
use supervisor::{elevation_program, Daemon, Input};

const TICK: Duration = Duration::from_millis(1000 / app::TICKS_PER_SEC);
const SUDO_KEEPALIVE: Duration = Duration::from_secs(60);
/// Give the daemon this many ticks to stop before the UI exits anyway.
const QUIT_PATIENCE_TICKS: u32 = 20;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("pdanet-tui: {error}");
            ExitCode::FAILURE
        }
    }
}

fn locate_daemon() -> Result<PathBuf, String> {
    let path = match std::env::var_os("PDANET_DAEMON") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("pdanet-linux"),
    };
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!("cannot find the daemon at {} (build it with `cargo build --release`)", path.display()))
    }
}

/// Makes sure `sudo -n` will work, asking for the password here, before the UI takes the screen.
fn ensure_sudo() -> Result<(), String> {
    let program = elevation_program();
    let works = |args: &[&str]| {
        Command::new(&program).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    };
    if works(&["-n", "true"]) {
        return Ok(());
    }
    println!("pdanet-tui needs {program} to create the tunnel. Please authenticate:");
    let status = Command::new(&program).arg("-v").status().map_err(|e| format!("cannot run {program}: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("{program} authentication failed")) }
}

fn run() -> Result<(), String> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return Err("run pdanet-tui as your normal user, not root: it uses sudo only for the tunnel, \
                    and adb must use your own USB-debugging authorisation"
            .into());
    }
    let daemon_path = locate_daemon()?;
    ensure_sudo()?;

    let (tx, rx) = mpsc::channel::<Input>();
    let paused = Arc::new(AtomicBool::new(false));
    spawn_input_thread(tx.clone(), paused.clone());
    spawn_tick_thread(tx.clone());
    spawn_sudo_keepalive();

    let mut app = App::new(settings::load());
    let mut runtime = Runtime { tx, daemon_path, paused, daemon: None, link: None, stop_requested: false, done: false, quit_ticks: 0 };
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, &mut runtime, &rx);
    ratatui::restore();
    runtime.shutdown();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App, runtime: &mut Runtime, rx: &Receiver<Input>) -> Result<(), String> {
    runtime.execute(vec![Cmd::RefreshDevices], app, terminal);
    while !runtime.done {
        terminal.draw(|frame| view::draw(frame, app)).map_err(|e| format!("cannot draw: {e}"))?;
        let input = rx.recv().map_err(|_| "event channel closed".to_owned())?;
        let cmds = runtime.handle(input, app);
        runtime.execute(cmds, app, terminal);
    }
    Ok(())
}

/// Reads terminal events on a helper thread; `paused` lets `sudo -v` have the keyboard.
fn spawn_input_thread(tx: Sender<Input>, paused: Arc<AtomicBool>) {
    thread::spawn(move || loop {
        if paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        match event::poll(Duration::from_millis(100)) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => break,
        }
        let msg = match event::read() {
            Ok(TermEvent::Key(key)) if key.kind == KeyEventKind::Press => Msg::Key(key),
            Ok(TermEvent::Resize(..)) => Msg::Redraw,
            Ok(_) => continue,
            Err(_) => break,
        };
        if tx.send(Input::Msg(msg)).is_err() {
            break;
        }
    });
}

fn spawn_tick_thread(tx: Sender<Input>) {
    thread::spawn(move || {
        while tx.send(Input::Msg(Msg::Tick)).is_ok() {
            thread::sleep(TICK);
        }
    });
}

/// Keeps the sudo timestamp fresh while the UI runs, so reconnecting hours later still works.
fn spawn_sudo_keepalive() {
    thread::spawn(|| loop {
        thread::sleep(SUDO_KEEPALIVE);
        let _ = Command::new(elevation_program())
            .args(["-n", "-v"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

/// Everything with side effects: the running daemon and the commands `App::update` asks for.
struct Runtime {
    tx: Sender<Input>,
    daemon_path: PathBuf,
    paused: Arc<AtomicBool>,
    daemon: Option<Daemon>,
    link: Option<StartInfo>,
    /// The user asked to stop while the daemon was still starting.
    stop_requested: bool,
    done: bool,
    quit_ticks: u32,
}

impl Runtime {
    fn handle(&mut self, input: Input, app: &mut App) -> Vec<Cmd> {
        match input {
            Input::Started(Ok((mut daemon, info))) => {
                if self.stop_requested {
                    daemon.stop();
                }
                self.daemon = Some(daemon);
                self.link = Some(info.clone());
                app.update(Msg::Started(Ok(info)))
            }
            Input::Started(Err(error)) => app.update(Msg::Started(Err(error))),
            Input::Msg(msg) => {
                match msg {
                    Msg::Exited { .. } => self.on_daemon_exit(),
                    Msg::Tick if app.quitting => {
                        self.quit_ticks += 1;
                        self.done |= self.quit_ticks > QUIT_PATIENCE_TICKS;
                    }
                    _ => {}
                }
                app.update(msg)
            }
        }
    }

    fn on_daemon_exit(&mut self) {
        self.daemon = None;
        self.stop_requested = false;
        if let Some(info) = self.link.take() {
            thread::spawn(move || adb::remove_forward(&info.serial, info.port));
        }
    }

    fn execute(&mut self, cmds: Vec<Cmd>, app: &mut App, terminal: &mut DefaultTerminal) {
        for cmd in cmds {
            match cmd {
                Cmd::RefreshDevices => {
                    let tx = self.tx.clone();
                    thread::spawn(move || {
                        let _ = tx.send(Input::Msg(Msg::Devices(adb::list_devices())));
                    });
                }
                Cmd::Connect { serial, settings } => {
                    self.stop_requested = false;
                    let (tx, path) = (self.tx.clone(), self.daemon_path.clone());
                    thread::spawn(move || {
                        let result = supervisor::start(&serial, &settings, &path, &tx);
                        let _ = tx.send(Input::Started(result));
                    });
                }
                Cmd::Disconnect => match self.daemon.as_mut() {
                    Some(daemon) => daemon.stop(),
                    None => self.stop_requested = true,
                },
                Cmd::SaveSettings(new_settings) => {
                    if let Err(error) = settings::save(&new_settings) {
                        app.update(Msg::Log(format!("could not save settings: {error}")));
                    }
                }
                Cmd::Reauth => self.reauthenticate(terminal),
                Cmd::Quit => self.done = true,
            }
        }
    }

    /// Hands the terminal to `sudo -v` for the password prompt, then takes it back.
    fn reauthenticate(&mut self, terminal: &mut DefaultTerminal) {
        self.paused.store(true, Ordering::Relaxed);
        thread::sleep(Duration::from_millis(200)); // let the input thread notice
        ratatui::restore();
        let ok = Command::new(elevation_program()).arg("-v").status().is_ok_and(|s| s.success());
        *terminal = ratatui::init();
        self.paused.store(false, Ordering::Relaxed);
        let _ = self.tx.send(Input::Msg(Msg::SudoRefreshed(ok)));
    }

    fn shutdown(&mut self) {
        if let Some(daemon) = self.daemon.as_mut() {
            daemon.stop();
        }
        if let Some(info) = self.link.take() {
            adb::remove_forward(&info.serial, info.port);
        }
    }
}
