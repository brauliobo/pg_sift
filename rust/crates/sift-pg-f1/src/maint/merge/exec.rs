//! Rust orchestration for Format 1 segment merge (`merge_segments_impl`) and TID merge inputs
//! (`tid_peek` / `TidInputs`), demolished from `src/host_pg/f1_pg_merge.c`.

use crate::common::host_out;
use crate::guard::run_ffi;
use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_delete;
use crate::seg::core::cseg_close_impl;
use crate::seg::core_exports::cseg_live_rows;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_pg_base::host_result;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f1_col::merge_plan::merge_by_superblock;
use sift_host::SiftError;

use crate::abi::bm::{
    SIFT_CPOINT_BUILD_ROWS, SIFT_SCOPE_JOURNALS, SIFT_SEG_IMMUTABLE, SiftConnStampC,
};
use crate::bm25::SiftSegEntry;
use crate::build::run::sift_rs_colb_budget;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_ereport_msg, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_mcxt_mem_alloc_rec, sift_cpg_mcxt_register_drop, sift_cpg_mcxt_switch,
    sift_cpg_mem_budget, sift_cpg_now_ts, sift_cpg_palloc,
};
use crate::core::batch::sift_cbatch_create;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::core::xstamp::{SiftXStampC, sift_xstamp_union};
use crate::keycols::report::sift_rs_col_pagg_rewrite;
#[cfg(feature = "testing")]
use crate::maint::maint_after_build;
use crate::maint::merge::driver::merge_switch_impl;
use crate::maint::merge::orch::sift_rs_maint_merge_open_inputs;
use crate::maint::merge::orch::sift_rs_maint_set_unordered;
use crate::maint::merge::out::MergeOutRs;
use crate::maint::merge::out::TidInRs;
use crate::maint::merge::out::TidMergeRs;
use crate::maint::merge::out::out_begin;
use crate::maint::merge::out::out_finish;
use crate::maint::merge::out::out_next_rs;
use crate::maint::orch::{sift_rs_mw_begin, sift_rs_mw_context, sift_rs_mw_free};
use crate::maint::{
    sift_col_unit_floor, sift_rs_maint_merge_parts, sift_rs_maint_overlay_rows,
    sift_rs_maint_rows_sparse, sift_rs_maint_segs_roots, sift_rs_maint_unit_floor_applies,
};
use crate::order::SiftColWindowC;
use crate::order::merge::colk_merge_rs;
use crate::order::streams::sift_rs_colk_streams;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::scope::fill::sift_scope_stamp_older;
use crate::seg::SiftColSegmentC;
use crate::seg::core_exports::sift_rs_col_dir_read;
use crate::seg::maint_exports::sift_rs_cseg_decode_unit;
use crate::table::col::api::{SiftColSchema, sift_cschema_nconn, sift_cschema_nscope};

pub(crate) use crate::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_SEG_SCOPE, SIFT_WRITE_SHARED};
pub(crate) use crate::consts::{SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX, SIFT_SEG_ROOTS};

pub(crate) use crate::consts::PG_ERROR;
pub(crate) use crate::consts::SIFT_SLICE_SLACK_PCT;
use crate::consts::{
    SIFT_COL_FORMAT_PRESENCE, SIFT_COL_FORMAT_TAGS, SIFT_SEG_KEYED, SIFT_SEG_XPENDING,
    SIFT_SEG_XSTAMP,
};
pub(crate) use crate::dml::core_orch::SIFT_SB_PAGES;
pub(crate) const DIR_ENTRY_LIMIT: usize = crate::consts::SIFT_DIR_WIDE_MAX;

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

pub(crate) use crate::maint::merge::hooks::sift_cpg_mrg_rel_info;
pub(crate) use crate::maint::merge::hooks::sift_cpg_mrg_same_leaves_cb;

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
    index: *mut HostRel,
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let caller = sift_cpg_mcxt_current();
        let (mut cx, mut icx) = (ptr::null_mut(), ptr::null_mut());

        sift_pg_base::host_result!(sift_cpg_mcxt_create(
            caller,
            c"sift_col merge".as_ptr(),
            false,
            &mut cx
        ))?;

        sift_pg_base::host_result!(sift_cpg_mcxt_create(
            cx,
            c"sift_col merge inputs".as_ptr(),
            false,
            &mut icx
        ))?;
        let old = sift_cpg_mcxt_switch(cx);
        let work = (|| -> Result<c_int, SiftError> {
            let info = host_out(MergeRelInfoC::default(), |output, err| {
                sift_cpg_mrg_rel_info(index, cx, output, err)
            })?;
            let (schema, policy, mut pagg_ptr) = if info.is_index && schema_in.is_null() {
                (info.schema, info.policy, info.pagg)
            } else {
                (schema_in, policy_in, pagg_in)
            };
            let np = if !slice.is_null() && (*slice).nparticipants > 0 {
                (*slice).nparticipants
            } else {
                1
            };
            let mb = sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, np, 1);
            let in_sl = if n > 0 {
                core::slice::from_raw_parts(in_segs, n as usize)
            } else {
                &[]
            };
            let in_b: u64 = in_sl.iter().map(|e| e.bytes).sum();
            let has_from = !slice.is_null() && !(*slice).from.is_null();
            let mi_bytes = if has_from {
                in_b
            } else {
                let mut mc = crate::maint::merge::hooks::ReadInputs {
                    arg0: (index).cast(),
                    arg1: (in_segs.cast_mut()).cast(),
                    number0: i64::from(n),
                    ..Default::default()
                };
                mc.execute()?;
                mc.value0
            };
            let wcx = create_context(cx, c"sift_col merge window", false)?;
            let win = sift_rs_mw_begin(wcx, schema, n, mb / 5);
            let _drop_slot = host_out(ptr::null_mut(), |output, err| {
                sift_cpg_mcxt_register_drop(wcx, win, sift_rs_mw_free, output, err)
            })?;
            let nscope = sift_cschema_nscope(schema);
            let scope = !in_sl.is_empty() && (in_sl[0].flags & SIFT_SEG_SCOPE) != 0;
            let build = has_from && info.key_cut;
            let part = if !slice.is_null() && (*slice).nslices > 0 {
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
                nconn: sift_cschema_nconn(schema),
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
                roots: info.is_index && sift_rs_maint_segs_roots(in_segs, n),
                budget: merge_writer_budget(np),
                held: 0,
                fill: ptr::null_mut(),
                wt: ptr::null_mut(),
                w: ptr::null_mut(),
                neu: Vec::new(),
                lo: Vec::new(),
                first_lo: core::mem::MaybeUninit::zeroed().assume_init(),
                xstamp: if info.is_index {
                    xstamp_inputs(in_sl)
                } else {
                    SiftXStampC::default()
                },
                cut: [0; SIFT_COL_CUT_MAX],
                carry: [[SiftConnStampC::default(); SIFT_SCOPE_JOURNALS]; SIFT_SCOPE_MAX],
            };
            let start = sift_cpg_now_ts();
            let kc = scope || (info.is_index && info.key_cut);
            let mut rw: SiftCPaggSpecC = core::mem::MaybeUninit::zeroed().assume_init();
            if info.is_index {
                if has_from {
                    rw = *pagg_ptr;
                } else {
                    sift_rs_col_pagg_rewrite(index, in_segs, n, &mut rw)?;
                }
                pagg_ptr = &raw const rw;
            }
            let dir_rel = if has_from {
                (*slice).from
            } else {
                index.cast()
            };
            let dir_snap = host_out(ptr::null_mut(), |output, err| {
                sift_rs_col_dir_read(dir_rel.cast(), 0, scope, ptr::null(), output, err)
            })?;
            let mut dc = crate::maint::merge::hooks::ReadSegments {
                arg0: (dir_snap),
                ..Default::default()
            };
            dc.execute()?;
            let (d_segs, d_n) = (dc.arg1.cast::<SiftSegEntry>(), dc.number0 as c_int);
            let mut largest = 0u64;
            let mut nimm: c_int = 0;
            for &e in sift_pg_base::guard::opt_slice(d_segs, d_n.max(0) as usize) {
                if e.kind == SIFT_SEG_IMMUTABLE {
                    o.index_rows += e.ndocs;
                    largest = largest.max(e.ndocs);
                    if (e.flags & SIFT_SEG_SCOPE) == 0 {
                        nimm += 1;
                    }
                }
            }
            let ovr = sift_rs_maint_overlay_rows(d_segs, d_n, in_segs, n);
            sift_cpg_dir_free(dir_snap);

            let mut seg = vec![ptr::null_mut::<SiftColSegmentC>(); n.max(1) as usize];
            let (mut exact, mut lb, mut lu, mut lr) = (true, 0u64, 0u64, 0u64);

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
            )?;
            let mut mtc = crate::maint::merge::hooks::AllocateTrackers {
                arg0: (cx).cast(),
                arg1: (icx).cast(),
                ..Default::default()
            };
            mtc.arg2 = sift_rs_mw_context(win).cast();
            mtc.value0 = mb as u64;
            mtc.execute()?;
            let (mt_i, mt_w) = (mtc.arg3, mtc.arg4);
            if !part.is_null() {
                let pr = &*part;
                if !pr.win.is_null() && pr.bytes > 0 && pr.bytes < lb {
                    let sh = (pr.bytes as f64) / (lb as f64);
                    lu = ((lu as f64) * sh) as u64;
                    lr = (((lr as f64) * sh) as u64).max(1);
                    lb = pr.bytes;
                }
            }
            #[cfg(feature = "testing")]
            {
                let skb_t = crate::build::sift_test_col_segment_kb.load(Ordering::Relaxed);
                if skb_t > 0 && !maint_after_build.load(Ordering::Relaxed) && slice.is_null() {
                    o.budget = (skb_t as usize) * 1024;
                }
            }
            if !part.is_null() && !(*part).win.is_null() && part_bytes == 0 {
                o.parts = window_parts;
            } else if build && lr > 0 {
                let pcx = create_context(cx, c"sift_col merge row probe", false)?;
                let b = sift_cbatch_create(pcx, (*seg[0]).schema);
                let mut ii = 0usize;
                while ii + 1 < (n as usize) && (*seg[ii]).nsb == 0 {
                    ii += 1;
                }
                if (*seg[ii]).nsb > 0 {
                    sift_rs_cseg_decode_unit(
                        seg[ii],
                        0,
                        b,
                        ptr::null(),
                        ptr::null(),
                        ptr::null_mut(),
                    )?;
                }
                let rb =
                    (sift_cpg_mcxt_mem_alloc_rec(pcx, true) as f64) / ((*b).nrows.max(1) as f64);
                host_mcxt_delete(pcx)?;
                let b1 = sift_rs_colb_budget(1) as f64;
                let p1 = (((lr as f64) * rb / b1).ceil().max(1.0) as usize).min(DIR_ENTRY_LIMIT);
                let p2 = (((lr + SIFT_CPOINT_BUILD_ROWS - 1) / SIFT_CPOINT_BUILD_ROWS) as usize)
                    .min(DIR_ENTRY_LIMIT);
                o.parts = p1.max(p2) as c_int;
            } else {
                o.parts = sift_rs_maint_merge_parts(lb, lr, part_bytes, kc);
            }
            o.live_rows = if !part.is_null() && (*part).win.is_null() {
                lr / ((*part).nslices as u64)
            } else {
                lr
            };
            if info.is_index {
                rw.lean = lr.saturating_mul(2) < largest;
                sift_rs_maint_set_unordered(&mut rw, schema, lr + ovr, o.index_rows);
            }
            o.units_left = lu;
            if !exact {
                o.format = o.format.min(SIFT_COL_FORMAT_TAGS);
            }
            o.pagg = pagg_ptr;
            let div = if !part.is_null() {
                ((*part).nslices) as u64
            } else {
                o.parts as u64
            };
            o.expect = mi_bytes / div.max(1);
            let unit = if scope { 0 } else { maint_floor_rows_rs(&info) };
            let hsbs = if unit > 0 { info.heap_sbs } else { 0 };
            let mut by_tid = o.parts == 1 && sift_rs_maint_unit_floor_applies(unit, lr, hsbs);
            for i in 0..(n.max(0) as usize) {
                if !by_tid {
                    break;
                }
                let live_r = cseg_live_rows(seg[i])?;
                let sbs = if (in_sl[i].flags & SIFT_SEG_KEYED) != 0 {
                    hsbs
                } else {
                    u64::from((*seg[i]).nsb)
                };
                by_tid = sift_rs_maint_rows_sparse(live_r, sbs, unit);
            }
            let mut cut: [c_int; SIFT_COL_CUT_MAX] = [0; SIFT_COL_CUT_MAX];
            let mut ncut: c_int = 0;
            let mut stream = vec![false; n.max(1) as usize];
            let mut by_key = false;
            if lr > 0 {
                if scope {
                    let mut cc = crate::maint::merge::hooks::CloseScope {
                        arg0: (info.r.cast_mut()),
                        arg1: (cut.as_mut_ptr()).cast(),
                        number0: i64::from(o.scope),
                        ..Default::default()
                    };
                    cc.execute()?;
                    ncut = cc.number1 as c_int;
                } else if kc {
                    ncut = info.ncut;
                    cut = info.cut;
                }

                sift_rs_colk_streams(
                    stream.as_mut_ptr(),
                    seg.as_ptr(),
                    n,
                    cut.as_ptr(),
                    ncut,
                    cx,
                    &mut by_key,
                )?;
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
                    let mkb = (sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024) as u64;
                    let (sl_i, sl_n, ubase, win_p) = if part.is_null() {
                        (0, 1, 0u32, ptr::null())
                    } else {
                        let pr = &*part;
                        let ub = if !pr.win.is_null() {
                            (*pr.win)._tail as u32
                        } else if kc {
                            (lr * (pr.i as u64) / (pr.nslices as u64) / u64::from(aim_u)) as u32
                        } else {
                            0
                        };
                        (pr.i, pr.nslices, ub, pr.win)
                    };
                    let _ = colk_merge_rs(
                        o.w,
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
                    )?;
                }
                for i in 0..(n.max(0) as usize) {
                    cur[i] = (*seg[i]).nsb;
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
                cseg_close_impl(sg)?;
            }
            if !o.w.is_null() {
                out_finish(&mut o)?;
            }
            let nneu = o.neu.len() as c_int;
            if !slice.is_null() {
                let sl = &*slice;
                if !sl.made.is_null() {
                    let dst = host_out(ptr::null_mut(), |output, err| {
                        sift_cpg_palloc(
                            old,
                            o.neu.len().max(1) * size_of::<SiftSegEntry>(),
                            false,
                            output,
                            err,
                        )
                    })?;
                    if !o.neu.is_empty() {
                        ptr::copy_nonoverlapping(
                            o.neu.as_ptr(),
                            dst.cast::<SiftSegEntry>(),
                            o.neu.len(),
                        );
                    }
                    *sl.made = dst.cast();
                } else if o.neu.is_empty() {
                    *sl.out = SiftSegEntry::default();
                } else {
                    if sl.nmax > 0 && nneu > sl.nmax {
                        host_result!(sift_cpg_ereport_msg(PG_ERROR,
                            c"a slice of the merge of a sift_col build writes more segments than it has room for".as_ptr(),
                            ptr::null(),
                            c"Raise maintenance_work_mem: a segment is cut when its writer holds its share of the memory.".as_ptr()))
                    ?;
                        return Ok(0);
                    }
                    ptr::copy_nonoverlapping(o.neu.as_ptr(), sl.out, o.neu.len());
                }
                if !sl.nout.is_null() {
                    *sl.nout = nneu;
                }
                #[cfg(feature = "testing")]
                {
                    let mut tc = crate::maint::merge::hooks::MergeGate {
                        number0: 2,
                        ..Default::default()
                    };
                    tc.flag0 = !part.is_null() && (*part).i == 0;
                    tc.execute()?;
                }
                return Ok(nneu);
            }
            #[cfg(feature = "testing")]
            {
                let mut tc = crate::maint::merge::hooks::MergeGate {
                    number0: 3,
                    ..Default::default()
                };
                tc.execute()?;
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
            let mut ac = crate::maint::merge::hooks::CheckMemory {
                arg0: (mt_w),
                arg1: (ptr::null_mut::<c_void>()),
                ..Default::default()
            };
            ac.execute()?;
            Ok(nneu)
        })();
        sift_cpg_mcxt_switch(old);
        let dr = host_mcxt_delete(cx);
        work.and_then(|v| dr.map(|()| v))
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_maint_merge_segments(
    index: *mut HostRel,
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
    let _f = || {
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
        // SAFETY: caller guarantees `out_n` is writable when non-null.
        unsafe { sift_pg_base::guard::write_opt(out_n, r) };
        Ok(())
    };
    unsafe { run_ffi(eb, _f) }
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
    let _f = || {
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
            idx.cast(),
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
    };
    unsafe { run_ffi(eb, _f) }
}

pub(crate) fn merge_segments_simple(
    index: *mut HostRel,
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
