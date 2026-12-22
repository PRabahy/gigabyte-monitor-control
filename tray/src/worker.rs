//! Background thread that owns the monitor connection.
//!
//! Every monitor operation takes 0.25–1.5 s, so the UI never talks to the monitor directly. It
//! sends [`Command`]s; the worker answers with [`Event`]s and wakes the main loop.
//! Repeated sets of the same setting that pile up while the worker is busy (a slider being dragged)
//! collapse into one write of the latest value.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use gigabyte_monitor_control::dashboard::Stat;
use gigabyte_monitor_control::features::{self, Code, Feature, Safety};
use gigabyte_monitor_control::{Error, Monitor};

use crate::sensors::Sensors;

/// How often the dashboard feed samples the sensors.
const SAMPLE_EVERY: Duration = Duration::from_secs(1);
/// Resend unchanged dashboard values this often, in case the monitor lost them (standby).
const RESEND_AFTER: Duration = Duration::from_secs(5);
/// While the monitor is unreachable, the feed retries the connection this often.
const RECONNECT_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Read one setting.
    Read(&'static str),
    /// Write a setting and read it back.
    Set(&'static str, u16),
    /// Start or stop feeding PC stats to the monitor's Dashboard overlay.
    Feed(bool),
    /// Turn the overlay off if it is being fed (its figures would freeze), then stop.
    Quit,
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
    /// The dashboard feed started (with the stats it sends) or stopped.
    Feed { on: bool, stats: Vec<Stat>, note: Option<String> },
    /// The latest readings, sent about once a second while feeding.
    Stats(Vec<(Stat, Option<i32>)>),
    /// The answer to [`Command::Quit`]; nothing follows.
    Stopped,
}

/// State of the dashboard feed while it runs.
struct Feed {
    sensors: Sensors,
    /// Monitor side prepared (overlay on, items shown/hidden to match the sensors).
    ready: bool,
    /// While not ready: don't try again before this.
    retry_at: Option<Instant>,
    pending: VecDeque<(Stat, Option<i32>)>,
    last_sample: Option<Instant>,
    sent: HashMap<Stat, (Option<i32>, Instant)>,
}

impl Feed {
    fn new() -> Self {
        Self { sensors: Sensors::new(), ready: false, retry_at: None, pending: VecDeque::new(), last_sample: None, sent: HashMap::new() }
    }

    /// How long until the feed has something to do.
    fn wait(&self) -> Duration {
        if !self.ready {
            return self.retry_at.map_or(Duration::ZERO, |t| t.saturating_duration_since(Instant::now()));
        }
        if !self.pending.is_empty() {
            return Duration::ZERO;
        }
        self.last_sample.map_or(Duration::ZERO, |t| SAMPLE_EVERY.saturating_sub(t.elapsed()))
    }

    /// The monitor side needs setting up (again), after `delay`.
    fn unprepare(&mut self, delay: Option<Duration>) {
        self.ready = false;
        self.pending.clear();
        self.retry_at = delay.map(|d| Instant::now() + d);
    }

    /// The next value to push, sampling the sensors when a new round is due.
    fn next(&mut self, send: &impl Fn(Event)) -> Option<(Stat, Option<i32>)> {
        if self.pending.is_empty() && self.wait().is_zero() {
            let readings = self.sensors.sample();
            self.last_sample = Some(Instant::now());
            for &(stat, value) in &readings {
                let stale = match self.sent.get(&stat) {
                    Some(&(v, at)) => v != value || at.elapsed() >= RESEND_AFTER,
                    None => true,
                };
                if stale {
                    self.pending.push_back((stat, value));
                }
            }
            send(Event::Stats(readings));
        }
        self.pending.pop_front()
    }

    /// Turn the overlay on and show exactly the items this PC can fill.
    fn prepare(&mut self, m: &mut Monitor, send: &impl Fn(Event)) -> Result<(), Error> {
        if m.get_e0(0x18)?.is_some_and(|v| v.current == 0) {
            m.set_e0_verified(0x18, 1)?;
        }
        send(Event::Value { name: "dashboard", value: Some((1, 1)) });
        let available = self.sensors.available();
        for stat in Stat::ALL {
            let want = available.contains(&stat) as u8;
            if let Some(v) = m.get_e0(stat.visibility_sub())?
                && v.current != want as u16
            {
                m.set_e0_verified(stat.visibility_sub(), want)?;
            }
        }
        self.ready = true;
        send(Event::Feed { on: true, stats: available, note: self.sensors.cpu_temp_note.clone() });
        Ok(())
    }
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
    let mut feed: Option<Feed> = None;
    let mut last_open: Option<Instant> = None;

    loop {
        if queue.is_empty() {
            // Block for UI commands; while feeding, wake up when the feed has work.
            let got = match feed.as_ref().map(Feed::wait) {
                None => match rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => return, // UI gone
                },
                Some(d) => match rx.recv_timeout(d) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
            };
            queue.extend(got);
        }
        // Pull in everything that arrived meanwhile and collapse duplicates.
        loop {
            match rx.try_recv() {
                Ok(c) => enqueue(&mut queue, c),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        // Feed switches take effect at once.
        while let Some(i) = queue.iter().position(|c| matches!(c, Command::Feed(_))) {
            let Some(Command::Feed(on)) = queue.remove(i) else { unreachable!() };
            match (on, feed.is_some()) {
                (true, false) => {
                    feed = Some(Feed::new());
                    // On from now, even if the monitor isn't ready for it yet.
                    send(Event::Feed { on: true, stats: Vec::new(), note: None });
                }
                (false, true) => {
                    feed = None;
                    send(Event::Feed { on: false, stats: Vec::new(), note: None });
                }
                _ => {}
            }
        }
        if queue.contains(&Command::Quit) {
            if let (Some(m), Some(_)) = (monitor.as_mut(), &feed) {
                let _ = m.set_e0_verified(0x18, 0);
            }
            send(Event::Stopped);
            return;
        }
        // Writes go ahead of pending reads so the UI feels immediate.
        let next = queue.iter().position(|c| matches!(c, Command::Set(..))).unwrap_or(0);
        let cmd = queue.remove(next);
        if cmd.is_none() && feed.is_none() {
            continue;
        }

        if cmd.is_some() {
            send(Event::Busy(true));
        }
        // Connect when needed; feed-only work retries at most every few seconds.
        if monitor.is_none() && (cmd.is_some() || last_open.is_none_or(|t| t.elapsed() >= RECONNECT_EVERY)) {
            last_open = Some(Instant::now());
            match Monitor::open_default(None) {
                Ok(mut m) => match (m.model(), m.firmware()) {
                    (Ok(model), Ok(firmware)) => {
                        send(Event::Connected { model, firmware });
                        monitor = Some(m);
                        if let Some(f) = feed.as_mut() {
                            f.retry_at = None;
                        }
                    }
                    (Err(e), _) | (_, Err(e)) => send(Event::Disconnected(e.to_string())),
                },
                Err(e) => send(Event::Disconnected(e.to_string())),
            }
        }
        let Some(m) = monitor.as_mut() else {
            if let Some(f) = feed.as_mut() {
                f.unprepare(Some(RECONNECT_EVERY)); // nothing to push to
            }
            if cmd.is_some() {
                send(Event::Busy(!queue.is_empty()));
            }
            continue;
        };

        let lost = match cmd {
            Some(Command::Read(name)) => read_one(m, name, &send),
            Some(Command::Set(name, value)) => set(m, name, value, &send),
            Some(Command::Feed(_) | Command::Quit) => None, // handled above
            None => feed.as_mut().and_then(|f| feed_step(f, m, &send)),
        };
        if let Some(e) = lost {
            send(Event::Disconnected(e.to_string()));
            monitor = None;
            if let Some(f) = feed.as_mut() {
                f.unprepare(None); // set the overlay up again after reconnecting
            }
        }
        if cmd.is_some() {
            send(Event::Busy(!queue.is_empty()));
        }
    }
}

/// One unit of dashboard work. Returns an error only when the connection is gone.
fn feed_step(f: &mut Feed, m: &mut Monitor, send: &impl Fn(Event)) -> Option<Error> {
    if !f.ready {
        if !f.wait().is_zero() {
            return None;
        }
        return match f.prepare(m, send) {
            Ok(()) => None,
            Err(e) if is_connection_error(&e) => Some(e),
            Err(e) => {
                // Busy or asleep: try again in a moment.
                send(Event::Warning(format!("Dashboard: {e}")));
                f.unprepare(Some(RECONNECT_EVERY));
                None
            }
        };
    }
    let (stat, value) = f.next(send)?;
    match m.push_dashboard(stat, value) {
        Ok(()) => {
            f.sent.insert(stat, (value, Instant::now()));
            None
        }
        Err(e) if is_connection_error(&e) => Some(e),
        Err(_) => None,
    }
}

/// Add a command, replacing a queued command it makes redundant.
fn enqueue(queue: &mut VecDeque<Command>, c: Command) {
    match &c {
        Command::Set(name, _) => queue.retain(|q| !matches!(q, Command::Set(n, _) if n == name)),
        Command::Read(name) => queue.retain(|q| !matches!(q, Command::Read(n) if n == name)),
        Command::Feed(_) => queue.retain(|q| !matches!(q, Command::Feed(_))),
        Command::Quit => {}
    }
    queue.push_back(c);
}

/// Whether an error means the USB connection itself is gone (reopen next time).
fn is_connection_error(e: &Error) -> bool {
    matches!(e, Error::Usb(_) | Error::NoDevice | Error::WrongDriver(_))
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
    use gigabyte_monitor_control::BridgeKind;
    use gigabyte_monitor_control::ddc;
    use gigabyte_monitor_control::usb::{DeviceInfo, UsbControl};
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A monitor that is busy (null replies) until `awake`. Its `E0` settings start at 1 and keep
    /// what is written to them.
    struct Sleepy {
        awake: Arc<AtomicBool>,
        values: HashMap<u8, u8>,
        asked: u8,
    }

    impl UsbControl for Sleepy {
        fn control_out(&mut self, _: u8, _: u8, _: u16, _: u16, d: &[u8], _: Duration) -> Result<usize, Error> {
            // 6E 51 84 03 E0 <sub> <value> sets, 6E 51 8x 01 E0 .. <sub> gets.
            if d[3] == 0x03 {
                self.values.insert(d[5], d[6]);
            } else {
                self.asked = *d.last().unwrap();
            }
            Ok(d.len())
        }
        fn control_in(&mut self, _: u8, _: u8, _: u16, _: u16, buf: &mut [u8], _: Duration) -> Result<usize, Error> {
            let v = *self.values.get(&self.asked).unwrap_or(&1);
            let mut r = if self.awake.load(Ordering::SeqCst) {
                vec![0x6F, 0x6E, 0x88, 0x02, 0, 0xFE, 1, 0, 1, 0, v, 0]
            } else {
                vec![0x6F, 0x6E, 0x80, 0xBE, 0, 0, 0, 0, 0, 0, 0, 0]
            };
            if r[2] == 0x88 {
                r[11] = ddc::checksum(ddc::HOST_VIRTUAL_ADDR, &r[1..11]);
            }
            buf.copy_from_slice(&r);
            Ok(r.len())
        }
    }

    #[test]
    fn feed_setup_is_retried_until_the_monitor_answers() {
        let awake = Arc::new(AtomicBool::new(false));
        let info = DeviceInfo { path: "test".into(), vid: 0x2109, pid: 0x8883 };
        let mut m = Monitor::with_transport(Box::new(Sleepy { awake: awake.clone(), values: HashMap::new(), asked: 0 }), BridgeKind::Via8883, info);
        let t = &mut m.timing;
        for d in [&mut t.write_to_read, &mut t.after_transaction, &mut t.busy_retry, &mut t.vcp_settle, &mut t.e0_settle, &mut t.dashboard_gap] {
            *d = Duration::ZERO;
        }
        let events = RefCell::new(Vec::new());
        let send = |e| events.borrow_mut().push(e);
        let mut f = Feed::new();

        assert!(feed_step(&mut f, &mut m, &send).is_none());
        assert!(!f.ready, "a failed setup must not count as done");
        assert!(!f.wait().is_zero(), "and must not be retried in a busy loop");
        assert!(matches!(events.borrow()[..], [Event::Warning(_)]));

        // Too early: nothing happens.
        assert!(feed_step(&mut f, &mut m, &send).is_none());
        assert_eq!(events.borrow().len(), 1);

        // Once due, setup runs again and completes.
        awake.store(true, Ordering::SeqCst);
        f.retry_at = None;
        assert!(feed_step(&mut f, &mut m, &send).is_none());
        assert!(f.ready);
        assert!(matches!(events.borrow()[1..], [Event::Value { name: "dashboard", .. }, Event::Feed { on: true, .. }]));
    }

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
