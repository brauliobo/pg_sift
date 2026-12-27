//! Direct Rust replacements for compact dv_walk/ranges/open/adopt/release hooks
//! formerly in `f2_storage_pg_compact.c`.

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::format::SIFT_PART_EXT_KEY_MARKS;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::{
    pg_alloc, sift_f2d_fsm_release_try, sift_f2d_part_read_sec_try, sift_f2d_xid_fxid_at,
    sift_f2d_xid_horizon_status,
};
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc};
use crate::f2::storage::build::metadata_hooks::sift_f2d_xid_horizon_next;
use crate::f2::storage::compact::exec_core::CCompactDead;
use crate::f2::storage::l0::delvec::{
    CDvGran, CDvWalk, sift_dv_gran_free, sift_dv_walk_end, sift_r3_dv_gran_bits,
    sift_r3_dv_release, sift_r3_dv_walk_begin, sift_r3_dv_walk_next,
};
use crate::f2::storage::meta::key_marks::{
    SiftKeyMarksC, sift_key_marks_check, sift_key_marks_open,
};
use crate::f2::storage::part::marks::{CKeySpec, sift_f2_part_key_spec};
use crate::f2::storage::root::entry::{sift_f2_spec_key_sig, sift_rs_f2_part_key_sig};

use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::f2::consts::SIFT_IOS_MAINT_SEQ;
use crate::f2::storage::abi::consts::{
    SEC_KEY_MARKS, SIFT_H_ABORTED, SIFT_H_COMMITTED_NEW, SIFT_H_COMMITTED_OLD,
};
const ROWBUF_MAX_ROWS: i64 = 26_843_545;

#[repr(C)]
struct CMemTrackerPrefix {
    _cx: *mut sift_abi::HostMemCtx,
    budget: usize,
}

#[inline]
unsafe fn sift_fsm_note_orphans(loc: *const crate::f2::storage::abi::base::CRelFileLocator) {
    // SAFETY: forwards to canonical `fsm_rt_sweep::sift_fsm_note_orphans`.
    unsafe { crate::f2::manifest::fsm_rt_sweep::sift_fsm_note_orphans(loc) };
}

use crate::f2::storage::root::stor_pg::sift_f2d_phase_compact_marks_overlap;
#[inline]
unsafe fn sift_r3_host_alloc_exact_cx(
    parent: *mut sift_abi::HostMemCtx,
    name: *const core::ffi::c_char,
    out_cx: *mut *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg::externs::sift_r3_host_alloc_exact_cx(parent, name, out_cx, err) }
}

pub(crate) struct ScratchCx {
    pub old: *mut sift_abi::HostMemCtx,
    pub cx: *mut sift_abi::HostMemCtx,
}
impl ScratchCx {
    pub(crate) unsafe fn enter(
        name: *const core::ffi::c_char,
        err: *mut SiftErrBuf,
    ) -> Result<Self, SiftStatus> {
        let old = unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current() };
        let cx = unsafe { crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_create(old, name, err) };
        if cx.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(cx) };
        Ok(Self { old, cx })
    }
}
impl Drop for ScratchCx {
    fn drop(&mut self) {
        unsafe {
            crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(self.old);
            crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete(self.cx);
        }
    }
}

/* ---- Dead bits walk ---- */

unsafe fn w4b_without_row(mut bits: *mut u64, all: *const u64, rows: u16, row: u16) -> *mut u64 {
    if bits as *const u64 == all {
        let bytes = (usize::from(rows).div_ceil(64)) * 8;
        let cp = unsafe { pg_alloc(ptr::null_mut(), bytes, false) }.cast::<u64>();
        if cp.is_null() {
            return bits;
        }
        unsafe { ptr::copy_nonoverlapping(all, cp, bytes / 8) };
        bits = cp;
    }
    unsafe { *bits.add(usize::from(row >> 6)) &= !(1u64 << (row & 63)) };
    bits
}

pub unsafe fn sift_f2d_compact_dv_walk_bits_try(
    rel: *mut HostRel,
    d: *const c_void,
    _ngranules: u32,
    grows: *const u16,
    hc: *mut c_void,
    sealed: bool,
    dead: *mut CCompactDead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let caller_cx = unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current() };
    let walk = match unsafe { ScratchCx::enter(c"sift compact dv walk".as_ptr(), err) } {
        Ok(w) => w,
        Err(st) => return st,
    };
    let mut w: CDvWalk = unsafe { zeroed() };
    let st = unsafe {
        sift_pg_base::guard::run_ffi(err, || sift_r3_dv_walk_begin(&mut w, rel, d.cast(), grows))
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let dr = unsafe { &mut *dead };
    dr.stream_len = w.len;
    let hc_next = unsafe { sift_f2d_xid_horizon_next(hc) };
    loop {
        let mut g: CDvGran = unsafe { zeroed() };
        let mut more = false;
        let st = unsafe {
            sift_pg_base::guard::run_ffi(err, || sift_r3_dv_walk_next(&mut w, &mut g, &mut more))
        };
        if st != SiftStatus::Ok {
            unsafe { sift_dv_walk_end(&mut w) };
            return st;
        }
        if !more {
            break;
        }
        let id = g.granule_id as usize;
        unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(caller_cx) };
        let mut all = ptr::null_mut();
        let st =
            unsafe { sift_pg_base::guard::run_ffi(err, || sift_r3_dv_gran_bits(&g, &mut all)) };
        if st != SiftStatus::Ok {
            unsafe {
                crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(walk.cx);
                sift_dv_gran_free(&mut g);
                sift_dv_walk_end(&mut w);
            }
            return st;
        }
        unsafe { *dr.all.add(id) = all };
        if !sealed {
            let mut settled = all;
            let mut committed = all;
            let grow_id = unsafe { *grows.add(id) };
            for i in 0..g.ndead as usize {
                let x = unsafe { (*g.xmax.add(i)).xmax };
                if x == 0 {
                    continue;
                }
                let hs = unsafe { sift_f2d_xid_horizon_status(hc, x) };
                if hs == SIFT_H_COMMITTED_OLD {
                    let fx = sift_f2d_xid_fxid_at(hc_next, x);
                    if fx > dr.stripped {
                        dr.stripped = fx;
                    }
                    continue;
                }
                if hs != SIFT_H_ABORTED {
                    dr.unsettled = true;
                }
                let row = unsafe { *g.rows.add(i) };
                settled = unsafe { w4b_without_row(settled, all, grow_id, row) };
                if hs != SIFT_H_COMMITTED_NEW {
                    committed = unsafe { w4b_without_row(committed, all, grow_id, row) };
                }
            }
            unsafe {
                *dr.settled.add(id) = settled;
                *dr.committed.add(id) = committed;
            }
        }
        unsafe {
            crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(walk.cx);
            sift_dv_gran_free(&mut g);
        }
    }
    unsafe { sift_dv_walk_end(&mut w) };
    SiftStatus::Ok
}

/* ---- Compact key ranges ---- */

struct PartRangeEntry {
    marks: SiftKeyMarksC,
    loaded: bool,
}

struct CompactRanges {
    rel: *mut HostRel,
    part_id: u32,
    key_sig: u32,
    keys: CKeySpec,
    parts: *const CSiftPartDesc,
    range: Vec<PartRangeEntry>,
    cx: *mut sift_abi::HostMemCtx,
}

pub unsafe fn sift_f2d_compact_ranges_begin_try(
    rel: *mut HostRel,
    part_id: u32,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    parts: *const c_void,
    n: c_int,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_ptr = ptr::null_mut() };
    let mut keys = CKeySpec::default();
    if n < 2 || !unsafe { sift_f2_part_key_spec(spec, &mut keys) } {
        return SiftStatus::Ok;
    }
    let old = unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current() };
    let cx = unsafe {
        crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_create(
            old,
            c"sift compact key ranges".as_ptr(),
            err,
        )
    };
    if cx.is_null() {
        return SiftStatus::ErrOom;
    }
    let mut range = Vec::with_capacity(n as usize);
    for _ in 0..n as usize {
        range.push(PartRangeEntry {
            marks: unsafe { zeroed() },
            loaded: false,
        });
    }
    let boxed = Box::into_raw(Box::new(CompactRanges {
        rel,
        part_id,
        key_sig: unsafe { sift_f2_spec_key_sig(spec) },
        keys,
        parts: parts.cast(),
        range,
        cx,
    }));
    unsafe { *out_ptr = boxed.cast() };
    SiftStatus::Ok
}

pub unsafe fn sift_f2d_compact_ranges_end(ranges: *mut c_void) {
    if ranges.is_null() {
        return;
    }
    let r = unsafe { Box::from_raw(ranges.cast::<CompactRanges>()) };
    unsafe { crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete(r.cx) };
}

unsafe fn range_part_marks<'a>(
    r: &'a mut CompactRanges,
    d: *const CSiftPartDesc,
    err: *mut SiftErrBuf,
) -> Result<Option<&'a SiftKeyMarksC>, SiftStatus> {
    let idx = unsafe { d.offset_from(r.parts) } as usize;
    if !r.range[idx].loaded {
        let old = unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current() };
        unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(r.cx) };
        let mut part_cx = ptr::null_mut();
        let mut part = ptr::null_mut();
        let st = unsafe {
            sift_f2d_compact_open_input_raw_try(
                r.rel,
                d.cast(),
                r.part_id,
                &mut part_cx,
                &mut part,
                err,
            )
        };
        if st != SiftStatus::Ok {
            unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(old) };
            return Err(st);
        }
        let mut sig = 0u32;
        let st = unsafe { sift_rs_f2_part_key_sig(r.rel, part, &mut sig, err) };
        let mut blob = ptr::null_mut();
        let mut len = 0u64;
        let st = if st == SiftStatus::Ok && sig == r.key_sig {
            unsafe {
                sift_f2d_part_read_sec_try(r.rel, part, SEC_KEY_MARKS, &mut len, &mut blob, err)
            }
        } else {
            st
        };
        let ngranules = unsafe { (*part).hdr.ngranules };
        if st == SiftStatus::Ok && !blob.is_null() {
            let e1 = unsafe {
                sift_key_marks_open(
                    blob,
                    len,
                    (&raw const r.keys).cast(),
                    ngranules,
                    &mut r.range[idx].marks,
                )
            };
            if !e1.is_null() || !unsafe { sift_key_marks_check(&r.range[idx].marks) }.is_null() {
                r.range[idx].marks = unsafe { zeroed() };
            }
        }
        unsafe {
            crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(old);
            crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete(part_cx);
        }
        if st != SiftStatus::Ok {
            return Err(st);
        }
        r.range[idx].loaded = true;
    }
    let km = &r.range[idx].marks;
    if km.has_hi && km.exact {
        Ok(Some(km))
    } else {
        Ok(None)
    }
}

#[inline]
unsafe fn km_lo(km: &SiftKeyMarksC, g: u32) -> &[u8] {
    let kb = usize::from(km.key_bytes);
    let stride = kb * if km.has_hi { 2 } else { 1 };
    unsafe { core::slice::from_raw_parts(km.base.add((g as usize) * stride), kb) }
}

#[inline]
unsafe fn km_hi(km: &SiftKeyMarksC, g: u32) -> Option<&[u8]> {
    if !km.has_hi {
        return None;
    }
    let kb = usize::from(km.key_bytes);
    let stride = kb * 2;
    Some(unsafe { core::slice::from_raw_parts(km.base.add((g as usize) * stride + kb), kb) })
}

pub unsafe fn sift_f2d_compact_ranges_overlap_try(
    ranges: *mut c_void,
    a: *const c_void,
    b: *const c_void,
    pruning: bool,
    out_ov: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ov = !pruning;
        sift_f2d_phase_compact_marks_overlap();
    }
    let (ar, br) = unsafe { (&*a.cast::<CSiftPartDesc>(), &*b.cast::<CSiftPartDesc>()) };
    if ranges.is_null() || (ar.ext_flags & br.ext_flags & SIFT_PART_EXT_KEY_MARKS) == 0 {
        return SiftStatus::Ok;
    }
    let rr = unsafe { &mut *ranges.cast::<CompactRanges>() };
    let x_copy = match unsafe { range_part_marks(rr, a.cast(), err) } {
        Ok(Some(km)) => *km,
        Ok(None) => return SiftStatus::Ok,
        Err(st) => return st,
    };
    let y_copy = match unsafe { range_part_marks(rr, b.cast(), err) } {
        Ok(Some(km)) => *km,
        Ok(None) => return SiftStatus::Ok,
        Err(st) => return st,
    };
    if !x_copy.has_hi || !y_copy.has_hi {
        return SiftStatus::Ok;
    }
    let mut i = 0u32;
    let mut j = 0u32;
    let mut found = false;
    while i < x_copy.ngranules && j < y_copy.ngranules {
        let (Some(xhi), Some(yhi)) = (unsafe { km_hi(&x_copy, i) }, unsafe { km_hi(&y_copy, j) })
        else {
            found = !pruning;
            break;
        };
        let xlo = unsafe { km_lo(&x_copy, i) };
        let ylo = unsafe { km_lo(&y_copy, j) };
        if xhi < ylo {
            i += 1;
        } else if yhi < xlo {
            j += 1;
        } else if !pruning || (xhi > ylo && yhi > xlo) {
            found = true;
            break;
        } else if xhi <= yhi {
            i += 1;
        } else {
            j += 1;
        }
    }
    unsafe { *out_ov = found };
    SiftStatus::Ok
}

/* ---- Output cap / open / adopt / release ---- */

pub unsafe fn sift_f2d_compact_output_row_cap(mem: *const c_void) -> c_int {
    let budget = if !mem.is_null() {
        unsafe { (*mem.cast::<CMemTrackerPrefix>()).budget }
    } else {
        crate::host::sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1)
    };
    let by_batch = (budget / 64).max(1024).min(c_int::MAX as usize) as c_int;
    let row_cap = unsafe {
        crate::c_host::sift_host_limit_get(c"rowbuf_rows".as_ptr(), ROWBUF_MAX_ROWS) as c_int
    };
    row_cap.min(by_batch)
}

pub(crate) unsafe fn open_maint_part(
    rel: *mut HostRel,
    d: &CSiftPartDesc,
    part_id: u32,
    part_out: &mut *mut CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe {
        crate::f2::storage::part::base::sift_r3_part_open(
            rel,
            d.header_blk,
            d.part_gen,
            part_id,
            part_out,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { (*(*part_out)).io_mode = SIFT_IOS_MAINT_SEQ };
    }
    st
}

pub unsafe fn sift_f2d_compact_open_input_raw_try(
    rel: *mut HostRel,
    d: *const c_void,
    part_id: u32,
    cx_out: *mut *mut sift_abi::HostMemCtx,
    part_out: *mut *mut sift_pg_col::host::types::CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current() };
    let mut cx = ptr::null_mut();
    let st =
        unsafe { sift_r3_host_alloc_exact_cx(old, c"sift compact input".as_ptr(), &mut cx, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        *cx_out = cx;
        crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(cx);
    }
    let dr = unsafe { &*d.cast::<CSiftPartDesc>() };
    let mut part = ptr::null_mut();
    let st = unsafe { open_maint_part(rel, dr, part_id, &mut part, err) };
    unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(old) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { *part_out = part };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_f2d_compact_open_input_try(
    rel: *mut HostRel,
    d: *const c_void,
    part_id: u32,
    cx_out: &mut *mut sift_abi::HostMemCtx,
    part_out: &mut *mut sift_pg_col::host::types::CSiftPart,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2d_compact_open_input_raw_try(rel, d, part_id, cx_out, part_out, err) }
}

pub unsafe fn sift_f2d_compact_adopt_dicts_try(
    rel: *mut HostRel,
    d: *const c_void,
    part_id: u32,
    parent: *mut sift_abi::HostMemCtx,
    cx_out: *mut *mut sift_abi::HostMemCtx,
    out_ds: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current() };
    unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(parent) };
    let mut part = ptr::null_mut();
    let st =
        unsafe { sift_f2d_compact_open_input_raw_try(rel, d, part_id, cx_out, &mut part, err) };
    let st = if st == SiftStatus::Ok {
        unsafe {
            sift_pg_base::guard::run_ffi(err, || {
                crate::f2::storage::granule::part::read_exports::sift_r3_part_codec_dicts(
                    rel,
                    part,
                    out_ds.cast(),
                )
            })
        }
    } else {
        st
    };
    unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(old) };
    st
}

pub unsafe fn sift_f2d_compact_release_outputs_try(
    rel: *mut HostRel,
    part_id: u64,
    out: *mut u8,
    nout: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let out_p = out.cast::<CSiftPartDesc>();
    for k in 0..nout.max(0) as usize {
        let slot = unsafe { &mut *out_p.add(k) };
        let d = *slot;
        if d.header_blk == INVALID_BLOCK_NUMBER {
            continue;
        }
        slot.header_blk = INVALID_BLOCK_NUMBER;
        slot.dv_blk = INVALID_BLOCK_NUMBER;
        let mut part = ptr::null_mut();
        let st = unsafe { open_maint_part(rel, &d, part_id as u32, &mut part, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut nb = 0;
        let mut blocks = ptr::null_mut();
        let st = unsafe {
            sift_pg_base::guard::run_ffi(err, || {
                crate::f2::storage::part::base::read::sift_r3_part_blocks(
                    part,
                    &mut nb,
                    &mut blocks,
                )
            })
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = unsafe { sift_f2d_fsm_release_try(rel, blocks, nb, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = unsafe {
            sift_pg_base::guard::run_ffi(err, || sift_r3_dv_release(rel, (&raw const d).cast()))
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    SiftStatus::Ok
}

pub unsafe fn sift_f2d_compact_release_outputs_quiet(
    rel: *mut HostRel,
    part_id: u64,
    out: *mut u8,
    nout: c_int,
) {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2d_compact_release_outputs_try(rel, part_id, out, nout, &mut eb) };
    if st != SiftStatus::Ok {
        let mut loc = crate::f2::storage::abi::base::CRelFileLocator::default();
        unsafe {
            crate::f2::storage::abi::base::sift_f2d_rel_locator(rel, &mut loc);
            sift_fsm_note_orphans(&loc);
        }
    }
}
