//! Background thread that owns the monitor connection.
//!
//! Every monitor operation takes 0.25–1.5 s, so the UI never talks to the monitor directly. It
//! sends [`Command`]s; the worker answers with [`Event`]s and wakes the UI with `request_repaint`.
//! Repeated sets of the same setting that pile up while the worker is busy (a slider being dragged)
//! collapse into one write of the latest value.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::thread;

use gigabyte_monitor_control::features::{self, Code, Feature, Safety};
use gigabyte_monitor_control::{Error, Monitor};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Read one setting.
    Read(&'static str),
    /// Write a setting and read it back.
    Set(&'static str, u16),
}

#[derive(Debug, Clone)]
pub enum Event {
    Connected { model: String, firmware: u16 },
    Disconnected(String),
    /// Current value and maximum, or `None` when the monitor does not support the setting.
    Value { name: &'static str, value: Option<(u16, u16)> },
    /// A set finished. `Err` holds a user-facing message.
    SetDone { name: &'static str, result: Result<u16, String> },
    /// A read failed without losing the connection (busy, asleep, odd reply).
    Warning(String),
    Busy(bool),
}

pub fn spawn(wake: impl Fn() + Send + 'static) -> (Sender<Command>, Receiver<Event>) {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Command>();
    let (ev_tx, ev_rx) = std::sync::mpsc::channel::<Event>();
    thread::Builder::new()
        .name("monitor".into())
        .spawn(move || run(cmd_rx, ev_tx, wake))
        .expect("spawn monitor thread");
    (cmd_tx, ev_rx)
}

fn run(rx: Receiver<Command>, tx: Sender<Event>, wake: impl Fn()) {
    let send = |e: Event| {
        let _ = tx.send(e);
        wake();
    };
    let mut monitor: Option<Monitor> = None;
    let mut queue: VecDeque<Command> = VecDeque::new();

    loop {
        if queue.is_empty() {
            match rx.recv() {
                Ok(c) => queue.push_back(c),
                Err(_) => return, // UI gone
            }
        }
        // Pull in everything that arrived meanwhile and collapse duplicates.
        loop {
            match rx.try_recv() {
                Ok(c) => enqueue(&mut queue, c),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        // Writes go ahead of pending reads so the UI feels immediate.
        let next = queue.iter().position(|c| matches!(c, Command::Set(..))).unwrap_or(0);
        let Some(cmd) = queue.remove(next) else { continue };

        send(Event::Busy(true));
        if monitor.is_none() {
            match Monitor::open_default(None) {
                Ok(mut m) => match (m.model(), m.firmware()) {
                    (Ok(model), Ok(firmware)) => {
                        send(Event::Connected { model, firmware });
                        monitor = Some(m);
                    }
                    (Err(e), _) | (_, Err(e)) => send(Event::Disconnected(e.to_string())),
                },
                Err(e) => send(Event::Disconnected(e.to_string())),
            }
        }
        if let Some(m) = monitor.as_mut() {
            let lost = match cmd {
                Command::Read(name) => read_one(m, name, &send),
                Command::Set(name, value) => set(m, name, value, &send),
            };
            if let Some(e) = lost {
                send(Event::Disconnected(e.to_string()));
                monitor = None;
            }
        }
        send(Event::Busy(!queue.is_empty()));
    }
}

/// Add a command, replacing a queued command it makes redundant.
fn enqueue(queue: &mut VecDeque<Command>, c: Command) {
    match &c {
        Command::Set(name, _) => queue.retain(|q| !matches!(q, Command::Set(n, _) if n == name)),
        Command::Read(name) => queue.retain(|q| !matches!(q, Command::Read(n) if n == name)),
    }
    queue.push_back(c);
}

/// Whether an error means the USB connection itself is gone (reopen next time).
fn is_connection_error(e: &Error) -> bool {
    matches!(e, Error::Usb(_) | Error::NoDevice)
}

fn read(m: &mut Monitor, f: &Feature) -> Result<Option<(u16, u16)>, Error> {
    Ok(match f.code {
        Code::Vcp(c) => Some(m.get_vcp(c)?),
        Code::E0(s) => m.get_e0(s)?,
    }
    .map(|v| (v.current, v.max)))
}

fn read_one(m: &mut Monitor, name: &'static str, send: &impl Fn(Event)) -> Option<Error> {
    let f = features::find(name)?;
    match read(m, f) {
        Ok(value) => {
            send(Event::Value { name, value });
            None
        }
        Err(e) if is_connection_error(&e) => Some(e),
        // Busy, corrupt or odd reply: keep the old value in the UI.
        Err(e) => {
            send(Event::Warning(e.to_string()));
            None
        }
    }
}

fn set(m: &mut Monitor, name: &'static str, value: u16, send: &impl Fn(Event)) -> Option<Error> {
    let f = features::find(name)?;
    let result = match (f.code, f.safety) {
        // The control channel moves to the other computer: nothing to read back.
        (Code::E0(s), Safety::ControlLoss) => m.set_e0(s, value as u8).map(|_| value),
        (Code::E0(s), _) => m.set_e0_verified(s, value as u8).map(|v| v.current),
        (Code::Vcp(c), _) => m.set_vcp_verified(c, value).map(|v| v.current),
    };
    match result {
        Ok(v) => {
            send(Event::SetDone { name, result: Ok(v) });
            None
        }
        Err(e) if is_connection_error(&e) => {
            send(Event::SetDone { name, result: Err(e.to_string()) });
            Some(e)
        }
        Err(e) => {
            send(Event::SetDone { name, result: Err(e.to_string()) });
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enqueue_keeps_only_the_latest_set_per_setting() {
        let mut q = VecDeque::new();
        enqueue(&mut q, Command::Set("brightness", 10));
        enqueue(&mut q, Command::Set("contrast", 50));
        enqueue(&mut q, Command::Set("brightness", 20));
        enqueue(&mut q, Command::Read("brightness"));
        enqueue(&mut q, Command::Read("contrast"));
        enqueue(&mut q, Command::Read("brightness"));
        assert_eq!(
            Vec::from(q),
            vec![
                Command::Set("contrast", 50),
                Command::Set("brightness", 20),
                Command::Read("contrast"),
                Command::Read("brightness"),
            ]
        );
    }
}
