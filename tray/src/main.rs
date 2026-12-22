//! Tray app for Gigabyte monitors: click the tray icon for a flyout panel with the everyday
//! settings. Clicking elsewhere or pressing Esc hides it again.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cputemp;
mod display;
mod icon;
mod instance;
mod nightlight;
mod nightpanel;
mod sensors;
mod win;
mod worker;

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui;
use gigabyte_monitor_control::features;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use gigabyte_monitor_control::dashboard::Stat;
use worker::{Command, Event};

/// Settings shown in the panel, in the order they are read when it opens.
const SHOWN: &[&str] = &[
    "brightness",
    "contrast",
    "picture-mode",
    "black-eq",
    "low-blue-light",
    "overdrive",
    "refresh-overlay",
    "crosshair",
    "input",
    "kvm",
    "kvm-enabled",
    "dashboard",
    "dashboard-location",
    "hdr",
];

const INPUTS: &[(u16, &str)] = &[(0, "HDMI 1"), (1, "HDMI 2"), (2, "DP")];

fn main() -> eframe::Result {
    // `--hdr [on|off]` and `--refresh [hz]`: Windows' display settings for the monitor, without
    // the UI (finds it as the only Gigabyte display).
    let args: Vec<String> = std::env::args().collect();
    let arg_after = |flag: &str| args.iter().position(|a| a == flag).map(|i| args.get(i + 1).cloned());
    if let Some(v) = arg_after("--hdr") {
        match v.as_deref() {
            Some(s @ ("on" | "off")) => match display::set_hdr(None, s == "on") {
                Ok(()) => println!("HDR switched {s}"),
                Err(e) => println!("error: {e}"),
            },
            _ => println!("{:?}", display::hdr(None)),
        }
        return Ok(());
    }
    if let Some(v) = arg_after("--refresh") {
        match v.and_then(|s| s.parse::<u32>().ok()) {
            Some(hz) => match display::set_refresh(None, hz) {
                Ok(()) => println!("refresh rate set to {hz} Hz"),
                Err(e) => println!("error: {e}"),
            },
            None => println!("{:?}", display::refresh(None)),
        }
        return Ok(());
    }
    // `--night-light [on|off|strength <0-100>|schedule off|sunset|<21:00-7:00>]`
    if let Some(i) = args.iter().position(|a| a == "--night-light") {
        let rest: Vec<&str> = args[i + 1..].iter().map(String::as_str).collect();
        if !rest.is_empty() {
            match nightlight::parse_args(&rest) {
                Some(changes) => {
                    if let Err(e) = nightlight::set_all(&changes) {
                        println!("error: {e}");
                    }
                }
                None => println!("error: expected on, off, strength <0-100> or schedule off|sunset|<21:00-7:00>"),
            }
        }
        println!("{:?}", nightlight::read());
        return Ok(());
    }
    if std::env::args().any(|a| a == "--print-sensors") {
        let mut s = sensors::Sensors::new();
        println!("available: {:?}", s.available());
        if let Some(note) = &s.cpu_temp_note {
            println!("{note}");
        }
        for _ in 0..3 {
            std::thread::sleep(Duration::from_secs(1));
            let line: Vec<String> = s
                .sample()
                .into_iter()
                .map(|(st, v)| format!("{} {}", st.label(), v.map_or("n/a".into(), |v| format!("{v} {}", st.unit()))))
                .collect();
            println!("{}", line.join(" | "));
        }
        return Ok(());
    }
    // The app may run as administrator (for CPU temperature), so never load DLLs from PATH or
    // the working directory: only the app's folder, System32 and explicit full paths.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, SetDefaultDllDirectories,
        };
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
    }
    // `--background`: start in the tray without opening the panel (used by the logon task).
    let background = std::env::args().any(|a| a == "--background");
    // Already running? Then that copy opens its panel instead.
    if !instance::claim(!background) {
        return Ok(());
    }
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Gigabyte Monitor Control")
            .with_inner_size([340.0, 780.0])
            .with_resizable(false)
            .with_decorations(false)
            .with_window_level(egui::WindowLevel::AlwaysOnTop)
            .with_taskbar(false),
        ..Default::default()
    };
    if background {
        // eframe always shows the window after its first frame; do that off-screen, and
        // `logic` hides it right after. Opening it from the tray moves it into place.
        options.viewport = options.viewport.with_position([-32000.0, -32000.0]);
    }
    eframe::run_native(
        "gigabyte-monitor-control",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, background)?))),
    )
}

#[derive(Default, Clone, Copy)]
struct Setting {
    /// Last value read from (or confirmed by) the monitor.
    value: Option<u16>,
    max: u16,
    /// `Some(false)` once the monitor said it does not have this setting.
    supported: Option<bool>,
    /// Value the user picked that the monitor has not confirmed yet.
    desired: Option<u16>,
}

impl Setting {
    fn shown(&self) -> Option<u16> {
        self.desired.or(self.value)
    }
}

/// An action that needs a second click.
#[derive(Clone, Copy, PartialEq)]
enum Confirm {
    Input(u16),
    Kvm,
}

/// A line shown at the top of the panel.
struct Message {
    text: String,
    /// When it goes away; `None` stays until the monitor connects.
    until: Option<Instant>,
}

/// How long a warning stays up.
const WARNING_FOR: Duration = Duration::from_secs(10);
/// Quit anyway if the monitor takes longer than this to turn its dashboard off.
const QUIT_TIMEOUT: Duration = Duration::from_secs(8);

struct App {
    /// `None` once quitting.
    tray: Option<TrayIcon>,
    quit_id: MenuId,
    open_id: MenuId,
    tray_rx: Receiver<TrayIconEvent>,
    menu_rx: Receiver<MenuEvent>,
    /// Another start of the app asked this one to open.
    open_rx: Receiver<()>,
    cmd: Sender<Command>,
    events: Receiver<Event>,
    hwnd: Option<win::Hwnd>,

    settings: HashMap<&'static str, Setting>,
    monitor: Option<String>,
    busy: bool,
    message: Option<Message>,
    confirm: Option<Confirm>,

    placed: bool,
    was_focused: bool,
    hidden_at: Option<Instant>,

    /// Dashboard feed running, the stats it sends, and the latest readings.
    feed: bool,
    feed_stats: Vec<Stat>,
    feed_note: Option<String>,
    readings: Vec<(Stat, Option<i32>)>,
    /// Whether the startup check "overlay already on, so start feeding" has happened.
    feed_autostart_checked: bool,
    /// The monitor's model name, to find its display in Windows.
    model: Option<String>,
    /// Windows' HDR state for the monitor's display (`None`: not found).
    win_hdr: Option<display::HdrState>,
    /// Windows' refresh rate for the monitor's display and the rates it offers.
    win_refresh: Option<display::Refresh>,
    night: nightpanel::NightPanel,
    /// A Windows display change (HDR or refresh rate) is in progress.
    display_busy: bool,
    display_tx: Sender<Result<(), String>>,
    display_rx: Receiver<Result<(), String>>,
    /// Ask the monitor for its HDR state again at these times (it follows Windows' switch with a
    /// delay).
    hdr_rereads: Vec<Instant>,
    /// Started with `--background` (at logon): keep the panel closed until asked.
    background: bool,
    background_hidden: bool,
    /// Until the monitor has told us whether its dashboard is on, ask again at this time (it
    /// may be asleep or on the other KVM input when the app starts).
    autostart_retry: Instant,
}

const AUTOSTART_RETRY: Duration = Duration::from_secs(15);

const LOCKED_HINT: &str = "Locked because HDR is enabled (see Windows → HDR)";

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        background: bool,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let ctx = cc.egui_ctx.clone();

        let menu = Menu::new();
        let open = MenuItem::new("Open", true, None);
        let quit = MenuItem::new("Quit", true, None);
        menu.append_items(&[&open, &quit])?;
        let tray = TrayIconBuilder::new()
            .with_icon(tray_icon::Icon::from_rgba(icon::rgba(), icon::SIZE, icon::SIZE)?)
            .with_tooltip("Gigabyte Monitor Control")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;

        // Tray and menu events arrive on the UI thread's message loop; forward them and wake
        // `logic`, which eframe calls even while the window is hidden.
        let (tray_tx, tray_rx) = mpsc::channel();
        let c = ctx.clone();
        TrayIconEvent::set_event_handler(Some(move |e| {
            let _ = tray_tx.send(e);
            c.request_repaint();
        }));
        let (menu_tx, menu_rx) = mpsc::channel();
        let c = ctx.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e| {
            let _ = menu_tx.send(e);
            c.request_repaint();
        })));

        let c = ctx.clone();
        let (cmd, events) = worker::spawn(move || c.request_repaint());

        let (open_tx, open_rx) = mpsc::channel();
        let c = ctx.clone();
        instance::on_open_request(move || {
            let _ = open_tx.send(());
            c.request_repaint();
        });
        let resume_dashboard = instance::take_dashboard();

        let hwnd = win::from_handle(cc);
        if let Some(h) = hwnd {
            win::round_corners(h);
        }

        let (display_tx, display_rx) = mpsc::channel();
        let app = Self {
            tray: Some(tray),
            quit_id: quit.id().clone(),
            open_id: open.id().clone(),
            tray_rx,
            menu_rx,
            open_rx,
            cmd,
            events,
            hwnd,
            settings: HashMap::new(),
            monitor: None,
            busy: true,
            message: None,
            confirm: None,
            placed: false,
            was_focused: false,
            hidden_at: None,
            feed: resume_dashboard,
            feed_stats: Vec::new(),
            feed_note: None,
            readings: Vec::new(),
            feed_autostart_checked: resume_dashboard,
            model: None,
            win_hdr: display::hdr(None),
            win_refresh: display::refresh(None),
            night: nightpanel::NightPanel::new(),
            display_busy: false,
            display_tx,
            display_rx,
            hdr_rereads: Vec::new(),
            background,
            background_hidden: false,
            autostart_retry: Instant::now() + AUTOSTART_RETRY,
        };
        if resume_dashboard {
            let _ = app.cmd.send(Command::Feed(true));
        }
        app.read_all();
        Ok(app)
    }

    fn read_all(&self) {
        for &name in SHOWN {
            let _ = self.cmd.send(Command::Read(name));
        }
    }

    fn set(&mut self, name: &'static str, value: u16) {
        self.settings.entry(name).or_default().desired = Some(value);
        let _ = self.cmd.send(Command::Set(name, value));
    }

    fn show(&mut self) {
        if let Some(h) = self.hwnd {
            win::show(h);
        }
        self.read_windows_display();
        self.read_all();
    }

    fn hide(&mut self) {
        if let Some(h) = self.hwnd {
            win::hide(h);
        }
        self.hidden_at = Some(Instant::now());
        self.night.release();
        self.was_focused = false;
        self.confirm = None;
    }

    fn warn(&mut self, text: String) {
        self.message = Some(Message { text, until: Some(Instant::now() + WARNING_FOR) });
    }

    /// Leave cleanly: figures nobody updates any more shouldn't stay on the monitor.
    fn quit(&mut self) {
        if self.tray.take().is_none() {
            return; // already quitting
        }
        self.hide();
        let _ = self.night.finish();
        instance::release();
        if self.feed {
            instance::remember_dashboard();
        }
        let _ = self.cmd.send(Command::Quit); // answered with `Event::Stopped`
        std::thread::spawn(|| {
            std::thread::sleep(QUIT_TIMEOUT);
            std::process::exit(0);
        });
    }

    fn toggle(&mut self) {
        let visible = self.hwnd.is_none_or(win::is_visible);
        // A click on the tray icon first takes focus away, which already hid the panel.
        let just_hidden = self.hidden_at.is_some_and(|t| t.elapsed() < Duration::from_millis(400));
        if visible {
            self.hide();
        } else if !just_hidden {
            self.show();
        }
    }

    fn handle_events(&mut self) {
        while let Ok(r) = self.display_rx.try_recv() {
            self.display_busy = false;
            self.read_windows_display();
            match r {
                Ok(()) => {
                    // The monitor re-syncs and changes mode a few seconds later.
                    let now = Instant::now();
                    self.hdr_rereads = [2, 4, 7].map(|s| now + Duration::from_secs(s)).to_vec();
                }
                Err(e) => self.warn(e),
            }
        }
        let now = Instant::now();
        let before = self.hdr_rereads.len();
        self.hdr_rereads.retain(|t| *t > now);
        if self.hdr_rereads.len() < before {
            let _ = self.cmd.send(Command::Read("hdr"));
        }
        if let Err(e) = self.night.poll(now) {
            self.warn(e);
        }
        while let Ok(e) = self.events.try_recv() {
            match e {
                Event::Connected { model, firmware } => {
                    self.monitor = Some(format!("{model}  ·  F{firmware:02}"));
                    self.model = Some(model);
                    self.read_windows_display();
                    self.message = None;
                }
                Event::Disconnected(msg) => {
                    self.monitor = None;
                    self.message = Some(Message { text: msg, until: None });
                }
                Event::Value { name, value } => {
                    if name == "dashboard" && !self.feed_autostart_checked {
                        // The overlay is already on: it has nothing to show unless we feed it.
                        self.feed_autostart_checked = true;
                        if value.is_some_and(|(v, _)| v == 1) {
                            let _ = self.cmd.send(Command::Feed(true));
                        }
                    }
                    let s = self.settings.entry(name).or_default();
                    match value {
                        Some((v, max)) => {
                            s.value = Some(v);
                            s.max = max;
                            s.supported = Some(true);
                        }
                        None => s.supported = Some(false),
                    }
                }
                Event::SetDone { name, result } => {
                    let s = self.settings.entry(name).or_default();
                    match result {
                        Ok(v) => {
                            s.value = Some(v);
                            if s.desired == Some(v) {
                                s.desired = None;
                            }
                        }
                        Err(msg) => {
                            s.desired = None;
                            self.warn(msg);
                            let _ = self.cmd.send(Command::Read(name));
                        }
                    }
                }
                Event::Warning(msg) => self.warn(msg),
                Event::Busy(b) => self.busy = b,
                Event::Feed { on, stats, note } => {
                    self.feed = on;
                    self.feed_stats = stats;
                    self.feed_note = note;
                    if !on {
                        self.readings.clear();
                    }
                }
                Event::Stats(r) => self.readings = r,
                Event::Stopped => std::process::exit(0),
            }
        }
        while let Ok(e) = self.tray_rx.try_recv() {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                self.toggle();
            }
        }
        while self.open_rx.try_recv().is_ok() {
            self.show();
        }
        while let Ok(e) = self.menu_rx.try_recv() {
            if e.id == self.quit_id {
                self.quit();
            } else if e.id == self.open_id {
                self.show();
            }
        }
    }

    /// Drop a warning whose time is up, and come back for one that is still showing.
    fn expire_message(&mut self, ctx: &egui::Context) {
        if let Some(until) = self.message.as_ref().and_then(|m| m.until) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.message = None;
            } else {
                ctx.request_repaint_after(left);
            }
        }
    }

    // ---- widgets -------------------------------------------------------------------------

    fn get(&self, name: &str) -> Option<Setting> {
        self.settings.get(name).copied()
    }

    /// Label cell plus a placeholder while the value is unknown. Returns the setting when it can
    /// be edited; `None` hides unsupported settings entirely.
    fn row_start(&self, ui: &mut egui::Ui, name: &str, label: &str) -> Option<(u16, u16)> {
        let s = self.get(name).unwrap_or_default();
        if s.supported == Some(false) {
            return None;
        }
        if self.locked(name) {
            ui.add(egui::Label::new(egui::RichText::new(label).weak())).on_hover_text(LOCKED_HINT);
        } else {
            ui.label(label);
        }
        match s.shown() {
            Some(v) => Some((v, s.max)),
            None => {
                ui.weak("…");
                ui.end_row();
                None
            }
        }
    }

    /// The monitor is in HDR mode and its menu locks this setting.
    fn locked(&self, name: &str) -> bool {
        features::locked_by_hdr(name) && self.get("hdr").and_then(|s| s.value) == Some(1)
    }

    fn slider(&mut self, ui: &mut egui::Ui, name: &'static str, label: &str) {
        let Some((cur, max)) = self.row_start(ui, name, label) else { return };
        let mut v = cur;
        ui.add_enabled(!self.locked(name), egui::Slider::new(&mut v, 0..=max))
            .on_disabled_hover_text(LOCKED_HINT);
        ui.end_row();
        if v != cur {
            self.set(name, v);
        }
    }

    fn toggle_row(&mut self, ui: &mut egui::Ui, name: &'static str, label: &str) {
        let Some((cur, _)) = self.row_start(ui, name, label) else { return };
        let mut on = cur != 0;
        ui.add_enabled(!self.locked(name), egui::Checkbox::without_text(&mut on))
            .on_disabled_hover_text(LOCKED_HINT);
        ui.end_row();
        if on != (cur != 0) {
            self.set(name, on as u16);
        }
    }

    /// Segmented buttons for 0..=max, labelled by `label_of`.
    fn steps(&mut self, ui: &mut egui::Ui, name: &'static str, label: &str, label_of: fn(u16) -> String) {
        let Some((cur, max)) = self.row_start(ui, name, label) else { return };
        let mut v = cur;
        let enabled = !self.locked(name);
        ui.horizontal(|ui| {
            ui.add_enabled_ui(enabled, |ui| {
                for i in 0..=max.min(10) {
                    ui.selectable_value(&mut v, i, label_of(i));
                }
            })
            .response
            .on_disabled_hover_text(LOCKED_HINT);
        });
        ui.end_row();
        if v != cur {
            self.set(name, v);
        }
    }

    fn read_windows_display(&mut self) {
        self.win_hdr = display::hdr(self.model.as_deref());
        self.win_refresh = display::refresh(self.model.as_deref());
        self.night.refresh();
    }

    /// Run a Windows display change off the UI thread (the display re-syncs for a moment).
    fn change_display(&mut self, ctx: &egui::Context, f: impl FnOnce(Option<&str>) -> Result<(), String> + Send + 'static) {
        self.display_busy = true;
        let (tx, model, ctx) = (self.display_tx.clone(), self.model.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(f(model.as_deref()));
            ctx.request_repaint();
        });
    }

    /// Windows' "Use HDR" switch for this monitor.
    fn hdr_row(&mut self, ui: &mut egui::Ui) {
        let Some(state) = self.win_hdr.filter(|s| s.supported) else { return };
        ui.label("HDR");
        let mut on = state.on;
        let r = ui
            .add_enabled(!self.display_busy, egui::Checkbox::without_text(&mut on))
            .on_hover_text("Windows' \"Use HDR\" for this monitor. While it is on, the monitor locks \
                            contrast, black equalizer and low blue light.");
        ui.end_row();
        if r.changed() {
            self.change_display(ui.ctx(), move |m| display::set_hdr(m, on));
        }
    }

    /// Windows' refresh rate for this monitor.
    fn refresh_row(&mut self, ui: &mut egui::Ui) {
        let Some(rr) = self.win_refresh.clone() else { return };
        ui.label("Refresh rate");
        let mut v = rr.current;
        ui.add_enabled_ui(!self.display_busy, |ui| {
            egui::ComboBox::from_id_salt("refresh-rate")
                .selected_text(format!("{} Hz", rr.current))
                .width(120.0)
                .show_ui(ui, |ui| {
                    for &hz in rr.available.iter().rev() {
                        ui.selectable_value(&mut v, hz, format!("{hz} Hz"));
                    }
                });
        });
        ui.end_row();
        if v != rr.current {
            self.change_display(ui.ctx(), move |m| display::set_refresh(m, v));
        }
    }

    fn picture_mode(&mut self, ui: &mut egui::Ui) {
        let Some((cur, max)) = self.row_start(ui, "picture-mode", "Picture mode") else { return };
        let names = features::find("picture-mode").map(|f| f.values).unwrap_or(&[]);
        let name_of = |i: u16| match names.iter().find(|(n, _)| *n == i) {
            Some((_, s)) => pretty(s),
            None => format!("Mode {i}"),
        };
        let mut v = cur;
        egui::ComboBox::from_id_salt("picture-mode")
            .selected_text(name_of(cur))
            .width(120.0)
            .show_ui(ui, |ui| {
                for i in 0..=max {
                    ui.selectable_value(&mut v, i, name_of(i));
                }
            });
        ui.end_row();
        if v != cur {
            self.set("picture-mode", v);
        }
    }

    fn input_row(&mut self, ui: &mut egui::Ui) {
        let Some((cur, max)) = self.row_start(ui, "input", "Input") else { return };
        let mut v = cur;
        ui.horizontal(|ui| {
            for &(i, text) in INPUTS.iter().filter(|(i, _)| *i <= max) {
                ui.selectable_value(&mut v, i, text);
            }
        });
        ui.end_row();
        if v != cur {
            self.confirm = Some(Confirm::Input(v));
        }
    }

    fn confirm_box(&mut self, ui: &mut egui::Ui) {
        let Some(c) = self.confirm else { return };
        let text = match c {
            Confirm::Input(i) => format!(
                "Switch the monitor to {}? This screen goes dark if that input has no signal.",
                INPUTS.iter().find(|(n, _)| *n == i).map_or("?", |(_, s)| s)
            ),
            Confirm::Kvm => "Hand the monitor's USB hub (keyboard, mouse and this app's connection) \
                to the other computer? Switching back needs the monitor's KVM button."
                .to_string(),
        };
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(text);
            ui.horizontal(|ui| {
                if ui.button("Switch").clicked() {
                    match c {
                        Confirm::Input(i) => self.set("input", i),
                        Confirm::Kvm => {
                            let other = 1 - self.get("kvm").and_then(|s| s.value).unwrap_or(0).min(1);
                            self.set("kvm", other);
                        }
                    }
                    self.confirm = None;
                }
                if ui.button("Cancel").clicked() {
                    self.confirm = None;
                }
            });
        });
    }
}

impl App {
    fn dashboard_rows(&mut self, ui: &mut egui::Ui) {
        if self.get("dashboard").is_some_and(|s| s.supported == Some(false)) {
            return;
        }
        ui.label("PC stats on monitor");
        let mut on = self.feed;
        ui.checkbox(&mut on, "");
        ui.end_row();
        if on != self.feed {
            self.feed = on;
            let _ = self.cmd.send(Command::Feed(on));
            if !on {
                self.set("dashboard", 0);
            }
        }
        if self.feed {
            self.steps(ui, "dashboard-location", "Position", |i| if i == 0 { "Top".into() } else { "Bottom".into() });
            ui.label("");
            ui.weak(stats_line(&self.readings, &self.feed_stats));
            ui.end_row();
            if let Some(note) = &self.feed_note {
                ui.label("");
                ui.add(egui::Label::new(egui::RichText::new(note).small().weak()).wrap());
                ui.end_row();
            }
        }
    }
}

/// "CPU 12% 3.7 GHz · GPU 43 °C 4% 210 MHz 0 RPM"
fn stats_line(readings: &[(Stat, Option<i32>)], stats: &[Stat]) -> String {
    if readings.is_empty() {
        return if stats.is_empty() { "Starting…".into() } else { "Waiting for the first reading…".into() };
    }
    let get = |s: Stat| readings.iter().find(|(r, _)| *r == s).and_then(|(_, v)| *v);
    let mut cpu = Vec::new();
    if let Some(v) = get(Stat::CpuTemp) {
        cpu.push(format!("{v} °C"));
    }
    if let Some(v) = get(Stat::CpuUsage) {
        cpu.push(format!("{v}%"));
    }
    if let Some(v) = get(Stat::CpuClock) {
        cpu.push(format!("{:.1} GHz", v as f32 / 1000.0));
    }
    let mut gpu = Vec::new();
    if let Some(v) = get(Stat::GpuTemp) {
        gpu.push(format!("{v} °C"));
    }
    if let Some(v) = get(Stat::GpuUsage) {
        gpu.push(format!("{v}%"));
    }
    if let Some(v) = get(Stat::GpuClock) {
        gpu.push(format!("{v} MHz"));
    }
    if let Some(v) = get(Stat::GpuFan) {
        gpu.push(format!("{v} RPM"));
    }
    let mut parts = Vec::new();
    if !cpu.is_empty() {
        parts.push(format!("CPU {}", cpu.join(" ")));
    }
    if !gpu.is_empty() {
        parts.push(format!("GPU {}", gpu.join(" ")));
    }
    parts.join("\n")
}

fn pretty(s: &str) -> String {
    match s {
        "fps" => "FPS".into(),
        "rts-rpg" => "RTS/RPG".into(),
        "srgb" => "sRGB".into(),
        _ => {
            let mut c = s.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // `--background`: eframe shows the window once it has painted (after a frame or two);
        // hide it the moment it becomes visible.
        if self.background && !self.background_hidden {
            match self.hwnd {
                Some(h) if win::is_visible(h) => {
                    win::hide(h);
                    self.background_hidden = true;
                }
                Some(_) => ctx.request_repaint(),
                None => self.background_hidden = true,
            }
        }
        self.handle_events();
        self.expire_message(ctx);
        if let Some(next) = self.hdr_rereads.iter().copied().chain(self.night.wake()).min() {
            ctx.request_repaint_after(next.saturating_duration_since(Instant::now()));
        }
        if !self.feed_autostart_checked {
            let now = Instant::now();
            if now >= self.autostart_retry {
                let _ = self.cmd.send(Command::Read("dashboard"));
                self.autostart_retry = now + AUTOSTART_RETRY;
            }
            ctx.request_repaint_after(self.autostart_retry.saturating_duration_since(now));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.placed {
            if let Some(h) = self.hwnd
                && !self.background
            {
                win::show(h);
            }
            self.placed = true;
        }
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(false);
        if (self.was_focused && !focused) || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.hide();
            return;
        }
        self.was_focused = focused;

        // The frame below only covers the content; paint the rest of the window too.
        ui.painter().rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);
        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading(self.monitor.as_deref().unwrap_or("No monitor"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Refresh").clicked() {
                        self.read_all();
                    }
                    if self.busy {
                        ui.spinner();
                    }
                });
            });
            ui.separator();
            // Above the scroll area, so it can't be pushed out of view.
            if let Some(m) = &self.message {
                ui.add(egui::Label::new(egui::RichText::new(&m.text).small().color(ui.visuals().warn_fg_color)).wrap());
                if self.monitor.is_none() && ui.small_button("Retry").clicked() {
                    self.read_all();
                }
                ui.separator();
            }

            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.spacing_mut().slider_width = 120.0;
                // Grids don't allow add_space; pad the heading label itself instead.
                let heading = |ui: &mut egui::Ui, text: &str| {
                    ui.add(egui::Label::new(egui::RichText::new(format!("\n{text}")).strong()));
                    ui.end_row();
                };
                egui::Grid::new("settings").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    heading(ui, "Picture");
                    self.slider(ui, "brightness", "Brightness");
                    self.slider(ui, "contrast", "Contrast");
                    self.picture_mode(ui);
                    self.slider(ui, "black-eq", "Black equalizer");
                    self.slider(ui, "low-blue-light", "Low blue light");
                    heading(ui, "Gaming");
                    self.steps(ui, "overdrive", "Overdrive", |i| if i == 0 { "Off".into() } else { i.to_string() });
                    self.toggle_row(ui, "refresh-overlay", "Refresh rate overlay");
                    self.steps(ui, "crosshair", "Crosshair", |i| if i == 0 { "Off".into() } else { i.to_string() });
                    heading(ui, "Dashboard");
                    self.dashboard_rows(ui);
                    heading(ui, "Input");
                    self.input_row(ui);
                    if self.win_hdr.is_some_and(|s| s.supported) || self.win_refresh.is_some() || self.night.available() {
                        heading(ui, "Windows");
                        self.hdr_row(ui);
                        self.refresh_row(ui);
                        if let Err(e) = self.night.rows(ui) {
                            self.warn(e);
                        }
                    }
                });
                let kvm_on = self.get("kvm-enabled").and_then(|s| s.value) == Some(1);
                ui.add_space(6.0);
                if kvm_on
                    && self.get("kvm").and_then(|s| s.value).is_some()
                    && self.confirm.is_none()
                    && ui.button("Send keyboard and mouse to the other computer").clicked()
                {
                    self.confirm = Some(Confirm::Kvm);
                }
                self.confirm_box(ui);
            });
        });
    }
}
