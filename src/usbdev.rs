//! The MCF54418's USB OTG controller in device mode (0xFC0B_0000), as far as the
//! Rytm's firmware needs it to work without a USB host attached (and, later, with
//! one simulated). ChipIdea-style register set (MCF5441x RM, USB OTG):
//!   0x140 USBCMD   bit 1 RST clears itself
//!   0x144 USBSTS   write 1 to clear
//!   0x1AC EPSETUPSR, 0x1BC EPCOMPLETE   write 1 to clear
//!   0x1B0 EPPRIME  priming sets the endpoints' EPSR bits; reads back 0
//!   0x1B4 EPFLUSH  flushing clears them; reads back 0 (the firmware waits for
//!                  that: 0x40002640, switching USB CONFIG)
//!   0x1B8 EPSR     primed endpoints
//!   0x178 EPNAK    write 1 to clear (the host sets a bit by polling an IN
//!                  endpoint with nothing primed: usbhost.rs, MIDI IN)
//!   0x144 USBSTS   HCH (bit 12) reads 1 while USBCMD's run bit is 0
//!   0x170 ULPI_VIEWPORT  the external ULPI PHY's registers (`Ulpi` below)
//! Register values live in the bus's plain storage (and so in snapshots); this
//! only adds what the hardware does by itself.

use serde::{Deserialize, Serialize};

pub const BASE: u32 = 0xFC0B_0000;
const USBCMD: u32 = 0x140;
const USBSTS: u32 = 0x144;
const EPSETUPSR: u32 = 0x1AC;
const EPPRIME: u32 = 0x1B0;
const EPFLUSH: u32 = 0x1B4;
const EPSR: u32 = 0x1B8;
const EPCOMPLETE: u32 = 0x1BC;
const OTGSC: u32 = 0x1A4;
const EPNAK: u32 = 0x178;
pub const ULPI_VIEWPORT: u32 = 0x170;
const STS_HCH: u32 = 1 << 12;

pub fn is_usb(a: u32) -> bool {
    a & 0xFFFF_C000 == BASE
}

/// A read the model answers itself (32-bit accesses only), or None.
pub fn read(off: u32, size: u32, plain: impl Fn(u32) -> u32) -> Option<u32> {
    if size != 4 {
        return None;
    }
    match off {
        EPPRIME | EPFLUSH => Some(0),
        USBCMD => Some(plain(USBCMD) & !2),
        USBSTS => Some(plain(USBSTS) | if plain(USBCMD) & 1 == 0 { STS_HCH } else { 0 }),
        _ => None,
    }
}

/// A write: Some((offset, value)) pairs to store instead of the plain write,
/// or None for a plain write.
pub fn write(off: u32, size: u32, v: u32, plain: impl Fn(u32) -> u32) -> Option<Vec<(u32, u32)>> {
    if size != 4 {
        return None;
    }
    match off {
        USBSTS | EPSETUPSR | EPCOMPLETE | EPNAK => Some(vec![(off, plain(off) & !v)]),
        // OTGSC: status bits 16..22 clear when written with 1; the line states
        // in bits 8..14 (ID, AVV, ASV, BSV, BSE, 1MST, DPS) are read-only, so a
        // host's VBUS survives the firmware's setup write (OS 1.74 writes
        // 0x08000000, 0x40004ea4); the rest is plain.
        OTGSC => {
            let keep = plain(OTGSC);
            Some(vec![(OTGSC, (v & !0x007F_7F00) | (keep & 0x0000_7F00) | (keep & 0x007F_0000 & !v))])
        }
        EPFLUSH => {
            if std::env::var_os("DTEMU_USB_LOG").is_some() {
                eprintln!("usb dev: flush {v:08x} (EPSR was {:08x})", plain(EPSR));
            }
            Some(vec![(EPFLUSH, 0), (EPSR, plain(EPSR) & !v)])
        }
        EPPRIME => {
            if v & !0x0001_0001 != 0 && std::env::var_os("DTEMU_USB_LOG").is_some() {
                eprintln!("usb dev: prime {v:08x} (EPSR was {:08x})", plain(EPSR));
            }
            Some(vec![(EPPRIME, 0), (EPSR, plain(EPSR) | v)])
        }
        USBCMD => Some(vec![(USBCMD, v & !2)]),
        _ => None,
    }
}

// ---- the ULPI PHY behind the viewport ----------------------------------------
//
// The Rytm MKII's USB PHY is an external ULPI part (PORTSC PTS = ULPI, OS 1.74
// 0x40004ea4); which one is not known (no firmware reads its ID), so the IDs
// here are a stand-in (SMSC USB3300's, 0424:0007). Stock firmware never uses
// the viewport; core-ar2 0.25 does (its restart's PHY park and readout).
// What is modelled, from ULPI 1.1:
//   - the immediate register map 0x00..0x3F, with the set (+1) and clear (+2)
//     aliases of Function Control (0x04), Interface Control (0x07), OTG Control
//     (0x0A) and the other read-write registers; Function Control's Reset bit
//     (5) clears itself and leaves the registers as they are;
//   - SuspendM (Function Control bit 6) 0 puts the PHY in low-power mode: its
//     clock stops, ULPISS reads 0, a register access never completes (RUN stays
//     set) until a wake-up (ULPIWU) brings it back, which sets SuspendM;
//   - the pull-up: D+ pulled up while TermSelect (bit 2) is set and OpMode
//     (bits 4-3) is not 01 (non-driving); each change is logged with who made it;
//   - the controller's own writes: run bit 0 -> 1 connects (Function Control
//     0x45, full speed with the pull-up), 1 -> 0 detaches (0x49), while the PHY
//     is awake;
//   - a SOFTRST does not reset it (Machine::reboot_from_flash carries it).
// Faults for the gates (environment, read when the machine starts):
//   DTEMU_ULPI_LOST_DETACH=1  the controller's detach write is lost: run bit 0
//                             leaves Function Control (and the pull-up) as it was
//   DTEMU_ULPI_SLEEP_AT_STOP=1  at the run bit's 1 -> 0 the PHY drops into
//                             low-power mode (SuspendM 0) with the pull-up kept
//   DTEMU_ULPI_DEAD=1         the viewport never completes an access or a wake
// A PHY in low-power mode sends no RxCmd, so the controller never learns VBUS:
// usbhost.rs leaves OTGSC's session bits at 0 while `asleep`.

const VP_WU: u32 = 1 << 31;
const VP_RUN: u32 = 1 << 30;
const VP_RW: u32 = 1 << 29;
const VP_SS: u32 = 1 << 27;

pub const ULPI_FUNC: usize = 0x04;
pub const ULPI_IFC: usize = 0x07;
pub const ULPI_OTG: usize = 0x0A;

#[derive(Clone, Serialize, Deserialize)]
pub struct Ulpi {
    pub regs: Vec<u8>,
    /// Low-power mode: no clock, no viewport, no RxCmd.
    pub asleep: bool,
    /// The viewport register as the firmware reads it (RUN set while an access
    /// waits for a clock).
    pub vp: u32,
    pub pullup: bool,
    /// Fault switches (module doc).
    pub lost_detach: bool,
    pub sleep_at_stop: bool,
    pub dead: bool,
    /// What happened, for the tools: (clock, text).
    #[serde(skip)]
    pub log: Vec<(u64, String)>,
    pub stats: UlpiStats,
}

#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct UlpiStats {
    pub reads: u64,
    pub writes: u64,
    pub wakes: u64,
    pub stuck: u64,
    pub pullup_off: u64,
    pub pullup_on: u64,
}

impl Default for Ulpi {
    fn default() -> Self {
        let mut regs = vec![0u8; 0x40];
        regs[0] = 0x24; // vendor 0x0424
        regs[1] = 0x04;
        regs[2] = 0x07; // product 0x0007
        regs[3] = 0x00;
        regs[ULPI_FUNC] = 0x41; // FS, TermSelect 0, OpMode 00, awake
        regs[ULPI_IFC] = 0x00;
        regs[ULPI_OTG] = 0x06; // DpPulldown, DmPulldown
        let on = |k: &str| std::env::var_os(k).is_some_and(|v| v != "0" && !v.is_empty());
        Ulpi {
            regs,
            asleep: false,
            vp: VP_SS,
            pullup: false,
            lost_detach: on("DTEMU_ULPI_LOST_DETACH"),
            sleep_at_stop: on("DTEMU_ULPI_SLEEP_AT_STOP"),
            dead: on("DTEMU_ULPI_DEAD"),
            log: Vec::new(),
            stats: UlpiStats::default(),
        }
    }
}

/// D+ pulled up for this Function Control value.
pub fn pullup_of(func: u8) -> bool {
    func & 0x04 != 0 && (func >> 3) & 3 != 1
}

impl Ulpi {
    fn say(&mut self, now: u64, s: String) {
        if std::env::var_os("DTEMU_USB_LOG").is_some() || std::env::var_os("DTEMU_ULPI_LOG").is_some() {
            eprintln!("[{now:>12}] usb phy: {s}");
        }
        if self.log.len() < 10_000 {
            self.log.push((now, s));
        }
    }

    fn settle(&mut self, now: u64, by: &str) {
        let func = self.regs[ULPI_FUNC];
        let p = pullup_of(func);
        if p != self.pullup {
            self.pullup = p;
            if p {
                self.stats.pullup_on += 1;
            } else {
                self.stats.pullup_off += 1;
            }
            self.say(now, format!("pull-up {} (Function Control {func:02x}, by {by})", if p { "on" } else { "off" }));
        }
        if func & 0x40 == 0 && !self.asleep {
            self.asleep = true;
            self.vp &= !VP_SS;
            self.say(now, format!("low-power mode (Function Control {func:02x}, by {by})"));
        }
    }

    fn reg_write(&mut self, addr: usize, v: u8, now: u64, by: &str) {
        let (base, op) = match addr {
            0x04..=0x06 => (0x04, addr - 0x04),
            0x07..=0x09 => (0x07, addr - 0x07),
            0x0A..=0x0C => (0x0A, addr - 0x0A),
            0x0D..=0x0F => (0x0D, addr - 0x0D),
            0x10..=0x12 => (0x10, addr - 0x10),
            0x16..=0x18 => (0x16, addr - 0x16),
            0x00..=0x03 => return, // IDs: read-only
            a => (a & 0x3F, 0),
        };
        let r = &mut self.regs[base];
        *r = match op {
            0 => v,
            1 => *r | v,
            _ => *r & !v,
        };
        if base == ULPI_FUNC {
            *r &= !0x20; // Reset clears itself; the registers stay
        }
        self.settle(now, by);
    }

    /// The controller's run bit changed (its own ULPI writes).
    pub fn run_bit(&mut self, was: bool, is: bool, now: u64) {
        if was == is || self.asleep {
            return;
        }
        if is {
            self.reg_write(ULPI_FUNC, 0x45, now, "controller, run bit on");
        } else if self.sleep_at_stop {
            let f = self.regs[ULPI_FUNC] & !0x40;
            self.reg_write(ULPI_FUNC, f, now, "controller, run bit off (fault: low-power, pull-up kept)");
        } else if self.lost_detach {
            self.say(now, "controller's detach write lost (fault)".into());
        } else {
            self.reg_write(ULPI_FUNC, 0x49, now, "controller, run bit off");
        }
    }

    /// One line for the tools at a reset: the pull-up, how long since it went
    /// off (`ips`: clocks a second), sleep, the counts.
    pub fn summary(&self, now: u64, ips: f64) -> String {
        let off_at = self.log.iter().rev().find(|(_, s)| s.starts_with("pull-up off")).map(|&(t, _)| t);
        let since = match (self.pullup, off_at) {
            (false, Some(t)) => format!(", off {:.1} ms before", (now - t) as f64 * 1000.0 / ips),
            _ => String::new(),
        };
        format!(
            "usb phy: pull-up {}{since}, {}, Function Control {:02x}, Interface Control {:02x}; viewport reads {} writes {} wakes {} stuck {}",
            if self.pullup { "ON" } else { "off" },
            if self.asleep { "ASLEEP" } else { "awake" },
            self.regs[ULPI_FUNC],
            self.regs[ULPI_IFC],
            self.stats.reads,
            self.stats.writes,
            self.stats.wakes,
            self.stats.stuck
        )
    }

    pub fn vp_read(&self) -> u32 {
        (self.vp & !VP_SS) | if self.asleep { 0 } else { VP_SS }
    }

    pub fn vp_write(&mut self, v: u32, now: u64) {
        if v & VP_WU != 0 {
            if self.dead {
                self.vp = (self.vp & !VP_SS) | VP_WU;
                self.stats.stuck += 1;
                self.say(now, "wake-up asked: no answer (fault)".into());
                return;
            }
            self.stats.wakes += 1;
            self.asleep = false;
            self.regs[ULPI_FUNC] |= 0x40;
            self.vp = VP_SS;
            self.say(now, format!("wake-up (Function Control {:02x})", self.regs[ULPI_FUNC]));
            return;
        }
        if v & VP_RUN == 0 {
            self.vp = (v & 0x00FF_00FF) | (self.vp & VP_SS);
            return;
        }
        if self.vp & VP_RUN != 0 {
            return; // one already waiting: the hardware ignores a second
        }
        let addr = ((v >> 16) & 0x3F) as usize;
        if self.asleep || self.dead {
            self.vp = v & !VP_SS;
            self.stats.stuck += 1;
            self.say(now, format!("access to {addr:02x} waits: no PHY clock"));
            return;
        }
        if v & VP_RW != 0 {
            self.stats.writes += 1;
            self.say(now, format!("viewport write {addr:02x} = {:02x}", v & 0xFF));
            self.reg_write(addr, (v & 0xFF) as u8, now, "viewport");
            self.vp = (v & !(VP_RUN | 0xFF00)) | if self.asleep { 0 } else { VP_SS };
        } else {
            self.stats.reads += 1;
            let d = self.regs[addr] as u32;
            self.say(now, format!("viewport read {addr:02x} -> {d:02x}"));
            self.vp = (v & !(VP_RUN | 0xFF00)) | (d << 8) | VP_SS;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet() -> Ulpi {
        let mut u = Ulpi::default();
        u.lost_detach = false;
        u.sleep_at_stop = false;
        u.dead = false;
        u
    }

    fn read(u: &mut Ulpi, a: u32) -> Option<u8> {
        u.vp_write(VP_RUN | (a << 16), 0);
        let v = u.vp_read();
        (v & VP_RUN == 0).then_some(((v >> 8) & 0xFF) as u8)
    }

    #[test]
    fn ulpi_ids_and_park() {
        let mut u = quiet();
        assert_eq!(read(&mut u, 0), Some(0x24));
        assert_eq!(read(&mut u, 1), Some(0x04));
        u.run_bit(false, true, 1);
        assert!(u.pullup);
        u.vp_write(VP_RUN | VP_RW | (4 << 16) | 0x49, 2);
        assert!(!u.pullup);
        assert_eq!(read(&mut u, 4), Some(0x49));
        u.vp_write(VP_RUN | VP_RW | (9 << 16) | 0xFF, 3);
        assert_eq!(read(&mut u, 7), Some(0));
        // Reset clears itself, the registers stay.
        u.vp_write(VP_RUN | VP_RW | (5 << 16) | 0x20, 4);
        assert_eq!(read(&mut u, 4), Some(0x49));
    }

    #[test]
    fn ulpi_sleep_needs_wake() {
        let mut u = quiet();
        u.run_bit(false, true, 1);
        u.sleep_at_stop = true;
        u.run_bit(true, false, 2);
        assert!(u.asleep && u.pullup);
        assert_eq!(u.vp_read() & VP_SS, 0);
        assert_eq!(read(&mut u, 4), None); // waits for a clock
        u.vp = 0;
        u.vp_write(VP_WU, 3);
        assert_eq!(u.vp_read() & (VP_WU | VP_SS), VP_SS);
        u.vp_write(VP_RUN | VP_RW | (4 << 16) | 0x49, 4);
        assert!(!u.pullup);
    }

    #[test]
    fn ulpi_controller_detach() {
        let mut u = quiet();
        u.run_bit(false, true, 1);
        u.run_bit(true, false, 2);
        assert!(!u.pullup);
        let mut u = quiet();
        u.lost_detach = true;
        u.run_bit(false, true, 1);
        u.run_bit(true, false, 2);
        assert!(u.pullup);
    }

    #[test]
    fn hch_follows_run_bit() {
        assert_eq!(read_sts(0, 0), STS_HCH);
        assert_eq!(read_sts(1, 0), 0);
    }

    fn read_sts(cmd: u32, sts: u32) -> u32 {
        super::read(USBSTS, 4, |o| if o == USBCMD { cmd } else if o == USBSTS { sts } else { 0 }).unwrap()
    }

    /// The firmware's setup write must not take the host's VBUS away (the
    /// Digitakt's and the Rytm's USB stacks start from BSV on a cold boot).
    #[test]
    fn otgsc_line_state_is_read_only() {
        let bsv_and_bsvis = (1 << 11) | (1 << 19);
        let w = write(OTGSC, 4, 0x0800_0000, |_| bsv_and_bsvis).unwrap();
        assert_eq!(w, vec![(OTGSC, 0x0800_0000 | bsv_and_bsvis)]);
        // Writing 1 clears a status bit; the line state stays.
        let w = write(OTGSC, 4, 1 << 19, |_| bsv_and_bsvis).unwrap();
        assert_eq!(w, vec![(OTGSC, 1 << 11)]);
    }
}
