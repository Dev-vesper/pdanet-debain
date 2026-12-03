//! Starts and stops the privileged daemon and turns its output into messages.
//!
//! The daemon runs through `sudo -n` with all three standard streams piped. Closing its stdin
//! stops it, so a crashed or killed UI can never leave a root tunnel behind.

use crate::{
    adb,
    app::{Msg, StartInfo},
    settings::Settings,
};
use pdanet_linux::events::Event;
use std::{
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{ChildStdin, Command, Stdio},
    sync::mpsc::Sender,
    thread,
};

/// Everything the UI thread can receive. `Started` carries the daemon handle, which is not
/// plain data, so it bypasses the pure `App::update`.
pub enum Input {
    Msg(Msg),
    Started(Result<(Daemon, StartInfo), String>),
}

pub struct Daemon {
    stdin: Option<ChildStdin>,
}

impl Daemon {
    /// Asks the daemon to stop (`quit`, then closing stdin, which works on its own as well).
    pub fn stop(&mut self) {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(b"quit\n");
        }
    }
}

/// Program used to get root. Overridable for tests and for `doas`-style setups.
pub fn elevation_program() -> String {
    std::env::var("PDANET_SUDO").unwrap_or_else(|_| "sudo".to_owned())
}

fn forward_lines<R: io::Read + Send + 'static>(
    reader: R,
    tx: Sender<Input>,
    to_message: fn(String) -> Msg,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            if tx.send(Input::Msg(to_message(line))).is_err() {
                break;
            }
        }
    })
}

fn stdout_message(line: String) -> Msg {
    match Event::parse(&line) {
        Some(event) => Msg::Daemon(event),
        None => Msg::Log(line),
    }
}

fn spawn(daemon_path: &Path, args: &[String], tx: &Sender<Input>) -> io::Result<Daemon> {
    let mut child = Command::new(elevation_program())
        .arg("-n")
        .arg("--")
        .arg(daemon_path)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take();
    let out = forward_lines(child.stdout.take().expect("piped"), tx.clone(), stdout_message);
    let err = forward_lines(child.stderr.take().expect("piped"), tx.clone(), Msg::Log);
    let tx = tx.clone();
    thread::spawn(move || {
        let code = child.wait().ok().and_then(|status| status.code());
        let _ = out.join();
        let _ = err.join();
        let _ = tx.send(Input::Msg(Msg::Exited { code }));
    });
    Ok(Daemon { stdin })
}

/// Full start-up sequence: check the phone, forward the port, start the daemon.
pub fn start(
    serial: &str,
    settings: &Settings,
    daemon_path: &Path,
    tx: &Sender<Input>,
) -> Result<(Daemon, StartInfo), String> {
    let device = adb::list_devices()?
        .into_iter()
        .find(|device| device.serial == serial)
        .ok_or_else(|| format!("phone {serial} is not connected"))?;
    if let Some(hint) = device.hint() {
        return Err(format!("{}: {hint}", device.label()));
    }
    let port = adb::forward(serial)?;
    match spawn(daemon_path, &settings.daemon_args(port), tx) {
        Ok(daemon) => Ok((daemon, StartInfo { serial: serial.to_owned(), port })),
        Err(error) => {
            adb::remove_forward(serial, port);
            Err(format!("cannot start `{} {}`: {error}", elevation_program(), daemon_path.display()))
        }
    }
}
