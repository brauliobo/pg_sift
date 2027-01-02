use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use sift_abi::{HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::{Host, RelHandle, SiftError};
use sift_pg_base::c::CAbiHost;
use sift_pg_base::guard::run_ffi;
use sift_pg_base::{ffi_catch_keep, ffi_catch_or};
use sift_pg_runtime::csys::par_pool::{sift_par_pool_drain, sift_par_pool_start};
static HANDLE_LIVE: AtomicU64 = AtomicU64::new(0);
static HANDLE_DROPPED: AtomicU64 = AtomicU64::new(0);
static UNWIND_DROPS: AtomicU64 = AtomicU64::new(0);
#[derive(Debug)]
pub struct SelftestHandle {
    _tag: u64,
    _payload: Vec<u8>,
}
struct UnwindGuard;
impl Drop for UnwindGuard {
    fn drop(&mut self) {
        UNWIND_DROPS.fetch_add(1, Ordering::Relaxed);
    }
}
fn selftest_roundtrip_safe(x: u64, slot: &mut u64) {
    let pc = sift_simd::popcount_u64(x) as u64;
    *slot = x.wrapping_mul(3).wrapping_add(pc);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_selftest_roundtrip(
    x: u64,
    out: Option<&mut u64>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let err = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    // SAFETY: `err` is null or a valid writable `SiftErrBuf`.
    unsafe {
        run_ffi(err, || {
            let slot = out.ok_or_else(|| SiftError::invalid("out pointer must not be null"))?;
            selftest_roundtrip_safe(x, slot);
            Ok(())
        })
    }
}
fn panic_with(text: &str) {
    let _guard = UnwindGuard;
    panic!("{text}");
}
const COUNT_ITEMS: u32 = 64;
/// Counts items on pool threads only. The leader waits for a count that a failed worker never completes.
struct CountJob {
    next: AtomicU32,
    done: AtomicU32,
    running: AtomicU32,
    stopped: AtomicBool,
    bad_item: AtomicU32,
}
static COUNT_JOB: CountJob = CountJob {
    next: AtomicU32::new(0),
    done: AtomicU32::new(0),
    running: AtomicU32::new(0),
    stopped: AtomicBool::new(false),
    bad_item: AtomicU32::new(0),
};
impl CountJob {
    fn prepare(&self, bad_item: u32) {
        for count in [&self.next, &self.done, &self.running] {
            count.store(0, Ordering::SeqCst);
        }
        self.stopped.store(false, Ordering::SeqCst);
        self.bad_item.store(bad_item, Ordering::SeqCst);
    }
    fn count(&self) {
        self.running.fetch_add(1, Ordering::SeqCst);
        let _leaves = LeaveOnDrop(&self.running);
        while !self.stopped.load(Ordering::SeqCst) {
            let item = self.next.fetch_add(1, Ordering::SeqCst);
            if item >= COUNT_ITEMS {
                return;
            }
            if item == self.bad_item.load(Ordering::SeqCst) {
                panic_with("intentional panic in a worker thread");
            }
            std::thread::yield_now();
            self.done.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn wait(&self) -> Result<(), SiftError> {
        let limit = std::time::Instant::now() + core::time::Duration::from_secs(20);
        while self.done.load(Ordering::SeqCst) < COUNT_ITEMS && !self.stopped.load(Ordering::SeqCst) {
            if std::time::Instant::now() > limit {
                self.stopped.store(true, Ordering::SeqCst);
                sift_par_pool_drain();
                // the panic would hide that the leader had to wait
                sift_pg_base::kept::take();
                return Err(SiftError::invariant("the leader waits for a worker that failed"));
            }
            std::thread::yield_now();
        }
        sift_par_pool_drain();
        match self.running.load(Ordering::SeqCst) {
            0 => Ok(()),
            _ => Err(SiftError::invariant("the pool returned before all workers had stopped")),
        }
    }
}
struct LeaveOnDrop<'a>(&'a AtomicU32);
impl Drop for LeaveOnDrop<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
extern "C" fn count_worker(_worker: i32, _arg: *mut c_void) {
    ffi_catch_keep!((), COUNT_JOB.count());
}
extern "C" fn count_stop(_arg: *mut c_void) {
    COUNT_JOB.stopped.store(true, Ordering::SeqCst);
}
/// Panics in a guard (0), in each helper that runs a closure in a C try frame (1 to 4), in a callback below a guard (6),
/// in a callback without a guard (8) or below the frame of a PostgreSQL call in a callback that hides panics (9).
/// Kind 5 raises a PostgreSQL error in a try frame. Kind 100 + N runs a pool job of 64 items whose item N panics; from
/// 164 on none does.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_selftest_panic(kind: i32, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    use sift_pg_base::pg::{pg_try_call, pg_try_eb};
    use sift_pg_f2_storage::storage::compact::runner::pg_try::pg_try as compact_try;
    let drops = UNWIND_DROPS.load(Ordering::Relaxed);
    let raise = || panic_with("intentional panic in a try frame");
    if kind == 8 {
        ffi_catch_keep!((), panic_with("intentional panic in a callback without a guard"));
        return SiftStatus::Ok;
    }
    let err = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    // SAFETY: every closure keeps its values below its own panic, and `err` is the caller's buffer.
    unsafe {
        run_ffi(err, || {
            let result = match kind {
                0 => {
                    panic_with("intentional phase 0 selftest panic");
                    Ok(())
                }
                1 => pg_try_call(raise),
                2 => sift_pg_base::guard::call_host(|eb| pg_try_eb(eb, raise)),
                3 => compact_try(raise),
                4 => sift_pg_bm25::dispatch::host_try(raise),
                6 => {
                    ffi_catch_keep!((), panic_with("intentional panic in a callback"));
                    Ok(())
                }
                9 => {
                    ffi_catch_or!(
                        (),
                        sift_pg_base::pg::frame::global::call(|_| {
                            panic_with("intentional panic below a frame");
                            SiftStatus::Ok
                        })
                    );
                    return Ok(());
                }
                100.. => {
                    let item = kind as u32 - 100;
                    COUNT_JOB.prepare(item);
                    sift_par_pool_start(4, count_worker, count_stop, core::ptr::null_mut());
                    let counted = COUNT_JOB.wait();
                    if item >= COUNT_ITEMS {
                        return counted;
                    }
                    counted
                }
                _ => {
                    return pg_try_call(|| {
                        let cx = sift_pg_base::pg::mcxt_current();
                        sift_pg_base::pg::server::MemoryContextAlloc(cx, usize::MAX);
                    });
                }
            };
            if UNWIND_DROPS.load(Ordering::Relaxed) != drops + 1 {
                return Err(SiftError::invariant("the panic did not drop its values"));
            }
            result
        })
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_selftest_host_err(
    rel: Option<&HostRel>,
    bad_blkno: u32,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let err = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    let rel = rel.map_or(core::ptr::null_mut(), HostRel::as_ptr);
    unsafe {
        run_ffi(err, || {
            let _guard = UnwindGuard;
            let mut page = [0u8; SIFT_RS_BLCKSZ];
            CAbiHost.read_page(RelHandle::from_raw(rel), bad_blkno, &mut page)?;
            Ok(())
        })
    }
}
fn selftest_handle_new_safe(tag: u64) -> *mut SelftestHandle {
    let payload = vec![(tag & 0xFF) as u8; 4096];
    let boxed = Box::new(SelftestHandle { _tag: tag, _payload: payload });
    HANDLE_LIVE.fetch_add(1, Ordering::Relaxed);
    Box::into_raw(boxed)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_selftest_handle_new(tag: u64, err: Option<&mut SiftErrBuf>) -> *mut SelftestHandle {
    let mut ptr = core::ptr::null_mut();
    let err = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    // SAFETY: caller upholds `err` pointer contract.
    let st = unsafe { run_ffi(err, || Ok(ptr = selftest_handle_new_safe(tag))) };
    if st.is_ok() { ptr } else { core::ptr::null_mut() }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_handle_drop(ptr: *mut SelftestHandle) {
    if ptr.is_null() {
        return;
    }
    ffi_catch_or!((), {
        // SAFETY: `ptr` was created with `Box::into_raw` in `sift_rs_selftest_handle_new`.
        unsafe { sift_pg_base::guard::drop_raw_box(ptr) };
        HANDLE_LIVE.fetch_sub(1, Ordering::Relaxed);
        HANDLE_DROPPED.fetch_add(1, Ordering::Relaxed);
    });
}
fn selftest_counts_snapshot() -> (u64, u64, u64) {
    (HANDLE_LIVE.load(Ordering::Relaxed), HANDLE_DROPPED.load(Ordering::Relaxed), UNWIND_DROPS.load(Ordering::Relaxed))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_selftest_counts(
    live_out: Option<&mut u64>,
    dropped_out: Option<&mut u64>,
    unwind_drops_out: Option<&mut u64>,
) {
    let (live, dropped, unwind_drops) = selftest_counts_snapshot();
    if let Some(out) = live_out {
        *out = live;
    }
    if let Some(out) = dropped_out {
        *out = dropped;
    }
    if let Some(out) = unwind_drops_out {
        *out = unwind_drops;
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_sift_ffi_selftest: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    sift_rs_selftest_counts as *const (),
    sift_rs_selftest_handle_new as *const (),
    sift_rs_selftest_host_err as *const (),
    sift_rs_selftest_panic as *const (),
    sift_rs_selftest_roundtrip as *const (),
]);
