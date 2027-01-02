//! Only the boot processor runs the local dispatcher and delivers interrupts.
//! This instrumentation is omitted from every single-backend image.

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use effect_stm::{Controlled, LocalControl};
use stm_baremetal::control::{CpuLocal, IrqPort, LocalState, MaskLocalIrq};

// SAFETY: All three startup files provide these C ABI entry points. Only
// the privileged boot CPU uses them, after exception setup is complete.
unsafe extern "C" {
    fn irq_mask() -> u32;
    fn irq_restore(masked: u32);
    fn irq_masked() -> u32;
    fn trigger_irq();
    fn ticks_start();
    fn ticks_stop();
    fn stack_used() -> u32;
}

struct Boot;

impl CpuLocal for Boot {
    fn local() -> &'static LocalState {
        static STATE: LocalState = LocalState::new();
        &STATE
    }
}

impl IrqPort for Boot {
    fn mask() -> bool {
        // SAFETY: Boot is private to this pinned, privileged CPU.
        unsafe { irq_mask() != 0 }
    }

    fn unmask() {
        // SAFETY: The last guard restores the saved enabled state.
        unsafe { irq_restore(0) }
    }
}

type Mask = MaskLocalIrq<Boot>;

fn masked() -> bool {
    // SAFETY: Read-only access to the current CPU's interrupt mask.
    unsafe { irq_masked() != 0 }
}

static REQUESTS: AtomicU32 = AtomicU32::new(0);

// SAFETY: Startup references only these fixed ABI symbols. QMP reads the
// counters and interrupted PCs from RAM after the completion marker.
#[unsafe(no_mangle)]
static PROBE_INFO: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
#[unsafe(no_mangle)]
static TICK_PCS: [AtomicU32; 512] = [const { AtomicU32::new(0) }; 512];

#[unsafe(no_mangle)]
extern "C" fn on_tick(pc: usize) {
    // Each test image lies below 4 GiB. The timer has only one writer.
    let index = PROBE_INFO[0].load(SeqCst) as usize;
    if let Some(slot) = TICK_PCS.get(index) {
        slot.store(pc as u32, SeqCst);
        PROBE_INFO[0].store(index as u32 + 1, SeqCst);
    }
}

#[unsafe(no_mangle)]
extern "C" fn on_request() -> u32 {
    REQUESTS.fetch_add(1, SeqCst);
    0
}

#[unsafe(no_mangle)]
extern "C" fn high_task() {}

#[cfg(not(target_arch = "arm"))]
#[unsafe(no_mangle)]
extern "C" fn secondary_main() {}

fn nested() -> bool {
    if masked() {
        return false;
    }
    let outer = Mask::enter();
    let inner = Mask::enter();
    // SAFETY: The wake vector is installed. Only one pending event is injected.
    unsafe { trigger_irq() };
    drop(outer);
    let held = masked() && REQUESTS.load(SeqCst) == 0;
    drop(inner);
    let delivered = !masked() && REQUESTS.load(SeqCst) == 1;

    let saved = Boot::mask();
    let result = super::verify::<Controlled<super::Ss, Mask>>();
    let preserved = masked();
    // SAFETY: Restore precisely the state saved before the outer mask.
    unsafe { irq_restore(u32::from(saved)) };
    held && delivered && result && preserved && !masked()
}

fn sample() -> bool {
    // SAFETY: Handlers are installed and the timer runs only in this phase.
    unsafe { ticks_start() };
    let mut ok = true;
    for _ in 0..100_000 {
        ok &= super::verify::<super::Mv>();
        if PROBE_INFO[0].load(SeqCst) as usize == TICK_PCS.len() {
            break;
        }
    }
    // SAFETY: Paired with ticks_start on this CPU.
    unsafe { ticks_stop() };
    ok && PROBE_INFO[0].load(SeqCst) > 0
}

pub(super) fn run() -> u32 {
    let flags = u32::from(nested()) | u32::from(sample()) << 1;
    // SAFETY: The startup code painted the low stack before any calls.
    PROBE_INFO[1].store(unsafe { stack_used() }, SeqCst);
    flags
}
