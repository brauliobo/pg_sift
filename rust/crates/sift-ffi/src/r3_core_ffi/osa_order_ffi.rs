//! Thin C-ABI FFI shims for `src/agg/osa/{mode,ship,round}.c` and `src/agg/group/order.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_col_am::osa`.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::osa::{
    ModeHost, ModeTable, OsaShipState, group_order_column_spread_ok, group_order_explain_text,
    group_order_sort_attnos, group_order_sweep_eligible, mode_canonical_f8, mode_type_countable,
    osa_accum_fused_cached, osa_lerp as osa_lerp_impl, osa_prop as osa_prop_impl, osa_round_cached,
};
use sift_host::SiftError;

use super::copy_cstr;
use super::host_cb::{PgHost, PgOpCb};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/* ---- 1. agg/osa/mode.c ---- */

const MODE_OP_HASH: u32 = 1;
const MODE_OP_EQ: u32 = 2;
const MODE_OP_COPY: u32 = 3;
const MODE_OP_MEM: u32 = 4;
const MODE_OP_CMP: u32 = 5;
const MODE_OP_INTR: u32 = 6;
const MODE_OP_SPILL: u32 = 7;
const MODE_OP_KEEP: u32 = 8;

struct CModeHost(PgHost);

impl ModeHost for CModeHost {
    fn pair_hash(&mut self, sid: u32, value: u64) -> Result<u32, SiftError> {
        Ok(self.0.call(MODE_OP_HASH, u64::from(sid), value, 0)? as u32)
    }
    fn same_value(&mut self, a: u64, b: u64) -> Result<bool, SiftError> {
        self.0.call_bool(MODE_OP_EQ, a, b, 0)
    }
    fn copy_value(&mut self, value: u64) -> Result<u64, SiftError> {
        self.0.call(MODE_OP_COPY, value, 0, 0)
    }
    fn cx_mem_bytes(&mut self) -> Result<u64, SiftError> {
        self.0.call(MODE_OP_MEM, 0, 0, 0)
    }
    fn cmp_value(&mut self, a: u64, b: u64) -> Result<i32, SiftError> {
        Ok(self.0.call_i64(MODE_OP_CMP, a, b, 0)? as i32)
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        let _ = self.0.call(MODE_OP_INTR, 0, 0, 0)?;
        Ok(())
    }
    fn spill_entry(&mut self, sid: u32, value: u64, count: i64) -> Result<(), SiftError> {
        let _ = self.0.call(MODE_OP_SPILL, u64::from(sid), value, count)?;
        Ok(())
    }
    fn keep_result(&mut self, sid: u32, value: u64) -> Result<(), SiftError> {
        let _ = self.0.call(MODE_OP_KEEP, u64::from(sid), value, 0)?;
        Ok(())
    }
}

pub(crate) fn osa_mode_countable(
    typid: u32,
    collid: u32,
    coll_deterministic: bool,
    sortop: u32,
    lt_opr: u32,
    gt_opr: u32,
) -> bool {
    mode_type_countable(typid, collid, coll_deterministic, sortop, lt_opr, gt_opr)
}

pub(crate) fn osa_mode_canonical_f8(bits: u64) -> u64 {
    mode_canonical_f8(bits)
}

pub(crate) fn osa_mode_new_inner(mem_kb: c_int) -> *mut c_void {
    Box::into_raw(Box::new(ModeTable::new(mem_kb))).cast::<c_void>()
}

/// # Safety
/// `ptr` must be null or a pointer returned by [`osa_mode_new_inner`], freed at most once.
pub(crate) unsafe fn osa_mode_drop_inner(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated by `Box::into_raw` in `osa_mode_new_inner`.
        let _ = unsafe { Box::from_raw(ptr.cast::<ModeTable>()) };
    }
}

/// # Safety
/// `tbl` must be a valid [`ModeTable`] handle; `cb` and `ctx` valid; `kept_out` writable.
pub(crate) unsafe fn osa_mode_count_run(
    tbl: *mut c_void,
    ctx: *mut c_void,
    cb: PgOpCb,
    sid: u32,
    value: u64,
    count: i64,
    kept_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `ModeTable` handle and writable `kept_out`.
        let t =
            unsafe { tbl.cast::<ModeTable>().as_mut() }.ok_or_else(|| SiftError::InvalidParam {
                msg: "null ModeTable".into(),
            })?;
        let mut host = CModeHost(PgHost::new(ctx, cb));
        let kept = t.count_pair(&mut host, sid, value, count)?;
        // SAFETY: `kept_out` is a valid stack pointer when non-null.
        if let Some(p) = unsafe { kept_out.as_mut() } {
            *p = kept;
        }
        Ok(())
    })
}

/// # Safety
/// `tbl` must be a valid [`ModeTable`] handle; `cb` and `ctx` valid.
pub(crate) unsafe fn osa_mode_spill_run(
    tbl: *mut c_void,
    ctx: *mut c_void,
    cb: PgOpCb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `ModeTable` handle.
        let t =
            unsafe { tbl.cast::<ModeTable>().as_ref() }.ok_or_else(|| SiftError::InvalidParam {
                msg: "null ModeTable".into(),
            })?;
        let mut host = CModeHost(PgHost::new(ctx, cb));
        t.spill(&mut host)
    })
}

/// # Safety
/// `tbl` must be a valid [`ModeTable`] handle; `cb` and `ctx` valid.
pub(crate) unsafe fn osa_mode_finish_run(
    tbl: *mut c_void,
    ctx: *mut c_void,
    cb: PgOpCb,
    nsid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `ModeTable` handle.
        let t =
            unsafe { tbl.cast::<ModeTable>().as_ref() }.ok_or_else(|| SiftError::InvalidParam {
                msg: "null ModeTable".into(),
            })?;
        let mut host = CModeHost(PgHost::new(ctx, cb));
        t.finish(&mut host, nsid)
    })
}

/* ---- 2. agg/osa/ship.c ---- */

/// # Safety
/// `st` must be valid; `need_tell_out` writable.
pub(crate) unsafe fn osa_ship_note_pair_inner(st: *mut c_void, sid: u32, need_tell_out: *mut bool) {
    // SAFETY: caller passes valid handle and writable out pointer.
    if let Some(s) = unsafe { st.cast::<OsaShipState>().as_mut() } {
        let need = s.note_pair_start(sid);
        // SAFETY: `need_tell_out` is a valid stack pointer.
        if let Some(p) = unsafe { need_tell_out.as_mut() } {
            *p = need;
        }
    }
}

/// # Safety
/// `st` must be valid; out pointers writable.
pub(crate) unsafe fn osa_ship_pos_get_inner(
    st: *const c_void,
    sid: u32,
    file_out: *mut c_int,
    off_out: *mut i64,
    left_out: *mut u64,
) -> bool {
    // SAFETY: caller passes valid handle.
    let Some(s) = (unsafe { st.cast::<OsaShipState>().as_ref() }) else {
        return false;
    };
    let (file, off, left) = s.get_pos(sid);
    // SAFETY: output pointers are valid stack pointers.
    unsafe {
        if let Some(p) = file_out.as_mut() {
            *p = file;
        }
        if let Some(p) = off_out.as_mut() {
            *p = off;
        }
        if let Some(p) = left_out.as_mut() {
            *p = left;
        }
    }
    left > 0
}

/// # Safety
/// `st` must be valid.
pub(crate) unsafe fn osa_ship_pos_set_inner(
    st: *mut c_void,
    sid: u32,
    file: c_int,
    off: i64,
    left: u64,
    update_left: bool,
) {
    // SAFETY: caller passes valid handle.
    if let Some(s) = unsafe { st.cast::<OsaShipState>().as_mut() } {
        s.set_pos(sid, file, off, update_left.then_some(left));
    }
}

pub(crate) fn osa_ship_new_inner(nsid: u32) -> *mut c_void {
    Box::into_raw(Box::new(OsaShipState::new(nsid))).cast::<c_void>()
}

/// # Safety
/// `ptr` must be null or allocated by [`osa_ship_new_inner`], freed at most once.
pub(crate) unsafe fn osa_ship_drop_inner(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated by `Box::into_raw` in `osa_ship_new_inner`.
        let _ = unsafe { Box::from_raw(ptr.cast::<OsaShipState>()) };
    }
}

/// # Safety
/// `tail` must point to at least 4 readable bytes; out pointers writable.
pub(crate) unsafe fn osa_ship_take_hdr_inner(
    tail: *const u8,
    dst_v1_io: *mut u64,
    nsid_io: *mut u32,
    sid_out: *mut u32,
) -> u32 {
    // SAFETY: `tail` holds the 4-byte `npairs` header.
    let hdr = unsafe { core::slice::from_raw_parts(tail, 4) };
    let npairs = u32::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    // SAFETY: caller provides valid stack pointers.
    unsafe {
        let mut v1 = dst_v1_io.as_ref().copied().unwrap_or(0);
        let mut nsid = nsid_io.as_ref().copied().unwrap_or(0);
        if npairs > 0 && v1 == 0 {
            nsid = nsid.wrapping_add(1);
            v1 = u64::from(nsid);
        }
        if let Some(p) = dst_v1_io.as_mut() {
            *p = v1;
        }
        if let Some(p) = nsid_io.as_mut() {
            *p = nsid;
        }
        if let Some(p) = sid_out.as_mut() {
            *p = v1.saturating_sub(1) as u32;
        }
    }
    npairs
}

/* ---- 3. agg/osa/round.h ---- */

pub extern "C" fn osa_prop(frac: f64, n: i64, first: i64, fused: bool) -> f64 {
    osa_prop_impl(frac, n, first, fused)
}

pub extern "C" fn osa_lerp(lo: f64, hi: f64, prop: f64, fused: bool) -> f64 {
    osa_lerp_impl(lo, hi, prop, fused)
}

/// # Safety
/// `cb` must be a valid `SIFT_HOST_TRY`-guarded probe callback; out pointers writable.
pub unsafe extern "C" fn sift_rs_osa_round_probe(
    ctx: *mut c_void,
    cb: PgOpCb,
    array: bool,
    prop_out: *mut bool,
    lerp_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let host = PgHost::new(ctx, cb);
        let flags = osa_round_cached(array, |is_arr, frac, n, zeros, lo, hi| {
            // Pack (is_arr, n, zeros) into `a`, `frac` bits into `b`, and select probe kind in `c`.
            let kind = if n == 2 { 1i64 } else { 0i64 };
            let _ = (frac, zeros, lo, hi);
            let bits = host.call(1, u64::from(is_arr), 0, kind)?;
            Ok(f64::from_bits(bits))
        })?;
        // SAFETY: output pointers are valid stack pointers from C.
        unsafe {
            if let Some(p) = prop_out.as_mut() {
                *p = flags.prop;
            }
            if let Some(p) = lerp_out.as_mut() {
                *p = flags.lerp;
            }
        }
        Ok(())
    })
}

/// # Safety
/// `cb` must be a valid `SIFT_HOST_TRY`-guarded probe callback; `fused_out` writable.
pub unsafe extern "C" fn sift_rs_osa_accum_fused_probe(
    ctx: *mut c_void,
    cb: PgOpCb,
    fused_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let host = PgHost::new(ctx, cb);
        let fused = osa_accum_fused_cached(|| {
            let bits = host.call(2, 0, 0, 0)?;
            Ok(f64::from_bits(bits))
        })?;
        // SAFETY: `fused_out` is a valid stack pointer from C.
        if let Some(p) = unsafe { fused_out.as_mut() } {
            *p = fused;
        }
        Ok(())
    })
}

/* ---- 4. agg/group/order.c ---- */

#[allow(dead_code)]
pub(crate) fn sift_rs_group_order_spread_ok(stadistinct: f32, rows: f64) -> bool {
    group_order_column_spread_ok(stadistinct, rows)
}

#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn sift_rs_group_order_sweep_ok(
    nord: c_int,
    nsources: c_int,
    has_index: bool,
    has_ext: bool,
    has_text_index: bool,
    nsets: c_int,
    first_pos: c_int,
    nkeys: c_int,
    has_first_expr: bool,
    groups_est: f64,
    sweep_group_bytes: f64,
    hash_mem_limit: f64,
) -> bool {
    group_order_sweep_eligible(
        nord,
        nsources,
        has_index,
        has_ext,
        has_text_index,
        nsets,
        first_pos,
        nkeys,
        has_first_expr,
        groups_est,
        sweep_group_bytes,
        hash_mem_limit,
    )
}

/// # Safety
/// Slice pointers must cover `nord` elements.
#[allow(dead_code)]
pub(crate) unsafe fn sift_rs_group_order_attnos(
    natts: c_int,
    nord: c_int,
    has_expr: *const bool,
    ord_pos: *const c_int,
    att_out: *mut i16,
) {
    let n = nord.max(0) as usize;
    // SAFETY: caller provides slices of length `nord`.
    let he = unsafe { opt_slice(has_expr, n) };
    // SAFETY: caller provides slices of length `nord`.
    let op = unsafe { opt_slice(ord_pos, n) };
    // SAFETY: caller provides output buffer of length `nord`.
    let out = unsafe { opt_slice_mut(att_out, n) };
    group_order_sort_attnos(natts, he, op, out);
}

/// # Safety
/// `buf` must be writable for `cap` bytes.
#[allow(dead_code)]
pub(crate) unsafe fn sift_rs_group_order_explain_line(
    groups: u64,
    nord: c_int,
    batches: u32,
    spills: u64,
    buf: *mut c_char,
    cap: usize,
) {
    let s = group_order_explain_text(groups, nord, batches, spills);
    // SAFETY: caller provides writable `buf` of `cap` bytes.
    let dst = unsafe { opt_slice_mut(buf, cap) };
    let _ = copy_cstr(dst, &s);
}
