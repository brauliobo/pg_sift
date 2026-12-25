//! Live C-ABI cutover for `src/col/f1/src_sel.c`.

use crate::guard::host_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLTAG_BOOLEAN;
use sift_abi::col::SIFT_COLTAG_NUMBER;
use sift_abi::col::SIFT_COLTAG_STRING;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::SiftColDictC;
use crate::ffi_guard;
use crate::flip2_f1::store_card::SiftSrcLeafC;
use crate::r3_f1_ws_ffi::abi::{
    SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64, SIFT_COL_IDXPAD, SIFT_COLL_CODE,
    SIFT_COLL_F64, SIFT_COLL_I32, SIFT_COLL_I64, SIFT_SRC_JT_ALL, SIFT_SRC_PAD, SiftColLaneInfoC,
    SiftColSelC, SiftColUnitC, SiftColVecC, SiftSrcBufC, SiftSrcDictC, SiftSrcLeafBufC,
    SiftSrcSelC, SiftSrcVecC, col_nwords, r3_a_col_filter_tids_try, r3_a_col_filter_types_try,
    r3_a_col_group_offsets_try, r3_a_col_point_narrow_try, r3_a_col_read_idx_try,
    r3_a_col_read_lane_try, r3_a_col_read_try, r3_a_col_sel_all_try, r3_a_col_sel_alloc_try,
    r3_a_col_sel_count, r3_a_col_sel_idx, r3_a_col_unit_allvisible_try, r3_a_col_vet_try,
    r3_a_cwbuf_invalidate_plans_try, r3_a_dict_full_cb,
};
use crate::r3_f1_ws_ffi::{err_from_buf, pg_alloc, pg_free, unsupported_err};

const SEL_SPARSE: u64 = 8;

/// Direct C-ABI export of `sift_src_vtype_size[]` (`src/col/f1/src_exec.h`).
#[unsafe(no_mangle)]
pub static sift_src_vtype_size: [usize; 4] = [
    size_of::<i32>(),
    size_of::<i64>(),
    size_of::<f64>(),
    size_of::<u32>(),
];

const VTYPE_LANE: [c_int; 4] = [SIFT_COLL_I32, SIFT_COLL_I64, SIFT_COLL_F64, SIFT_COLL_CODE];

#[inline]
fn src_nan_leaf(l: &SiftSrcLeafC) -> bool {
    l.typid == NUMERICOID && l.kind == SCL_SCALAR
}

#[inline]
unsafe fn src_dict_from_col(d: &SiftColDictC) -> SiftSrcDictC {
    if d.off.is_null() {
        SiftSrcDictC {
            id: d.id as usize as *const c_void,
            n: d.n,
            off: ptr::null(),
            bytes: ptr::null(),
            order: None,
            octx: ptr::null(),
            get: d.get,
            // SAFETY: returns a static C callback pointer.
            full: Some(unsafe { r3_a_dict_full_cb() }),
            gctx: d.gctx,
        }
    } else {
        SiftSrcDictC {
            id: d.id as usize as *const c_void,
            n: d.n,
            off: d.off,
            bytes: d.bytes,
            order: d.order,
            octx: d.octx,
            get: None,
            full: None,
            gctx: ptr::null(),
        }
    }
}

unsafe fn nan_values(l: &SiftSrcLeafC, data: *mut c_void, isnull: *mut u8, vec: &SiftSrcVecC) {
    if vec.ovf.is_null() || !src_nan_leaf(l) {
        return;
    }
    let n = vec.n as usize;
    let i64_data = data as *mut i64;
    let mut w = 0usize;
    while w * 64 < n {
        // SAFETY: `vec.ovf` has at least `n.div_ceil(64)` words.
        let mut b = unsafe { *vec.ovf.add(w) };
        while b != 0 {
            let tz = b.trailing_zeros() as usize;
            let i = w * 64 + tz;
            // SAFETY: `i < n` and `data`/`isnull` hold `n` elements.
            unsafe {
                *i64_data.add(i) = i64::MAX;
                *isnull.add(i) = 0;
            }
            b &= b - 1;
        }
        w += 1;
    }
}

unsafe fn overflow_error(heapoid: u32) -> SiftError {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `r3_a_cwbuf_invalidate_plans_try` wraps invalidation in `SIFT_HOST_TRY`.
    let st = unsafe { r3_a_cwbuf_invalidate_plans_try(heapoid, &mut eb) };
    if !st.is_ok() {
        return err_from_buf(st, &eb);
    }
    unsupported_err(
        "sift: a column of the aggregate scan holds values its index cannot store",
        "The plan was made before the value was written: run the statement again, it is planned afresh. Or set sift.enable_agg to off for this query.",
    )
}

/// Direct infallible C-ABI export of `sift_srcsel_init`.
///
/// # Safety
/// `a` must be a valid writable pointer to `SiftSrcSel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_init(
    a: *mut SiftSrcSelC,
    mcxt: *mut HostMemCtx,
    heapoid: u32,
) {
    // SAFETY: `a` is valid writable memory for `SiftSrcSelC`.
    unsafe {
        ptr::write_bytes(a, 0, 1);
        (*a).mcxt = mcxt;
        (*a).heapoid = heapoid;
    }
}

/// Direct infallible C-ABI export of `sift_srcsel_rows_left`.
///
/// # Safety
/// `bits` must be valid for `(nrow + 63) / 64` `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcsel_rows_left(bits: *const u64, nrow: u32) -> bool {
    let nw = (nrow as usize).div_ceil(64);
    for w in 0..nw {
        // SAFETY: `w < nw` and `bits` holds at least `nw` words.
        if unsafe { *bits.add(w) } != 0 {
            return true;
        }
    }
    false
}

unsafe fn compact_idx(a: &mut SiftSrcSelC) -> Result<(), SiftError> {
    let need = a.sel.count + (SIFT_COL_IDXPAD as u32);
    if a.idxcap < need {
        // SAFETY: `a.idx` is null or a valid PG allocation.
        unsafe { pg_free(a.idx.cast()) };
        a.idxcap = need.max(1024);
        // SAFETY: `a.mcxt` is a valid PG MemoryContext.
        a.idx =
            unsafe { pg_alloc(a.mcxt, (a.idxcap as usize) * size_of::<u32>(), 8, false)? }.cast();
    }
    // SAFETY: `a.sel` and `a.idx` are valid.
    unsafe { r3_a_col_sel_idx(&a.sel, a.idx) };
    Ok(())
}

pub(crate) unsafe fn srcsel_unit_impl(
    a: &mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    nrow: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `cu`, `a.sel`, `eb` are valid.
    host_try(|eb| unsafe { r3_a_col_sel_all_try(cu, &mut a.sel, eb) })?;
    a.nrow = a.sel.n;
    let mut kept = false;
    // SAFETY: `cu`, `a.keep`, `a.sel`, `kept`, `eb` are valid.
    host_try(|eb| unsafe { r3_a_col_filter_tids_try(cu, a.keep, &mut a.sel, &mut kept, eb) })?;
    if !kept {
        a.units_skipped += 1;
        return Ok(false);
    }
    a.compact = u64::from(a.sel.count) * SEL_SPARSE <= u64::from(a.nrow);
    // SAFETY: `nrow` is a valid output pointer.
    unsafe { *nrow = if a.compact { a.sel.count } else { a.nrow } };
    if a.compact {
        // SAFETY: `a` is valid.
        unsafe { compact_idx(a)? };
    }
    Ok(true)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcsel_unit(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    nrow: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let r = unsafe { srcsel_unit_impl(&mut *a, cu, nrow)? };
        // SAFETY: `out` is a valid output pointer.
        unsafe { *out = r };
        Ok(())
    })
}

pub(crate) unsafe fn srcsel_read_impl(
    a: &SiftSrcSelC,
    cu: *const SiftColUnitC,
    col: c_int,
    vec: *mut SiftColVecC,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let st = if a.compact {
        // SAFETY: `a.idx` holds `a.sel.count` ordinals.
        unsafe { r3_a_col_read_idx_try(cu, col, a.idx, a.sel.count, vec, &mut eb) }
    } else {
        // SAFETY: `cu`, `vec`, `eb` are valid.
        unsafe { r3_a_col_read_try(cu, col, ptr::null(), vec, &mut eb) }
    };
    if !st.is_ok() {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcsel_read(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    col: c_int,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { srcsel_read_impl(&*a, cu, col, vec) }
    })
}

pub(crate) unsafe fn srcsel_live_impl(
    a: &SiftSrcSelC,
    cu: *const SiftColUnitC,
    bits: *mut u64,
) -> Result<(), SiftError> {
    if a.compact {
        let nw = (a.sel.count as usize).div_ceil(64);
        // SAFETY: `bits` holds at least `nw` words.
        unsafe { ptr::write_bytes(bits, 0, nw) };
        for i in 0..(a.sel.count as usize) {
            // SAFETY: `(i >> 6) < nw`.
            unsafe { *bits.add(i >> 6) |= 1u64 << (i & 63) };
        }
        return Ok(());
    }
    if !a.keep.is_null() {
        // SAFETY: `a.sel.bits` and `bits` hold `a.sel.nwords` words.
        unsafe { ptr::copy_nonoverlapping(a.sel.bits, bits, a.sel.nwords as usize) };
        return Ok(());
    }
    let mut all = SiftColSelC {
        n: 0,
        nwords: 0,
        count: 0,
        bits: ptr::null_mut(),
    };
    // SAFETY: `cu`, `all`, `eb` are valid.
    host_try(|eb| unsafe { r3_a_col_sel_all_try(cu, &mut all, eb) })?;
    // SAFETY: `cu`, `all`, `eb` are valid.
    host_try(|eb| unsafe { r3_a_col_point_narrow_try(cu, &mut all, eb) })?;
    // SAFETY: `all.bits` and `bits` hold `all.nwords` words.
    unsafe { ptr::copy_nonoverlapping(all.bits, bits, all.nwords as usize) };
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcsel_live(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { srcsel_live_impl(&*a, cu, bits) }
    })
}

unsafe fn srcsel_stored<F>(
    a: &SiftSrcSelC,
    src: *mut c_void,
    cu: *const SiftColUnitC,
    bits: *mut u64,
    mut op: F,
) -> Result<(), SiftError>
where
    F: FnMut(*const SiftColUnitC, &mut SiftColSelC) -> Result<(), SiftError>,
{
    let mut vs = SiftColSelC {
        n: 0,
        nwords: 0,
        count: 0,
        bits: ptr::null_mut(),
    };
    if a.compact {
        // SAFETY: `src`, `vs`, `eb` are valid.
        host_try(|eb| unsafe { r3_a_col_sel_alloc_try(src, a.nrow, &mut vs, eb) })?;
        for i in 0..(a.sel.count as usize) {
            // SAFETY: `bits`, `a.idx`, `vs.bits` are valid for the unit's rows.
            unsafe {
                if ((*bits.add(i >> 6)) >> (i & 63)) & 1 != 0 {
                    let ord = *a.idx.add(i) as usize;
                    *vs.bits.add(ord >> 6) |= 1u64 << (ord & 63);
                }
            }
        }
        // SAFETY: `vs` is valid.
        unsafe { r3_a_col_sel_count(&mut vs) };
        op(cu, &mut vs)?;
        for i in 0..(a.sel.count as usize) {
            // SAFETY: `a.idx`, `vs.bits`, `bits` are valid.
            unsafe {
                let ord = *a.idx.add(i) as usize;
                if ((*vs.bits.add(ord >> 6)) >> (ord & 63)) & 1 == 0 {
                    *bits.add(i >> 6) &= !(1u64 << (i & 63));
                }
            }
        }
        return Ok(());
    }
    // SAFETY: `cu` is valid.
    let n = if !a.keep.is_null() {
        a.nrow
    } else {
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        unsafe { (*cu).nrows }
    };
    // SAFETY: `src`, `vs`, `eb` are valid.
    host_try(|eb| unsafe { r3_a_col_sel_alloc_try(src, n, &mut vs, eb) })?;
    // SAFETY: `bits` and `vs.bits` hold `vs.nwords` words.
    unsafe { ptr::copy_nonoverlapping(bits, vs.bits, vs.nwords as usize) };
    // SAFETY: `vs` is valid.
    unsafe { r3_a_col_sel_count(&mut vs) };
    op(cu, &mut vs)?;
    // SAFETY: `vs.bits` and `bits` hold `vs.nwords` words.
    unsafe { ptr::copy_nonoverlapping(vs.bits, bits, vs.nwords as usize) };
    Ok(())
}

pub(crate) unsafe fn srcsel_vet_needed_impl(cu: *const SiftColUnitC) -> Result<bool, SiftError> {
    let mut av = false;
    // SAFETY: `cu`, `av`, `eb` are valid.
    host_try(|eb| unsafe { r3_a_col_unit_allvisible_try(cu, &mut av, eb) })?;
    Ok(!av)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcsel_vet_needed(
    cu: *const SiftColUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let r = unsafe { srcsel_vet_needed_impl(cu)? };
        // SAFETY: `out` is valid.
        unsafe { *out = r };
        Ok(())
    })
}

pub(crate) unsafe fn srcsel_vet_impl(
    a: &SiftSrcSelC,
    src: *mut c_void,
    cu: *const SiftColUnitC,
    bits: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: `cu` is valid.
    if unsafe { srcsel_vet_needed_impl(cu)? } {
        // SAFETY: `a`, `src`, `cu`, `bits` are valid.
        unsafe {
            srcsel_stored(a, src, cu, bits, |u, vs| {
                host_try(|eb| r3_a_col_vet_try(u, vs, eb))
            })?;
        }
    }
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcsel_vet(
    a: *mut SiftSrcSelC,
    src: *mut c_void,
    cu: *const SiftColUnitC,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { srcsel_vet_impl(&*a, src, cu, bits) }
    })
}

pub(crate) unsafe fn srcsel_leaf_buf_impl(
    cxt: *mut HostMemCtx,
    b: &mut SiftSrcLeafBufC,
    n: usize,
) -> Result<(), SiftError> {
    let need = n + SIFT_SRC_PAD;
    if b.cap >= need {
        return Ok(());
    }
    // SAFETY: `b.data`, `b.isnull`, `b.ovf` are null or valid PG allocations.
    unsafe {
        pg_free(b.data);
        pg_free(b.isnull.cast());
        pg_free(b.ovf.cast());
    }
    b.cap = need.max(4096);
    // SAFETY: `cxt` is a valid PG MemoryContext.
    b.data = unsafe { pg_alloc(cxt, b.cap * 8, 8, false)? };
    // SAFETY: `cxt` is a valid PG MemoryContext.
    b.isnull = unsafe { pg_alloc(cxt, b.cap, 8, false)? }.cast();
    // SAFETY: `cxt` is a valid PG MemoryContext.
    b.ovf = unsafe { pg_alloc(cxt, col_nwords(b.cap) * size_of::<u64>(), 8, false)? }.cast();
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcsel_leaf_buf(
    cxt: *mut HostMemCtx,
    b: *mut SiftSrcLeafBufC,
    n: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { srcsel_leaf_buf_impl(cxt, &mut *b, n) }
    })
}

pub(crate) unsafe fn srcsel_fill_impl(
    a: &SiftSrcSelC,
    l: &SiftSrcLeafC,
    v: &SiftColVecC,
    buf: &SiftSrcBufC,
    dict: *mut SiftSrcDictC,
    vec: &mut SiftSrcVecC,
) -> Result<(), SiftError> {
    let n = v.n as usize;
    vec.ovf = ptr::null();
    vec.eoff = ptr::null();
    if !v.ovf.is_null() && buf.ovf.is_null() {
        // SAFETY: invalidates plans via `SIFT_HOST_TRY`.
        return Err(unsafe { overflow_error(a.heapoid) });
    }
    match l.vtype {
        SCV_I32 => {
            let dst = buf.data as *mut i32;
            for i in 0..n {
                // SAFETY: `v.i` and `dst` hold `n` entries.
                unsafe { *dst.add(i) = *v.i.add(i) as i32 };
            }
        }
        SCV_I64 => {
            // SAFETY: `v.i` and `buf.data` hold `n` `i64` entries.
            unsafe { ptr::copy_nonoverlapping(v.i, buf.data as *mut i64, n) };
        }
        SCV_F64 => {
            // SAFETY: `v.f` and `buf.data` hold `n` `f64` entries.
            unsafe { ptr::copy_nonoverlapping(v.f, buf.data as *mut f64, n) };
        }
        SCV_CODE => {
            // SAFETY: `v.codes`, `buf.data`, `v.dict`, and `dict` are valid.
            unsafe {
                ptr::copy_nonoverlapping(v.codes, buf.data as *mut u32, n);
                *dict = src_dict_from_col(&*v.dict);
            }
        }
        _ => {}
    }
    let esz = sift_src_vtype_size[l.vtype as usize];
    // SAFETY: `buf.data` has room for `n + SIFT_SRC_PAD` elements of size `esz`.
    unsafe { ptr::write_bytes((buf.data as *mut u8).add(n * esz), 0, SIFT_SRC_PAD * esz) };
    vec.data = buf.data;
    vec.dict = if l.vtype == SCV_CODE {
        dict
    } else {
        ptr::null()
    };
    vec.n = n as i64;
    vec.isnull = ptr::null();
    if !v.ovf.is_null() {
        let nw = col_nwords(n);
        // SAFETY: `v.ovf` and `buf.ovf` hold `nw` words.
        unsafe { ptr::copy_nonoverlapping(v.ovf, buf.ovf, nw) };
        vec.ovf = buf.ovf;
    }
    if !v.nulls.is_null() {
        for i in 0..n {
            // SAFETY: `v.nulls` has bitmap for `n` values and `buf.isnull` has `n` bytes.
            unsafe {
                *buf.isnull.add(i) = (((*v.nulls.add(i >> 6)) >> (i & 63)) & 1) as u8;
            }
        }
        vec.isnull = buf.isnull;
    }
    // SAFETY: `buf.data`, `buf.isnull`, `vec` are valid.
    unsafe { nan_values(l, buf.data, buf.isnull, vec) };
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcsel_fill(
    a: *mut SiftSrcSelC,
    l: *const SiftSrcLeafC,
    v: *const SiftColVecC,
    buf: *const SiftSrcBufC,
    dict: *mut SiftSrcDictC,
    vec: *mut SiftSrcVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { srcsel_fill_impl(&*a, &*l, &*v, &*buf, dict, &mut *vec) }
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcsel_ords(
    a: *const SiftSrcSelC,
    rows: *const u32,
    n: c_int,
    out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `a` is valid; allocates in `CurrentMemoryContext`.
        let a_ref = unsafe { &*a };
        let count = n.max(0) as usize;
        let alloc_n = count.max(1) + SIFT_COL_IDXPAD;
        // SAFETY: allocates in `CurrentMemoryContext` via `sift_host_alloc`.
        let ords =
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { pg_alloc(ptr::null_mut(), alloc_n * size_of::<u32>(), 8, false)? } as *mut u32;
        for i in 0..count {
            // SAFETY: `rows` has `count` elements; when compact, `a_ref.idx` holds mapped ordinals.
            unsafe {
                let r = *rows.add(i);
                *ords.add(i) = if a_ref.compact {
                    *a_ref.idx.add(r as usize)
                } else {
                    r
                };
            }
        }
        // SAFETY: zero-pads trailing `SIFT_COL_IDXPAD` slots.
        unsafe {
            ptr::write_bytes(ords.add(count), 0, SIFT_COL_IDXPAD);
            *out = ords;
        }
        Ok(())
    })
}

pub(crate) unsafe fn srcsel_read_lane_impl(
    a: &SiftSrcSelC,
    cu: *const SiftColUnitC,
    col: c_int,
    l: &SiftSrcLeafC,
    buf: &SiftSrcBufC,
    dict: *mut SiftSrcDictC,
    vec: &mut SiftSrcVecC,
) -> Result<(), SiftError> {
    let mut info = SiftColLaneInfoC {
        n: 0,
        nulls: false,
        ovf: false,
        dict: SiftColDictC {
            n: 0,
            off: ptr::null(),
            bytes: ptr::null(),
            id: 0,
            order: None,
            octx: ptr::null(),
            get: None,
            gctx: ptr::null(),
        },
    };
    // SAFETY: `cu`, `buf`, `info`, `eb` are valid.
    host_try(|eb| unsafe {
        r3_a_col_read_lane_try(
            cu,
            col,
            VTYPE_LANE[l.vtype as usize],
            buf.data,
            buf.isnull,
            &mut info,
            eb,
        )
    })?;
    vec.ovf = ptr::null();
    if info.ovf && !buf.ovf.is_null() {
        // SAFETY: zero-init `SiftColVecC` before `r3_a_col_read_try`.
        let mut v: SiftColVecC = unsafe { core::mem::zeroed() };
        // SAFETY: `cu`, `v`, `eb` are valid.
        host_try(|eb| unsafe { r3_a_col_read_try(cu, col, ptr::null(), &mut v, eb) })?;
        let nw = col_nwords(info.n as usize);
        // SAFETY: `v.ovf` and `buf.ovf` hold `nw` words.
        unsafe { ptr::copy_nonoverlapping(v.ovf, buf.ovf, nw) };
        vec.ovf = buf.ovf;
    } else if info.ovf {
        // SAFETY: invalidates plans via `SIFT_HOST_TRY`.
        return Err(unsafe { overflow_error(a.heapoid) });
    }
    let n = info.n as usize;
    let esz = sift_src_vtype_size[l.vtype as usize];
    // SAFETY: `buf.data` has room for `n + SIFT_SRC_PAD` values.
    unsafe { ptr::write_bytes((buf.data as *mut u8).add(n * esz), 0, SIFT_SRC_PAD * esz) };
    vec.data = buf.data;
    vec.n = n as i64;
    vec.isnull = if info.nulls { buf.isnull } else { ptr::null() };
    vec.dict = ptr::null();
    vec.eoff = if a.compact {
        ptr::null()
    } else {
        let mut eoff = ptr::null();
        // SAFETY: `cu`, `eoff`, `eb` are valid.
        host_try(|eb| unsafe { r3_a_col_group_offsets_try(cu, col, &mut eoff, eb) })?;
        eoff
    };
    // SAFETY: `buf.data`, `buf.isnull`, `vec` are valid.
    unsafe { nan_values(l, buf.data, buf.isnull, vec) };
    if l.vtype == SCV_CODE {
        // SAFETY: `dict` is valid writable memory.
        unsafe {
            *dict = src_dict_from_col(&info.dict);
            vec.dict = dict;
        }
    }
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcsel_read_lane(
    a: *mut SiftSrcSelC,
    cu: *const SiftColUnitC,
    col: c_int,
    l: *const SiftSrcLeafC,
    buf: *const SiftSrcBufC,
    dict: *mut SiftSrcDictC,
    vec: *mut SiftSrcVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { srcsel_read_lane_impl(&*a, cu, col, &*l, &*buf, dict, &mut *vec) }
    })
}

#[inline]
const fn stored_tag(typid: u32) -> u8 {
    if typid == BOOLOID {
        SIFT_COLTAG_BOOLEAN
    } else if typid == TEXTOID {
        SIFT_COLTAG_STRING
    } else {
        SIFT_COLTAG_NUMBER
    }
}

pub(crate) unsafe fn srcsel_filter_types_impl(
    a: &SiftSrcSelC,
    cs: *mut c_void,
    cu: *const SiftColUnitC,
    col: c_int,
    typid: u32,
    astext: bool,
    types: u32,
    bits: *mut u64,
) -> Result<bool, SiftError> {
    let mask = (types & SIFT_SRC_JT_ALL) << 1;
    let deftag = stored_tag(typid);
    let mut known = true;
    // SAFETY: `a`, `cs`, `cu`, `bits` are valid.
    unsafe {
        srcsel_stored(a, cs, cu, bits, |u, vs| {
            host_try(|eb| {
                r3_a_col_filter_types_try(u, col, mask, deftag, astext, vs, &mut known, eb)
            })
        })?;
    }
    Ok(known)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcsel_filter_types(
    a: *mut SiftSrcSelC,
    cs: *mut c_void,
    cu: *const SiftColUnitC,
    col: c_int,
    typid: u32,
    astext: bool,
    types: u32,
    bits: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let known =
            unsafe { srcsel_filter_types_impl(&*a, cs, cu, col, typid, astext, types, bits)? };
        // SAFETY: `out` is valid.
        unsafe { *out = known };
        Ok(())
    })
}
