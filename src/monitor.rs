//! High-level access to a Gigabyte monitor through its USB bridge.

use std::thread::sleep;
use std::time::Duration;

use crate::ddc::{self, Reply, VcpReply};
use crate::sync::{BusGuard, BusLock};
use crate::usb::{self, DeviceInfo, UsbControl, VIA_PID_8883, VIA_PID_8886, VIA_VID};
use crate::Error;

/// vendor | host→device | device
const REQ_TYPE_OUT: u8 = 0x40;
/// vendor | device→host | device
const REQ_TYPE_IN: u8 = 0xC0;
/// Bridge request that forwards a DDC/CI frame to the scaler.
const REQ_WRITE: u8 = 0xB2;
/// wIndex of a read: the DDC/CI read address.
const READ_INDEX: u16 = 0x6F;
const USB_TIMEOUT: Duration = Duration::from_millis(1000);
/// How long to wait for another program's exchange. One takes about a second at most.
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// Name of the lock for a device path. All versions must agree on it, or they don't take turns.
fn lock_name(path: &str) -> String {
    path.trim_start_matches(r"\\.\").trim_start_matches(r"\\?\").replace('\\', "")
}

/// Which bridge chip the monitor uses. Decides the read request and reply layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeKind {
    /// VIA `2109:8883` (M27Q and others). Tested.
    Via8883,
    /// VIA `2109:8886` (MediaTek-scaler models). Read request and layout inferred, untested.
    Via8886,
}

impl BridgeKind {
    pub fn from_ids(vid: u16, pid: u16) -> Option<Self> {
        match (vid, pid) {
            (VIA_VID, VIA_PID_8883) => Some(Self::Via8883),
            (VIA_VID, VIA_PID_8886) => Some(Self::Via8886),
            _ => None,
        }
    }

    /// The USB request that reads a reply.
    fn read_request(self) -> u8 {
        match self {
            Self::Via8883 => 0xA2,
            Self::Via8886 => 0xA3,
        }
    }

    /// Bytes the bridge puts before the DDC/CI reply.
    pub fn reply_prefix(self) -> usize {
        match self {
            Self::Via8883 => 1,
            Self::Via8886 => 0,
        }
    }
}

/// Delays between bridge operations. The defaults are what worked on an M27Q.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Between sending a get and reading its reply.
    pub write_to_read: Duration,
    /// After each completed transaction.
    pub after_transaction: Duration,
    /// Wait before retrying when the display answers with a null message (busy).
    pub busy_retry: Duration,
    pub busy_attempts: u32,
    /// After a standard VCP set.
    pub vcp_settle: Duration,
    /// After a Gigabyte `E0` set. 300 ms was too short on an M27Q: the next command was dropped.
    pub e0_settle: Duration,
    /// After each dashboard push (OSD Sidekick uses 300 ms).
    pub dashboard_gap: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            write_to_read: Duration::from_millis(150),
            after_transaction: Duration::from_millis(100),
            busy_retry: Duration::from_millis(400),
            busy_attempts: 6,
            vcp_settle: Duration::from_millis(300),
            e0_settle: Duration::from_millis(1000),
            dashboard_gap: Duration::from_millis(300),
        }
    }
}

/// An open connection to one monitor.
pub struct Monitor {
    usb: Box<dyn UsbControl>,
    kind: BridgeKind,
    info: DeviceInfo,
    /// Shared with other programs; `None` for test transports.
    lock: Option<BusLock>,
    pub timing: Timing,
}

impl Monitor {
    /// All connected bridge devices this crate knows how to drive.
    pub fn find_all() -> Result<Vec<DeviceInfo>, Error> {
        usb::enumerate(&[(VIA_VID, VIA_PID_8883), (VIA_VID, VIA_PID_8886)])
    }

    pub fn open(info: &DeviceInfo) -> Result<Self, Error> {
        let kind = BridgeKind::from_ids(info.vid, info.pid)
            .ok_or_else(|| Error::Usb(format!("{:04x}:{:04x} is not a known bridge", info.vid, info.pid)))?;
        let lock = BusLock::new(&lock_name(&info.path))?;
        Ok(Self { usb: usb::open(info)?, kind, info: info.clone(), lock: Some(lock), timing: Timing::default() })
    }

    /// Open the first bridge found, or the one at `path` if given.
    pub fn open_default(path: Option<&str>) -> Result<Self, Error> {
        let all = Self::find_all()?;
        let info = match path {
            Some(p) => all.into_iter().find(|d| d.path == p).ok_or(Error::NoDevice)?,
            None => all.into_iter().next().ok_or(Error::NoDevice)?,
        };
        Self::open(&info)
    }

    /// Build a monitor on top of any [`UsbControl`] (used by tests).
    pub fn with_transport(usb: Box<dyn UsbControl>, kind: BridgeKind, info: DeviceInfo) -> Self {
        Self { usb, kind, info, lock: None, timing: Timing::default() }
    }

    pub fn device(&self) -> &DeviceInfo {
        &self.info
    }

    pub fn bridge(&self) -> BridgeKind {
        self.kind
    }

    /// Have the monitor to ourselves for one exchange: a request with its reply, or a write with
    /// its settle time.
    fn exchange<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R, Error>) -> Result<R, Error> {
        let _guard: Option<BusGuard> = self.lock.as_ref().map(|l| l.acquire(LOCK_TIMEOUT)).transpose()?;
        let r = f(self);
        self.usb.release();
        r
    }

    fn send(&mut self, frame: &[u8]) -> Result<(), Error> {
        self.usb.control_out(REQ_TYPE_OUT, REQ_WRITE, 0, 0, frame, USB_TIMEOUT)?;
        Ok(())
    }

    /// Send a request and read `len` reply bytes, retrying while the display reports busy.
    pub fn transact_raw(&mut self, frame: &[u8], len: usize) -> Result<Vec<u8>, Error> {
        let prefix = self.kind.reply_prefix();
        for attempt in 0..self.timing.busy_attempts {
            if attempt > 0 {
                sleep(self.timing.busy_retry);
            }
            let buf = self.exchange(|m| {
                m.send(frame)?;
                sleep(m.timing.write_to_read);
                let mut buf = vec![0u8; len];
                let request = m.kind.read_request();
                let n = m.usb.control_in(REQ_TYPE_IN, request, 0, READ_INDEX, &mut buf, USB_TIMEOUT)?;
                buf.truncate(n);
                sleep(m.timing.after_transaction);
                Ok(buf)
            })?;
            if !ddc::is_null(&buf, prefix) {
                return Ok(buf);
            }
        }
        Err(Error::Busy)
    }

    /// Send a request and parse the reply, retrying a few times when the reply is corrupt.
    fn get_reply(&mut self, frame: &[u8]) -> Result<VcpReply, Error> {
        let mut last = None;
        for attempt in 0..3 {
            if attempt > 0 {
                sleep(self.timing.busy_retry);
            }
            let buf = self.transact_raw(frame, 12)?;
            match ddc::parse_reply(&buf, self.kind.reply_prefix()) {
                Ok(Reply::Vcp(v)) => return Ok(v),
                Ok(other) => return Err(Error::Unexpected(format!("{other:?}"))),
                Err(e) => last = Some(e),
            }
        }
        Err(Error::Corrupt(last.expect("at least one attempt")))
    }

    /// Read a standard MCCS VCP code.
    pub fn get_vcp(&mut self, code: u8) -> Result<VcpReply, Error> {
        let v = self.get_reply(&ddc::get_vcp(code))?;
        if v.result != 0 {
            return Err(Error::Unsupported(format!("VCP {code:#04x} (result code {})", v.result)));
        }
        if v.code != code {
            return Err(Error::Unexpected(format!("asked for VCP {code:#04x}, reply is for {:#04x}", v.code)));
        }
        Ok(v)
    }

    /// Read a Gigabyte `E0 <sub>` setting. `Ok(None)` means this firmware does not handle the
    /// sub-command (the reply carried stale values, which are discarded).
    pub fn get_e0(&mut self, sub: u8) -> Result<Option<VcpReply>, Error> {
        let v = self.get_reply(&ddc::get_e0(sub))?;
        if v.e0_handled() {
            Ok(Some(v))
        } else if v.code == ddc::GIGABYTE_VCP {
            Ok(None)
        } else {
            Err(Error::Unexpected(format!("E0 {sub:02X}: reply code {:#04x}", v.code)))
        }
    }

    /// Set a standard MCCS VCP code. Not verified; call [`Monitor::get_vcp`] to check.
    pub fn set_vcp(&mut self, code: u8, value: u16) -> Result<(), Error> {
        self.exchange(|m| {
            m.send(&ddc::set_vcp(code, value))?;
            sleep(m.timing.vcp_settle);
            Ok(())
        })
    }

    /// Set a Gigabyte `E0 <sub>` setting and wait for the display to settle. Not verified.
    pub fn set_e0(&mut self, sub: u8, value: u8) -> Result<(), Error> {
        self.exchange(|m| {
            m.send(&ddc::set_e0(sub, value))?;
            sleep(m.timing.e0_settle);
            Ok(())
        })
    }

    /// Set a standard VCP code and read it back.
    pub fn set_vcp_verified(&mut self, code: u8, value: u16) -> Result<VcpReply, Error> {
        self.set_vcp(code, value)?;
        let v = self.get_vcp(code)?;
        if v.current != value {
            return Err(Error::NotConfirmed { wanted: value, got: v.current });
        }
        Ok(v)
    }

    /// Set an `E0` setting and read it back, resending once if the display dropped the write.
    pub fn set_e0_verified(&mut self, sub: u8, value: u8) -> Result<VcpReply, Error> {
        let mut last = 0;
        for _ in 0..2 {
            self.set_e0(sub, value)?;
            let v = self
                .get_e0(sub)?
                .ok_or_else(|| Error::Unsupported(format!("E0 {sub:02X} cannot be read back")))?;
            if v.current == value as u16 {
                return Ok(v);
            }
            last = v.current;
        }
        Err(Error::NotConfirmed { wanted: value as u16, got: last })
    }

    /// Push one Dashboard figure (`None` shows it as unavailable). Write-only: the monitor has no
    /// way to read it back.
    pub fn push_dashboard(&mut self, stat: crate::dashboard::Stat, value: Option<i32>) -> Result<(), Error> {
        self.exchange(|m| {
            m.send(&crate::dashboard::push_frame(stat, value))?;
            sleep(m.timing.dashboard_gap);
            Ok(())
        })
    }

    /// Model string (`E0 5E`), e.g. `M27Q` (Novatek build) or `M27Q_1` (Realtek build).
    pub fn model(&mut self) -> Result<String, Error> {
        for attempt in 0..3 {
            if attempt > 0 {
                sleep(self.timing.busy_retry);
            }
            let buf = self.transact_raw(&ddc::get_e0(0x5E), 36)?;
            if let Some(s) = ddc::parse_string_reply(&buf, self.kind.reply_prefix()) {
                return Ok(s);
            }
        }
        Err(Error::Unexpected("no model string in reply (is the monitor in standby?)".into()))
    }

    /// Firmware version number (`E0 38`); Gigabyte shows 8 as "F08".
    pub fn firmware(&mut self) -> Result<u16, Error> {
        self.get_e0(0x38)?
            .map(|v| v.current)
            .ok_or_else(|| Error::Unsupported("firmware version (E0 38)".into()))
    }

    /// The DDC/CI capabilities string.
    pub fn capabilities(&mut self) -> Result<String, Error> {
        let mut out = Vec::new();
        while out.len() < 4096 {
            let buf = self.transact_raw(&ddc::capabilities(out.len() as u16), 40)?;
            match ddc::parse_reply(&buf, self.kind.reply_prefix())? {
                Reply::Capabilities { offset, data } => {
                    if offset as usize != out.len() {
                        return Err(Error::Unexpected(format!(
                            "capabilities offset {offset}, expected {}",
                            out.len()
                        )));
                    }
                    if data.is_empty() {
                        break;
                    }
                    out.extend_from_slice(&data);
                }
                other => return Err(Error::Unexpected(format!("{other:?}"))),
            }
        }
        while out.last() == Some(&0) {
            out.pop();
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    /// Replays canned bridge replies and records every frame written.
    #[derive(Default, Clone)]
    struct Fake {
        replies: Arc<Mutex<VecDeque<Vec<u8>>>>,
        writes: Arc<Mutex<Vec<Vec<u8>>>>,
        releases: Arc<Mutex<usize>>,
    }

    impl UsbControl for Fake {
        fn control_out(&mut self, rt: u8, req: u8, _v: u16, _i: u16, data: &[u8], _t: Duration) -> Result<usize, Error> {
            assert_eq!((rt, req), (0x40, 0xB2));
            self.writes.lock().unwrap().push(data.to_vec());
            Ok(data.len())
        }
        fn control_in(&mut self, rt: u8, req: u8, _v: u16, idx: u16, buf: &mut [u8], _t: Duration) -> Result<usize, Error> {
            assert_eq!((rt, req, idx), (0xC0, 0xA2, 0x6F));
            let r = self.replies.lock().unwrap().pop_front().ok_or(Error::NoDevice)?;
            let n = r.len().min(buf.len());
            buf[..n].copy_from_slice(&r[..n]);
            Ok(buf.len())
        }
        fn release(&mut self) {
            *self.releases.lock().unwrap() += 1;
        }
    }

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
    }

    fn monitor(replies: &[&str]) -> (Monitor, Fake) {
        let fake = Fake::default();
        fake.replies.lock().unwrap().extend(replies.iter().map(|r| hex(r)));
        let info = DeviceInfo { path: "test".into(), vid: VIA_VID, pid: VIA_PID_8883 };
        let mut m = Monitor::with_transport(Box::new(fake.clone()), BridgeKind::Via8883, info);
        m.timing = Timing {
            write_to_read: Duration::ZERO,
            after_transaction: Duration::ZERO,
            busy_retry: Duration::ZERO,
            busy_attempts: 6,
            vcp_settle: Duration::ZERO,
            e0_settle: Duration::ZERO,
            dashboard_gap: Duration::ZERO,
        };
        (m, fake)
    }

    #[test]
    fn get_e0_retries_through_busy_replies() {
        let (mut m, fake) = monitor(&[
            "6F 6E 80 BE 6E 80 BE 6E 80 BE 6E 80",
            "6F 6E 88 02 00 FE 01 00 01 00 01 4B",
        ]);
        let v = m.get_e0(0x22).unwrap().unwrap();
        assert_eq!((v.max, v.current), (1, 1));
        assert_eq!(fake.writes.lock().unwrap().len(), 2);
    }

    #[test]
    fn unhandled_e0_is_none() {
        let mut stale = hex("6F 6E 88 02 00 E0 00 00 02 00 00 00");
        stale[11] = ddc::checksum(0x50, &stale[1..11]);
        let hex_str: String = stale.iter().map(|b| format!("{b:02X} ")).collect();
        let (mut m, _) = monitor(&[hex_str.trim()]);
        assert_eq!(m.get_e0(0x10).unwrap(), None);
    }

    #[test]
    fn set_e0_verified_resends_a_dropped_write() {
        let (mut m, fake) = monitor(&[
            "6F 6E 88 02 00 FE 01 00 01 00 01 4B", // still 1: write dropped
            "6F 6E 88 02 00 FE 01 00 01 00 00 4A", // 0 after resend
        ]);
        let v = m.set_e0_verified(0x22, 0).unwrap();
        assert_eq!(v.current, 0);
        let w = fake.writes.lock().unwrap();
        assert_eq!(w[0], hex("6E 51 84 03 E0 22 00"));
        assert_eq!(w[2], hex("6E 51 84 03 E0 22 00"));
    }

    #[test]
    fn reads_model_and_firmware() {
        let mut model = hex("6F 6E 88 02 00 FE 01 4D 32 37 51");
        model.resize(32, 0);
        let model: String = model.iter().map(|b| format!("{b:02X} ")).collect();
        let (mut m, _) = monitor(&[model.trim(), "6F 6E 88 02 00 FE 01 00 FF 00 08 BC"]);
        assert_eq!(m.model().unwrap(), "M27Q");
        assert_eq!(m.firmware().unwrap(), 8);
    }

    #[test]
    fn lets_other_programs_in_after_every_exchange() {
        let (mut m, fake) = monitor(&["6F 6E 88 02 00 FE 01 00 01 00 01 4B"]);
        m.set_e0(0x22, 1).unwrap();
        m.get_e0(0x22).unwrap();
        assert_eq!(*fake.releases.lock().unwrap(), 2);
        assert!(m.get_e0(0x22).is_err()); // unplugged
        assert_eq!(*fake.releases.lock().unwrap(), 3);
    }

    #[test]
    fn lock_names_stay_the_same() {
        assert_eq!(lock_name(r"\\.\libusb0-0006"), "libusb0-0006");
        assert_eq!(lock_name(r"\\?\usb#vid_2109&pid_8883#1#{a5}"), "usb#vid_2109&pid_8883#1#{a5}");
    }
}
