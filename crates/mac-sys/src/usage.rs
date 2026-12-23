//! What this program has used so far, for measuring.

use std::mem;

use anyhow::{Result, ensure};
use libc::{RUSAGE_SELF, getrusage, integer_t, task_info, timeval};

/// Counted by macOS for all threads together.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// Seconds on a processor, in the program and in the kernel for it.
    pub processor: f64,
    /// Calls of the kernel: the ordinary ones, such as reading and writing.
    pub calls: u32,
    /// Its other calls, such as waking a thread.
    pub mach_calls: u32,
    /// How often a processor went from one thread to another.
    pub switches: u32,
}

impl Usage {
    /// What was used since `before`.
    #[must_use]
    pub fn since(self, before: Self) -> Self {
        Self {
            processor: self.processor - before.processor,
            // macOS's own counters start over at 32 bits.
            calls: self.calls.wrapping_sub(before.calls),
            mach_calls: self.mach_calls.wrapping_sub(before.mach_calls),
            switches: self.switches.wrapping_sub(before.switches),
        }
    }
}

/// `task_events_info` of `mach/task_info.h`, which libc lacks.
#[repr(C)]
#[derive(Default)]
struct Events {
    faults: integer_t,
    pageins: integer_t,
    cow_faults: integer_t,
    messages_sent: integer_t,
    messages_received: integer_t,
    syscalls_mach: integer_t,
    syscalls_unix: integer_t,
    csw: integer_t,
}

unsafe extern "C" {
    /// This program, for the kernel. libc has it only as deprecated.
    static mach_task_self_: libc::mach_port_t;
}

const TASK_EVENTS_INFO: u32 = 2;

/// Of this program, until now.
pub fn now() -> Result<Usage> {
    let mut events = Events::default();
    let mut count = (size_of::<Events>() / size_of::<integer_t>()) as u32;
    // SAFETY: macOS sets `mach_task_self_` before the program starts and never changes it. `events` has the layout that this kind of question asks for, and `count` is its length in integers.
    let result = unsafe {
        task_info(
            mach_task_self_,
            TASK_EVENTS_INFO,
            (&raw mut events).cast(),
            &mut count,
        )
    };
    ensure!(result == 0, "macOS does not count kernel calls: {result}");
    // SAFETY: all zeros is a valid `rusage`, which holds only numbers.
    let mut times: libc::rusage = unsafe { mem::zeroed() };
    // SAFETY: `times` is valid for writing.
    let result = unsafe { getrusage(RUSAGE_SELF, &mut times) };
    ensure!(result == 0, "macOS does not tell the processor time");
    let seconds = |time: timeval| time.tv_sec as f64 + f64::from(time.tv_usec) / 1e6;
    Ok(Usage {
        processor: seconds(times.ru_utime) + seconds(times.ru_stime),
        calls: events.syscalls_unix.cast_unsigned(),
        mach_calls: events.syscalls_mach.cast_unsigned(),
        switches: events.csw.cast_unsigned(),
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn counts_kernel_calls() {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/null")
            .unwrap();
        let before = now().unwrap();
        for _ in 0..1000 {
            file.write_all(b"x").unwrap();
        }
        // Other tests run beside this one.
        assert!(now().unwrap().since(before).calls >= 1000);
    }
}
