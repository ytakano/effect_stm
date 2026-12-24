//! Linux/x86-64 instruction and syscall boundary.

use crate::{Capabilities, Stamp};
use anyhow::{Result, ensure};
use std::{arch::x86_64::__cpuid, marker::PhantomData, rc::Rc};

fn timespec_ns(t: libc::timespec) -> Option<u64> {
    if !(0..1_000_000_000).contains(&t.tv_nsec) {
        return None;
    }
    u64::try_from(t.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(t.tv_nsec as u64)
}

/// Read CLOCK_MONOTONIC_RAW. Zero indicates an unavailable or invalid timestamp.
/// The caller must independently verify the underlying Linux clocksource.
#[inline]
pub fn raw_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts is writable and the clock_gettime call retains no pointer.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &mut ts) } == 0 {
        timespec_ns(ts).unwrap_or(0)
    } else {
        0
    }
}

// The Linux TSC permission and affinity checks are thread-specific.
pub(crate) struct Reader(PhantomData<Rc<()>>);

impl Reader {
    pub(crate) fn open(cpu: usize) -> Result<(Self, Capabilities)> {
        // SAFETY: the zeroed bytes represent the empty cpu_set_t bit mask.
        let mut mask: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: mask is writable at the supplied size. The CPU index is
        // bounded before CPU_ISSET and sched_getcpu takes no arguments.
        let pinned = unsafe {
            libc::sched_getaffinity(0, size_of_val(&mask), &mut mask) == 0
                && cpu < libc::CPU_SETSIZE as usize
                && libc::CPU_COUNT(&mask) == 1
                && libc::CPU_ISSET(cpu, &mask)
                && libc::sched_getcpu() == cpu as i32
        };
        ensure!(pinned, "inconsistent: thread is not pinned to CPU {cpu}");
        let mut mode: libc::c_int = 0;
        // SAFETY: PR_GET_TSC writes one int to the supplied pointer.
        let rc = unsafe { libc::prctl(libc::PR_GET_TSC, &mut mode, 0usize, 0usize, 0usize) };
        ensure!(
            rc == 0 && mode == libc::PR_TSC_ENABLE,
            "uncheckable: PR_GET_TSC denied"
        );
        // SAFETY: ARCH_GET_CPUID takes no pointer and returns the current
        // thread's permission. Do not issue CPUID if the query fails.
        let cpuid = unsafe { libc::syscall(libc::SYS_arch_prctl, 0x1011u64, 0usize) };
        ensure!(cpuid == 1, "uncheckable: ARCH_GET_CPUID denied");
        let basic = __cpuid(0).eax;
        ensure!(
            basic >= 1 && __cpuid(0x8000_0000).eax >= 0x8000_0007,
            "uncheckable: missing extended CPUID leaves"
        );
        let flags = __cpuid(1);
        let nominal_hz = if basic >= 0x15 {
            let r = __cpuid(0x15);
            if r.eax != 0 && r.ebx != 0 && r.ecx != 0 {
                Some((u64::from(r.ecx) * u64::from(r.ebx)) / u64::from(r.eax))
            } else {
                None
            }
        } else {
            None
        };
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: ts is writable and the call retains no pointer.
        let rc = unsafe { libc::clock_getres(libc::CLOCK_MONOTONIC_RAW, &mut ts) };
        ensure!(rc == 0, "uncheckable: RAW resolution unavailable");
        let mut capabilities = Capabilities {
            tsc: flags.edx & (1 << 4) != 0,
            rdtscp: __cpuid(0x8000_0001).edx & (1 << 27) != 0,
            invariant_tsc: __cpuid(0x8000_0007).edx & (1 << 8) != 0,
            hypervisor: flags.ecx & (1 << 31) != 0,
            aux: 0,
            nominal_hz,
            resolution_ns: timespec_ns(ts).unwrap_or(0),
        };
        capabilities.check()?;
        let reader = Self(PhantomData);
        capabilities.aux = reader.read().aux;
        Ok((reader, capabilities))
    }

    #[inline(always)]
    pub(crate) fn read(&self) -> Stamp {
        let (lo, hi, aux): (u32, u32, u32);
        // SAFETY: open checked RDTSCP and thread access. SSE2 fences are
        // baseline x86-64. No stack or memory operands, all outputs declared.
        // MFENCE drains prior stores, RDTSCP orders older loads, LFENCE
        // prevents younger work from crossing the read. Keep the implicit
        // compiler memory clobber (no nomem/readonly) at both boundaries.
        unsafe {
            std::arch::asm!(
                "mfence", "rdtscp", "lfence",
                out("eax") lo, out("edx") hi, out("ecx") aux,
                options(nostack, preserves_flags),
            );
        }
        Stamp {
            ticks: u64::from(hi) << 32 | u64::from(lo),
            aux,
        }
    }
}
