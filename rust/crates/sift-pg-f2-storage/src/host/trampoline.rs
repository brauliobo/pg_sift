use super::*;
use crate::pg::externs::sift_host_try_thunk;
use core::mem::MaybeUninit;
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
    let status = unsafe { sift_host_try_thunk(trampoline::<T, F>, (&raw mut st).cast(), err) };
    if status == SiftStatus::Ok {
        Ok(unsafe { st.out.assume_init() })
    } else {
        Err(status)
    }
}
#[inline]
pub unsafe fn host_try_unit<F: FnOnce() + Copy>(err: &mut SiftErrBuf, f: F) -> SiftStatus {
    match unsafe { try_thunk(err, f) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
