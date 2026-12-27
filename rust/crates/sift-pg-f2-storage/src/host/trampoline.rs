use super::*;
use crate::pg::externs::sift_host_try_thunk;
use core::mem::MaybeUninit;

/// Runs `f` inside `SIFT_HOST_TRY`, returning `Ok(val)` or `Err(status)` with
/// `err` populated on a PG error.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread; `f` must not panic.
#[inline]
pub unsafe fn try_thunk<T: Copy, F: FnOnce() -> T + Copy>(
    err: *mut SiftErrBuf,
    f: F,
) -> Result<T, SiftStatus> {
    struct HostTryState<T, F> {
        f: F,
        out: MaybeUninit<T>,
    }
    unsafe extern "C" fn trampoline<T: Copy, F: FnOnce() -> T + Copy>(raw: *mut c_void) {
        // SAFETY: `raw` points to stack-pinned `HostTryState<T, F>`; `F: Copy` guarantees zero `Drop` locals.
        unsafe {
            let st = &mut *raw.cast::<HostTryState<T, F>>();
            let func = st.f;
            st.out.write(func());
        }
    }
    let mut st = HostTryState {
        f,
        out: MaybeUninit::<T>::uninit(),
    };
    // SAFETY: `trampoline` runs inside C `SIFT_HOST_TRY` and writes `st.out` iff returning `Ok`.
    let status = unsafe { sift_host_try_thunk(trampoline::<T, F>, (&raw mut st).cast(), err) };
    if status == SiftStatus::Ok {
        // SAFETY: `trampoline` initialized `st.out`.
        Ok(unsafe { st.out.assume_init() })
    } else {
        Err(status)
    }
}

/// Runs a `Copy` closure returning `()` inside `SIFT_HOST_TRY`, returning `SiftStatus`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread; `f` must not panic.
#[inline]
pub unsafe fn host_try_unit<F: FnOnce() + Copy>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    // SAFETY: delegates to `try_thunk`.
    match unsafe { try_thunk(err, f) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
