use super::{abi, cube, dayblock, object, wire};
use crate::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::cube::out::ScopeOut;
use crate::host::{sift_host_alloc_huge, sift_host_realloc_huge};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgBytes};
use sift_pg_base::zero::FromZeros;
#[inline]
pub(crate) unsafe fn try_regrow_in(
    cx: &HostMemCtx,
    p: *mut u8,
    new_bytes: usize,
    zero: bool,
) -> Result<core::ptr::NonNull<u8>, SiftError> {
    let mut eb = SiftErrBuf::uninit_header();
    let out = if p.is_null() {
        unsafe {
            sift_host_alloc(cx.as_ptr(), ptr::null_mut(), new_bytes.max(1), 8, zero, eb.as_mut_ptr()).cast::<u8>()
        }
    } else {
        unsafe { sift_host_realloc(p, ptr::null_mut(), new_bytes.max(1), eb.as_mut_ptr()) }
    };
    if let Some(nn) = core::ptr::NonNull::new(out) {
        return Ok(nn);
    }
    Err(sift_pg_base::guard::err_from_buf(SiftStatus::ErrOom, &eb))
}
#[inline]
pub(crate) unsafe fn palloc_in(cx: &HostMemCtx, bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::uninit_header();
    unsafe { sift_host_alloc(cx.as_ptr(), ptr::null_mut(), bytes.max(1), 8, zero, eb.as_mut_ptr()).cast::<u8>() }
}
#[inline]
pub(crate) unsafe fn palloc(bytes: usize, zero: bool) -> *mut u8 {
    unsafe { palloc_in(sift_pg_base::pg::context(ptr::null_mut()), bytes, zero) }
}
#[inline]
pub(crate) unsafe fn regrow_in(cx: *mut HostMemCtx, p: *mut u8, new_bytes: usize) -> *mut u8 {
    unsafe {
        if p.is_null() {
            palloc_in(sift_pg_base::pg::context(cx), new_bytes, false)
        } else {
            let mut eb = SiftErrBuf::uninit_header();
            sift_host_realloc(p, ptr::null_mut(), new_bytes.max(1), eb.as_mut_ptr())
        }
    }
}
#[inline]
pub(crate) unsafe fn pfree<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { sift_host_free(p) };
    }
}
#[inline]
pub(crate) fn palloc_huge(bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::uninit_header();
    unsafe { sift_host_alloc_huge(ptr::null_mut(), bytes.max(1), 8, zero, eb.as_mut_ptr()) }
}
#[inline]
pub(crate) unsafe fn repalloc_huge(p: *mut c_void, new_bytes: usize) -> *mut u8 {
    let mut eb = SiftErrBuf::uninit_header();
    unsafe { sift_host_realloc_huge(p.cast(), new_bytes.max(1), eb.as_mut_ptr()) }
}
pub(crate) use sift_abi::align::align8_u64;
#[inline]
/// An empty byte string in the current memory context.
///
/// # Safety
/// The context is not reset while the string lives.
pub(crate) unsafe fn pg_bytes<'a>(cap: usize) -> Result<PgBytes<'a>, SiftError> {
    PgBytes::with_capacity_in(unsafe { McxtRef::from_raw(ptr::null_mut()) }, cap)
}
#[inline]
pub(in crate::cube) fn read_init_opt<T: FromZeros>(
    init_fn: impl FnOnce(&mut T, &mut bool) -> Result<(), sift_host::SiftError>,
) -> Result<Option<T>, sift_host::SiftError> {
    let mut val: T = FromZeros::new_zeroed();
    let mut ok = false;
    init_fn(&mut val, &mut ok)?;
    Ok(ok.then_some(val))
}
#[inline]
pub(crate) fn new_pool_budget(limit: usize, live_cx: &HostMemCtx) -> abi::SiftScopePoolBudgetC {
    abi::SiftScopePoolBudgetC { limit: limit as u64, used: 0, peak: 0, live_cx: live_cx.as_ptr() }
}
#[inline]
pub(crate) unsafe fn sort_lazy_table<T, K: Ord>(
    ptr: *mut T,
    n: u32,
    unsorted: &mut bool,
    last: &mut u32,
    key: impl FnMut(&T) -> K,
) {
    if !*unsorted {
        return;
    }
    if n > 1 {
        sift_host::sort::sort_unstable_by_key(unsafe { sift_pg_base::guard::opt_slice_mut(ptr, n as usize) }, key);
    }
    *unsorted = false;
    *last = 0;
}
#[inline]
pub(crate) fn lower_bound_u32(
    hi: u32,
    mut is_lt: impl FnMut(u32) -> Result<bool, sift_host::SiftError>,
) -> Result<u32, sift_host::SiftError> {
    Ok(sift_host::sort::try_partition_point_usize(0, hi as usize, |mid| is_lt(mid as u32))? as u32)
}
#[inline]
pub(in crate::cube) fn resolve_root_ord(
    m: &abi::SiftScopeMetaC,
    root: &abi::SiftScopeL2RootC,
    cached_ord: u32,
) -> Result<u32, sift_host::SiftError> {
    if cached_ord != u32::MAX {
        return Ok(cached_ord);
    }
    object::sift_rs_f2a_scope_root_ordinal(m, &*root)
}
#[derive(Default)]
pub(crate) struct KeyExclusion(*mut abi::SiftKeyExclC);
impl KeyExclusion {
    pub(crate) fn as_mut(&mut self) -> Option<&mut abi::SiftKeyExclC> {
        unsafe { self.0.as_mut() }
    }
    pub(crate) fn as_ref(&self) -> Option<&abi::SiftKeyExclC> {
        unsafe { self.0.as_ref() }
    }
    pub(crate) unsafe fn ensure(&mut self, shape: abi::SiftScopeShapeC) -> Result<&mut abi::SiftKeyExclC, SiftError> {
        if self.0.is_null() {
            let p = sift_pg_base::pg::alloc_typed::<abi::SiftKeyExclC>(1, true)?;
            if let Err(e) = unsafe { cube::scube_init_inner(&mut (*p).all, shape) } {
                unsafe { pfree(p) };
                return Err(e);
            }
            self.0 = p;
        }
        Ok(unsafe { &mut *self.0 })
    }
    pub(crate) fn transfer(mut self, dst: &mut *mut abi::SiftKeyExclC) {
        *dst = core::mem::take(&mut self.0);
    }
}
impl Drop for KeyExclusion {
    fn drop(&mut self) {
        unsafe {
            if let Some(ex) = self.0.as_mut() {
                free_excl_tables(&mut ex.all, Some(&mut ex.years), &mut ex.months, &mut ex.days, self.0.cast());
            }
        }
    }
}
pub(crate) unsafe fn key_excl_free(slot: &mut *mut abi::SiftKeyExclC) {
    drop(KeyExclusion(core::mem::take(slot)));
}
pub(crate) unsafe fn ensure_key_excl(
    slot: &mut *mut abi::SiftKeyExclC,
    shape: abi::SiftScopeShapeC,
) -> Result<&mut abi::SiftKeyExclC, SiftError> {
    if slot.is_null() {
        let mut owned = KeyExclusion::default();
        unsafe { owned.ensure(shape) }?;
        owned.transfer(slot);
    }
    Ok(unsafe { &mut **slot })
}
#[inline]
pub(crate) unsafe fn free_excl_tables(
    all: &mut abi::SiftScopeCubeAccC,
    years: Option<&mut abi::SiftScopeYearTableC>,
    months: &mut abi::SiftScopeMonthTableC,
    days: &mut abi::SiftScopeDayTableC,
    owner: *mut c_void,
) {
    unsafe {
        cube::sift_scube_free(all);
        if let Some(y) = years {
            dayblock::sift_syear_free(&mut *y);
        }
        cube::sift_smonth_free(months);
        dayblock::sift_sday_free(days);
        pfree(owner);
    }
}
#[inline]
pub(crate) unsafe fn create_temp_mcxt(name: *const core::ffi::c_char) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    let caller_cx = crate::host::sift_host_current_mcxt();
    let mut cx = ptr::null_mut();
    unsafe { abi::sift_f2a_allocset_exact_create(sift_pg_base::pg::context(caller_cx), name, &mut cx)? };
    Ok(cx)
}
#[inline]
pub(in crate::cube) fn for_each_timed_row(
    rr: &abi::SiftScopeRowsC,
    selected: impl IntoIterator<Item = u32>,
    mut on_row: impl FnMut(u32, i64) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if rr.time.is_null() {
            return Ok(());
        }
        for row in selected {
            if !rr.time_null.is_null() && sift_pg_base::guard::opt_slice(rr.time_null, rr.n as usize)[row as usize] != 0
            {
                continue;
            }
            let ts = sift_pg_base::guard::opt_slice(rr.time, rr.n as usize)[row as usize];
            on_row(row, ts)?;
        }
        Ok(())
    }
}
pub(crate) fn decode_gran_refs(
    bytes: &[u8],
    nrefs: u32,
    out: &mut [abi::SiftScopeGranRefC],
    err_msg: &str,
) -> Result<(), sift_host::SiftError> {
    let mut c = wire::WireCursor::new(bytes);
    let mut prev = 0i64;
    for (idx, slot) in out.iter_mut().take(nrefs as usize).enumerate() {
        let g = c.get_var();
        let slice = (c.get_var() as u32).wrapping_sub(1);
        prev = if idx == 0 { wire::wire_unzig(g) } else { prev + wire::wire_unzig(g) };
        *slot = abi::SiftScopeGranRefC { global_granule_idx: prev as u32, slice_id: slice };
    }
    if c.bad {
        return Err(crate::err_of(SiftStatus::ErrInvariant, err_msg));
    }
    Ok(())
}
#[inline]
pub(crate) const fn ord_i32(o: core::cmp::Ordering) -> i32 {
    o as i32
}
#[inline]
pub(crate) unsafe fn pg_vec_push_in<T>(
    mcxt: &HostMemCtx,
    ptr: &mut *mut T,
    len: &mut u32,
    cap: &mut u32,
    init_cap: u32,
    val: T,
) {
    unsafe {
        if *len == *cap {
            let ncap = if *cap == 0 { init_cap } else { *cap * 2 };
            *ptr = regrow_in(mcxt.as_ptr(), ptr.cast(), (ncap as usize) * core::mem::size_of::<T>()).cast::<T>();
            *cap = ncap;
        }
        ptr.add(*len as usize).write(val);
        *len += 1;
    }
}
#[inline]
pub(crate) unsafe fn pg_vec_push<T>(ptr: &mut *mut T, len: &mut u32, cap: &mut u32, init_cap: u32, val: T) {
    unsafe { pg_vec_push_in(sift_pg_base::pg::context(ptr::null_mut()), ptr, len, cap, init_cap, val) }
}
pub(crate) unsafe fn permute_fixed_records(buf: *mut u8, n: usize, rec_size: usize, order: &[usize]) {
    unsafe {
        let mut tmp = vec![0u8; n * rec_size];
        for (dst_i, &src_i) in order.iter().enumerate() {
            sift_pg_base::guard::copy_opt(buf.add(src_i * rec_size), tmp.as_mut_ptr().add(dst_i * rec_size), rec_size);
        }
        sift_pg_base::guard::copy_opt(tmp.as_ptr(), buf, n * rec_size);
    }
}
#[inline]
pub(crate) fn write_sec_footer(out: &mut dyn ScopeOut, cnt: u32, flags: u32, pool_len: u64) -> Result<(), SiftError> {
    out.put(&[cnt, flags])?;
    out.put(&pool_len)
}
#[inline]
pub(crate) const fn empty_owners() -> abi::SiftScopeOwnersC {
    abi::SiftScopeOwnersC { pm: ptr::null(), pos: 0, end: 0 }
}
pub use crate::f2::consts::EM_HLL_M;
pub const SIFT_AGG_USECS_PER_DAY: i64 = 86_400_000_000;
pub const SIFT_COAL_MEM_BLOOM: u32 = 1;
pub const SIFT_COAL_MEM_EXACT: u32 = 0;
pub const SIFT_COAL_MEM_RANGE: u32 = 2;
pub use crate::f2::consts::SIFT_COV_DIRECT;
pub const SIFT_EMIT_STREAM_POOL_CAP: u64 = 2 * 1024 * 1024;
pub const SIFT_ENT_MONTH_MIN_ROWS: u64 = 64;
pub const SIFT_ENT_MONTH_MAP_MIN_ROWS: u64 = 16;
pub const SIFT_ENT_MONTH_MAP_MULTIDIM_MIN_ROWS: u64 = 20;
pub const SIFT_ENT_MONTH_MAP_MULTIDIM_MAX_DIMS: u16 = 6;
/// Minimum rows per `(entity, month)` slot before `SEC_SCOPE_ENTITY_MONTH` is
/// dropped as sparse. Non-map scopes and wide builds (`ndims > 6`) keep the
/// 64-row floor so sparse high-cardinality wide builds drop early without
/// bloating disk or temp files; narrow map-measure scopes (`ndims <= 1`) use
/// 16 rows/slot and multi-dim map-measure scopes (`2 <= ndims <= 6`) use 12
/// rows/slot so realistic multi-dim scopes retain `SEC_SCOPE_ENTITY_MONTH`
/// and day masks.
#[inline]
pub const fn em_min_rows(has_map_meas: bool, ndims: u16) -> u64 {
    if !has_map_meas || ndims > SIFT_ENT_MONTH_MAP_MULTIDIM_MAX_DIMS {
        SIFT_ENT_MONTH_MIN_ROWS
    } else if ndims <= 1 {
        SIFT_ENT_MONTH_MAP_MIN_ROWS
    } else {
        SIFT_ENT_MONTH_MAP_MULTIDIM_MIN_ROWS
    }
}
pub const SIFT_EXT_TOP2_MIN_ROWS: u32 = 128;
pub const SIFT_L1_ROWBUF_FOLD_SMALL: usize = 512 * 1024;
pub use crate::f2::consts::SIFT_SCOPE_POOL_INLINE;
