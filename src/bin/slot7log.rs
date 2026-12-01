//! slot7log: per-block log of one sample-layer slot on the Analog Rytm MKII OS 1.74,
//! for elekloader issue #433 ("+0x28 = 1 on slot 7 with no trig").
//!
//! Stops at the sample intake's call site (0x40121134, the start/stop masks are
//! final in %d3/%d5 there) once per audio block and logs, for slot S (default 7):
//! the start and stop bits this block, MASK_NOW 0x8000586c / MASK_LAST 0x80005868,
//! the slot's +0x28 (playing), +0x29 (fade), +0x04 (position), the trig state
//! 0x8000e508 + 4t and flags 0x8000e53c + 4t of the slot's tracks, and OWNERS[S]
//! (0x40291138 + S). A line is printed when any of those (position aside) change,
//! or every block with --all. Every CPU or eDMA write to the slot's +0x28/+0x29
//! is caught by an SRAM watchpoint (interpreter only, so DTEMU_NO_JIT is set
//! here) and printed with its PC under the block it happened in.
//!
//! usage: slot7log FW.syx [--card IMG] [--load SNAP] [--save SNAP] [--instr N]
//!        [--slot S] [--all] [--press KEY@T[+HOLD]].. [--midi HEX@T]..
//!        [--mute A..B].. [--shot T]..
//! Clocks are instruction counts relative to the start of the run (k, M, G).
//! --mute A..B: in every block from A to B, before the intake, store 0 to the
//! slot's +0x28 and +0x29 and clear its history +0x2c..+0x5b (what core-ar2
//! 0.23's h1 leaves; h1 runs later in the block, which only matters for a trig
//! in the mute's own blocks).

use dtemu::firmware::Firmware;
use dtemu::machine::Machine;
use std::path::Path;

const INTAKE: u32 = 0x4012_1134;
const SLOTS: u32 = 0x8000_5b30;
const SLOT_SIZE: u32 = 0x5c;
const MASK_NOW: u32 = 0x8000_586c;
const MASK_LAST: u32 = 0x8000_5868;
const TRIG_STATE: u32 = 0x8000_e508;
const TRIG_FLAGS: u32 = 0x8000_e53c;
const OWNERS: u32 = 0x4029_1138;
const VOICE_OF_TRACK: u32 = 0x4025_a3a0;

fn num(s: &str) -> u64 {
    let s = s.replace('_', "");
    let (n, mul) = match s.chars().last() {
        Some('M') => (&s[..s.len() - 1], 1_000_000),
        Some('G') => (&s[..s.len() - 1], 1_000_000_000),
        Some('k') => (&s[..s.len() - 1], 1_000),
        _ => (&s[..], 1),
    };
    n.parse::<f64>().map(|v| (v * mul as f64) as u64).expect("number")
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Row {
    start: bool,
    stop: bool,
    now7: bool,
    last7: bool,
    playing: u8,
    fade: u8,
    ts: [u32; 2],
    fl: [u32; 2],
    owner: u8,
}

enum Ev {
    Key(String, bool),
    Midi(Vec<u8>),
    Shot,
}

fn main() {
    // The SRAM watchpoint is seen by the interpreter only.
    std::env::set_var("DTEMU_NO_JIT", "1");
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut syx = None;
    let (mut card, mut load, mut save) = (None, None, None);
    let mut instr = 1_000_000_000u64;
    let mut slot = 7u32;
    let mut all = false;
    let mut events: Vec<(u64, Ev)> = Vec::new();
    let mut mutes: Vec<(u64, u64)> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--card" => card = it.next().cloned(),
            "--load" => load = it.next().cloned(),
            "--save" => save = it.next().cloned(),
            "--instr" => instr = num(it.next().unwrap()),
            "--slot" => slot = num(it.next().unwrap()) as u32,
            "--all" => all = true,
            "--press" => {
                let v = it.next().unwrap();
                let (k, t) = v.split_once('@').expect("--press KEY@T[+HOLD]");
                let (t, hold) = match t.split_once('+') {
                    Some((t, h)) => (num(t), num(h)),
                    None => (num(t), 20_000_000),
                };
                events.push((t, Ev::Key(k.to_string(), true)));
                events.push((t + hold, Ev::Key(k.to_string(), false)));
            }
            "--midi" => {
                let v = it.next().unwrap();
                let (h, t) = v.split_once('@').expect("--midi HEX@T");
                let b = (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect();
                events.push((num(t), Ev::Midi(b)));
            }
            "--mute" => {
                let v = it.next().unwrap();
                let (x, y) = v.split_once("..").expect("--mute A..B");
                mutes.push((num(x), num(y)));
            }
            "--shot" => events.push((num(it.next().unwrap()), Ev::Shot)),
            _ => syx = Some(a.clone()),
        }
    }
    let syx = syx.expect("firmware file");
    let fw = Firmware::from_file(Path::new(&syx)).unwrap();
    let mut m = Machine::new(&fw, 128).unwrap();
    if let Some(p) = &card {
        m.attach_card(Path::new(p)).unwrap();
    }
    if let Some(p) = &load {
        dtemu::snapshot::load(&mut m, Path::new(p)).unwrap();
        println!("restored {p} at clock {}", m.now());
    }
    let base = SLOTS + SLOT_SIZE * slot;
    let p28 = base + 0x28;
    // Watch +0x28 and +0x29 (SRAM offsets).
    let o = p28 & 0xFFFF;
    m.cpu.bus.sram_watch = Some((o, o + 2));
    // The tracks whose voice is this slot.
    let tracks: Vec<u32> = (0..12).filter(|&t| m.cpu.bus.peek8(VOICE_OF_TRACK + t) as u32 == slot).collect();
    println!("slot {slot}: struct {base:08x}, +0x28 at {p28:08x}; tracks {tracks:?} (voice table {VOICE_OF_TRACK:08x})");
    let (ta, tb) = (tracks.first().copied().unwrap_or(0), tracks.get(1).copied().unwrap_or(0));
    let t0 = m.now();
    let end = t0 + instr;
    events.sort_by_key(|e| e.0);
    let mut ev = events.into_iter().peekable();
    m.add_breakpoint(INTAKE);
    let (mut blocks, mut playing_blocks, mut writes, mut unexplained) = (0u64, 0u64, 0u64, 0u64);
    let mut prev: Option<Row> = None;
    let mut last_mask_bit = false; // MASK_LAST bit as the previous block's intake set it
    let mut was_muted = false;
    loop {
        let next = ev.peek().map_or(end, |e| (t0 + e.0).min(end));
        let s = m.run_until(next);
        match s {
            dtemu::cpu::Stop::Hook(INTAKE) => {
                m.add_breakpoint(INTAKE);
                blocks += 1;
                let rel = m.now() - t0;
                let b = &m.cpu.bus;
                let (d3, d5) = (m.cpu.d[3], m.cpu.d[5]);
                let r = Row {
                    start: d3 >> slot & 1 != 0,
                    stop: d5 >> slot & 1 != 0,
                    now7: b.peek32(MASK_NOW) >> slot & 1 != 0,
                    last7: b.peek32(MASK_LAST) >> slot & 1 != 0,
                    playing: b.peek8(p28),
                    fade: b.peek8(p28 + 1),
                    ts: [b.peek32(TRIG_STATE + 4 * ta), b.peek32(TRIG_STATE + 4 * tb)],
                    fl: [b.peek32(TRIG_FLAGS + 4 * ta), b.peek32(TRIG_FLAGS + 4 * tb)],
                    owner: b.peek8(OWNERS + slot),
                };
                let pos = b.peek32(base + 0x04);
                if r.playing != 0 {
                    playing_blocks += 1;
                }
                // Writes since the previous stop, i.e. in the previous block.
                let log: Vec<_> = std::mem::take(&mut m.cpu.bus.watch_log);
                for (pc, a, n, v) in &log {
                    writes += 1;
                    let dma = pc & 1 != 0;
                    // A set of +0x28 (v != 0 at p28) that no start bit explains: the
                    // previous block's MASK_LAST bit is what the trig setup acts on.
                    let set28 = *a == p28 && (*v & 0xff) != 0 || *a + n - 1 == p28 && n > &1 && (*v >> (8 * (a + n - 1 - p28))) & 0xff != 0;
                    let flag = if set28 && !last_mask_bit { unexplained += 1; "  <-- SET WITH MASK_LAST BIT CLEAR" } else { "" };
                    println!("    write pc={:08x}{} [{a:08x}].{n} <- {v:08x}{flag}", pc & !1, if dma { " (eDMA)" } else { "" });
                }
                let muted = mutes.iter().any(|&(x, y)| rel >= x && rel < y);
                if all || prev != Some(r) || muted != was_muted {
                    println!(
                        "blk {blocks:>7} t={:>6}M start={} stop={} MASK_NOW={} MASK_LAST={} +28={} +29={} pos={pos:08x} ts{ta}={} ts{tb}={} fl{ta}={:05x} fl{tb}={:05x} own={}{}",
                        rel / 1_000_000, r.start as u8, r.stop as u8, r.now7 as u8, r.last7 as u8, r.playing, r.fade,
                        r.ts[0], r.ts[1], r.fl[0], r.fl[1], r.owner as i8,
                        if muted { " MUTED" } else { "" }
                    );
                }
                if muted {
                    let b = &mut m.cpu.bus;
                    b.poke8(p28, 0);
                    b.poke8(p28 + 1, 0);
                    for k in 0..0x30 {
                        b.poke8(base + 0x2c + k, 0);
                    }
                }
                was_muted = muted;
                prev = Some(r);
                // The bit the intake is about to copy into MASK_LAST for the next block.
                last_mask_bit = r.now7;
            }
            dtemu::cpu::Stop::Fault(v, pc) => {
                println!("fault vector {v} at {pc:08x}");
                break;
            }
            _ => {}
        }
        if m.now() >= end {
            break;
        }
        while ev.peek().is_some_and(|e| t0 + e.0 <= m.now()) {
            let (t, e) = ev.next().unwrap();
            match e {
                Ev::Key(k, down) => {
                    let ok = m.key_named(&k, down);
                    println!("t={}M key {k} {}{}", t / 1_000_000, if down { "down" } else { "up" }, if ok { "" } else { " (unknown key)" });
                }
                Ev::Midi(b) => {
                    println!("t={}M midi {b:02x?}", t / 1_000_000);
                    m.midi_send(&b);
                }
                Ev::Shot => {
                    println!("t={}M screen:", t / 1_000_000);
                    print!("{}", Machine::pixels_ascii(&m.panel_pixels()));
                }
            }
        }
    }
    println!("screen at end:");
    print!("{}", Machine::pixels_ascii(&m.panel_pixels()));
    println!(
        "summary: {blocks} blocks, slot {slot} +0x28 != 0 in {playing_blocks}; {writes} writes to +0x28/+0x29 ({} more not logged); sets of +0x28 with MASK_LAST bit clear: {unexplained}",
        m.cpu.bus.watch_hits.saturating_sub(writes)
    );
    if let Some(p) = &save {
        dtemu::snapshot::save(&m, Path::new(p)).unwrap();
        println!("saved {p}");
    }
}
