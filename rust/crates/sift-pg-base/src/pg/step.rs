//! Counts the instructions of a call by stepping through it in a child process, so that a test can limit them without
//! performance counters and on a loaded machine.

/// The instructions of `body` and of the two signals around it, or `None` where a process cannot step through another
/// or the build is not optimized.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64", not(debug_assertions))))]
pub(super) fn instructions<T>(_: impl Fn() -> T) -> Option<i64> {
    None
}

#[cfg(all(target_os = "linux", target_arch = "x86_64", not(debug_assertions)))]
pub(super) use linux::instructions;

#[cfg(all(target_os = "linux", target_arch = "x86_64", not(debug_assertions)))]
mod linux {
    use core::{
        cell::Cell,
        ffi::{c_int, c_long},
        hint::black_box,
    };

    use crate::pg::externs::kill;

    unsafe extern "C" {
        fn fork() -> c_int;
        fn ptrace(request: c_long, ...) -> c_long;
        fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
        fn raise(signal: c_int) -> c_int;
        fn _exit(status: c_int) -> !;
    }

    const TRACE_ME: c_long = 0;
    const SINGLE_STEP: c_long = 9;
    const TRAP: c_int = 5;
    const KILL: c_int = 9;
    const STOP: c_int = 19;

    pub(in crate::pg) fn instructions<T>(body: impl Fn() -> T) -> Option<i64> {
        black_box(body());
        // SAFETY: the child calls only `body` between its two stops and leaves without the cleanup of the backend, and
        // every request names that child while it is stopped, which nothing else waits for.
        unsafe {
            let child = fork();
            if child == 0 {
                if ptrace(TRACE_ME) == 0 {
                    raise(STOP);
                    black_box(body());
                    raise(STOP);
                }
                _exit(0);
            }
            let ended = Cell::new(child <= 0);
            let stopped_by = || {
                let mut status = 0;
                let changed = waitpid(child, &raw mut status, 0) == child;
                let stopped = changed && status & 0xff == 0x7f;
                ended.set(changed && !stopped);
                stopped.then_some(status >> 8)
            };
            let step = || {
                ptrace(SINGLE_STEP, child, 0 as c_long, 0 as c_long);
                stopped_by()
            };
            let mut steps = 0;
            let mut stop = (child > 0).then(stopped_by).flatten();
            let started = stop == Some(STOP);
            while started && {
                stop = step();
                stop == Some(TRAP)
            } {
                steps += 1;
            }
            if !ended.get() {
                kill(child, KILL);
                while stopped_by().is_some() {}
            }
            (started && stop == Some(STOP)).then_some(steps)
        }
    }
}
