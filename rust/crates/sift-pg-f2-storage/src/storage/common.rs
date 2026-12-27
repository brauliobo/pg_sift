use crate::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
#[cfg(feature = "host-pg")]
use crate::f2::storage::abi::{SiftPartBuf, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
#[cfg(feature = "host-pg")]
use crate::host::sift_host_derived_seg_corrupt;
#[cfg(feature = "host-pg")]
use core::cmp::Ordering;
#[cfg(feature = "host-pg")]
use core::ffi::c_char;
#[cfg(feature = "host-pg")]
use core::ffi::c_int;
use core::ffi::c_void;
use core::ptr;
#[cfg(feature = "host-pg")]
use core::slice;
#[cfg(feature = "host-pg")]
use sift_abi::SiftStatus;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;
pub(crate) unsafe fn host_alloc_raw(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::default();
    let sz = bytes.max(1);
    unsafe { sift_host_alloc(cx, ptr::null_mut(), sz, align, zero, &mut eb) }
}
pub(crate) fn host_palloc(bytes: usize, zero: bool) -> *mut u8 {
    unsafe { host_alloc_raw(ptr::null_mut(), bytes, 8, zero) }.cast::<u8>()
}
#[cfg(feature = "host-pg")]
pub unsafe fn host_alloc_bytes(bytes: usize, zero: bool) -> *mut u8 {
    unsafe { host_alloc_raw(ptr::null_mut(), bytes, 0, zero) }.cast::<u8>()
}
pub(crate) fn host_palloc_copy(src: &[u8]) -> *mut u8 {
    unsafe {
        let out = host_palloc(src.len(), false);
        if out.is_null() {
            return ptr::null_mut();
        }
        if !src.is_empty() {
            sift_pg_base::guard::write_slice(out, src.as_ref());
        }
        out
    }
}
pub(crate) unsafe fn host_repalloc(ptr_arg: *mut c_void, new_bytes: usize) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_realloc(ptr_arg, ptr::null_mut(), new_bytes.max(1), &mut eb).cast::<u8>() }
}
pub(crate) unsafe fn host_pfree<T>(ptr_arg: *mut T) {
    if !ptr_arg.is_null() {
        unsafe { sift_host_free(ptr_arg) };
    }
}
#[cfg(feature = "host-pg")]
pub(crate) struct PgFreePtr(pub(crate) *mut c_void);
#[cfg(feature = "host-pg")]
impl Drop for PgFreePtr {
    fn drop(&mut self) {
        unsafe { host_pfree(self.0) };
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn host_free_ptr<T>(ptr_arg: *mut T) {
    unsafe { host_pfree(ptr_arg) };
}
pub(crate) fn host_palloc_slice<T: Copy>(items: &[T]) -> *mut T {
    if items.is_empty() {
        return ptr::null_mut();
    }
    let bytes = core::mem::size_of_val(items);
    let out = host_palloc(bytes, false).cast::<T>();
    if out.is_null() {
        return ptr::null_mut();
    }
    unsafe { sift_pg_base::guard::write_slice(out, items.as_ref()) };
    out
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn host_grow_copy(
    cx: *mut HostMemCtx,
    old_ptr: *mut c_void,
    old_len: usize,
    new_len: usize,
    align: usize,
) -> *mut c_void {
    unsafe {
        let dst = host_alloc_raw(cx, new_len, align, false);
        if dst.is_null() {
            return ptr::null_mut();
        }
        if !old_ptr.is_null() && old_len > 0 {
            let copy_len = old_len.min(new_len);
            ptr::copy_nonoverlapping(old_ptr.cast::<u8>(), dst.cast::<u8>(), copy_len);
            sift_host_free(old_ptr);
        } else if !old_ptr.is_null() {
            sift_host_free(old_ptr);
        }
        dst
    }
}
pub(crate) unsafe fn collect_c_blobs<'a>(
    blobs: *const *const c_void,
    lens: *const u64,
    n: i32,
    min_len: usize,
) -> Option<Vec<&'a [u8]>> {
    if n <= 0 || blobs.is_null() || lens.is_null() {
        return None;
    }
    let count = n as usize;
    let mut slices = Vec::with_capacity(count);
    for i in 0..count {
        let (p, l) = unsafe { (*blobs.add(i), *lens.add(i)) };
        if p.is_null() || (l as usize) < min_len {
            return None;
        }
        slices.push(unsafe { core::slice::from_raw_parts(p.cast::<u8>(), l as usize) });
    }
    Some(slices)
}
#[inline]
pub(crate) fn corrupt_data(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptData {
        msg: msg.into(),
        detail: String::new(),
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    crate::guard::read_le_u64(buf, off)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    let mut b = [0u8; 4];
    b.copy_from_slice(&buf[off..off + 4]);
    u32::from_le_bytes(b)
}
#[cfg(feature = "host-pg")]
pub unsafe fn part_buf_reserve(buf: &mut SiftPartBuf, extra: u64) -> bool {
    let Some(need) = buf.len.checked_add(extra) else {
        return false;
    };
    if need <= buf.cap {
        return true;
    }
    let grown = if buf.cap <= (1u64 << 20) {
        buf.cap.saturating_mul(2).max(1024)
    } else {
        buf.cap.saturating_add(buf.cap / 2)
    };
    let new_cap = grown.max(need);
    let Ok(new_cap_usize) = usize::try_from(new_cap) else {
        return false;
    };
    let new_data = unsafe { host_alloc_bytes(new_cap_usize, false) };
    if new_data.is_null() {
        return false;
    }
    if !buf.data.is_null() {
        if buf.len > 0 {
            unsafe { ptr::copy_nonoverlapping(buf.data, new_data, buf.len as usize) };
        }
        unsafe { host_free_ptr(buf.data) };
    }
    buf.data = new_data;
    buf.cap = new_cap;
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
    *buf = SiftPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
}
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn pg_mcxt_reset(cx: *mut sift_abi::HostMemCtx) {
    if !cx.is_null() {
        let mut eb = sift_abi::SiftErrBufUninit::new();
        let _ = unsafe { sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr()) };
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn pg_mcxt_delete(cx: *mut sift_abi::HostMemCtx) {
    if !cx.is_null() {
        let mut eb = sift_abi::SiftErrBufUninit::new();
        let _ = unsafe { sift_host_pg_mcxt_delete(cx, eb.as_mut_ptr()) };
    }
}
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::frame::{pg_rs_call, pg_rs_call_out};
#[cfg(feature = "host-pg")]
pub unsafe fn pg_rs_seg_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    f: F,
) {
    unsafe {
        let corrupt = |st, eb: &SiftErrBuf| {
            if st == SiftStatus::ErrCorruptIndex && !rel.is_null() && !part.is_null() {
                let pgen = (*part.cast::<crate::host::CPart>()).hdr.part_gen;
                sift_host_derived_seg_corrupt(rel, pgen, eb.msg.as_ptr().cast());
            }
        };
        sift_pg_base::pg::frame::pg_rs_call_or(rel, f, corrupt);
    }
}
#[cfg(feature = "host-pg")]
pub fn pg_alloc_in(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    let sz = bytes.max(1);
    let ptr = unsafe { sift_host_alloc(cx, ptr::null_mut(), sz, 0, zero, &mut eb) };
    if ptr.is_null() {
        return Err(err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(ptr.cast::<u8>())
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_alloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    pg_alloc_in(ptr::null_mut(), bytes, zero)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    crate::guard::err_from_buf(st, eb)
}
#[cfg(feature = "host-pg")]
pub(crate) fn copy_slice_to_pg<T: Copy>(
    src: &[T],
    alloc_min_one: bool,
) -> Result<*mut T, SiftError> {
    if src.is_empty() && !alloc_min_one {
        return Ok(ptr::null_mut());
    }
    let bytes = src.len().max(usize::from(alloc_min_one)) * core::mem::size_of::<T>();
    let raw = pg_alloc_cur(bytes, false)?.cast::<T>();
    unsafe { sift_pg_base::guard::write_slice(raw, src.as_ref()) };
    Ok(raw)
}
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn opt_cstr_str<'a>(p: *const c_char) -> &'a str {
    unsafe { crate::guard::cstr_or_empty(p) }
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn check_interrupts() -> Result<(), SiftError> {
    sift_pg_base::pg::check_interrupts()
}
#[cfg(feature = "host-pg")]
pub use crate::host::sift_f2c_current_mem_ctx;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_open_desc<P>(
    rel: *mut sift_abi::HostRel,
    desc: *const crate::f2::storage::abi::SiftPartDesc,
    part_id: u32,
) -> *mut P {
    unsafe {
        crate::f2::storage::part::base::api::sift_part_open_desc(rel, desc.cast(), part_id).cast()
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_read_section<T>(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    len_out: *mut u64,
) -> *mut T {
    unsafe {
        crate::f2::storage::part::base::api::sift_part_read_section(rel, part, tag, len_out).cast()
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_section_length(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const crate::f2::storage::part::base::CSecDirEntry,
) -> u64 {
    unsafe { crate::f2::storage::part::base::api::sift_part_section_length(rel, part, sec) }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_view_section(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const crate::f2::storage::part::base::CSecDirEntry,
) -> *const c_void {
    unsafe { crate::f2::storage::part::base::api::sift_part_view_section(rel, part, sec) }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_read_section_bytes(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const crate::f2::storage::part::base::CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    unsafe {
        crate::f2::storage::part::base::api::sift_part_read_section_bytes(
            rel, part, sec, off, len, dst,
        );
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_write(
    rel: *mut sift_abi::HostRel,
    input: *const c_void,
) -> crate::f2::storage::abi::SiftPartDesc {
    let d = unsafe { crate::f2::storage::part::base::api::sift_part_write(rel, input.cast()) };
    unsafe { ptr::read((&raw const d).cast()) }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn compact_lineage_read_for_ledger(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    previous: *const c_void,
    lin_out: *mut c_void,
) -> bool {
    unsafe {
        crate::f2::storage::compact::runner::xform_lineage_api::sift_compact_lineage_read_for_ledger(
            rel,
            part,
            previous,
            lin_out.cast(),
        )
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn dv_read(
    rel: *mut sift_abi::HostRel,
    desc: *const crate::f2::storage::abi::SiftPartDesc,
    pid: u32,
    grows: *const u16,
) -> *mut c_void {
    unsafe {
        crate::f2::storage::l0::delvec::api::sift_dv_read(rel, desc.cast(), pid, grows).cast()
    }
}
#[cfg(feature = "host-pg")]
pub use crate::abi::consts::MAX_ALLOC_SIZE;
#[cfg(all(feature = "host-pg", feature = "testing"))]
unsafe extern "C" {
    fn sift_compact_phase_visit(visit: core::ffi::c_int);
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn compact_visit(visit: sift_f2_compact::visit::CompactVisit) {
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
#[inline]
pub fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn corrupt_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptIndex {
        msg: msg.into(),
        detail: String::new(),
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn corrupt_data_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptData {
        msg: msg.into(),
        detail: String::new(),
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn limit_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::Limit {
        msg: msg.into(),
        detail: String::new(),
        hint: hint.into(),
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn invalid_err(msg: impl Into<String>) -> SiftError {
    SiftError::InvalidParam { msg: msg.into() }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn unsupported_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::Unsupported {
        msg: msg.into(),
        detail: String::new(),
        hint: hint.into(),
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn oom_err() -> SiftError {
    SiftError::Oom {
        msg: "out of memory".to_owned(),
        hint: String::new(),
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn check_eb(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn status_from_eb(eb: &SiftErrBuf, fallback: SiftStatus) -> SiftStatus {
    if eb.status != 0 {
        SiftStatus::from_u32(eb.status)
    } else {
        fallback
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn scope_alloc(bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::default();
    let p = unsafe {
        crate::f2::storage::abi::granule::sift_f2d_scope_alloc(bytes.max(1), zero, &mut eb)
    };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn mcxt_alloc(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::default();
    let p = unsafe { crate::c::sift_host_alloc(cx, ptr::null_mut(), bytes, 0, zero, &mut eb) };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn host_realloc(
    ptr_arg: *mut c_void,
    bytes: usize,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::default();
    let q = unsafe { crate::c::sift_host_realloc(ptr_arg, ptr::null_mut(), bytes, &mut eb) };
    if q.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(q)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn scope_alloc_huge(bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::default();
    let p = unsafe {
        crate::f2::storage::abi::granule::sift_f2d_scope_alloc_huge(bytes.max(1), &mut eb)
    };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn scope_free<T>(ptr_arg: *mut T) {
    if !ptr_arg.is_null() {
        unsafe { crate::f2::storage::abi::granule::sift_f2d_scope_free(ptr_arg.cast()) };
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn col_f8_key(f: f64) -> i64 {
    let b = if f.is_nan() {
        0x7FF8_0000_0000_0000u64
    } else {
        f.to_bits()
    };
    let mask = (((b as i64) >> 63) as u64) >> 1;
    (b ^ mask) as i64
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn scope_alloc_t<T>(len: usize, zero: bool) -> Result<*mut T, SiftError> {
    let bytes = len
        .checked_mul(core::mem::size_of::<T>())
        .ok_or_else(|| limit_err("allocation size overflow", ""))?;
    scope_alloc(bytes, zero).map(|p| p.cast::<T>())
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn raw_slice<'a, T>(ptr_arg: *const T, len: usize) -> &'a [T] {
    if ptr_arg.is_null() || len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(ptr_arg, len) }
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn raw_slice_mut<'a, T>(ptr_arg: *mut T, len: usize) -> &'a mut [T] {
    if ptr_arg.is_null() || len == 0 {
        &mut []
    } else {
        unsafe { core::slice::from_raw_parts_mut(ptr_arg, len) }
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn opt_raw_slice<'a, T>(ptr_arg: *const T, len: usize) -> Option<&'a [T]> {
    if ptr_arg.is_null() {
        None
    } else {
        Some(unsafe { raw_slice(ptr_arg, len) })
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn write_opt<T>(out: *mut T, val: T) {
    if let Some(p) = unsafe { out.as_mut() } {
        *p = val;
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_f2_str_cmp(a: *const c_char, alen: u32, b: *const c_char, blen: u32) -> c_int {
    let sa = if alen == 0 {
        &[][..]
    } else {
        unsafe { slice::from_raw_parts(a.cast::<u8>(), alen as usize) }
    };
    let sb = if blen == 0 {
        &[][..]
    } else {
        unsafe { slice::from_raw_parts(b.cast::<u8>(), blen as usize) }
    };
    match sa.cmp(sb) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
