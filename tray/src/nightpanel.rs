//! The panel's rows for Windows' Night light: on/off, strength and schedule.

use std::time::{Duration, Instant};

use eframe::egui;

use crate::nightlight::{self, Change, NightLight, PREVIEW_HOLD, PREVIEW_STEP, Schedule, Time};

pub struct NightPanel {
    /// `None`: not available.
    now: Option<NightLight>,
    /// Strength picked on the slider. Passed on to Windows by `poll`, as its own slider does it:
    /// preview on, the values, preview off. `None` when all that is done.
    wanted: Option<u8>,
    /// The slider is held.
    dragging: bool,
    /// The preview is on, with this value passed on.
    preview: Option<Option<u8>>,
    /// When Windows was last told something.
    sent: Instant,
    /// Read the settings again at these times: Windows follows a new schedule a moment later.
    rereads: Vec<Instant>,
}

impl NightPanel {
    pub fn new() -> Self {
        Self { now: nightlight::read(), wanted: None, dragging: false, preview: None, sent: Instant::now(), rereads: Vec::new() }
    }

    pub fn available(&self) -> bool {
        self.now.is_some()
    }

    pub fn refresh(&mut self) {
        self.now = nightlight::read();
    }

    /// The next step towards showing `wanted`, and how long to wait for it.
    fn step(&self) -> Option<(Change, Duration)> {
        let v = self.wanted?;
        match self.preview {
            None => Some((Change::Preview(true), Duration::ZERO)),
            Some(shown) if shown != Some(v) => Some((Change::Strength(v), PREVIEW_STEP)),
            Some(_) if !self.dragging => Some((Change::Preview(false), PREVIEW_HOLD)),
            Some(_) => None,
        }
    }

    fn take(&mut self, c: Change) -> Result<(), String> {
        match c {
            Change::Preview(true) => self.preview = Some(None),
            Change::Strength(v) => self.preview = Some(Some(v)),
            _ => (self.preview, self.wanted) = (None, None),
        }
        let r = self.set(c);
        if r.is_err() {
            (self.preview, self.wanted) = (None, None); // don't keep trying
        }
        r
    }

    /// When `poll` has something to do next.
    pub fn wake(&self) -> Option<Instant> {
        self.rereads.iter().copied().chain(self.step().map(|(_, wait)| self.sent + wait)).min()
    }

    /// Do what is due. Also needed while the panel is hidden.
    pub fn poll(&mut self, now: Instant) -> Result<(), String> {
        let before = self.rereads.len();
        self.rereads.retain(|t| *t > now);
        if self.rereads.len() < before {
            self.refresh();
        }
        match self.step() {
            Some((c, wait)) if now >= self.sent + wait => self.take(c),
            _ => Ok(()),
        }
    }

    /// The panel is going away, and the slider with it.
    pub fn release(&mut self) {
        self.dragging = false;
    }

    /// Do all that is left at once: the app is about to exit.
    pub fn finish(&mut self) -> Result<(), String> {
        self.release();
        while let Some((c, _)) = self.step() {
            self.take(c)?;
        }
        Ok(())
    }

    fn set(&mut self, c: Change) -> Result<(), String> {
        let r = nightlight::set(c);
        self.refresh();
        self.sent = Instant::now();
        self.rereads = [1, 3].map(|s| self.sent + Duration::from_secs(s)).to_vec();
        r
    }

    /// The rows, for a two-column grid. `Err` holds a message for the user.
    pub fn rows(&mut self, ui: &mut egui::Ui) -> Result<(), String> {
        let Some(night) = self.now else { return Ok(()) };
        ui.label("Night light");
        let mut on = night.on;
        ui.add(egui::Checkbox::without_text(&mut on)).on_hover_text(
            "Windows' warmer colors for the evening. With a schedule, this lasts until its next change.",
        );
        ui.end_row();
        if on != night.on {
            self.set(Change::On(on))?;
        }

        ui.label("    Strength");
        let mut v = self.wanted.unwrap_or(night.strength);
        let r = ui.add(egui::Slider::new(&mut v, 0..=100));
        ui.end_row();
        if r.changed() {
            self.wanted = Some(v);
        }
        self.dragging = r.dragged();
        if let Some((_, wait)) = self.step() {
            ui.ctx().request_repaint_after(wait);
        }

        ui.label("    Schedule");
        let name = |s| match s {
            Schedule::Off => "Off",
            Schedule::Sun => "Sunset to sunrise",
            Schedule::Hours => "Set hours",
        };
        let mut schedule = night.schedule;
        egui::ComboBox::from_id_salt("night-schedule").selected_text(name(schedule)).width(140.0).show_ui(ui, |ui| {
            for s in [Schedule::Off, Schedule::Sun, Schedule::Hours] {
                // Without a known location Windows has no sunset to go by.
                if s != Schedule::Sun || night.sun.is_some() || night.schedule == s {
                    ui.selectable_value(&mut schedule, s, name(s));
                }
            }
        });
        ui.end_row();
        if schedule != night.schedule {
            self.set(Change::Schedule(schedule))?;
        }

        match (night.schedule, night.sun) {
            (Schedule::Sun, Some((from, until))) => {
                ui.label("");
                ui.weak(format!("{} – {}", nightlight::clock(from), nightlight::clock(until)));
                ui.end_row();
            }
            (Schedule::Hours, _) => {
                let (mut from, mut until) = night.hours;
                ui.label("");
                ui.horizontal(|ui| {
                    time_picker(ui, "night-from", &mut from);
                    ui.label("–");
                    time_picker(ui, "night-until", &mut until);
                });
                ui.end_row();
                if (from, until) != night.hours {
                    self.set(Change::Hours(from, until))?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// A drop-down of times in 15-minute steps, plus the current one.
fn time_picker(ui: &mut egui::Ui, id: &str, t: &mut Time) {
    let was = *t;
    egui::ComboBox::from_id_salt(id).selected_text(nightlight::clock(was)).width(80.0).show_ui(ui, |ui| {
        let mut times: Vec<Time> = (0..96).map(|q| Time { hour: q / 4, minute: q % 4 * 15 }).collect();
        if !times.contains(&was) {
            times.push(was);
            times.sort_by_key(|t| (t.hour, t.minute));
        }
        // Start the list at the current time: when it wasn't shown just before, scroll there. (Its
        // first frame only measures, so allow two.)
        let (id, frame) = (egui::Id::unique((id, "shown")), ui.ctx().cumulative_frame_nr());
        let (first, last) = ui.data(|d| d.get_temp::<(u64, u64)>(id)).unwrap_or((0, 0));
        let first = if last + 1 >= frame { first } else { frame };
        ui.data_mut(|d| d.insert_temp(id, (first, frame)));
        for x in times {
            let r = ui.selectable_value(t, x, nightlight::clock(x));
            if x == was && frame <= first + 1 {
                r.scroll_to_me(Some(egui::Align::Center));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    //! Uses the rows the way a person would, with a pointer and what is on screen.
    use super::*;
    use egui::{Event, PointerButton, Pos2, Rect, Shape, pos2, vec2};

    struct Screen {
        ctx: egui::Context,
        panel: NightPanel,
        texts: Vec<(String, Rect)>,
        time: f64,
    }

    fn collect(s: &Shape, clip: Rect, out: &mut Vec<(String, Rect)>) {
        match s {
            Shape::Vec(v) => v.iter().for_each(|s| collect(s, clip, out)),
            Shape::Text(t) => {
                let r = Rect::from_min_size(t.pos, t.galley.size());
                if clip.contains(r.center()) {
                    out.push((t.galley.text().trim().to_string(), r));
                }
            }
            _ => {}
        }
    }

    impl Screen {
        fn new() -> Self {
            nightlight::tests::use_samples();
            let mut s = Self { ctx: egui::Context::default(), panel: NightPanel::new(), texts: vec![], time: 0.0 };
            s.settle();
            s
        }

        fn frame(&mut self, events: Vec<Event>) {
            let due = self.panel.wake().unwrap_or(self.panel.sent);
            self.panel.poll(due).unwrap(); // as if time had passed
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(340.0, 780.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let panel = &mut self.panel;
            let mut out = self.ctx.run_ui(input, |ui| {
                egui::Grid::new("g").num_columns(2).show(ui, |ui| panel.rows(ui).unwrap());
            });
            out.textures_delta.clear(); // nothing is painted here
            self.texts.clear();
            for s in &out.shapes {
                collect(&s.shape, s.clip_rect, &mut self.texts);
            }
        }

        fn settle(&mut self) {
            for _ in 0..8 {
                self.frame(vec![]);
            }
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            let e = Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            self.frame(vec![Event::PointerMoved(pos), e]);
        }

        fn click(&mut self, pos: Pos2) {
            self.frame(vec![Event::PointerMoved(pos)]);
            self.button(pos, true);
            self.button(pos, false);
            self.settle();
        }

        /// Where a text is; the last one drawn, as pop-ups come on top.
        fn find(&self, text: &str) -> Rect {
            let found = self.texts.iter().rev().find(|(t, _)| t == text);
            found.unwrap_or_else(|| panic!("no {text:?} in {:?}", self.texts)).1
        }

        fn click_text(&mut self, text: &str) {
            self.click(self.find(text).center());
        }

        /// What Windows' settings are now.
        fn stored(&self) -> NightLight {
            nightlight::read().unwrap()
        }
    }

    fn clock(hour: u8, minute: u8) -> String {
        nightlight::clock(Time { hour, minute })
    }

    #[test]
    fn checkbox_switches_it_off_and_on() {
        let mut s = Screen::new();
        let was = s.stored();
        let at = pos2(s.find("Sunset to sunrise").left(), s.find("Night light").center().y);
        s.click(at);
        assert_eq!(s.stored(), NightLight { on: false, ..was });
        s.click(at);
        assert_eq!(s.stored(), was);
    }

    #[test]
    fn strength_is_previewed_while_dragging() {
        let mut s = Screen::new();
        let was = s.stored();
        let y = s.find("Strength").center().y;
        let (left, right) = (s.find("Sunset to sunrise").left(), s.find("53").left());
        let at = |f: f32| pos2(left + (right - left) * f, y);
        s.button(at(0.5), true);
        for f in [0.4, 0.3, 0.2, 0.2, 0.2] {
            s.frame(vec![Event::PointerMoved(at(f))]);
        }
        assert!(nightlight::tests::previewing(), "until released");
        assert!((5..35).contains(&s.stored().strength), "{:?}", s.stored());
        s.button(at(0.2), false);
        s.settle();
        assert!(!nightlight::tests::previewing());
        let now = s.stored();
        assert!((5..35).contains(&now.strength), "{now:?}");
        assert_eq!(now, NightLight { strength: now.strength, ..was });
        s.find(&now.strength.to_string());
    }

    #[test]
    fn a_preview_ends_when_the_panel_closes_or_the_app_quits() {
        for quit in [false, true] {
            nightlight::tests::use_samples();
            let mut p = NightPanel::new();
            (p.wanted, p.dragging) = (Some(20), true);
            while let Some((_, wait)) = p.step() {
                p.poll(p.sent + wait).unwrap();
            }
            assert!(nightlight::tests::previewing());
            assert!(p.wake().is_none_or(|t| t > p.sent + PREVIEW_HOLD), "nothing to do while it is held still");
            p.wanted = Some(30);
            if quit {
                p.finish().unwrap();
            } else {
                p.release();
                for _ in 0..2 {
                    p.poll(p.sent + PREVIEW_HOLD).unwrap();
                }
            }
            assert!(!nightlight::tests::previewing());
            assert_eq!(nightlight::read().unwrap().strength, 30);
            assert!(p.step().is_none());
        }
    }

    #[test]
    fn schedule_and_hours_can_be_picked() {
        let mut s = Screen::new();
        let was = s.stored();
        s.find(&format!("{} – {}", clock(18, 30), clock(6, 0)));

        s.click_text("Sunset to sunrise");
        s.click_text("Set hours");
        assert_eq!(s.stored(), NightLight { schedule: Schedule::Hours, ..was });

        // The list opens at the current time, so a neighbor is in view without scrolling.
        s.click_text(&clock(21, 0));
        s.click_text(&clock(21, 30));
        let hours = (Time { hour: 21, minute: 30 }, Time { hour: 7, minute: 0 });
        assert_eq!(s.stored(), NightLight { schedule: Schedule::Hours, hours, ..was });

        s.click_text("Set hours");
        s.click_text("Off");
        assert_eq!(s.stored(), NightLight { schedule: Schedule::Off, hours, ..was });
    }
}
