use super::{abi, cube, dayblock, object, pool, wire};
use crate::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::host::{sift_host_alloc_huge, sift_host_realloc_huge};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
#[inline]
pub(crate) fn set_err(err: *mut SiftErrBuf, status: SiftStatus, msg: &str) -> SiftStatus {
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.set(status, msg, "", "");
    }
    status
}
#[inline]
pub(crate) fn set_err_hint(
    err: *mut SiftErrBuf,
    status: SiftStatus,
    msg: &str,
    hint: &str,
) -> SiftStatus {
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.set(status, msg, "", hint);
    }
    status
}
#[inline]
pub(crate) unsafe fn palloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::uninit_header();
    unsafe {
        sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 8, zero, eb.as_mut_ptr()).cast::<u8>()
    }
}
#[inline]
pub(crate) unsafe fn palloc(bytes: usize, zero: bool) -> *mut u8 {
    unsafe { palloc_in(ptr::null_mut(), bytes, zero) }
}
#[inline]
pub(crate) unsafe fn repalloc_or_alloc(p: *mut u8, new_bytes: usize) -> *mut u8 {
    unsafe {
        if p.is_null() {
            palloc(new_bytes, false)
        } else {
            let mut eb = SiftErrBuf::uninit_header();
            sift_host_realloc(p, ptr::null_mut(), new_bytes.max(1), eb.as_mut_ptr())
        }
    }
}
#[inline]
pub(crate) unsafe fn regrow_in(cx: *mut HostMemCtx, p: *mut u8, new_bytes: usize) -> *mut u8 {
    unsafe {
        if p.is_null() {
            palloc_in(cx, new_bytes, false)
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
pub(crate) fn stringinfo_new(cap: usize) -> abi::StringInfoDataC {
    unsafe {
        let data = palloc(cap, false).cast::<core::ffi::c_char>();
        sift_pg_base::guard::write_opt(data, 0);
        abi::StringInfoDataC {
            data,
            len: 0,
            maxlen: cap as i32,
            cursor: 0,
        }
    }
}
#[inline]
pub(crate) fn empty_write() -> abi::SiftScopeWriteC {
    FromZeros::new_zeroed()
}
#[inline]
pub(crate) fn writer_with_append(
    append: *const c_void,
    arg: *mut c_void,
    len: u64,
) -> abi::SiftScopeWriteC {
    let mut wr = empty_write();
    wr.append = append;
    wr.arg = arg;
    wr.len = len;
    wr
}
#[inline]
pub(crate) fn pool_append_writer(pool: *mut abi::SiftScopePoolC) -> abi::SiftScopeWriteC {
    writer_with_append(abi::sift_f2a_scpool_write_cb_fn(), pool.cast(), 0)
}
#[inline]
pub(crate) fn pool_writer(
    pool: *mut abi::SiftScopePoolC,
    with_borrow: bool,
) -> abi::SiftScopeWriteC {
    let mut wr = pool_append_writer(pool);
    wr.read = abi::sift_f2a_scpool_read_fn();
    if with_borrow {
        wr.borrow = abi::sift_f2a_scpool_borrow_fn();
    }
    wr
}
#[inline]
pub(crate) unsafe fn read_init_opt<T: FromZeros>(
    init_fn: impl FnOnce(*mut T, *mut bool) -> SiftStatus,
) -> Result<Option<T>, SiftStatus> {
    let mut val: T = FromZeros::new_zeroed();
    let mut ok = false;
    crate::check_status(init_fn(&raw mut val, &mut ok))?;
    if !ok {
        return Ok(None);
    }
    Ok(Some(val))
}
#[inline]
pub(crate) fn new_pool_budget(limit: usize, live_cx: *mut HostMemCtx) -> abi::SiftScopePoolBudgetC {
    abi::SiftScopePoolBudgetC {
        limit: limit as u64,
        used: 0,
        peak: 0,
        live_cx,
    }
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
        sift_host::sort::sort_unstable_by_key(
            unsafe { core::slice::from_raw_parts_mut(ptr, n as usize) },
            key,
        );
    }
    *unsorted = false;
    *last = 0;
}
#[inline]
pub(crate) fn lower_bound_u32(
    mut hi: u32,
    mut is_lt: impl FnMut(u32) -> Result<bool, SiftStatus>,
) -> Result<u32, SiftStatus> {
    let mut lo = 0u32;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if is_lt(mid)? {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}
#[inline]
pub(crate) unsafe fn scope_node_at_val(
    m: *const crate::cube::abi::SiftScopeMetaC,
    idx: u32,
    err: &mut SiftErrBuf,
) -> Result<abi::SiftScopeL1NodeC, SiftStatus> {
    let mut nd = abi::SiftScopeL1NodeC::default();
    let st = unsafe { crate::status_of(err, abi::sift_f2a_scope_node_at(m, idx, &mut nd)) };
    if st.is_ok() { Ok(nd) } else { Err(st) }
}
#[inline]
pub(crate) unsafe fn resolve_root_ord(
    m: *const abi::SiftScopeMetaC,
    root: *const abi::SiftScopeL2RootC,
    cached_ord: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    if cached_ord != u32::MAX {
        return Ok(cached_ord);
    }
    let mut ord = u32::MAX;
    let st = unsafe {
        crate::status_of(
            err,
            object::sift_rs_f2a_scope_root_ordinal(&*m, root, &mut ord),
        )
    };
    if st.is_ok() { Ok(ord) } else { Err(st) }
}
pub(crate) unsafe fn ensure_key_excl(
    ex: *mut *mut abi::SiftKeyExclC,
    shape: abi::SiftScopeShapeC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !(*ex).is_null() {
            return Ok(());
        }
        let p = palloc(core::mem::size_of::<abi::SiftKeyExclC>(), true).cast::<abi::SiftKeyExclC>();
        let st = cube::scube_init_inner(&mut (*p).all, shape);
        if !st.is_ok() {
            pfree(p);
            return st;
        }
        cube::sift_smonth_init(&mut (*p).months);
        dayblock::sift_sday_init(&mut (*p).days);
        *ex = p;
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn free_excl_tables(
    all: &mut abi::SiftScopeCubeAccC,
    years: Option<*mut abi::SiftScopeYearTableC>,
    months: &mut abi::SiftScopeMonthTableC,
    days: &mut abi::SiftScopeDayTableC,
    owner: *mut c_void,
) {
    unsafe {
        cube::sift_scube_free(all);
        if let Some(y) = years {
            dayblock::sift_syear_free(y);
        }
        cube::sift_smonth_free(months);
        dayblock::sift_sday_free(days);
        pfree(owner);
    }
}
#[inline]
pub(crate) unsafe fn create_temp_mcxt(
    name: *const core::ffi::c_char,
    err: &mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    let caller_cx = crate::host::sift_host_current_mcxt();
    let mut cx = ptr::null_mut();
    let st = unsafe {
        crate::status_of(
            err,
            abi::sift_f2a_allocset_exact_create(caller_cx, name, &mut cx),
        )
    };
    if st.is_ok() { Ok(cx) } else { Err(st) }
}
#[inline]
pub(crate) unsafe fn read_sec_tail_pod<T: Default>(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> Result<Option<(u64, T)>, SiftStatus> {
    unsafe {
        if sec.is_null() {
            return Ok(None);
        }
        let slen = abi::sift_f2a_section_len(sec);
        let sz = core::mem::size_of::<T>() as u64;
        if slen < sz {
            return Ok(None);
        }
        let val: T = read_pod(sec, slen - sz, err)?;
        Ok(Some((slen, val)))
    }
}
#[inline]
pub(crate) unsafe fn for_each_timed_row(
    rr: &abi::SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    mut on_row: impl FnMut(u32, i64) -> SiftStatus,
) -> SiftStatus {
    unsafe {
        if rr.time.is_null() {
            return SiftStatus::Ok;
        }
        for i in 0..nsel {
            let row = if sel.is_null() {
                i
            } else {
                *sel.add(i as usize)
            };
            if !rr.time_null.is_null() && *rr.time_null.add(row as usize) != 0 {
                continue;
            }
            let ts = *rr.time.add(row as usize);
            crate::try_status!(on_row(row, ts));
        }
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn finish_cb_status(
    st: SiftStatus,
    cb_st: SiftStatus,
    cb_err: &SiftErrBuf,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        crate::try_status!(st);
        if !cb_st.is_ok() {
            if !err.is_null() {
                unsafe { *err = *cb_err };
            }
            return cb_st;
        }
        SiftStatus::Ok
    })
}
#[inline]
pub(crate) unsafe fn write_ok_status(
    res: Result<bool, SiftStatus>,
    ok_out: *mut bool,
) -> SiftStatus {
    match res {
        Ok(ok) => {
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
pub(crate) fn decode_gran_refs(
    p: *const core::ffi::c_char,
    len: u32,
    nrefs: u32,
    out: &mut [abi::SiftScopeGranRefC],
    err_msg: &str,
) -> Result<(), sift_host::SiftError> {
    let mut c = wire::WireCurC::from_raw(p, len as usize);
    let mut prev = 0i64;
    for (idx, slot) in out.iter_mut().take(nrefs as usize).enumerate() {
        let g = c.get_var();
        let slice = (c.get_var() as u32).wrapping_sub(1);
        prev = if idx == 0 {
            wire::wire_unzig(g)
        } else {
            prev + wire::wire_unzig(g)
        };
        *slot = abi::SiftScopeGranRefC {
            global_granule_idx: prev as u32,
            slice_id: slice,
        };
    }
    if c.bad {
        return Err(crate::err_of(SiftStatus::ErrInvariant, err_msg));
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn read_pod_at<T: Default>(
    sec: &abi::SiftScopeSectionC,
    base: u64,
    idx: u32,
    err: *mut SiftErrBuf,
) -> Result<T, SiftStatus> {
    unsafe {
        read_pod(
            ptr::from_ref(sec),
            base + u64::from(idx) * (core::mem::size_of::<T>() as u64),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn cmp_c_ptrs<T>(
    a: *const c_void,
    b: *const c_void,
    cmp_fn: impl FnOnce(&T, &T) -> core::cmp::Ordering,
) -> i32 {
    unsafe { ord_i32(cmp_fn(&*a.cast::<T>(), &*b.cast::<T>())) }
}
#[inline]
pub(crate) const fn ord_i32(o: core::cmp::Ordering) -> i32 {
    o as i32
}
#[inline]
pub(crate) unsafe fn pg_vec_push_in<T>(
    mcxt: *mut HostMemCtx,
    ptr: &mut *mut T,
    len: &mut u32,
    cap: &mut u32,
    init_cap: u32,
    val: T,
) {
    unsafe {
        if *len == *cap {
            let ncap = if *cap == 0 { init_cap } else { *cap * 2 };
            *ptr = regrow_in(
                mcxt,
                (*ptr).cast(),
                (ncap as usize) * core::mem::size_of::<T>(),
            )
            .cast::<T>();
            *cap = ncap;
        }
        (*ptr).add(*len as usize).write(val);
        *len += 1;
    }
}
#[inline]
pub(crate) unsafe fn pg_vec_push<T>(
    ptr: &mut *mut T,
    len: &mut u32,
    cap: &mut u32,
    init_cap: u32,
    val: T,
) {
    unsafe {
        if *len == *cap {
            let ncap = if *cap == 0 { init_cap } else { *cap * 2 };
            *ptr = repalloc_or_alloc((*ptr).cast(), (ncap as usize) * core::mem::size_of::<T>())
                .cast::<T>();
            *cap = ncap;
        }
        (*ptr).add(*len as usize).write(val);
        *len += 1;
    }
}
pub(crate) unsafe fn permute_fixed_records(
    buf: *mut u8,
    n: usize,
    rec_size: usize,
    order: &[usize],
) {
    unsafe {
        let mut tmp = vec![0u8; n * rec_size];
        for (dst_i, &src_i) in order.iter().enumerate() {
            ptr::copy_nonoverlapping(
                buf.add(src_i * rec_size),
                tmp.as_mut_ptr().add(dst_i * rec_size),
                rec_size,
            );
        }
        ptr::copy_nonoverlapping(tmp.as_ptr(), buf, n * rec_size);
    }
}
#[inline]
pub(crate) fn sort_dedup_i64(ptr: &mut [i64], n: u32) -> u32 {
    if n <= 1 {
        return n;
    }
    let s = ptr;
    s.sort_unstable();
    let mut dst = 1usize;
    for idx in 1..s.len() {
        if s[idx] != s[dst - 1] {
            s[dst] = s[idx];
            dst += 1;
        }
    }
    dst as u32
}
#[inline]
pub(crate) unsafe fn write_sec_footer_st(
    out: *mut abi::SiftScopeWriteC,
    cnt: u32,
    flags: u32,
    pool_len: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: [u32; 2] = [cnt, flags];
        write_pod_st(out, &f)?;
        write_pod_st(out, &pool_len)
    }
}
#[inline]
pub(crate) const fn empty_owners() -> abi::SiftScopeOwnersC {
    abi::SiftScopeOwnersC {
        pm: ptr::null(),
        pos: 0,
        end: 0,
    }
}
#[inline]
pub(crate) unsafe fn read_pod_into<T>(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    out: &mut T,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        abi::sift_f2a_bytes_read(
            sec,
            off,
            core::mem::size_of::<T>() as u64,
            ptr::from_mut(out).cast(),
        )
    }
}
#[inline]
pub(crate) unsafe fn write_pod_st<T>(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    val: &T,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        abi::sift_f2a_scope_write(
            out,
            ptr::from_ref(val).cast(),
            core::mem::size_of::<T>() as u64,
        )
    }
}
#[inline]
pub(crate) unsafe fn write_bytes_st(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    bytes: &[u8],
) -> Result<(), sift_host::SiftError> {
    unsafe { abi::sift_f2a_scope_write(out, bytes.as_ptr().cast(), bytes.len() as u64) }
}
#[inline]
pub(crate) unsafe fn pool_read_into<T>(
    pool_ptr: *mut c_void,
    pos: u64,
    out: &mut T,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pool::sift_rs_f2a_scpool_read(
            pool_ptr.cast(),
            pos,
            core::mem::size_of::<T>() as u64,
            ptr::from_mut(out).cast(),
        )
    }
}
#[inline]
pub(crate) const fn empty_section() -> abi::SiftScopeSectionC {
    abi::SiftScopeSectionC {
        p: ptr::null(),
        len: 0,
        off: 0,
        read: ptr::null(),
        arg: ptr::null_mut(),
    }
}
#[inline]
pub(crate) unsafe fn read_bytes(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { crate::status_of(err, abi::sift_f2a_bytes_read(sec, off, len, dst)) };
    if st.is_ok() { Ok(()) } else { Err(st) }
}
#[inline]
pub(crate) unsafe fn read_pod<T: Default>(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    err: *mut SiftErrBuf,
) -> Result<T, SiftStatus> {
    let mut val = T::default();
    unsafe {
        read_bytes(
            sec,
            off,
            core::mem::size_of::<T>() as u64,
            ptr::from_mut(&mut val).cast(),
            err,
        )?;
    }
    Ok(val)
}
#[inline]
pub(crate) unsafe fn bytes_view(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u64,
    err: *mut SiftErrBuf,
) -> Result<(*mut core::ffi::c_char, *const core::ffi::c_char), SiftStatus> {
    let (mut owned, mut bytes) = (ptr::null_mut(), ptr::null());
    let st = unsafe {
        crate::status_of(
            err,
            abi::sift_f2a_bytes_view(sec, off, len, &mut owned, &mut bytes),
        )
    };
    if st.is_ok() {
        Ok((owned, bytes))
    } else {
        Err(st)
    }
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
/// Minimum rows per `(entity, month)` slot before `SEC_SCOPE_ENTITY_MONTH` is
/// dropped as sparse. Map-measure scopes keep a lower floor only for narrow
/// shapes (`ndims <= 1`); multi-dim cubes scale back up to
/// `SIFT_ENT_MONTH_MIN_ROWS` so wide scopes do not bloat disk or temp files.
#[inline]
pub const fn em_min_rows(has_map_meas: bool, ndims: u16) -> u64 {
    if !has_map_meas {
        SIFT_ENT_MONTH_MIN_ROWS
    } else {
        let scale = if ndims > 1 { ndims as u64 } else { 1 };
        let scaled = SIFT_ENT_MONTH_MAP_MIN_ROWS * scale;
        if scaled < SIFT_ENT_MONTH_MIN_ROWS {
            scaled
        } else {
            SIFT_ENT_MONTH_MIN_ROWS
        }
    }
}
pub const SIFT_EXT_TOP2_MIN_ROWS: u32 = 128;
pub const SIFT_L1_ROWBUF_FOLD_SMALL: usize = 512 * 1024;
pub const SIFT_PATCH_OK: u32 = 0;
pub use crate::f2::consts::SIFT_SCOPE_POOL_INLINE;
