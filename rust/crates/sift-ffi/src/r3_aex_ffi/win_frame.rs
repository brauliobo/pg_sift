//! Live C-ABI replacement for `src/agg/win/frame.c` (956 LOC) — buffer, push, and spill.
//!
//! Opaque PG-context-allocated `SiftWinFrameBuf` handling partition buffering,
//! peer-group tracking, string dictionary interning, and BufFile spill/restore.

use crate::agg1_exec_ffi::win_dict::{sift_win_dict_extra_bytes, sift_win_dict_reset};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::pg::VARHDRSZ;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_exec::win::frame_math::needs_frame_buf as safe_needs_frame_buf;

use crate::agg_exec_f2_ffi::{
    CSiftStrView, CSiftVec, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64,
    SVEC_NUM128, SVEC_STRVIEW,
};
use crate::agg1_exec_ffi::{alloc_pg_bytes, realloc_pg_bytes, set_err};
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write, sift_host_check_interrupts, sift_host_free,
};
use crate::flip5_agg_exec::PG_MAX_ALLOC_SIZE;

use super::window_abi::{
    CSiftWinBatch, CSiftWinFuncSpec, CSiftWinVal, CSiftWindowSpec, SWIN_NTH_VALUE,
};

pub(crate) const FRAME_ERR_NTILE: u32 = 1;
pub(crate) const FRAME_ERR_NTH_VALUE: u32 = 2;

/// C-ABI mirror of `SiftWinVarLoc` (`src/agg/win/dict.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarLoc {
    pub off: i64,
    pub len: u32,
}

/// C-ABI mirror of `SiftWinDict` (`src/agg/win/dict.h`, size 72).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinDict {
    pub vals: *mut *mut c_void,
    pub len: *mut u32,
    pub hashes: *mut u64,
    pub ht: *mut u32,
    pub n: u32,
    pub cap: u32,
    pub ht_cap: u32,
    pub bytes: u64,
    pub hits: u64,
    pub entries: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct FrameCell {
    pub(crate) arg: CSiftWinVal,
    pub(crate) nth: i64,
    pub(crate) null: bool,
    pub(crate) nan: bool,
    pub(crate) nth_null: bool,
}

#[repr(C)]
pub(crate) struct FrameFunc {
    pub(crate) typlen: i16,
    pub(crate) typbyval: bool,
    pub(crate) is_varlena: bool,
    pub(crate) use_dict: bool,
    pub(crate) ntile_null: bool,
    pub(crate) full_null: bool,
    pub(crate) ntile_n: i64,
    pub(crate) ntile_start: u64,
    pub(crate) full_val: CSiftWinVal,
    pub(crate) dict: CSiftWinDict,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct PeerSpan {
    pub(crate) start: u64,
    pub(crate) end: u64,
}

/// Opaque PG-context-allocated `SiftWinFrameBuf`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftWinFrameBuf {
    pub(crate) spec: CSiftWindowSpec,
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) part_cx: *mut HostMemCtx,
    pub(crate) emit_cx: *mut HostMemCtx,
    pub(crate) max_bytes: u64,

    pub(crate) func: *mut FrameFunc,
    pub(crate) row_size: usize,
    pub(crate) rows: *mut u8,
    pub(crate) cur: *mut u8,
    pub(crate) scratch: *mut u8,
    pub(crate) nrows: u64,
    pub(crate) cap: u64,
    pub(crate) peers: *mut PeerSpan,
    pub(crate) npeers: u64,
    pub(crate) peer_cap: u64,

    pub(crate) row_spill: *mut HostBufFile,
    pub(crate) var_spill: *mut HostBufFile,
    pub(crate) var_off: i64,
    pub(crate) mem_bytes: u64,
    pub(crate) spilled: bool,

    pub(crate) finished: bool,
    pub(crate) emit_pos: u64,
}

pub(crate) use super::leaf::sift_r3_win_var_read;
use super::leaf::{
    sift_r3_cstring_to_text_in, sift_r3_datum_copy_in, sift_r3_datum_size, sift_r3_get_typlenbyval,
    sift_r3_mcxt_create_allocset, sift_r3_win_dict_intern, sift_r3_win_dict_spill,
    sift_r3_win_var_write,
};
pub(crate) use super::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};

#[inline]
pub(crate) unsafe fn frame_row_tag(row: *const u8) -> u64 {
    // SAFETY: `tag` is at offset 0 of `FrameRow`.
    unsafe { *row.cast::<u64>() }
}

#[inline]
pub(crate) unsafe fn frame_row_set_tag(row: *mut u8, tag: u64) {
    // SAFETY: `tag` is at offset 0 of `FrameRow`.
    unsafe { *row.cast::<u64>() = tag };
}

#[inline]
pub(crate) unsafe fn frame_row_peer_grp(row: *const u8) -> u64 {
    // SAFETY: `peer_grp` is at offset 8 of `FrameRow`.
    unsafe { *row.add(8).cast::<u64>() }
}

#[inline]
pub(crate) unsafe fn frame_row_set_peer_grp(row: *mut u8, g: u64) {
    // SAFETY: `peer_grp` is at offset 8 of `FrameRow`.
    unsafe { *row.add(8).cast::<u64>() = g };
}

#[inline]
pub(crate) unsafe fn frame_row_cell_ptr(row: *const u8, f: usize) -> *const FrameCell {
    // SAFETY: `cell[f]` starts at offset 16 (aligned to 16).
    unsafe { row.add(16).cast::<FrameCell>().add(f) }
}

#[inline]
pub(crate) unsafe fn frame_row_cell_ptr_mut(row: *mut u8, f: usize) -> *mut FrameCell {
    // SAFETY: `cell[f]` starts at offset 16 (aligned to 16).
    unsafe { row.add(16).cast::<FrameCell>().add(f) }
}

#[inline]
unsafe fn vec_valid_at(v: &CSiftVec, r: usize) -> bool {
    if v.all_valid {
        true
    } else {
        // SAFETY: `v.valid` covers `r >> 6`.
        ((unsafe { *v.valid.add(r >> 6) } >> (r & 63)) & 1) != 0
    }
}

#[inline]
unsafe fn vec_nan_at(v: &CSiftVec, r: usize) -> bool {
    if v.nan.is_null() {
        false
    } else {
        // SAFETY: `v.nan` covers `r >> 6`.
        ((unsafe { *v.nan.add(r >> 6) } >> (r & 63)) & 1) != 0
    }
}

#[inline]
unsafe fn vec_int_at(v: &CSiftVec, r: usize) -> i64 {
    // SAFETY: delegates to shared `agg1_exec_ffi::vec_int_at`.
    unsafe { crate::agg1_exec_ffi::vec_int_at(v, r) }
}

#[inline]
unsafe fn strview_ptr(sv: &CSiftStrView) -> *const u8 {
    if sv.len > 12 {
        // SAFETY: `len > 12` selects pointer representation.
        unsafe { sv.u.ptr.cast() }
    } else {
        sv.prefix.as_ptr()
    }
}

pub(crate) unsafe fn with_win_func_flags<R>(
    spec: *const CSiftWindowSpec,
    flag_of: impl Fn(&CSiftWinFuncSpec) -> bool,
    f: impl FnOnce(&CSiftWindowSpec, &[u32], &[bool]) -> R,
) -> Option<R> {
    if spec.is_null() {
        return None;
    }
    // SAFETY: `spec` is valid and `spec.funcs` has `spec.n_funcs` entries.
    let (sp, funcs) = unsafe {
        let sp = &*spec;
        let funcs = if sp.n_funcs <= 0 || sp.funcs.is_null() {
            &[]
        } else {
            slice::from_raw_parts(sp.funcs, sp.n_funcs as usize)
        };
        (sp, funcs)
    };
    let mut kinds = [0u32; 32];
    let mut flags = [false; 32];
    if funcs.len() <= 32 {
        for (i, fs) in funcs.iter().enumerate() {
            kinds[i] = fs.kind;
            flags[i] = flag_of(fs);
        }
        return Some(f(sp, &kinds[..funcs.len()], &flags[..funcs.len()]));
    }
    let kvec: Vec<u32> = funcs.iter().map(|fs| fs.kind).collect();
    let fvec: Vec<bool> = funcs.iter().map(flag_of).collect();
    Some(f(sp, &kvec, &fvec))
}

/// Returns whether a window spec requires the partition-buffered frame evaluator.
///
/// # Safety
/// `spec` must point to a valid `CSiftWindowSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_win_needs_frame_buf(spec: *const CSiftWindowSpec) -> bool {
    // SAFETY: `spec` and `spec.funcs` are valid per caller contract.
    unsafe {
        with_win_func_flags(
            spec,
            |fs| matches!(fs.arg_type, SVEC_I32 | SVEC_I64 | SVEC_F64),
            |sp, kinds, fast| safe_needs_frame_buf(sp.mode, sp.has_frame, kinds, fast),
        )
    }
    .unwrap_or(false)
}

/// Rust entrypoint for `sift_win_frame_create`.
///
/// # Safety
/// `spec`, `out`, `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_win_frame_create(
    cxt: *mut HostMemCtx,
    spec: *const CSiftWindowSpec,
    max_bytes: u64,
    out: *mut *mut CSiftWinFrameBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `CSiftWinFrameBuf` and child contexts in `cxt`.
    unsafe {
        let sp = &*spec;
        let fb_ptr = alloc_pg_bytes(cxt, size_of::<CSiftWinFrameBuf>(), 16, true, err)
            .cast::<CSiftWinFrameBuf>();
        if fb_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        let fb = &mut *fb_ptr;
        fb.spec = *sp;
        fb.cxt = cxt;
        let st = sift_r3_mcxt_create_allocset(cxt, 0, &mut fb.part_cx, err);
        if !st.is_ok() {
            return st;
        }
        let st = sift_r3_mcxt_create_allocset(cxt, 1, &mut fb.emit_cx, err);
        if !st.is_ok() {
            return st;
        }
        let nf = sp.n_funcs.max(0) as usize;
        fb.row_size = 16 + nf * size_of::<FrameCell>();
        fb.max_bytes = max_bytes.max(64 * (fb.row_size as u64));
        fb.func = alloc_pg_bytes(cxt, nf * size_of::<FrameFunc>(), 16, true, err).cast();
        if fb.func.is_null() {
            return SiftStatus::ErrOom;
        }
        fb.cur = alloc_pg_bytes(cxt, fb.row_size, 16, false, err).cast();
        if fb.cur.is_null() {
            return SiftStatus::ErrOom;
        }
        fb.scratch = alloc_pg_bytes(cxt, fb.row_size, 16, false, err).cast();
        if fb.scratch.is_null() {
            return SiftStatus::ErrOom;
        }
        for f in 0..nf {
            let fn_spec = &*sp.funcs.add(f);
            let ff = &mut *fb.func.add(f);
            if fn_spec.arg_type == SVEC_DATUM && fn_spec.arg_typid != 0 {
                let st = sift_r3_get_typlenbyval(
                    fn_spec.arg_typid,
                    &mut ff.typlen,
                    &mut ff.typbyval,
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
            }
            ff.is_varlena = fn_spec.arg_type == SVEC_STRVIEW
                || (fn_spec.arg_type == SVEC_DATUM && !ff.typbyval);
            ff.use_dict = fn_spec.arg_type == SVEC_STRVIEW;
        }
        *out = fb_ptr;
    }
    SiftStatus::Ok
}

/// Resets per-partition state while preserving cumulative dictionary stats.
///
/// # Safety
/// `fb_ptr` must point to a valid `CSiftWinFrameBuf`.
pub unsafe extern "C" fn sift_win_frame_reset(fb_ptr: *mut CSiftWinFrameBuf) {
    // SAFETY: closes spill files, frees peers, resets dicts and partition contexts.
    unsafe {
        let fb = &mut *fb_ptr;
        if !fb.row_spill.is_null() {
            sift_host_buffile_close(fb.row_spill);
        }
        if !fb.var_spill.is_null() {
            sift_host_buffile_close(fb.var_spill);
        }
        fb.row_spill = ptr::null_mut();
        fb.var_spill = ptr::null_mut();
        fb.var_off = 0;
        fb.mem_bytes = 0;
        fb.spilled = false;
        if !fb.peers.is_null() {
            sift_host_free(fb.peers.cast());
        }
        fb.rows = ptr::null_mut();
        fb.peers = ptr::null_mut();
        fb.nrows = 0;
        fb.cap = 0;
        fb.npeers = 0;
        fb.peer_cap = 0;
        fb.finished = false;
        fb.emit_pos = 0;
        for f in 0..(fb.spec.n_funcs as usize) {
            sift_win_dict_reset((&raw mut (*fb.func.add(f)).dict).cast());
        }
        sift_r3_mcxt_reset(fb.emit_cx);
        sift_r3_mcxt_reset(fb.part_cx);
    }
}

/// Sums cumulative string dictionary stats across functions.
///
/// # Safety
/// `fb_ptr`, `hits`, `entries` must be valid pointers.
pub unsafe extern "C" fn sift_win_frame_dict_stats(
    fb_ptr: *const CSiftWinFrameBuf,
    hits: *mut u64,
    entries: *mut u64,
) {
    // SAFETY: reads `dict.hits` and `dict.entries` across functions.
    unsafe {
        let fb = &*fb_ptr;
        let mut h = 0u64;
        let mut e = 0u64;
        for f in 0..(fb.spec.n_funcs as usize) {
            let d = &(*fb.func.add(f)).dict;
            h += d.hits;
            e += d.entries;
        }
        *hits = h;
        *entries = e;
    }
}

/// Frees `SiftWinFrameBuf` and its child memory contexts.
///
/// # Safety
/// `fb_ptr` may be null or a live `CSiftWinFrameBuf`.
pub unsafe extern "C" fn sift_win_frame_free(fb_ptr: *mut CSiftWinFrameBuf) {
    if fb_ptr.is_null() {
        return;
    }
    // SAFETY: resets and frees all allocations owned by `fb_ptr`.
    unsafe {
        sift_win_frame_reset(fb_ptr);
        let fb = &*fb_ptr;
        sift_r3_mcxt_delete(fb.emit_cx);
        sift_r3_mcxt_delete(fb.part_cx);
        sift_host_free(fb.func.cast());
        sift_host_free(fb.cur.cast());
        sift_host_free(fb.scratch.cast());
        sift_host_free(fb_ptr.cast());
    }
}

/// Returns whether the frame buffer has finished buffering and still has rows to emit.
///
/// # Safety
/// `fb_ptr` may be null or a valid `CSiftWinFrameBuf`.
pub unsafe extern "C" fn sift_win_frame_draining(fb_ptr: *const CSiftWinFrameBuf) -> bool {
    if fb_ptr.is_null() {
        return false;
    }
    // SAFETY: `fb_ptr` is valid.
    let fb = unsafe { &*fb_ptr };
    fb.finished && fb.emit_pos < fb.nrows
}

unsafe fn spill_start(fb: &mut CSiftWinFrameBuf, err: *mut SiftErrBuf) -> SiftStatus {
    let nf = fb.spec.n_funcs as usize;
    // SAFETY: spills buffered rows and varlena values to temporary BufFiles.
    unsafe {
        let dlocs = alloc_pg_bytes(fb.cxt, nf * size_of::<*mut CSiftWinVarLoc>(), 8, true, err)
            .cast::<*mut CSiftWinVarLoc>();
        if dlocs.is_null() {
            return SiftStatus::ErrOom;
        }
        let st = sift_host_buffile_create_temp(false, &mut fb.row_spill, err);
        if !st.is_ok() {
            sift_host_free(dlocs.cast());
            return st;
        }
        for f in 0..nf {
            let ff = &*fb.func.add(f);
            if ff.use_dict && ff.dict.n > 0 {
                if fb.var_spill.is_null() {
                    let st = sift_host_buffile_create_temp(false, &mut fb.var_spill, err);
                    if !st.is_ok() {
                        sift_host_free(dlocs.cast());
                        return st;
                    }
                }
                let st = sift_r3_win_dict_spill(
                    &ff.dict,
                    fb.part_cx,
                    fb.var_spill,
                    &mut fb.var_off,
                    dlocs.add(f),
                    err,
                );
                if !st.is_ok() {
                    sift_host_free(dlocs.cast());
                    return st;
                }
            }
        }
        for i in 0..fb.nrows {
            let row = fb.rows.add((i as usize) * fb.row_size);
            for f in 0..nf {
                let ff = &*fb.func.add(f);
                let cell = &mut *frame_row_cell_ptr_mut(row, f);
                if !ff.is_varlena || cell.null || cell.nan {
                    continue;
                }
                let loc = if ff.use_dict {
                    *(*dlocs.add(f)).add(cell.arg.as_i64() as u32 as usize)
                } else {
                    let mut loc = CSiftWinVarLoc::default();
                    let st = sift_r3_win_var_write(
                        fb.cxt,
                        &mut fb.var_spill,
                        &mut fb.var_off,
                        (*fb.spec.funcs.add(f)).arg_type == SVEC_STRVIEW,
                        ff.typbyval,
                        ff.typlen,
                        cell.arg.as_i64() as u64,
                        false,
                        &mut loc,
                        err,
                    );
                    if !st.is_ok() {
                        sift_host_free(dlocs.cast());
                        return st;
                    }
                    loc
                };
                ptr::copy_nonoverlapping(
                    (&loc as *const CSiftWinVarLoc).cast::<u8>(),
                    (&mut cell.arg as *mut CSiftWinVal).cast::<u8>(),
                    size_of::<CSiftWinVarLoc>(),
                );
            }
            let st = sift_host_buffile_write(fb.row_spill, row, fb.row_size, err);
            if !st.is_ok() {
                sift_host_free(dlocs.cast());
                return st;
            }
        }
        sift_host_free(dlocs.cast());
        if !fb.rows.is_null() {
            sift_host_free(fb.rows.cast());
        }
        fb.rows = ptr::null_mut();
        fb.cap = 0;
        fb.mem_bytes = 0;
        fb.spilled = true;
        for f in 0..nf {
            sift_win_dict_reset((&raw mut (*fb.func.add(f)).dict).cast());
        }
        sift_r3_mcxt_reset(fb.part_cx);
    }
    SiftStatus::Ok
}

unsafe fn read_arg_cell(
    fb: &mut CSiftWinFrameBuf,
    f: usize,
    b: &CSiftWinBatch,
    r: usize,
    fr: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads column `f` at row `r` into `fr.cell[f]`.
    unsafe {
        let vp = *b.arg.add(f);
        if vp.is_null() {
            return SiftStatus::Ok;
        }
        let v = &*vp;
        let cell = &mut *frame_row_cell_ptr_mut(fr, f);
        if vec_nan_at(v, r) {
            if v.r#type == SVEC_F64 {
                cell.arg = CSiftWinVal::from_f64(f64::NAN);
            } else {
                cell.nan = true;
            }
            return SiftStatus::Ok;
        }
        if !vec_valid_at(v, r) {
            cell.null = true;
            return SiftStatus::Ok;
        }
        match v.r#type {
            SVEC_I32 | SVEC_I64 | SVEC_BOOL | SVEC_NUM64 => {
                cell.arg = CSiftWinVal::from_i64(vec_int_at(v, r));
            }
            SVEC_F64 => {
                cell.arg = CSiftWinVal::from_f64(*v.data.cast::<f64>().add(r));
            }
            SVEC_NUM128 => {
                let raw = *v.data.cast::<[u64; 2]>().add(r);
                cell.arg = CSiftWinVal { raw };
            }
            SVEC_STRVIEW => {
                let sv = &*v.data.cast::<CSiftStrView>().add(r);
                let p = strview_ptr(sv);
                let ff = &mut *fb.func.add(f);
                if !fb.spilled && ff.use_dict {
                    let mut added = 0u64;
                    let mut code = 0u32;
                    let st = sift_r3_win_dict_intern(
                        &mut ff.dict,
                        fb.part_cx,
                        p,
                        sv.len,
                        &mut added,
                        &mut code,
                        err,
                    );
                    if !st.is_ok() {
                        return st;
                    }
                    cell.arg = CSiftWinVal::from_i64(i64::from(code));
                    fb.mem_bytes += added;
                } else {
                    let dst_cx = if fb.spilled { fb.emit_cx } else { fb.part_cx };
                    let mut d = 0u64;
                    let st = sift_r3_cstring_to_text_in(dst_cx, p, sv.len, &mut d, err);
                    if !st.is_ok() {
                        return st;
                    }
                    cell.arg = CSiftWinVal::from_i64(d as i64);
                    if !fb.spilled {
                        fb.mem_bytes += (VARHDRSZ as u64) + u64::from(sv.len);
                    }
                }
            }
            SVEC_DATUM => {
                let d = *v.data.cast::<u64>().add(r);
                let ff = &*fb.func.add(f);
                let dst_cx = if fb.spilled { fb.emit_cx } else { fb.part_cx };
                let mut copied = 0u64;
                let st = sift_r3_datum_copy_in(dst_cx, d, ff.typbyval, ff.typlen, &mut copied, err);
                if !st.is_ok() {
                    return st;
                }
                cell.arg = CSiftWinVal::from_i64(copied as i64);
                if !fb.spilled && !ff.typbyval {
                    let mut sz = 0usize;
                    let st = sift_r3_datum_size(d, ff.typbyval, ff.typlen, &mut sz, err);
                    if !st.is_ok() {
                        return st;
                    }
                    fb.mem_bytes += sz as u64;
                }
            }
            _ => {}
        }
    }
    SiftStatus::Ok
}

unsafe fn arg_cell_bytes(
    fb: &CSiftWinFrameBuf,
    f: usize,
    b: &CSiftWinBatch,
    r: usize,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    // SAFETY: estimates allocation bytes for row `r` in column `f`.
    unsafe {
        let vp = *b.arg.add(f);
        if vp.is_null() {
            return Ok(0);
        }
        let v = &*vp;
        if vec_nan_at(v, r) || !vec_valid_at(v, r) {
            return Ok(0);
        }
        let ff = &*fb.func.add(f);
        if v.r#type == SVEC_STRVIEW {
            let sv = &*v.data.cast::<CSiftStrView>().add(r);
            let p = strview_ptr(sv);
            return Ok(if ff.use_dict {
                sift_win_dict_extra_bytes((&raw const ff.dict).cast(), p, sv.len)
            } else {
                (VARHDRSZ as u64) + u64::from(sv.len)
            });
        }
        if v.r#type == SVEC_DATUM && !ff.typbyval {
            let d = *v.data.cast::<u64>().add(r);
            let mut sz = 0usize;
            let st = sift_r3_datum_size(d, ff.typbyval, ff.typlen, &mut sz, err);
            if !st.is_ok() {
                return Err(st);
            }
            return Ok(sz as u64);
        }
        Ok(0)
    }
}

/// Rust entrypoint for `sift_win_frame_push`.
///
/// # Safety
/// `fb_ptr`, `b_ptr`, `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_win_frame_push(
    fb_ptr: *mut CSiftWinFrameBuf,
    b_ptr: *const CSiftWinBatch,
    orig_r: u32,
    tag: u64,
    peer_start: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: buffers row `orig_r` into memory or spill BufFile.
    unsafe {
        let fb = &mut *fb_ptr;
        let b = &*b_ptr;
        let fr = fb.cur;
        ptr::write_bytes(fr, 0, fb.row_size);
        frame_row_set_tag(fr, tag);

        if fb.npeers == 0 || peer_start {
            if fb.npeers == fb.peer_cap {
                let cap = (fb.peer_cap * 2).max(64);
                let mut cap32 = fb.peer_cap as u32;
                let st = super::group_topk::grow_pg_array(
                    fb.cxt,
                    &mut fb.peers,
                    &mut cap32,
                    cap as u32,
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
                fb.peer_cap = u64::from(cap32);
            }
            *fb.peers.add(fb.npeers as usize) = PeerSpan {
                start: fb.nrows,
                end: fb.nrows,
            };
            fb.npeers += 1;
        } else {
            (*fb.peers.add((fb.npeers - 1) as usize)).end = fb.nrows;
        }
        frame_row_set_peer_grp(fr, fb.npeers - 1);

        let nf = fb.spec.n_funcs as usize;
        let r = orig_r as usize;
        if !fb.spilled {
            let mut row_bytes = 0u64;
            for f in 0..nf {
                match arg_cell_bytes(fb, f, b, r, err) {
                    Ok(add) => row_bytes += add,
                    Err(st) => return st,
                }
            }
            let next_mem = fb.mem_bytes + row_bytes;
            let peer_bytes = fb.npeers * (size_of::<PeerSpan>() as u64);
            let next_bytes = next_mem + (fb.nrows + 1) * (fb.row_size as u64) + peer_bytes;
            if next_mem + fb.nrows * (fb.row_size as u64) + peer_bytes > fb.max_bytes
                || fb.nrows == fb.cap
            {
                let new_cap = if fb.nrows < fb.cap {
                    fb.cap
                } else {
                    (fb.cap * 2).max(128)
                };
                let cap_bytes = new_cap * (fb.row_size as u64);
                if cap_bytes > fb.max_bytes
                    || next_bytes > fb.max_bytes
                    || cap_bytes > PG_MAX_ALLOC_SIZE as u64
                {
                    let st = spill_start(fb, err);
                    if !st.is_ok() {
                        return st;
                    }
                } else if fb.nrows == fb.cap {
                    let ptr = if fb.rows.is_null() {
                        alloc_pg_bytes(fb.part_cx, cap_bytes as usize, 16, false, err)
                    } else {
                        realloc_pg_bytes(fb.rows.cast(), cap_bytes as usize, err)
                    };
                    if ptr.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    fb.rows = ptr.cast();
                    fb.cap = new_cap;
                }
            }
        }

        for f in 0..nf {
            let fn_spec = &*fb.spec.funcs.add(f);
            if !(*b.arg.add(f)).is_null() {
                let st = read_arg_cell(fb, f, b, r, fr, err);
                if !st.is_ok() {
                    return st;
                }
            }
            if fn_spec.kind == SWIN_NTH_VALUE && !fn_spec.nth_const {
                let v2p = *b.arg2.add(f);
                let cell = &mut *frame_row_cell_ptr_mut(fr, f);
                if v2p.is_null() || !vec_valid_at(&*v2p, r) {
                    cell.nth_null = true;
                } else {
                    cell.nth = vec_int_at(&*v2p, r);
                }
            }
        }

        if fb.spilled {
            for f in 0..nf {
                let ff = &*fb.func.add(f);
                let cell = &mut *frame_row_cell_ptr_mut(fr, f);
                if ff.is_varlena && !(cell.null || cell.nan) {
                    let mut loc = CSiftWinVarLoc::default();
                    let st = sift_r3_win_var_write(
                        fb.cxt,
                        &mut fb.var_spill,
                        &mut fb.var_off,
                        (*fb.spec.funcs.add(f)).arg_type == SVEC_STRVIEW,
                        ff.typbyval,
                        ff.typlen,
                        cell.arg.as_i64() as u64,
                        true,
                        &mut loc,
                        err,
                    );
                    if !st.is_ok() {
                        return st;
                    }
                    cell.arg = CSiftWinVal::default();
                    ptr::copy_nonoverlapping(
                        (&loc as *const CSiftWinVarLoc).cast::<u8>(),
                        (&mut cell.arg as *mut CSiftWinVal).cast::<u8>(),
                        size_of::<CSiftWinVarLoc>(),
                    );
                }
            }
            let st = sift_host_buffile_write(fb.row_spill, fr, fb.row_size, err);
            sift_r3_mcxt_reset(fb.emit_cx);
            if !st.is_ok() {
                return st;
            }
        } else {
            ptr::copy_nonoverlapping(
                fr,
                fb.rows.add((fb.nrows as usize) * fb.row_size),
                fb.row_size,
            );
        }
        fb.nrows += 1;
        if (fb.nrows & 1023) == 0 {
            return sift_host_check_interrupts(err);
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn load_row_meta(
    fb: &mut CSiftWinFrameBuf,
    idx: u64,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: copies row `idx` from memory or reads it from `row_spill`.
    unsafe {
        if !fb.spilled {
            ptr::copy_nonoverlapping(fb.rows.add((idx as usize) * fb.row_size), out, fb.row_size);
            return SiftStatus::Ok;
        }
        let st =
            sift_host_buffile_seek(fb.row_spill, 0, (idx as i64) * (fb.row_size as i64), 0, err);
        if !st.is_ok() {
            set_err(
                err,
                SiftStatus::ErrInvariant,
                "window: could not seek frame spill",
            );
            return SiftStatus::ErrInvariant;
        }
        sift_host_buffile_read_exact(fb.row_spill, out, fb.row_size, err)
    }
}

pub(crate) unsafe fn load_row(
    fb: &mut CSiftWinFrameBuf,
    idx: u64,
    out: *mut u8,
    tmp_cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: loads metadata and resolves dict codes or spilled varlena values.
    unsafe {
        let st = load_row_meta(fb, idx, out, err);
        if !st.is_ok() {
            return st;
        }
        let nf = fb.spec.n_funcs as usize;
        if !fb.spilled {
            for f in 0..nf {
                let ff = &*fb.func.add(f);
                let cell = &mut *frame_row_cell_ptr_mut(out, f);
                if ff.use_dict && !(cell.null || cell.nan) {
                    let code = cell.arg.as_i64() as u32 as usize;
                    let p = *ff.dict.vals.add(code);
                    cell.arg = CSiftWinVal::from_i64(p as usize as i64);
                }
            }
            return SiftStatus::Ok;
        }
        for f in 0..nf {
            let ff = &*fb.func.add(f);
            let cell = &mut *frame_row_cell_ptr_mut(out, f);
            if !ff.is_varlena || cell.null || cell.nan {
                continue;
            }
            let mut loc = CSiftWinVarLoc::default();
            ptr::copy_nonoverlapping(
                (&cell.arg as *const CSiftWinVal).cast::<u8>(),
                (&mut loc as *mut CSiftWinVarLoc).cast::<u8>(),
                size_of::<CSiftWinVarLoc>(),
            );
            let mut d = 0u64;
            let st = sift_r3_win_var_read(
                fb.var_spill,
                &loc,
                (*fb.spec.funcs.add(f)).arg_type == SVEC_STRVIEW,
                tmp_cx,
                &mut d,
                err,
            );
            if !st.is_ok() {
                return st;
            }
            cell.arg = CSiftWinVal::from_i64(d as i64);
        }
    }
    SiftStatus::Ok
}
