//! Rust orchestration for Format 1 segment merge (`merge_segments_impl`) and TID merge inputs
//! (`r3_tid_peek` / `TidInputs`), demolished from `src/host_pg/f1_pg_merge.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f1_col::merge_plan::merge_by_superblock;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColSchema, sift_cschema_nconn, sift_cschema_nscope};
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::batch::sift_cbatch_create;
use crate::flip2_f1::order_bound::sift_colk_unit_rows;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::flip2_f1::xstamp::{SiftXStampC, sift_xstamp_union};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, cpg_call, sift_cpg_dir_free, sift_cpg_ereport_msg, sift_cpg_mcxt_create,
    sift_cpg_mcxt_current, sift_cpg_mcxt_mem_alloc_rec, sift_cpg_mcxt_register_drop,
    sift_cpg_mcxt_switch, sift_cpg_mem_budget, sift_cpg_now_ts, sift_cpg_palloc,
    sift_host_pg_mcxt_delete,
};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_CPOINT_BUILD_ROWS, SIFT_SCOPE_JOURNALS, SIFT_SEG_IMMUTABLE, SiftConnStampC,
};
use crate::r3_f1_bm_ffi::build::run::sift_rs_colb_budget;
use crate::r3_f1_bm_ffi::keycols::report::sift_rs_col_pagg_rewrite;
#[cfg(feature = "testing")]
use crate::r3_f1_bm_ffi::maint::maint_after_build;
use crate::r3_f1_bm_ffi::maint::merge_driver::merge_switch_impl;
use crate::r3_f1_bm_ffi::maint::merge_orch::{
    sift_rs_maint_merge_open_inputs, sift_rs_maint_set_unordered,
};
use crate::r3_f1_bm_ffi::maint::merge_out::{
    MergeOutRs, TidInRs, TidMergeRs, out_begin, out_finish, out_next_rs,
};
use crate::r3_f1_bm_ffi::maint::orch::{sift_rs_mw_begin, sift_rs_mw_context, sift_rs_mw_free};
use crate::r3_f1_bm_ffi::maint::{
    sift_col_unit_floor, sift_rs_maint_merge_parts, sift_rs_maint_overlay_rows,
    sift_rs_maint_rows_sparse, sift_rs_maint_segs_roots, sift_rs_maint_unit_floor_applies,
};
use crate::r3_f1_bm_ffi::order::SiftColWindowC;
use crate::r3_f1_bm_ffi::order::merge::colk_merge_rs;
use crate::r3_f1_bm_ffi::order::streams::sift_rs_colk_streams;
use crate::r3_f1_bm_ffi::root::am::sift_col_format_minor;
use crate::r3_f1_bm_ffi::scope::fill::sift_scope_stamp_older;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::maint_ffi::sift_rs_cseg_decode_unit;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{
    sift_rs_col_dir_read, sift_rs_cseg_close, sift_rs_cseg_live_rows,
};

pub(crate) const SIFT_SCOPE_MAX: usize = 4;
pub(crate) const SIFT_COL_CUT_MAX: usize = 4;
pub(crate) const SIFT_SEG_ROOTS: u16 = 0x0004;
pub(crate) const SIFT_SEG_SCOPE: u16 = 0x0008;
pub(crate) const SIFT_BUDGET_MAINT_MEM: c_int = 2;
pub(crate) const SIFT_WRITE_SHARED: c_int = 1;

pub(crate) const SIFT_DIR_WIDE_MAX: usize = 32_768;
const SIFT_SEG_XSTAMP: u16 = 0x4000;
const SIFT_SEG_XPENDING: u16 = 0x0040;
const SIFT_SEG_KEYED: u16 = 0x0800;
const SIFT_COL_FORMAT_TAGS: c_int = 4;
const SIFT_COL_FORMAT_PRESENCE: c_int = 15;
pub(crate) const SIFT_SLICE_SLACK_PCT: u32 = 12;
pub(crate) const SIFT_SB_PAGES: u32 = 256;
pub(crate) const PG_ERROR: c_int = 21;

/// C-ABI mirror of `MergeSlice` in `src/col/f1/maint/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MergeSliceC {
    pub i: c_int,
    pub nslices: c_int,
    pub out: *mut SiftSegEntry,
    pub win: *const SiftColWindowC,
    pub bytes: u64,
    pub nout: *mut c_int,
    pub made: *mut *mut SiftSegEntry,
    pub from: *mut c_void,
    pub nfrom: c_int,
    pub nparticipants: c_int,
    pub nmax: c_int,
}

/// Thin PG relation metadata snapshot returned by `sift_cpg_mrg_rel_info`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MergeRelInfoC {
    pub is_index: bool,
    pub key_cut: bool,
    pub r: *const c_void,
    pub schema: *const SiftColSchema,
    pub policy: *const c_void,
    pub pagg: *const SiftCPaggSpecC,
    pub ncut: c_int,
    pub nscope: c_int,
    pub nconn: c_int,
    pub cut: [c_int; SIFT_COL_CUT_MAX],
    pub scope_leaf: [c_int; SIFT_SCOPE_MAX],
    pub scope_cols: [*const bool; SIFT_SCOPE_MAX],
    pub aim_rows: u32,
    pub heap_sbs: u64,
}

impl Default for MergeRelInfoC {
    fn default() -> Self {
        Self {
            is_index: false,
            key_cut: false,
            r: ptr::null(),
            schema: ptr::null(),
            policy: ptr::null(),
            pagg: ptr::null(),
            ncut: 0,
            nscope: 0,
            nconn: 0,
            cut: [0; SIFT_COL_CUT_MAX],
            scope_leaf: [0; SIFT_SCOPE_MAX],
            scope_cols: [ptr::null(); SIFT_SCOPE_MAX],
            aim_rows: 0,
            heap_sbs: 0,
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_cpg_mrg_exec_op(
        op: c_int,
        c: *mut CpgCall,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cpg_mrg_rel_info(
        idx: *mut c_void,
        cx: *mut HostMemCtx,
        out: *mut MergeRelInfoC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cpg_mrg_same_leaves_cb(
        a: *const SiftColSchema,
        b: *const SiftColSchema,
        idx: *mut c_void,
    ) -> bool;
}

fn seg_xstamp_of(e: &SiftSegEntry) -> SiftXStampC {
    if (e.flags & SIFT_SEG_XSTAMP) != 0 {
        SiftXStampC {
            next: e.reserved,
            base: 0,
            open: 0,
        }
    } else if (e.flags & SIFT_SEG_XPENDING) != 0 {
        SiftXStampC {
            next: e.reserved,
            base: e.pad,
            open: e.sum_dl,
        }
    } else {
        SiftXStampC::default()
    }
}

fn xstamp_inputs(segs: &[SiftSegEntry]) -> SiftXStampC {
    if segs.is_empty() {
        return SiftXStampC::default();
    }
    let mut acc = seg_xstamp_of(&segs[0]);
    for e in &segs[1..] {
        let b = seg_xstamp_of(e);
        if !unsafe { sift_xstamp_union(&mut acc, &b) } {
            return SiftXStampC::default();
        }
    }
    acc
}

pub(crate) fn seg_set_xstamp(e: &mut SiftSegEntry, s: SiftXStampC) {
    if (e.flags & SIFT_SEG_XPENDING) != 0 {
        e.pad = 0;
    }
    if (e.flags & (SIFT_SEG_XSTAMP | SIFT_SEG_XPENDING)) != 0 {
        e.reserved = 0;
        e.sum_dl = 0;
    }
    e.flags &= !(SIFT_SEG_XSTAMP | SIFT_SEG_XPENDING);
    if s.next < 3 {
        return;
    }
    e.reserved = s.next;
    if s.open == 0 {
        e.flags |= SIFT_SEG_XSTAMP;
    } else {
        e.flags |= SIFT_SEG_XPENDING;
        e.pad = s.base;
        e.sum_dl = s.open;
    }
}

fn maint_floor_rows_rs(info: &MergeRelInfoC) -> u32 {
    let floor = sift_col_unit_floor.load(Ordering::Relaxed);
    if floor == 0
        || !info.is_index
        || info.key_cut
        || sift_col_format_minor.load(Ordering::Relaxed) < SIFT_COL_FORMAT_PRESENCE
    {
        return 0;
    }
    let fl = floor as u32;
    let aim = info.aim_rows;
    (if aim > 0 { aim.min(fl) } else { fl }).max(64)
}

pub(crate) fn merge_writer_budget(np: c_int) -> usize {
    unsafe { sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, np, 1) * 2 / 5 }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_segments_rs(
    index: *mut c_void,
    schema_in: *const SiftColSchema,
    policy_in: *const c_void,
    pagg_in: *const SiftCPaggSpecC,
    in_segs: *const SiftSegEntry,
    n: c_int,
    format_in: c_int,
    freeze: *const c_void,
    freeze_arg: *mut c_void,
    part_bytes: u64,
    window_parts: c_int,
    slice: *const MergeSliceC,
) -> Result<c_int, SiftError> {
    let caller = unsafe { sift_cpg_mcxt_current() };
    let (mut cx, mut icx) = (ptr::null_mut(), ptr::null_mut());
    host_try(|eb| unsafe {
        sift_cpg_mcxt_create(caller, c"sift_col merge".as_ptr(), false, &mut cx, eb)
    })?;
    host_try(|eb| unsafe {
        sift_cpg_mcxt_create(cx, c"sift_col merge inputs".as_ptr(), false, &mut icx, eb)
    })?;
    let old = unsafe { sift_cpg_mcxt_switch(cx) };
    let work = (|| -> Result<c_int, SiftError> {
        let mut info = MergeRelInfoC::default();
        host_try(|eb| unsafe { sift_cpg_mrg_rel_info(index, cx, &mut info, eb) })?;
        let (schema, policy, mut pagg_ptr) = if info.is_index && schema_in.is_null() {
            (info.schema, info.policy, info.pagg)
        } else {
            (schema_in, policy_in, pagg_in)
        };
        let np = if !slice.is_null() && unsafe { (*slice).nparticipants } > 0 {
            unsafe { (*slice).nparticipants }
        } else {
            1
        };
        let mb = unsafe { sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, np, 1) };
        let in_sl = if n > 0 {
            unsafe { core::slice::from_raw_parts(in_segs, n as usize) }
        } else {
            &[]
        };
        let in_b: u64 = in_sl.iter().map(|e| e.bytes).sum();
        let has_from = !slice.is_null() && !unsafe { (*slice).from }.is_null();
        let mi_bytes = if has_from {
            in_b
        } else {
            let mut mc = CpgCall::default();
            mc.p[0] = index;
            mc.p[1] = in_segs.cast_mut().cast();
            mc.i[0] = i64::from(n);
            cpg_call(sift_cpg_mrg_exec_op, 11, &mut mc)?;
            mc.u[0]
        };
        let mut wcx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(cx, c"sift_col merge window".as_ptr(), false, &mut wcx, eb)
        })?;
        let win = unsafe { sift_rs_mw_begin(wcx, schema, n, mb / 5) };
        let mut _drop_slot = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_register_drop(wcx, win, sift_rs_mw_free, &mut _drop_slot, eb)
        })?;
        let nscope = unsafe { sift_cschema_nscope(schema) };
        let scope = !in_sl.is_empty() && (in_sl[0].flags & SIFT_SEG_SCOPE) != 0;
        let build = has_from && info.key_cut;
        let part = if !slice.is_null() && unsafe { (*slice).nslices } > 0 {
            slice
        } else {
            ptr::null()
        };
        let mut o = MergeOutRs {
            index,
            schema,
            policy,
            pagg: pagg_ptr,
            format: format_in,
            parts: 1,
            scope: if scope { in_sl[0].pad as c_int } else { -1 },
            ncut: 0,
            nconn: unsafe { sift_cschema_nconn(schema) },
            aim_rows: info.aim_rows,
            cx,
            pcx: ptr::null_mut(),
            index_rows: 0,
            expect: 0,
            units_left: 0,
            live_rows: 0,
            rows_done: 0,
            build,
            by_budget: true,
            keyed: false,
            lo_known: true,
            first_ok: false,
            roots: info.is_index && unsafe { sift_rs_maint_segs_roots(in_segs, n) },
            budget: merge_writer_budget(np),
            held: 0,
            fill: ptr::null_mut(),
            wt: ptr::null_mut(),
            w: ptr::null_mut(),
            neu: Vec::new(),
            lo: Vec::new(),
            first_lo: unsafe { core::mem::MaybeUninit::zeroed().assume_init() },
            xstamp: if info.is_index {
                xstamp_inputs(in_sl)
            } else {
                SiftXStampC::default()
            },
            cut: [0; SIFT_COL_CUT_MAX],
            carry: [[SiftConnStampC::default(); SIFT_SCOPE_JOURNALS]; SIFT_SCOPE_MAX],
        };
        let start = unsafe { sift_cpg_now_ts() };
        let kc = scope || (info.is_index && info.key_cut);
        let mut rw: SiftCPaggSpecC = unsafe { core::mem::MaybeUninit::zeroed().assume_init() };
        if info.is_index {
            if has_from {
                rw = unsafe { *pagg_ptr };
            } else {
                host_try(|eb| unsafe { sift_rs_col_pagg_rewrite(index, in_segs, n, &mut rw, eb) })?;
            }
            pagg_ptr = &raw const rw;
        }
        let dir_rel = if has_from {
            unsafe { (*slice).from }
        } else {
            index
        };
        let mut dir_snap = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_rs_col_dir_read(dir_rel, 0, scope, ptr::null(), &mut dir_snap, eb)
        })?;
        let mut dc = CpgCall::default();
        dc.p[0] = dir_snap;
        cpg_call(sift_cpg_mrg_exec_op, 12, &mut dc)?;
        let (d_segs, d_n) = (dc.p[1].cast::<SiftSegEntry>(), dc.i[0] as c_int);
        let mut largest = 0u64;
        let mut nimm: c_int = 0;
        for i in 0..(d_n.max(0) as usize) {
            let e = unsafe { *d_segs.add(i) };
            if e.kind == SIFT_SEG_IMMUTABLE {
                o.index_rows += e.ndocs;
                largest = largest.max(e.ndocs);
                if (e.flags & SIFT_SEG_SCOPE) == 0 {
                    nimm += 1;
                }
            }
        }
        let ovr = unsafe { sift_rs_maint_overlay_rows(d_segs, d_n, in_segs, n) };
        unsafe { sift_cpg_dir_free(dir_snap) };

        let mut seg = vec![ptr::null_mut::<SiftColSegmentC>(); n.max(1) as usize];
        let (mut exact, mut lb, mut lu, mut lr) = (true, 0u64, 0u64, 0u64);
        host_try(|eb| unsafe {
            sift_rs_maint_merge_open_inputs(
                index,
                if slice.is_null() {
                    ptr::null_mut()
                } else {
                    (*slice).from
                },
                if slice.is_null() { 0 } else { (*slice).nfrom },
                icx,
                cx,
                mb,
                schema,
                in_segs,
                n,
                nscope,
                seg.as_mut_ptr(),
                sift_cpg_mrg_same_leaves_cb,
                sift_scope_stamp_older,
                o.carry.as_mut_ptr(),
                &mut exact,
                &mut lb,
                &mut lu,
                &mut lr,
                eb,
            )
        })?;
        let mut mtc = CpgCall::default();
        mtc.p[0] = cx.cast();
        mtc.p[1] = icx.cast();
        mtc.p[2] = unsafe { sift_rs_mw_context(win) }.cast();
        mtc.u[0] = mb as u64;
        cpg_call(sift_cpg_mrg_exec_op, 13, &mut mtc)?;
        let (mt_i, mt_w) = (mtc.p[3], mtc.p[4]);
        if !part.is_null() {
            let pr = unsafe { &*part };
            if !pr.win.is_null() && pr.bytes > 0 && pr.bytes < lb {
                let sh = (pr.bytes as f64) / (lb as f64);
                lu = ((lu as f64) * sh) as u64;
                lr = (((lr as f64) * sh) as u64).max(1);
                lb = pr.bytes;
            }
        }
        #[cfg(feature = "testing")]
        {
            let skb_t =
                crate::r3_f1_bm_ffi::build::sift_test_col_segment_kb.load(Ordering::Relaxed);
            if skb_t > 0 && !maint_after_build.load(Ordering::Relaxed) && slice.is_null() {
                o.budget = (skb_t as usize) * 1024;
            }
        }
        if !part.is_null() && !unsafe { (*part).win }.is_null() && part_bytes == 0 {
            o.parts = window_parts;
        } else if build && lr > 0 {
            let mut pcx = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_cpg_mcxt_create(
                    cx,
                    c"sift_col merge row probe".as_ptr(),
                    false,
                    &mut pcx,
                    eb,
                )
            })?;
            let b = unsafe { sift_cbatch_create(pcx, (*seg[0]).schema) };
            let mut ii = 0usize;
            while ii + 1 < (n as usize) && unsafe { (*seg[ii]).nsb } == 0 {
                ii += 1;
            }
            if unsafe { (*seg[ii]).nsb } > 0 {
                host_try(|eb| unsafe {
                    sift_rs_cseg_decode_unit(
                        seg[ii],
                        0,
                        b,
                        ptr::null(),
                        ptr::null(),
                        ptr::null_mut(),
                        eb,
                    )
                })?;
            }
            let rb = (unsafe { sift_cpg_mcxt_mem_alloc_rec(pcx, true) } as f64)
                / (unsafe { (*b).nrows }.max(1) as f64);
            host_try(|eb| unsafe { sift_host_pg_mcxt_delete(pcx, eb) })?;
            let b1 = unsafe { sift_rs_colb_budget(1) } as f64;
            let p1 = (((lr as f64) * rb / b1).ceil().max(1.0) as usize).min(SIFT_DIR_WIDE_MAX);
            let p2 = (((lr + SIFT_CPOINT_BUILD_ROWS - 1) / SIFT_CPOINT_BUILD_ROWS) as usize)
                .min(SIFT_DIR_WIDE_MAX);
            o.parts = p1.max(p2) as c_int;
        } else {
            o.parts = unsafe { sift_rs_maint_merge_parts(lb, lr, part_bytes, kc) };
        }
        o.live_rows = if !part.is_null() && unsafe { (*part).win }.is_null() {
            lr / (unsafe { (*part).nslices } as u64)
        } else {
            lr
        };
        if info.is_index {
            rw.lean = lr.saturating_mul(2) < largest;
            unsafe { sift_rs_maint_set_unordered(&mut rw, schema, lr + ovr, o.index_rows) };
        }
        o.units_left = lu;
        if !exact {
            o.format = o.format.min(SIFT_COL_FORMAT_TAGS);
        }
        o.pagg = pagg_ptr;
        let div = if !part.is_null() {
            (unsafe { (*part).nslices }) as u64
        } else {
            o.parts as u64
        };
        o.expect = mi_bytes / div.max(1);
        let unit = if scope { 0 } else { maint_floor_rows_rs(&info) };
        let hsbs = if unit > 0 { info.heap_sbs } else { 0 };
        let mut by_tid =
            o.parts == 1 && unsafe { sift_rs_maint_unit_floor_applies(unit, lr, hsbs) };
        for i in 0..(n.max(0) as usize) {
            if !by_tid {
                break;
            }
            let mut live_r = 0u64;
            host_try(|eb| unsafe { sift_rs_cseg_live_rows(seg[i], &mut live_r, eb) })?;
            let sbs = if (in_sl[i].flags & SIFT_SEG_KEYED) != 0 {
                hsbs
            } else {
                u64::from(unsafe { (*seg[i]).nsb })
            };
            by_tid = unsafe { sift_rs_maint_rows_sparse(live_r, sbs, unit) };
        }
        let mut cut: [c_int; SIFT_COL_CUT_MAX] = [0; SIFT_COL_CUT_MAX];
        let mut ncut: c_int = 0;
        let mut stream = vec![false; n.max(1) as usize];
        let mut by_key = false;
        if lr > 0 {
            if scope {
                let mut cc = CpgCall::default();
                cc.p[0] = info.r.cast_mut();
                cc.p[1] = cut.as_mut_ptr().cast();
                cc.i[0] = i64::from(o.scope);
                cpg_call(sift_cpg_mrg_exec_op, 2, &mut cc)?;
                ncut = cc.i[1] as c_int;
            } else if kc {
                ncut = info.ncut;
                cut = info.cut;
            }
            host_try(|eb| unsafe {
                sift_rs_colk_streams(
                    stream.as_mut_ptr(),
                    seg.as_ptr(),
                    n,
                    cut.as_ptr(),
                    ncut,
                    cx,
                    &mut by_key,
                    eb,
                )
            })?;
        }
        let mut cur = vec![0u32; n.max(1) as usize];
        let mut tin = Vec::with_capacity(n.max(0) as usize);
        for _ in 0..(n.max(0) as usize) {
            tin.push(TidInRs {
                seg: ptr::null_mut(),
                win: ptr::null_mut(),
                buf: ptr::null_mut(),
                next: 0,
                pos: 0,
                last: u32::MAX,
            });
        }
        if kc || by_tid || by_key {
            if lr > 0 {
                o.cut = cut;
                o.ncut = ncut;
                o.keyed = true;
                if part.is_null() {
                    out_begin(&mut o)?;
                }
                let aim_u = sift_colk_unit_rows(info.aim_rows);
                let urows = if by_tid && !kc { unit } else { aim_u };
                let mkb =
                    (unsafe { sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 1) } / 1024) as u64;
                let (sl_i, sl_n, ubase, win_p) = if part.is_null() {
                    (0, 1, 0u32, ptr::null())
                } else {
                    let pr = unsafe { &*part };
                    let ub = if !pr.win.is_null() {
                        unsafe { (*pr.win)._tail as u32 }
                    } else if kc {
                        (lr * (pr.i as u64) / (pr.nslices as u64) / u64::from(aim_u)) as u32
                    } else {
                        0
                    };
                    (pr.i, pr.nslices, ub, pr.win)
                };
                let _ = unsafe {
                    colk_merge_rs(
                        o.w.cast(),
                        in_segs,
                        seg.as_ptr(),
                        n,
                        freeze,
                        freeze_arg,
                        schema,
                        cut.as_ptr(),
                        ncut,
                        urows,
                        mkb,
                        o.cx,
                        Some(out_next_rs),
                        (&raw mut o).cast(),
                        sl_i,
                        sl_n,
                        ubase,
                        stream.as_ptr(),
                        win_p,
                        ptr::null_mut(),
                        mt_i.cast(),
                    )?
                };
            }
            for i in 0..(n.max(0) as usize) {
                cur[i] = unsafe { (*seg[i]).nsb };
            }
        } else {
            for i in 0..(n.max(0) as usize) {
                if (in_sl[i].flags & SIFT_SEG_KEYED) != 0 {
                    tin[i].seg = seg[i];
                    tin[i].win = win;
                }
            }
        }
        let mut tids = TidMergeRs {
            win,
            tin,
            seg: &seg[..(n.max(0) as usize)],
            cur,
            o: &mut o,
            freeze,
            freeze_arg,
            inputs_mt: mt_i,
            window_mt: mt_w,
        };
        merge_by_superblock(&mut tids, n.max(0) as usize)?;
        for &sg in &seg[..(n.max(0) as usize)] {
            host_try(|eb| unsafe { sift_rs_cseg_close(sg, eb) })?;
        }
        if !o.w.is_null() {
            out_finish(&mut o)?;
        }
        let nneu = o.neu.len() as c_int;
        if !slice.is_null() {
            let sl = unsafe { &*slice };
            if !sl.made.is_null() {
                let mut dst = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_cpg_palloc(
                        old,
                        o.neu.len().max(1) * size_of::<SiftSegEntry>(),
                        false,
                        &mut dst,
                        eb,
                    )
                })?;
                if !o.neu.is_empty() {
                    unsafe {
                        ptr::copy_nonoverlapping(
                            o.neu.as_ptr(),
                            dst.cast::<SiftSegEntry>(),
                            o.neu.len(),
                        );
                    }
                }
                unsafe { *sl.made = dst.cast() };
            } else if o.neu.is_empty() {
                unsafe { *sl.out = SiftSegEntry::default() };
            } else {
                if sl.nmax > 0 && nneu > sl.nmax {
                    host_try(|eb| unsafe {
                        sift_cpg_ereport_msg(
                            PG_ERROR,
                            c"a slice of the merge of a sift_col build writes more segments than it has room for".as_ptr(),
                            ptr::null(),
                            c"Raise maintenance_work_mem: a segment is cut when its writer holds its share of the memory.".as_ptr(),
                            eb,
                        )
                    })?;
                    return Ok(0);
                }
                unsafe { ptr::copy_nonoverlapping(o.neu.as_ptr(), sl.out, o.neu.len()) };
            }
            if !sl.nout.is_null() {
                unsafe { *sl.nout = nneu };
            }
            #[cfg(feature = "testing")]
            {
                let mut tc = CpgCall::default();
                tc.i[0] = 2;
                tc.b[0] = !part.is_null() && unsafe { (*part).i } == 0;
                cpg_call(sift_cpg_mrg_exec_op, 9, &mut tc)?;
            }
            return Ok(nneu);
        }
        #[cfg(feature = "testing")]
        {
            let mut tc = CpgCall::default();
            tc.i[0] = 3;
            cpg_call(sift_cpg_mrg_exec_op, 9, &mut tc)?;
        }
        let pn = if part_bytes > 0 && kc && !scope && info.is_index && n == nimm {
            nneu
        } else {
            0
        };
        let known = if o.lo_known {
            o.lo.as_ptr()
        } else {
            ptr::null()
        };
        merge_switch_impl(
            index,
            in_segs,
            n,
            o.neu.as_ptr(),
            nneu,
            start,
            0,
            pn,
            ptr::null(),
            known,
        )?;
        let mut ac = CpgCall::default();
        ac.p[0] = mt_w;
        ac.p[1] = ptr::null_mut();
        cpg_call(sift_cpg_mrg_exec_op, 10, &mut ac)?;
        Ok(nneu)
    })();
    unsafe { sift_cpg_mcxt_switch(old) };
    let dr = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) });
    work.and_then(|v| dr.map(|()| v))
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_merge_segments(
    index: *mut c_void,
    schema: *const SiftColSchema,
    policy: *const c_void,
    pagg: *const SiftCPaggSpecC,
    in_segs: *const SiftSegEntry,
    n: c_int,
    format: c_int,
    freeze: *const c_void,
    freeze_arg: *mut c_void,
    part_bytes: u64,
    window_parts: c_int,
    slice: *const MergeSliceC,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let r = merge_segments_rs(
            index,
            schema,
            policy,
            pagg,
            in_segs,
            n,
            format,
            freeze,
            freeze_arg,
            part_bytes,
            window_parts,
            slice,
        )?;
        if !out_n.is_null() {
            unsafe { *out_n = r };
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn roll_write_rs_cb(
    idx: *mut c_void,
    in_segs: *const SiftSegEntry,
    n: c_int,
    win: *const c_void,
    bytes: u64,
    parts: c_int,
    out: *mut SiftSegEntry,
    nout: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *nout = 0 };
        let sl = MergeSliceC {
            i: 0,
            nslices: 1,
            nparticipants: 0,
            nmax: 0,
            out,
            made: ptr::null_mut(),
            nout,
            from: ptr::null_mut(),
            nfrom: 0,
            win: win.cast(),
            bytes,
        };
        let fmt = sift_col_format_minor.load(Ordering::Relaxed);
        let _ = merge_segments_rs(
            idx,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            in_segs,
            n,
            fmt,
            ptr::null(),
            ptr::null_mut(),
            0,
            parts,
            &sl,
        )?;
        Ok(())
    })
}
pub(crate) fn merge_segments_simple(
    index: *mut c_void,
    in_segs: *const SiftSegEntry,
    n: c_int,
    part_bytes: u64,
) -> Result<c_int, SiftError> {
    let fmt = sift_col_format_minor.load(Ordering::Relaxed);
    merge_segments_rs(
        index,
        ptr::null(),
        ptr::null(),
        ptr::null(),
        in_segs,
        n,
        fmt,
        ptr::null(),
        ptr::null_mut(),
        part_bytes,
        1,
        ptr::null(),
    )
}
