//! QEMU board image. Architecture-specific startup and exception entry live in start.S.
#![no_std]

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

// SAFETY: Startup calls this unique symbol once on the primary CPU.
#[unsafe(no_mangle)]
pub extern "C" fn run_trials() -> u32 {
    u32::from(stm_baremetal::ss_stm().is_ok_and(|t| t.balances == [900, 600]))
}
