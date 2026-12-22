//! Windows' Night light (Settings → System → Display → Night light).
//!
//! Windows has no public API for it. Its Settings page keeps two values in the per-user "cloud
//! store" in the registry, and Windows applies a change to them right away. Each is a Microsoft
//! Bond "compact binary v1" document wrapping another one:
//!
//! ```text
//! outer: { 0: {..}, 1: { 0: uint64 Unix time of the change, 1: { 1: list<int8> = inner } } }
//! inner, state:    { 0: int32, present while on, 20: uint64 FILETIME of the change }
//! inner, settings: { 0: bool schedule on, 10: bool, present and false for "Set hours",
//!                    20: from {0: hour, 1: minute}, 30: until, 40: int16 color temperature in K,
//!                    50: sunset, 60: sunrise, 70: bool, present and true during a preview }
//! ```
//!
//! The Settings page's slider turns on the preview (70), writes the temperature about 20 times a
//! second while it is dragged, and turns the preview off when it is released; [`Change::Preview`]
//! is for doing the same. (While Night light is on, a new temperature shows without it too.)
//!
//! Worked out on Windows 11 build 26300. Fields this module doesn't know are kept, and a value is
//! only replaced if it could be decoded and encoded back to exactly the same bytes; otherwise
//! Night light counts as unavailable.

use std::ops::RangeInclusive;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    pub hour: u8,
    pub minute: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schedule {
    Off,
    /// Sunset to sunrise.
    Sun,
    /// The user's own hours.
    Hours,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NightLight {
    pub on: bool,
    /// 0 to 100, as on the Settings page's slider.
    pub strength: u8,
    pub schedule: Schedule,
    /// The user's own hours, kept while another schedule is chosen.
    pub hours: (Time, Time),
    /// Sunset and sunrise as Windows last worked them out (needs its location service).
    pub sun: Option<(Time, Time)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    On(bool),
    Strength(u8),
    Preview(bool),
    Schedule(Schedule),
    Hours(Time, Time),
}

// ---- the stored values --------------------------------------------------------------------------

const BOOL: u8 = 2;
const UINT64: u8 = 6;
const STRUCT: u8 = 10;
const LIST: u8 = 11;
const INT8: u8 = 14;
const INT16: u8 = 15;
const INT32: u8 = 16;

const MAGIC: [u8; 4] = [b'C', b'B', 1, 0];

/// Color temperature, in K, at strength 100 and 0.
const KELVIN: RangeInclusive<i64> = 1200..=6500;
/// What the Settings page shows for values never set.
const DEFAULT_HOURS: (Time, Time) = (Time { hour: 21, minute: 0 }, Time { hour: 7, minute: 0 });
const DEFAULT_STRENGTH: u8 = 48;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Field {
    id: u16,
    ty: u8,
    /// The encoded value; for a struct, its fields including the end marker.
    raw: Vec<u8>,
}

/// Fields of one struct, in ascending order of id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Fields(Vec<Field>);

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.data.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    fn done(&self) -> bool {
        self.at == self.data.len()
    }

    fn fields(&mut self, depth: u8) -> Option<Fields> {
        let mut out = Vec::new();
        loop {
            let head = self.byte()?;
            let ty = head & 0x1F;
            if ty == 0 {
                return (head == 0).then_some(Fields(out)); // end of the struct
            }
            let id = match head >> 5 {
                6 => self.byte()? as u16,
                7 => u16::from_le_bytes(self.take(2)?.try_into().ok()?),
                n => n as u16,
            };
            let start = self.at;
            self.skip(ty, depth)?;
            out.push(Field { id, ty, raw: self.data[start..self.at].to_vec() });
        }
    }

    /// Step over one value. `None` for types these documents don't use.
    fn skip(&mut self, ty: u8, depth: u8) -> Option<()> {
        match ty {
            BOOL | 3 | INT8 => {
                self.byte()?;
            }
            4..=UINT64 | INT16..=17 => {
                self.varint()?;
            }
            STRUCT if depth > 0 => {
                self.fields(depth - 1)?;
            }
            LIST if depth > 0 => {
                let of = self.byte()?;
                let n = self.varint()?;
                if n > self.data.len() as u64 {
                    return None;
                }
                for _ in 0..n {
                    self.skip(of, depth - 1)?;
                }
            }
            _ => return None,
        }
        Some(())
    }
}

fn varint(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
    out
}

impl Fields {
    /// The fields of a complete struct.
    fn parse(data: &[u8]) -> Option<Self> {
        let mut r = Reader::new(data);
        let f = r.fields(8)?;
        r.done().then_some(f)
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for f in &self.0 {
            match f.id {
                0..=5 => out.push((f.id as u8) << 5 | f.ty),
                6..=0xFF => out.extend([6 << 5 | f.ty, f.id as u8]),
                _ => {
                    out.push(7 << 5 | f.ty);
                    out.extend(f.id.to_le_bytes());
                }
            }
            out.extend(&f.raw);
        }
        out.push(0);
        out
    }

    fn get(&self, id: u16, ty: u8) -> Option<&[u8]> {
        self.0.iter().find(|f| f.id == id && f.ty == ty).map(|f| f.raw.as_slice())
    }

    fn number(&self, id: u16, ty: u8) -> Option<u64> {
        Reader::new(self.get(id, ty)?).varint()
    }

    fn remove(&mut self, id: u16) {
        self.0.retain(|f| f.id != id);
    }

    fn set(&mut self, id: u16, ty: u8, raw: Vec<u8>) {
        self.remove(id);
        let at = self.0.partition_point(|f| f.id < id);
        self.0.insert(at, Field { id, ty, raw });
    }

    /// A time of day. Zero parts are left out of the document.
    fn time(&self, id: u16) -> Option<Time> {
        let t = Fields::parse(self.get(id, STRUCT)?)?;
        let part = |i| t.get(i, INT8).map_or(0, |b| b[0]);
        let t = Time { hour: part(0), minute: part(1) };
        (t.hour < 24 && t.minute < 60).then_some(t)
    }

    fn set_time(&mut self, id: u16, t: Time) {
        let mut f = Fields::default();
        for (i, v) in [(0, t.hour), (1, t.minute)] {
            if v != 0 {
                f.set(i, INT8, vec![v]);
            }
        }
        self.set(id, STRUCT, f.encode());
    }
}

/// One stored value, unwrapped.
#[derive(Clone, Debug)]
struct Document {
    outer: Fields,
    changed: u64,
    inner: Fields,
}

impl Document {
    fn parse(data: &[u8]) -> Option<Self> {
        let outer = Fields::parse(data.strip_prefix(&MAGIC)?)?;
        let entry = Fields::parse(outer.get(1, STRUCT)?)?;
        let changed = entry.number(0, UINT64)?;
        let holder = Fields::parse(entry.get(1, STRUCT)?)?;
        let mut list = Reader::new(holder.get(1, LIST)?);
        if list.byte()? != INT8 {
            return None;
        }
        let n = list.varint()? as usize;
        let inner = Fields::parse(list.take(n)?.strip_prefix(&MAGIC)?)?;
        let doc = Self { outer, changed, inner };
        // Never write over something this code would not reproduce.
        (doc.encode()? == data).then_some(doc)
    }

    fn encode(&self) -> Option<Vec<u8>> {
        let inner = [&MAGIC[..], &self.inner.encode()].concat();
        let list = [&[INT8][..], &varint(inner.len() as u64), &inner].concat();
        let mut entry = Fields::parse(self.outer.get(1, STRUCT)?)?;
        let mut holder = Fields::parse(entry.get(1, STRUCT)?)?;
        holder.set(1, LIST, list);
        entry.set(0, UINT64, varint(self.changed));
        entry.set(1, STRUCT, holder.encode());
        let mut outer = self.outer.clone();
        outer.set(1, STRUCT, entry.encode());
        Some([&MAGIC[..], &outer.encode()].concat())
    }
}

fn decode(state: &Document, settings: &Document) -> NightLight {
    let s = &settings.inner;
    let strength = s.number(40, INT16).map_or(DEFAULT_STRENGTH, |z| {
        let kelvin = ((z >> 1) as i64) ^ -((z & 1) as i64); // zigzag
        let (min, max) = (*KELVIN.start(), *KELVIN.end());
        let k = kelvin.clamp(min, max);
        (((max - k) * 100 + (max - min) / 2) / (max - min)) as u8
    });
    NightLight {
        on: state.inner.get(0, INT32).is_some(),
        strength,
        schedule: match (s.get(0, BOOL), s.get(10, BOOL)) {
            (Some([1]), Some([0])) => Schedule::Hours,
            (Some([1]), _) => Schedule::Sun,
            _ => Schedule::Off,
        },
        hours: (s.time(20).unwrap_or(DEFAULT_HOURS.0), s.time(30).unwrap_or(DEFAULT_HOURS.1)),
        sun: s.time(50).zip(s.time(60)),
    }
}

/// Seconds between the FILETIME epoch (1601) and the Unix one.
const FILETIME_OFFSET: u64 = 11_644_473_600;

/// Edit the document `c` is about, dated `now` (Unix time).
fn apply(c: Change, state: &mut Document, settings: &mut Document, now: u64) {
    let s = &mut settings.inner;
    match c {
        Change::On(on) => {
            if on {
                state.inner.set(0, INT32, vec![0]);
            } else {
                state.inner.remove(0);
            }
            state.inner.set(20, UINT64, varint((now + FILETIME_OFFSET) * 10_000_000));
        }
        Change::Strength(p) => {
            let kelvin = KELVIN.end() - (KELVIN.end() - KELVIN.start()) * p.min(100) as i64 / 100;
            s.set(40, INT16, varint((kelvin as u64) << 1)); // zigzag of a positive number
        }
        Change::Preview(true) => s.set(70, BOOL, vec![1]),
        Change::Preview(false) => s.remove(70),
        Change::Schedule(kind) => {
            match kind {
                Schedule::Off => s.remove(0),
                _ => s.set(0, BOOL, vec![1]),
            }
            match kind {
                Schedule::Off => {}
                Schedule::Sun => s.remove(10),
                Schedule::Hours => s.set(10, BOOL, vec![0]),
            }
        }
        Change::Hours(from, until) => {
            s.set_time(20, from);
            s.set_time(30, until);
        }
    }
    let doc = if matches!(c, Change::On(_)) { state } else { settings };
    // Windows ignores a change that isn't newer than the stored one.
    doc.changed = now.max(doc.changed + 1);
}

// ---- the registry -------------------------------------------------------------------------------

/// Tests work on a copy in memory and never touch the real settings.
#[cfg(test)]
pub mod store {
    use std::cell::RefCell;
    use std::collections::HashMap;

    thread_local!(static VALUES: RefCell<HashMap<String, Vec<u8>>> = RefCell::default());

    pub fn load(name: &str) -> Option<Vec<u8>> {
        VALUES.with_borrow(|v| v.get(name).cloned())
    }
    pub fn save(name: &str, data: &[u8]) -> Result<(), String> {
        VALUES.with_borrow_mut(|v| v.insert(name.into(), data.into()));
        Ok(())
    }
}

#[cfg(all(not(windows), not(test)))]
mod store {
    pub fn load(_name: &str) -> Option<Vec<u8>> {
        None
    }
    pub fn save(_name: &str, _data: &[u8]) -> Result<(), String> {
        Err("Windows only".into())
    }
}

#[cfg(not(windows))]
pub fn clock(t: Time) -> String {
    format!("{}:{:02}", t.hour, t.minute)
}

#[cfg(all(windows, not(test)))]
mod store {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_BINARY, RRF_RT_REG_BINARY, RegGetValueW, RegSetKeyValueW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn key(name: &str) -> Vec<u16> {
        let full = format!("windows.data.bluelightreduction.{name}");
        wide(&format!(
            r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default${full}\{full}"
        ))
    }

    pub fn load(name: &str) -> Option<Vec<u8>> {
        let mut buf = vec![0u8; 4096];
        let mut size = buf.len() as u32;
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key(name).as_ptr(),
                wide("Data").as_ptr(),
                RRF_RT_REG_BINARY,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        (r == 0).then(|| {
            buf.truncate(size as usize);
            buf
        })
    }

    pub fn save(name: &str, data: &[u8]) -> Result<(), String> {
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key(name).as_ptr(),
                wide("Data").as_ptr(),
                REG_BINARY,
                data.as_ptr().cast(),
                data.len() as u32,
            )
        };
        if r == 0 { Ok(()) } else { Err(format!("couldn't change Night light (Win32 error {r})")) }
    }
}

/// A time of day the way the user's Windows writes it.
#[cfg(windows)]
pub fn clock(t: Time) -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
    let st = SYSTEMTIME { wHour: t.hour as u16, wMinute: t.minute as u16, ..Default::default() };
    let mut buf = [0u16; 32];
    let n = unsafe {
        GetTimeFormatEx(std::ptr::null(), TIME_NOSECONDS, &st, std::ptr::null(), buf.as_mut_ptr(), buf.len() as i32)
    };
    if n > 1 {
        String::from_utf16_lossy(&buf[..n as usize - 1])
    } else {
        format!("{}:{:02}", t.hour, t.minute)
    }
}


const STATE: &str = "bluelightreductionstate";
const SETTINGS: &str = "settings";

fn load() -> Option<(Document, Document)> {
    Some((Document::parse(&store::load(STATE)?)?, Document::parse(&store::load(SETTINGS)?)?))
}

/// Night light as Windows has it now; `None` if it was never set up or isn't stored as expected.
pub fn read() -> Option<NightLight> {
    load().map(|(state, settings)| decode(&state, &settings))
}

pub fn set(c: Change) -> Result<(), String> {
    let (mut state, mut settings) = load().ok_or("Windows' Night light settings weren't recognized")?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    apply(c, &mut state, &mut settings, now);
    let (name, doc) = if matches!(c, Change::On(_)) { (STATE, &state) } else { (SETTINGS, &settings) };
    store::save(name, &doc.encode().ok_or("Windows' Night light settings weren't recognized")?)
}

/// Let Windows see one step of a preview before the next.
pub const PREVIEW_STEP: std::time::Duration = std::time::Duration::from_millis(50);
/// How long the last value is previewed before the preview ends.
pub const PREVIEW_HOLD: std::time::Duration = std::time::Duration::from_millis(400);

/// Make changes from a command line, with a preview around a new strength.
pub fn set_all(changes: &[Change]) -> Result<(), String> {
    for &c in changes {
        if let Change::Strength(_) = c {
            set(Change::Preview(true))?;
            std::thread::sleep(PREVIEW_STEP);
            set(c)?;
            std::thread::sleep(PREVIEW_HOLD);
            set(Change::Preview(false))?;
        } else {
            set(c)?;
        }
    }
    Ok(())
}

/// `21:30` as typed on a command line.
fn parse_time(s: &str) -> Option<Time> {
    let (h, m) = s.split_once(':')?;
    let t = Time { hour: h.parse().ok()?, minute: m.parse().ok()? };
    (t.hour < 24 && t.minute < 60).then_some(t)
}

/// `on`, `off`, `strength 40`, `schedule off|sunset|21:00-7:00`.
pub fn parse_args(args: &[&str]) -> Option<Vec<Change>> {
    Some(match args {
        ["on"] => vec![Change::On(true)],
        ["off"] => vec![Change::On(false)],
        ["strength", p] => vec![Change::Strength(p.parse().ok().filter(|p| *p <= 100)?)],
        ["schedule", "off"] => vec![Change::Schedule(Schedule::Off)],
        ["schedule", "sunset"] => vec![Change::Schedule(Schedule::Sun)],
        ["schedule", hours] => {
            let (from, until) = hours.split_once('-')?;
            vec![Change::Hours(parse_time(from)?, parse_time(until)?), Change::Schedule(Schedule::Hours)]
        }
        _ => return None,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
    }

    // Stored by Windows 11 (the times and dates are changed).
    const ON: &str = "43 42 01 00 0A 02 01 00 2A 06 80 E2 CF AA 06 2A 2B 0E 12 43 42 01 00 10 00 C6 14 \
                      85 F5 A0 D8 F0 B2 E4 EE 01 00 00 00 00";
    const SUNSET: &str = "43 42 01 00 0A 02 01 00 2A 06 80 E2 CF AA 06 2A 2B 0E 21 43 42 01 00 02 01 CA 14 0E \
                          15 00 CA 1E 0E 07 00 CF 28 D6 39 CA 32 0E 12 2E 1E 00 CA 3C 0E 06 00 00 00 00 00";
    /// Fill the test store with the values above.
    pub fn use_samples() {
        store::save(STATE, &hex(ON)).unwrap();
        store::save(SETTINGS, &hex(SUNSET)).unwrap();
    }

    /// Whether the test store has the preview turned on.
    pub fn previewing() -> bool {
        load().unwrap().1.inner.get(70, BOOL) == Some(&[1])
    }

    const T0: u64 = 1_800_000_000;

    fn docs() -> (Document, Document) {
        (Document::parse(&hex(ON)).unwrap(), Document::parse(&hex(SUNSET)).unwrap())
    }

    /// Apply, encode, and parse back, as the next read would.
    fn after(c: Change) -> (NightLight, Document, Document) {
        let (mut a, mut b) = docs();
        apply(c, &mut a, &mut b, T0);
        let a = Document::parse(&a.encode().unwrap()).unwrap();
        let b = Document::parse(&b.encode().unwrap()).unwrap();
        (decode(&a, &b), a, b)
    }

    fn t(hour: u8, minute: u8) -> Time {
        Time { hour, minute }
    }

    #[test]
    fn reads_what_windows_stored() {
        let (a, b) = docs();
        assert_eq!(
            decode(&a, &b),
            NightLight {
                on: true,
                strength: 53,
                schedule: Schedule::Sun,
                hours: (t(21, 0), t(7, 0)),
                sun: Some((t(18, 30), t(6, 0))),
            }
        );
    }

    #[test]
    fn each_change_touches_only_its_own_setting() {
        let (a, b) = docs();
        let was = decode(&a, &b);
        assert_eq!(after(Change::On(false)).0, NightLight { on: false, ..was });
        assert_eq!(after(Change::On(true)).0, was);
        for p in 0..=100 {
            assert_eq!(after(Change::Strength(p)).0, NightLight { strength: p, ..was });
        }
        for schedule in [Schedule::Off, Schedule::Sun, Schedule::Hours] {
            assert_eq!(after(Change::Schedule(schedule)).0, NightLight { schedule, ..was });
        }
        for on in [true, false] {
            let (now, _, b) = after(Change::Preview(on));
            assert_eq!((now, b.inner.get(70, BOOL).is_some()), (was, on));
        }
        let hours = (t(0, 0), t(6, 45));
        assert_eq!(after(Change::Hours(hours.0, hours.1)).0, NightLight { hours, ..was });
    }

    #[test]
    fn matches_what_the_settings_slider_writes() {
        // Recorded while the Settings page's slider was dragged (times and dates changed).
        let (mut a, mut b) = docs();
        for c in [Change::Preview(true), Change::Strength(54)] {
            apply(c, &mut a, &mut b, T0);
        }
        let inner = [&MAGIC[..], &b.inner.encode()].concat();
        assert_eq!(
            inner,
            hex("43 42 01 00 02 01 CA 14 0E 15 00 CA 1E 0E 07 00 CF 28 EC 38 CA 32 0E 12 2E 1E 00 CA 3C 0E 06 00 C2 46 01 00")
        );
        apply(Change::Preview(false), &mut a, &mut b, T0);
        apply(Change::Strength(53), &mut a, &mut b, T0);
        assert_eq!(b.inner, docs().1.inner);
    }

    #[test]
    fn every_change_is_newer_than_the_last() {
        let (_, a, b) = after(Change::On(false));
        assert_eq!((a.changed, b.changed), (T0, docs().1.changed));
        let (mut a, mut b) = docs();
        b.changed = T0 + 5; // two changes within a second, or a clock set back
        apply(Change::Strength(10), &mut a, &mut b, T0);
        assert_eq!(b.changed, T0 + 6);
    }

    #[test]
    fn refuses_what_it_does_not_understand() {
        let good = hex(SUNSET);
        for n in 0..good.len() {
            assert!(Document::parse(&good[..n]).is_none(), "cut to {n} bytes");
        }
        assert!(Document::parse(&[good.clone(), vec![0]].concat()).is_none());
        let mut v2 = good.clone();
        v2[2] = 2;
        assert!(Document::parse(&v2).is_none());
        // The stub Windows keeps before Night light is ever used.
        assert!(Document::parse(&hex("43 42 01 00 0A 00 26 80 E2 CF AA 06 00")).is_none());
    }

    #[test]
    fn parses_command_lines() {
        assert_eq!(parse_args(&["strength", "40"]), Some(vec![Change::Strength(40)]));
        assert_eq!(parse_args(&["strength", "101"]), None);
        assert_eq!(
            parse_args(&["schedule", "21:30-6:00"]),
            Some(vec![Change::Hours(t(21, 30), t(6, 0)), Change::Schedule(Schedule::Hours)])
        );
        assert_eq!(parse_args(&["schedule", "25:00-6:00"]), None);
    }
}
