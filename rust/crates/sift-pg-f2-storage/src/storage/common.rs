#[cfg(feature = "host-pg")]
use crate::f2::storage::abi::SiftPartBuf;
#[cfg(feature = "host-pg")]
use core::cmp::Ordering;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::mem::{alloc_typed_in, context_ptr};

#[cfg(feature = "host-pg")]
use core::ptr;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) use sift_pg_base::guard::free_opt as host_pfree;
#[cfg(feature = "host-pg")]
pub(crate) struct PgFreePtr(pub(crate) *mut c_void);
#[cfg(feature = "host-pg")]
impl Drop for PgFreePtr {
    fn drop(&mut self) {
        unsafe { host_pfree(self.0) };
    }
}
#[cfg(feature = "host-pg")]
pub use sift_pg_base::guard::free_opt as host_free_ptr;
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn host_grow_copy<'a, T: Copy>(
    cx: Option<&'a HostMemCtx>,
    old: &[T],
    count: usize,
) -> Result<sift_pg_base::pg::PgSlice<'a, MaybeUninit<T>>, SiftError> {
    let data = alloc_typed_in::<MaybeUninit<T>>(context_ptr(cx), count, false)?;
    unsafe {
        let mut slots = sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(data, count))
            .ok_or_else(crate::storage::common::oom_err)?;
        slots[..old.len()].write_copy_of_slice(old);
        Ok(slots)
    }
}
#[inline]
pub(crate) fn corrupt_data(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(msg)
}
#[inline]
pub(crate) fn or_raise<T>(res: Result<T, SiftError>) -> T {
    match res {
        Ok(v) => v,
        Err(e) => unsafe { raise_sift_err(e) },
    }
}
#[cfg(feature = "host-pg")]
pub use sift_abi::bytes::{read_u32_le, read_u64_le};
#[cfg(feature = "host-pg")]
pub unsafe fn part_buf_reserve(buf: &mut SiftPartBuf, extra: u64) -> bool {
    let Some(need) = buf.len.checked_add(extra) else {
        return false;
    };
    if need <= buf.cap {
        return true;
    }
    let grown =
        if buf.cap <= (1u64 << 20) { buf.cap.saturating_mul(2).max(1024) } else { buf.cap.saturating_add(buf.cap / 2) };
    let new_cap = grown.max(need);
    let Ok(new_cap_usize) = usize::try_from(new_cap) else {
        return false;
    };
    unsafe {
        let new_data = or_raise(sift_pg_base::pg::mem::alloc_typed::<u8>(new_cap_usize, false));
        if !buf.data.is_null() {
            if buf.len > 0 {
                sift_pg_base::guard::copy_opt(buf.data, new_data, buf.len as usize);
            }
            host_free_ptr(buf.data);
        }
        buf.data = new_data;
        buf.cap = new_cap;
    }
    true
}
#[cfg(feature = "host-pg")]
pub unsafe fn part_buf_append(buf: &mut SiftPartBuf, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    if !unsafe { part_buf_reserve(buf, bytes.len() as u64) } {
        return false;
    }
    unsafe { sift_pg_base::guard::write_slice(buf.data.add(buf.len as usize), bytes.as_ref()) };
    buf.len += bytes.len() as u64;
    true
}
#[cfg(feature = "host-pg")]
pub unsafe fn part_buf_free(buf: &mut SiftPartBuf) {
    if !buf.data.is_null() {
        unsafe { host_free_ptr(buf.data) };
    }
    *buf = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
}
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::frame::{pg_rs_call, pg_rs_call_out};
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::mcxt::{pg_alloc_cur, pg_alloc_in};
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::mcxt::{pg_mcxt_delete, pg_mcxt_reset};
#[cfg(feature = "host-pg")]
#[inline]
pub fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    crate::guard::err_from_buf(st, eb)
}
#[cfg(feature = "host-pg")]
pub(crate) use crate::guard::cstr_or_empty;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::check_interrupts;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_open_desc<'a>(
    rel: &'a sift_abi::HostRel,
    desc: &crate::f2::storage::abi::SiftPartDesc,
    part_id: u32,
) -> &'a crate::host::CPart {
    unsafe { &*crate::storage::part::base::api::sift_part_open_desc(rel.as_ptr(), ptr::from_ref(desc).cast(), part_id) }
}
#[cfg(feature = "host-pg")]
pub(crate) use crate::f2::storage::part::base::api::sift_part_section_length as part_section_length;
#[cfg(feature = "host-pg")]
pub(crate) use crate::f2::storage::part::base::api::sift_part_view_section as part_view_section;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_write(
    rel: &sift_abi::HostRel,
    input: &crate::storage::granule::part::write_abi::CPartIn,
) -> crate::f2::storage::abi::SiftPartDesc {
    let d = unsafe { crate::f2::storage::part::base::api::sift_part_write(rel.as_ptr(), ptr::from_ref(input).cast()) };
    unsafe { ptr::read((&raw const d).cast()) }
}
#[cfg(feature = "host-pg")]
pub use crate::abi::consts::MAX_ALLOC_SIZE;
#[cfg(all(feature = "host-pg", feature = "testing"))]
unsafe extern "C" {
    fn sift_compact_phase_visit(visit: core::ffi::c_int);
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn compact_visit(visit: sift_f2_compact::visit::CompactVisit) {
    #[cfg(feature = "testing")]
    unsafe {
        sift_compact_phase_visit(visit as core::ffi::c_int)
    };
    #[cfg(not(feature = "testing"))]
    let _ = visit;
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn maxalign_u64(n: u64) -> u64 {
    (n + 7) & !7
}
#[cfg(feature = "host-pg")]
pub use sift_abi::bytes::range_within;
#[cfg(feature = "host-pg")]
#[inline]
pub fn corrupt_err(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(msg)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn corrupt_data_err(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(msg)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn limit_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::limit(msg, hint)
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn invalid_err(msg: impl Into<String>) -> SiftError {
    SiftError::invalid(msg)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn unsupported_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::unsupported(msg, hint)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn oom_err() -> SiftError {
    SiftError::oom("out of memory", String::new())
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn check_eb(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok { Ok(()) } else { Err(err_from_buf(st, eb)) }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn status_from_eb(eb: &SiftErrBuf, fallback: SiftStatus) -> SiftStatus {
    if eb.status != 0 { SiftStatus::from_u32(eb.status) } else { fallback }
}
#[inline]
#[cfg(feature = "host-pg")]
fn allocate_scope<T>(len: usize, zero: bool, huge: bool) -> Result<ScopeSlice<MaybeUninit<T>>, SiftError> {
    let bytes = sift_pg_base::pg::mem::checked_array_bytes::<T>(len)?.max(1);
    let mut out = ptr::null_mut();
    crate::guard::call_host(|eb| {
        out = unsafe {
            if huge {
                crate::storage::abi::granule::sift_f2d_scope_alloc_huge(bytes, eb)
            } else {
                crate::storage::abi::granule::sift_f2d_scope_alloc(bytes, zero, eb)
            }
        };
        if out.is_null() {
            let st = SiftStatus::from_u32(eb.status);
            if st.is_ok() { SiftStatus::ErrOom } else { st }
        } else {
            SiftStatus::Ok
        }
    })?;
    unsafe { ScopeSlice::adopt(ptr::slice_from_raw_parts_mut(out.cast(), len).as_mut()) }
}
#[cold]
#[inline(never)]
pub(crate) unsafe fn raise_sift_err(e: SiftError) -> ! {
    #[cfg(feature = "host-pg")]
    {
        let mut eb = SiftErrBuf::zero();
        let st = unsafe { sift_pg_base::guard::write_error(&mut eb, &e) };
        drop(e);
        unsafe { crate::f2::storage::abi::sift_pg_raise_status(ptr::null_mut(), st, &eb) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = e;
        std::process::abort()
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn scope_alloc(bytes: usize, zero: bool) -> Result<ScopeSlice<MaybeUninit<u8>>, SiftError> {
    scope_alloc_t(bytes, zero)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn scope_alloc_huge(bytes: usize) -> Result<ScopeSlice<MaybeUninit<u8>>, SiftError> {
    allocate_scope(bytes, false, true)
}
#[cfg(feature = "host-pg")]
pub(crate) use crate::storage::abi::granule::sift_f2d_scope_free as scope_free;
#[cfg(feature = "host-pg")]
use crate::storage::granule::ScopeSlice;
#[cfg(feature = "host-pg")]
use core::mem::MaybeUninit;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn col_f8_key(f: f64) -> i64 {
    let b = if f.is_nan() { 0x7FF8_0000_0000_0000u64 } else { f.to_bits() };
    let mask = (((b as i64) >> 63) as u64) >> 1;
    (b ^ mask) as i64
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn scope_alloc_t<T>(len: usize, zero: bool) -> Result<ScopeSlice<MaybeUninit<T>>, SiftError> {
    allocate_scope(len, zero, false)
}
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::guard::write_opt;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::guard::{opt_slice as raw_slice, opt_slice_mut as raw_slice_mut};
#[cfg(feature = "host-pg")]
pub fn sift_f2_str_cmp(a: &[u8], b: &[u8]) -> Ordering {
    a.cmp(b)
}
#[cfg(feature = "host-pg")]
pub(crate) struct ReleaseContext<'a>(pub(crate) Option<sift_pg_base::pg::PgMemCtx<'a>>);
#[cfg(feature = "host-pg")]
impl Drop for ReleaseContext<'_> {
    fn drop(&mut self) {
        if let Some(cx) = self.0.take() {
            unsafe { (crate::host::bindings().crt.sift_mem_delete_release)(cx.into_raw()) };
        }
    }
}
