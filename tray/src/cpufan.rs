//! CPU fan speed on Gigabyte motherboards with an ITE IT8686E Super I/O chip, through PawnIO.
//!
//! The chip counts the fan's tachometer pulses. We load the official `LpcIO` module (bundled in
//! `assets/pawnio`) and read the count the way Linux's `it87` driver and LibreHardwareMonitor do.
//!
//! The chip also controls the fans, so the only things written here are what reading takes: the
//! keys that open and close its configuration mode, the number of the part to talk to, and the
//! number of the register to read. See `writes_nothing_but_what_reading_takes`.

use std::ffi::CStr;
use std::time::Duration;

const CONFIG_INDEX: u16 = 0x2E;
const CONFIG_DATA: u16 = 0x2F;
const CHIP_ID: u64 = 0x20;
const IT8686E: u64 = 0x8686;
const LOGICAL_DEVICE: u64 = 0x07;
/// The part of the chip that measures temperatures and fans.
const ENVIRONMENT_CONTROLLER: u64 = 0x04;
const ACTIVE: u64 = 0x30;
const BASE_ADDRESS: u64 = 0x60;

// Registers of the environment controller.
const BANK: u8 = 0x06;
const VENDOR_ID: u8 = 0x58;
const ITE: u8 = 0x90;
/// The first tachometer: the CPU_FAN header on Gigabyte boards.
const FAN1_LOW: u8 = 0x0D;
const FAN1_HIGH: u8 = 0x18;

/// The functions of PawnIO's `LpcIO` module.
pub trait Lpc {
    /// Call a function that returns nothing.
    fn run(&self, function: &CStr, input: &[u64]) -> Option<()>;
    /// Call a function that returns a value.
    fn get(&self, function: &CStr, input: &[u64]) -> Option<u64>;
}

/// Fan speed from the tachometer count, a clock of 1.35 MHz over two pulses a turn.
///
/// `Some(0)` is a fan that stands still. `None`: over 10,000 RPM, so not a real reading.
pub fn decode_rpm(count: u16) -> Option<i32> {
    match count {
        0xFFFF => Some(0),
        0..=0x43 => None,
        n => Some((1_350_000.0 / (n as f32 * 2.0)).round() as i32),
    }
}

/// The chip, once found.
pub struct Chip<L> {
    lpc: L,
    base: u16,
}

impl<L: Lpc> Chip<L> {
    /// Look for the chip and where its registers are. Call it with the ISA bus lock held.
    pub fn find(lpc: L) -> Result<Self, String> {
        let base = {
            lpc.run(c"ioctl_select_slot", &[0]).ok_or("the sensor chip did not answer")?;
            let out = |port: u16, value: u64| lpc.run(c"ioctl_pio_outb", &[port as u64, value]);
            let opened = [0x87, 0x01, 0x55, 0x55].iter().all(|&key| out(CONFIG_INDEX, key).is_some());
            let base = if opened { Self::locate(&lpc) } else { Err("the sensor chip did not answer".into()) };
            // Always close configuration mode again.
            let _ = out(CONFIG_INDEX, 0x02);
            let _ = out(CONFIG_DATA, 0x02);
            base?
        };
        let chip = Self { lpc, base };
        if chip.read(VENDOR_ID) != Some(ITE) {
            return Err("the sensor chip did not answer".into());
        }
        Ok(chip)
    }

    fn locate(lpc: &L) -> Result<u16, String> {
        let id = lpc.get(c"ioctl_superio_inw", &[CHIP_ID]).unwrap_or(0xFFFF);
        if id != IT8686E {
            return Err(format!("this motherboard's sensor chip is not supported yet ({id:04X})"));
        }
        let failed = || "the sensor chip gave no address".to_string();
        // Also makes the module allow access to the addresses it finds.
        lpc.run(c"ioctl_find_bars", &[]).ok_or_else(failed)?;
        lpc.run(c"ioctl_superio_outb", &[LOGICAL_DEVICE, ENVIRONMENT_CONTROLLER]).ok_or_else(failed)?;
        let active = lpc.get(c"ioctl_superio_inb", &[ACTIVE]).ok_or_else(failed)?;
        let first = lpc.get(c"ioctl_superio_inw", &[BASE_ADDRESS]).ok_or_else(failed)?;
        std::thread::sleep(Duration::from_millis(1));
        let second = lpc.get(c"ioctl_superio_inw", &[BASE_ADDRESS]).ok_or_else(failed)?;
        if active & 1 == 0 || first != second || first < 0x100 || first & 0xF007 != 0 {
            return Err(failed());
        }
        Ok(first as u16)
    }

    fn read(&self, register: u8) -> Option<u8> {
        self.lpc.run(c"ioctl_pio_outb", &[self.base as u64 + 5, register as u64])?;
        self.lpc.get(c"ioctl_pio_inb", &[self.base as u64 + 6]).map(|v| v as u8)
    }

    /// CPU fan speed in RPM. Call it with the ISA bus lock held.
    pub fn cpu_fan(&self) -> Option<i32> {
        // The high byte is only there while register bank 0 is selected. Leave that to its owner.
        if self.read(BANK)? & 0x60 != 0 {
            return None;
        }
        // The count can change between its two bytes, and a program that ignores the bus lock can
        // get in between: take a value only when it comes twice in a row.
        let mut last = None;
        for _ in 0..5 {
            let count = u16::from_le_bytes([self.read(FAN1_LOW)?, self.read(FAN1_HIGH)?]);
            if last == Some(count) {
                return decode_rpm(count);
            }
            last = Some(count);
        }
        None
    }
}

#[cfg(windows)]
pub use imp::CpuFan;

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::pawnio::{BusLock, Module, machine_value};

    static MODULE: &[u8] = include_bytes!("../assets/pawnio/LpcIO.bin");

    impl Lpc for Module {
        fn run(&self, function: &CStr, input: &[u64]) -> Option<()> {
            self.call::<0>(function, input).map(|_| ())
        }
        fn get(&self, function: &CStr, input: &[u64]) -> Option<u64> {
            self.call::<1>(function, input).map(|[v]| v)
        }
    }

    pub struct CpuFan {
        chip: Chip<Module>,
        isa: BusLock,
    }

    impl CpuFan {
        /// Find the sensor chip. `Err` says why CPU fan speed is unavailable.
        pub fn open() -> Result<Self, String> {
            // Don't knock on other makers' chips.
            let maker = machine_value(r"HARDWARE\DESCRIPTION\System\BIOS", "BaseBoardManufacturer");
            if !maker.is_some_and(|m| m.starts_with("Gigabyte")) {
                return Err("only some Gigabyte motherboards are supported so far".into());
            }
            let module = Module::load(MODULE)?;
            let isa = BusLock::new(r"Global\Access_ISABUS.HTP.Method").ok_or("cannot lock the sensor chip")?;
            let chip = isa.with(|| Chip::find(module)).ok_or("another program is using the sensor chip")??;
            Ok(Self { chip, isa })
        }

        /// CPU fan speed in RPM.
        pub fn read(&self) -> Option<i32> {
            self.isa.with(|| self.chip.cpu_fan()).flatten()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    const BASE: u16 = 0x0A40;

    /// A stand-in for the module and the chip behind it.
    struct Fake {
        id: u64,
        registers: RefCell<HashMap<u8, Vec<u8>>>,
        selected: RefCell<u8>,
        writes: RefCell<Vec<(String, Vec<u64>)>>,
    }

    impl Fake {
        /// Each register gives its values in turn, then keeps giving the last one.
        fn new(registers: &[(u8, &[u8])]) -> Self {
            let mut r: HashMap<u8, Vec<u8>> = HashMap::from([(VENDOR_ID, vec![ITE]), (BANK, vec![0x08])]);
            r.extend(registers.iter().map(|(n, v)| (*n, v.to_vec())));
            Self { id: IT8686E, registers: r.into(), selected: 0.into(), writes: RefCell::default() }
        }
    }

    impl Lpc for &Fake {
        fn run(&self, function: &CStr, input: &[u64]) -> Option<()> {
            self.writes.borrow_mut().push((function.to_str().unwrap().into(), input.to_vec()));
            if input.len() == 2 && input[0] == BASE as u64 + 5 {
                *self.selected.borrow_mut() = input[1] as u8;
            }
            Some(())
        }
        fn get(&self, function: &CStr, input: &[u64]) -> Option<u64> {
            match (function.to_str().unwrap(), input[0]) {
                ("ioctl_superio_inw", CHIP_ID) => Some(self.id),
                ("ioctl_superio_inw", BASE_ADDRESS) => Some(BASE as u64),
                ("ioctl_superio_inb", ACTIVE) => Some(1),
                ("ioctl_pio_inb", port) if port == BASE as u64 + 6 => {
                    let mut registers = self.registers.borrow_mut();
                    let values = registers.get_mut(&self.selected.borrow())?;
                    Some(if values.len() > 1 { values.remove(0) } else { values[0] } as u64)
                }
                other => panic!("unexpected read {other:?}"),
            }
        }
    }

    fn fan(registers: &[(u8, &[u8])]) -> Option<i32> {
        Chip::find(&Fake::new(registers)).ok().unwrap().cpu_fan()
    }

    #[test]
    fn decodes_the_tachometer_count() {
        assert_eq!(decode_rpm(358), Some(1885)); // as read on a B450M DS3H
        assert_eq!(decode_rpm(0xFFFF), Some(0)); // standing still
        assert_eq!(decode_rpm(0), None);
        assert_eq!(decode_rpm(0x40), None); // over 10,000 RPM
        assert_eq!(decode_rpm(0xFFFE), Some(10));
    }

    #[test]
    fn reads_the_cpu_fan() {
        assert_eq!(fan(&[(FAN1_LOW, &[0x66]), (FAN1_HIGH, &[0x01])]), Some(1885));
        assert_eq!(fan(&[(FAN1_LOW, &[0xFF]), (FAN1_HIGH, &[0xFF])]), Some(0));
    }

    #[test]
    fn reads_again_when_the_count_changes_in_between() {
        // 0x0200, torn as 0x0100 while the count went from 0x01FF to 0x0200
        assert_eq!(fan(&[(FAN1_LOW, &[0x00]), (FAN1_HIGH, &[0x01, 0x02])]), Some(1318));
        // never the same twice
        assert_eq!(fan(&[(FAN1_LOW, &[1, 2, 3, 4, 5, 6]), (FAN1_HIGH, &[0x01])]), None);
    }

    #[test]
    fn gives_nothing_while_another_bank_is_selected() {
        assert_eq!(fan(&[(BANK, &[0x28]), (FAN1_LOW, &[0x66]), (FAN1_HIGH, &[0x01])]), None);
    }

    #[test]
    fn leaves_other_chips_alone_and_closes_configuration_mode() {
        let fake = Fake { id: 0x8688, ..Fake::new(&[]) };
        let why = Chip::find(&fake).err().unwrap();
        assert!(why.contains("8688"), "{why}");
        let writes = fake.writes.borrow();
        assert!(writes.iter().all(|(f, _)| f == "ioctl_select_slot" || f == "ioctl_pio_outb"));
        assert_eq!(writes.last().unwrap().1, [CONFIG_DATA as u64, 0x02]);
    }

    #[test]
    fn writes_nothing_but_what_reading_takes() {
        let fake = Fake::new(&[(FAN1_LOW, &[0x66]), (FAN1_HIGH, &[0x01])]);
        Chip::find(&fake).ok().unwrap().cpu_fan();
        for (function, input) in fake.writes.borrow().iter() {
            let ok = match (function.as_str(), input.as_slice()) {
                ("ioctl_select_slot", [0]) | ("ioctl_find_bars", []) => true,
                ("ioctl_superio_outb", input) => input == [LOGICAL_DEVICE, ENVIRONMENT_CONTROLLER],
                ("ioctl_pio_outb", [0x2E, 0x87 | 0x01 | 0x55 | 0x02]) | ("ioctl_pio_outb", [0x2F, 0x02]) => true,
                // the index port: picks what to read
                ("ioctl_pio_outb", [port, _]) => *port == BASE as u64 + 5,
                _ => false,
            };
            assert!(ok, "{function} {input:x?}");
        }
    }
}
