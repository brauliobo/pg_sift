use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::{Host, RelHandle};
use sift_pg_base::c::CAbiHost;
use sift_pg_base::guard::{run_ffi, write_opt};
use sift_pg_base::require_mut;
use sift_pg_base::{ffi_catch_keep, ffi_catch_or};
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_roundtrip(x: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let f = || {
            let slot = require_mut(out, "out")?;
            let pc = sift_simd::popcount_u64(x) as u64;
            *slot = x.wrapping_mul(3).wrapping_add(pc);
            Ok(())
        };
        run_ffi(err, f)
    }
}
fn panic_with(text: &str) {
    let _guard = UnwindGuard;
    panic!("{text}");
}
extern "C" fn panic_job(_worker: i32, _arg: *mut c_void) {
    ffi_catch_keep!((), panic_with("intentional panic in a worker thread"));
}
extern "C" fn stop_job(_arg: *mut c_void) {}
/// Panics in a guard (0), in each helper that runs a closure in a C try frame (1 to 4), in a callback below a guard (6),
/// in a pool thread (7) or in a callback without a guard (8). Kind 5 raises a PostgreSQL error in a try frame.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_panic(kind: i32, err: *mut SiftErrBuf) -> SiftStatus {
    use sift_pg_base::pg::{pg_try_call, pg_try_eb};
    use sift_pg_f2_storage::storage::compact::runner::pg_try::pg_try as compact_try;
    let drops = UNWIND_DROPS.load(Ordering::Relaxed);
    let raise = || panic_with("intentional panic in a try frame");
    if kind == 8 {
        ffi_catch_keep!((), panic_with("intentional panic in a callback without a guard"));
        return SiftStatus::Ok;
    }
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
                7 => {
                    use sift_pg_runtime::csys::par_pool::{sift_par_pool_drain, sift_par_pool_start};
                    sift_par_pool_start(2, panic_job, stop_job, core::ptr::null_mut());
                    sift_par_pool_drain();
                    Ok(())
                }
                _ => {
                    return pg_try_call(|| {
                        let cx = sift_pg_base::pg::mcxt_current();
                        sift_pg_base::pg::server::MemoryContextAlloc(cx, usize::MAX);
                    });
                }
            };
            if UNWIND_DROPS.load(Ordering::Relaxed) != drops + 1 {
                return Err(sift_host::SiftError::invariant("the panic did not drop its values"));
            }
            result
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_host_err(
    rel: *mut HostRel,
    bad_blkno: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let _guard = UnwindGuard;
            let mut page = [0u8; SIFT_RS_BLCKSZ];
            CAbiHost.read_page(RelHandle::from_raw(rel), bad_blkno, &mut page)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_handle_new(tag: u64, err: *mut SiftErrBuf) -> *mut SelftestHandle {
    let mut ptr = core::ptr::null_mut();
    let st = unsafe {
        run_ffi(err, || {
            let payload = vec![(tag & 0xFF) as u8; 4096];
            let boxed = Box::new(SelftestHandle { _tag: tag, _payload: payload });
            HANDLE_LIVE.fetch_add(1, Ordering::Relaxed);
            ptr = Box::into_raw(boxed);
            Ok(())
        })
    };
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_counts(
    live_out: *mut u64,
    dropped_out: *mut u64,
    unwind_drops_out: *mut u64,
) {
    unsafe {
        write_opt(live_out, HANDLE_LIVE.load(Ordering::Relaxed));
        write_opt(dropped_out, HANDLE_DROPPED.load(Ordering::Relaxed));
        write_opt(unwind_drops_out, UNWIND_DROPS.load(Ordering::Relaxed));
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
