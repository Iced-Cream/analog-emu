//! The USB MIDI hand-over (`Machine::feed_usb_midi`) on a small synthetic
//! guest: an idle loop, stand-ins for the OS's `queue_send` and `sem_post` that
//! log the level they run at, and a task-switch interrupt. No OS file needed.

use super::*;

const IDLE: u32 = 0x4001_0000;
const QUEUE_SEND: u32 = 0x4001_0100;
const SEM_POST: u32 = 0x4001_0200;
const SWITCH: u32 = 0x4001_0300;

// The guest's log.
const LOG: u32 = 0x4100_0000;
const LEVEL_SEND: u32 = LOG;
const LEVEL_POST: u32 = LOG + 4;
const SWITCH_SR: u32 = LOG + 8;
const SWITCH_PC: u32 = LOG + 12;
const SWITCHES: u32 = LOG + 16;
const ITEM: u32 = LOG + 20;
const EVENT: u32 = LOG + 24;

const SP: u32 = 0x4070_0000;
/// The level the guest gives the USB source: neither OS's, so a test that sees
/// it sees it read at run time.
const LEVEL: u8 = 3;
const NOTE: [u8; 3] = [0x90, 60, 100];

struct Code(Vec<u8>);

impl Code {
    fn w(mut self, v: &[u16]) -> Code {
        self.0.extend(v.iter().flat_map(|w| w.to_be_bytes()));
        self
    }
    /// An opcode, then a 32-bit absolute address or immediate.
    fn l(self, op: u16, v: u32) -> Code {
        self.w(&[op, (v >> 16) as u16, v as u16])
    }
    /// Log SR; spoil what a call may change.
    fn log_sr(self, at: u32) -> Code {
        // moveq #0,d0; move.w sr,d0; move.l d0,at
        self.w(&[0x7000, 0x40C0]).l(0x23C0, at)
    }
    fn spoil(self) -> Code {
        // moveq #-1,d0; moveq #-1,d1; movea.l d1,a0; movea.l d1,a1
        self.w(&[0x70FF, 0x72FF, 0x2041, 0x2241])
    }
}

fn guest() -> Machine {
    let mut p = Profile::rytm_174("synthetic".into(), vec![IDLE]);
    p.entry = IDLE;
    p.queue_send = QUEUE_SEND;
    p.sem_post = SEM_POST;
    let (q, event) = (p.usb_midi_queue, p.midi_event);
    let sem = p.midi_pool_sem;
    let mut img = vec![0u8; 0x1_1000];
    let mut put = |a: u32, c: Code| {
        let o = (a - MAIN_LOAD) as usize;
        img[o..o + c.0.len()].copy_from_slice(&c.0);
    };
    put(IDLE, Code(vec![]).w(&[0x60FE])); // bra.b *
    // queue_send(queue, item): log the level and the item, count it.
    put(QUEUE_SEND, Code(vec![]).log_sr(LEVEL_SEND).w(&[0x202F, 8]).l(0x23C0, ITEM).l(0x52B9, q + 4).spoil().w(&[0x4E75]));
    // sem_post(event): log the level, ask for the switch (INTC2 source 13).
    put(
        SEM_POST,
        Code(vec![]).log_sr(LEVEL_POST).w(&[0x202F, 4]).l(0x23C0, EVENT).l(0x203C, 1 << 13).l(0x81B9, 0xFC05_0014).spoil().w(&[0x4E75]),
    );
    // The switch: withdraw the request, log what it interrupted, take the item.
    put(
        SWITCH,
        Code(vec![])
            .w(&[0x2F00])
            .l(0x203C, !(1 << 13))
            .l(0xC1B9, 0xFC05_0014)
            .w(&[0x202F, 4])
            .l(0x23C0, SWITCH_SR)
            .w(&[0x202F, 8])
            .l(0x23C0, SWITCH_PC)
            .l(0x53B9, q + 4)
            .l(0x52B9, SWITCHES)
            .w(&[0x201F, 0x4E73]),
    );
    let mut m = Machine::with_profile(p, &img, &[], None, 128).unwrap();
    m.opts.fast_idle = true;
    let c = &mut m.cpu;
    c.pc = IDLE;
    c.set_sr(0x2015); // supervisor, level 0, X Z C set
    c.a[7] = SP;
    c.d[0] = 0x1111_1111;
    c.d[1] = 0x2222_2222;
    c.a[0] = 0x3333_3333;
    c.a[1] = 0x4444_4444;
    c.bus.poke32(DEFAULT_VBR + 4 * (64 + 2 * 64 + 13), SWITCH);
    c.bus.poke32(q + 16, 63);
    c.bus.poke32(sem, 8);
    c.bus.io.intc[2].icr[13] = 1;
    c.bus.io.intc[1].icr[6] = LEVEL;
    c.bus.io.intc[1].imr &= !(1 << 6);
    assert_ne!(event, 0);
    m
}

fn run(m: &mut Machine, clocks: u64) {
    let t = m.now() + clocks;
    while m.now() < t {
        let s = m.run_until(t);
        assert!(matches!(s, Stop::Budget), "{s:?}");
    }
}

fn run_to(m: &mut Machine, pc: u32) {
    m.add_breakpoint(pc);
    let t = m.now() + 1_000_000;
    let s = m.run_until(t);
    assert!(matches!(s, Stop::Hook(p) if p == pc), "{s:?}");
}

fn level(m: &Machine, at: u32) -> u32 {
    m.cpu.bus.peek32(at) >> 8 & 7
}

fn log(m: &Machine) -> Vec<u32> {
    (0..7).map(|k| m.cpu.bus.peek32(LOG + 4 * k)).collect()
}

fn assert_idle_restored(m: &Machine) {
    let c = &m.cpu;
    assert_eq!((c.pc, c.sr, c.a[7]), (IDLE, 0x2015, SP));
    assert_eq!((c.d[0], c.d[1], c.a[0], c.a[1]), (0x1111_1111, 0x2222_2222, 0x3333_3333, 0x4444_4444));
}

#[test]
fn both_calls_run_at_the_usb_interrupts_level() {
    let mut m = guest();
    m.usb_midi_send(&NOTE);
    run(&mut m, 1_000_000);
    assert_eq!((level(&m, LEVEL_SEND), level(&m, LEVEL_POST)), (LEVEL as u32, LEVEL as u32));
    assert_eq!(m.cpu.bus.peek32(EVENT), m.prof.midi_event);
    assert_eq!(m.cpu.bus.peek32(SWITCHES), 1);
}

#[test]
fn the_switch_interrupts_the_idle_loop_itself() {
    let mut m = guest();
    m.usb_midi_send(&NOTE);
    run(&mut m, 1_000_000);
    assert_eq!(m.cpu.bus.peek32(SWITCH_PC), IDLE);
    assert_eq!(m.cpu.bus.peek32(SWITCH_SR) & 0xFFFF, 0x2015);
}

#[test]
fn sr_stack_and_registers_come_back() {
    let mut m = guest();
    m.usb_midi_send(&NOTE);
    run_to(&mut m, SWITCH);
    // At the handler: only the exception frame is on the stack.
    assert_eq!(m.cpu.a[7], SP - 8);
    assert_eq!((m.cpu.d[0], m.cpu.d[1], m.cpu.a[0], m.cpu.a[1]), (0x1111_1111, 0x2222_2222, 0x3333_3333, 0x4444_4444));
    run(&mut m, 1_000_000);
    assert_idle_restored(&m);
}

#[test]
fn no_clock_is_skipped_before_the_switch() {
    let mut m = guest();
    m.usb_midi_send(&NOTE);
    run_to(&mut m, SEM_POST);
    let posted = m.now();
    run_to(&mut m, SWITCH);
    assert!(m.now() - posted < 64, "{} clocks", m.now() - posted);
    // The skip does work here: the idle loop is jumped over afterwards.
    let skipped = m.stats.idle_skipped;
    run(&mut m, 1_000_000);
    assert!(m.stats.idle_skipped - skipped > 900_000);
}

#[test]
fn nothing_is_handed_over_where_the_interrupt_could_not_be_taken() {
    let mut m = guest();
    m.cpu.set_sr(0x2000 | (LEVEL as u16) << 8);
    m.usb_midi_send(&NOTE);
    run(&mut m, 1_000_000);
    assert_eq!((m.cpu.bus.io.usb_in.len(), m.cpu.bus.peek32(ITEM)), (1, 0));
    m.cpu.set_sr(0x2000);
    run(&mut m, 1_000_000);
    assert_eq!((m.cpu.bus.io.usb_in.len(), m.cpu.bus.peek32(SWITCHES)), (0, 1));
}

#[test]
fn a_source_not_set_up_keeps_the_idle_tasks_level() {
    let no_level = |m: &mut Machine| m.cpu.bus.io.intc[1].icr[6] = 0;
    let masked = |m: &mut Machine| m.cpu.bus.io.intc[1].imr |= 1 << 6;
    let unknown = |m: &mut Machine| m.prof.usb_soft_irq = None;
    for f in [&no_level as &dyn Fn(&mut Machine), &masked, &unknown] {
        let mut m = guest();
        f(&mut m);
        m.usb_midi_send(&NOTE);
        run(&mut m, 1_000_000);
        assert_eq!((level(&m, LEVEL_SEND), level(&m, LEVEL_POST)), (0, 0));
        assert_eq!((m.cpu.bus.peek32(SWITCHES), m.usb_fed), (1, (0, 1)));
        assert_eq!(m.cpu.a[7], SP);
    }
}

#[test]
fn a_long_sysex_is_one_chain_in_order() {
    let mut m = guest();
    let mut msg = vec![0xF0];
    msg.extend((0..400).map(|k| (k % 127) as u8));
    msg.push(0xF7);
    m.usb_midi_send(&msg);
    run(&mut m, 1_000_000);
    let b = &m.cpu.bus;
    let (mut blk, mut got) = (b.peek32(ITEM), Vec::new());
    while blk != 0 {
        let n = b.peek32(blk);
        got.extend((0..n).map(|k| b.peek8(blk + 8 + k)));
        blk = b.peek32(blk + 4);
    }
    assert_eq!(got, msg);
    assert_eq!((level(&m, LEVEL_SEND), m.usb_fed), (LEVEL as u32, (1, 0)));
    assert_idle_restored(&m);
}

#[test]
fn a_snapshot_holds_no_half_done_hand_over() {
    let mut whole = guest();
    whole.usb_midi_send(&NOTE);
    run(&mut whole, 1_000_000);
    for (k, at) in [QUEUE_SEND, SEM_POST].into_iter().enumerate() {
        let path = std::env::temp_dir().join(format!("dtemu-usb-midi-{}-{k}.snap", std::process::id()));
        let mut m = guest();
        m.usb_midi_send(&NOTE);
        run_to(&mut m, at);
        assert!(m.usb_call.is_some());
        m.add_breakpoint(SWITCH);
        crate::snapshot::save(&mut m, &path).unwrap();
        assert!(m.usb_call.is_none());
        assert_eq!(m.breakpoints, [SWITCH]);
        let mut back = guest();
        // The state loaded replaces one with a hand-over of its own.
        back.usb_midi_send(&NOTE);
        run_to(&mut back, SEM_POST);
        crate::snapshot::load(&mut back, &path).unwrap();
        std::fs::remove_file(&path).unwrap();
        run(&mut back, 1_000_000);
        assert_eq!(log(&back), log(&whole));
        assert_idle_restored(&back);
    }
}

#[test]
fn the_block_compiler_does_the_same() {
    let done = |jit: bool| {
        let mut m = guest();
        m.cpu.jitw = None;
        m.cpu.jit = jit.then(|| Box::new(crate::jit::Jit::new(m.cpu.bus.icache_flushes)));
        for k in 0..3000u32 {
            m.usb_midi_send(&[0x90, (k % 128) as u8, 100]);
        }
        run(&mut m, 3_000_000);
        assert_eq!((m.usb_fed, m.cpu.bus.peek32(SWITCHES)), ((3000, 0), 3000));
        m
    };
    let (a, b) = (done(false), done(true));
    assert!(b.cpu.jit_runs > 0);
    assert_eq!((a.now(), a.stats.idle_skipped), (b.now(), b.stats.idle_skipped));
    assert_eq!(log(&a), log(&b));
    assert!(a.cpu.bus.ddr == b.cpu.bus.ddr);
    assert_idle_restored(&a);
    assert_idle_restored(&b);
}
