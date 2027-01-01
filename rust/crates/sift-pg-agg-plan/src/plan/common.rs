use crate::c::sift_host_free;
pub use crate::guard::{opt_slice as c_slice, opt_slice_mut as c_slice_mut};
use core::mem::size_of;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
pub use sift_pg_base::guard::write_opt;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::frame::global as pg_global;
pub fn req_mut<'a, T>(p: Option<&'a mut T>, what: &str) -> Result<&'a mut T, SiftError> {
    p.ok_or_else(|| SiftError::invalid(format!("{what}: null pointer")))
}
pub trait HostBuffer {
    unsafe fn reserve_in(
        &mut self,
        cxt: Option<&HostMemCtx>,
        len: u32,
        cap: &mut u32,
        need: u32,
        first_cap: u32,
    ) -> Result<(), SiftError>;
}
impl<T> HostBuffer for *mut T {
    unsafe fn reserve_in(
        &mut self,
        cxt: Option<&HostMemCtx>,
        len: u32,
        cap: &mut u32,
        need: u32,
        first_cap: u32,
    ) -> Result<(), SiftError> {
        unsafe {
            if need <= *cap {
                return Ok(());
            }
            let base = if *cap != 0 { cap.saturating_mul(2) } else { first_cap };
            let ncap = need.checked_next_power_of_two().unwrap_or(u32::MAX).max(base);
            let bytes = (ncap as usize) * size_of::<T>();
            let raw = sift_pg_base::pg::mem::palloc_aligned_in_checked(
                sift_pg_base::pg::mem::context_ptr(cxt),
                bytes,
                0,
                false,
            )?
            .cast::<T>();
            let old = *self;
            if !old.is_null() {
                if len > 0 {
                    sift_pg_base::guard::copy_opt(old, raw, len as usize);
                }
                sift_host_free(old);
            }
            *self = raw;
            *cap = ncap;
            Ok(())
        }
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_call<F>(f: F)
where
    F: FnOnce() -> Result<(), SiftError>,
{
    let body = |eb: &mut sift_abi::SiftErrBuf| unsafe { crate::guard::run_ffi(eb, || f()) };
    unsafe { pg_global::call(body) };
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_call_ret<T: Copy, F>(default: T, f: F) -> T
where
    F: FnOnce() -> Result<T, SiftError>,
{
    unsafe {
        let mut out = default;
        let body = |eb: &mut sift_abi::SiftErrBuf| {
            crate::guard::run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        };
        pg_global::call(body);
        out
    }
}

#[cfg(feature = "host-pg")]
pub(crate) trait StoredHandle<T> {
    unsafe fn borrow(&self) -> Option<sift_pg_base::pg::borrow::PgRef<'_, T>>;
}
#[cfg(feature = "host-pg")]
impl<T> StoredHandle<T> for Option<core::ptr::NonNull<T>> {
    unsafe fn borrow(&self) -> Option<sift_pg_base::pg::borrow::PgRef<'_, T>> {
        self.and_then(|p| unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(p.as_ptr()) })
    }
}
