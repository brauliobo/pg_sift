use crate::abi::bm::{
    SIFT_CPOINT_BUILD_ROWS, SIFT_SCOPE_JOURNALS, SIFT_SEG_IMMUTABLE, SiftConnStampC,
};
pub(crate) use crate::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_SEG_SCOPE, SIFT_WRITE_SHARED};
use crate::bm25::SiftSegEntry;
use crate::build::run::sift_rs_colb_budget;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_ereport_msg, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_mcxt_mem_alloc_rec, sift_cpg_mcxt_register_drop, sift_cpg_mcxt_switch,
    sift_cpg_mem_budget, sift_cpg_now_ts, sift_cpg_palloc,
};
use crate::common::host_out;
pub(crate) use crate::consts::{PG_ERROR, SIFT_SLICE_SLACK_PCT};
pub(crate) use crate::consts::{SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX, SIFT_SEG_ROOTS};
use crate::consts::{
    SIFT_COL_FORMAT_PRESENCE, SIFT_COL_FORMAT_TAGS, SIFT_SEG_KEYED, SIFT_SEG_XPENDING,
    SIFT_SEG_XSTAMP,
};
use crate::core::batch::sift_cbatch_create;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::core::xstamp::{SiftXStampC, sift_xstamp_union};
pub(crate) use crate::dml::core_orch::SIFT_SB_PAGES;
use crate::guard::run_ffi;
use crate::keycols::report::sift_rs_col_pagg_rewrite;
use crate::leaf::helpers::create_context;
#[cfg(feature = "testing")]
use crate::maint::maint_after_build;
use crate::maint::merge::driver::{MergeSwitchImplArgs, merge_switch_impl};
use crate::maint::merge::orch::{
    SiftRsMaintMergeOpenInputsArgs, sift_rs_maint_merge_open_inputs, sift_rs_maint_set_unordered,
};
use crate::maint::merge::out::{
    MergeOutRs, TidInRs, TidMergeRs, out_begin, out_finish, out_next_rs,
};
use crate::maint::orch::{sift_rs_mw_begin, sift_rs_mw_context, sift_rs_mw_free};
use crate::maint::{
    SIFT_COL_UNIT_FLOOR, sift_rs_maint_merge_parts, sift_rs_maint_overlay_rows,
    sift_rs_maint_rows_sparse, sift_rs_maint_segs_roots, sift_rs_maint_unit_floor_applies,
};
use crate::order::SiftColWindowC;
use crate::order::merge::{ColkMergeRsArgs, colk_merge_rs};
use crate::order::streams::sift_rs_colk_streams;
use crate::pagg::types::SiftCPaggSpecC;
use crate::pg::mcxt::host_mcxt_delete;
use crate::root::am::sift_col_format_minor;
use crate::scope::fill::sift_scope_stamp_older;
use crate::seg::SiftColSegmentC;
use crate::seg::core::cseg_close_impl;
use crate::seg::core_exports::cseg_live_rows;
use crate::seg::core_exports::sift_rs_col_dir_read;
use crate::seg::maint_exports::sift_rs_cseg_decode_unit;
use crate::table::col::api::{SiftColSchema, sift_cschema_nconn, sift_cschema_nscope};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f1_col::merge_plan::merge_by_superblock;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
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
pub(crate) use crate::maint::merge::hooks::{sift_cpg_mrg_rel_info, sift_cpg_mrg_same_leaves_cb};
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
    let floor = SIFT_COL_UNIT_FLOOR.load(Ordering::Relaxed);
    if floor == 0
        || !info.is_index
        || info.key_cut
        || sift_col_format_minor.load(Ordering::Relaxed) < SIFT_COL_FORMAT_PRESENCE
    {
        return 0;
    }
    let (fl, aim) = (floor as u32, info.aim_rows);
    (if aim > 0 { aim.min(fl) } else { fl }).max(64)
}
pub(crate) fn merge_writer_budget(np: c_int) -> usize {
    unsafe { sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, np, 1) * 2 / 5 }
}
pub(crate) struct MergeSegmentsRsArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) schema_in: *const SiftColSchema,
    pub(crate) policy_in: *const c_void,
    pub(crate) pagg_in: *const SiftCPaggSpecC,
    pub(crate) in_segs: *const SiftSegEntry,
    pub(crate) n: c_int,
    pub(crate) format_in: c_int,
    pub(crate) freeze: *const c_void,
    pub(crate) freeze_arg: *mut c_void,
    pub(crate) part_bytes: u64,
    pub(crate) window_parts: c_int,
    pub(crate) slice: *const MergeSliceC,
}
pub(crate) fn merge_segments_rs(
    MergeSegmentsRsArgs {
        index,
        schema_in,
        policy_in,
        pagg_in,
        in_segs,
        n,
        format_in,
        freeze,
        freeze_arg,
        part_bytes,
        window_parts,
        slice,
    }: MergeSegmentsRsArgs,
) -> Result<c_int, SiftError> {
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
                scope: if scope { in_sl[0].pad as i32 } else { -1 },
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
                roots: info.is_index && sift_rs_maint_segs_roots(opt_slice(in_segs, n as usize), n),
                budget: merge_writer_budget(np),
                held: 0,
                fill: ptr::null_mut(),
                wt: ptr::null_mut(),
                w: ptr::null_mut(),
                neu: Vec::new(),
                lo: Vec::new(),
                first_lo: FromZeros::new_zeroed(),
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
            let mut rw: SiftCPaggSpecC = FromZeros::new_zeroed();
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
            let (d_segs, d_n) = (dc.arg1.cast::<SiftSegEntry>(), dc.number0 as i32);
            let mut largest = 0u64;
            let mut nimm: c_int = 0;
            for &e in opt_slice(d_segs, d_n.max(0) as usize) {
                if e.kind == SIFT_SEG_IMMUTABLE {
                    o.index_rows += e.ndocs;
                    largest = largest.max(e.ndocs);
                    if (e.flags & SIFT_SEG_SCOPE) == 0 {
                        nimm += 1;
                    }
                }
            }
            let ovr = sift_rs_maint_overlay_rows(
                opt_slice(d_segs, d_n as usize),
                d_n,
                opt_slice(in_segs, n as usize),
                n,
            );
            sift_cpg_dir_free(dir_snap);
            let mut seg = vec![ptr::null_mut::<SiftColSegmentC>(); n.max(1) as usize];
            let (mut exact, mut lb, mut lu, mut lr) = (true, 0u64, 0u64, 0u64);
            sift_rs_maint_merge_open_inputs(SiftRsMaintMergeOpenInputsArgs {
                index,
                from: if slice.is_null() {
                    ptr::null_mut()
                } else {
                    (*slice).from
                },
                nfrom: if slice.is_null() { 0 } else { (*slice).nfrom },
                icx,
                cx,
                mb,
                schema,
                in_ents: in_segs,
                n,
                nscope,
                seg_out: seg.as_mut_ptr(),
                same_leaves_cb: sift_cpg_mrg_same_leaves_cb,
                stamp_older_cb: sift_scope_stamp_older,
                carry: o.carry.as_mut_ptr(),
                exact_out: &mut exact,
                lb_out: &mut lb,
                lu_out: &mut lu,
                lr_out: &mut lr,
            })?;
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
                let skb_t = crate::build::SIFT_TEST_COL_SEGMENT_KB.load(Ordering::Relaxed);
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
                o.parts = p1.max(p2) as i32;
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
                sift_rs_maint_set_unordered(&mut rw, &*schema, lr + ovr, o.index_rows);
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
                    ncut = cc.number1 as i32;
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
                    let _ = colk_merge_rs(ColkMergeRsArgs {
                        w: o.w,
                        ent: in_segs,
                        seg: seg.as_ptr(),
                        n,
                        freeze,
                        freeze_arg,
                        schema,
                        leaf: cut.as_ptr(),
                        nleaf: ncut,
                        unit_rows: urows,
                        memory_kb: mkb,
                        cx: o.cx,
                        cutfn: Some(out_next_rs),
                        cutarg: (&raw mut o).cast(),
                        slice: sl_i,
                        nslices: sl_n,
                        unit_base: ubase,
                        stream: stream.as_ptr(),
                        win: win_p,
                        sorted: ptr::null_mut(),
                        inputs: mt_i.cast(),
                    })?;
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
            let nneu = o.neu.len() as i32;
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
            merge_switch_impl(MergeSwitchImplArgs {
                index,
                in_segs,
                n,
                out_segs: o.neu.as_ptr(),
                nout: nneu,
                start,
                pf: 0,
                pn,
                lo0: ptr::null(),
                known,
            })?;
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
pub(crate) struct SiftRsMaintMergeSegmentsArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) policy: *const c_void,
    pub(crate) pagg: *const SiftCPaggSpecC,
    pub(crate) in_segs: *const SiftSegEntry,
    pub(crate) n: c_int,
    pub(crate) format: c_int,
    pub(crate) freeze: *const c_void,
    pub(crate) freeze_arg: *mut c_void,
    pub(crate) part_bytes: u64,
    pub(crate) window_parts: c_int,
    pub(crate) slice: *const MergeSliceC,
    pub(crate) out_n: *mut c_int,
    pub(crate) eb: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_maint_merge_segments(
    SiftRsMaintMergeSegmentsArgs {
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
        out_n,
        eb,
    }: SiftRsMaintMergeSegmentsArgs,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let r = merge_segments_rs(MergeSegmentsRsArgs {
                index,
                schema_in: schema,
                policy_in: policy,
                pagg_in: pagg,
                in_segs,
                n,
                format_in: format,
                freeze,
                freeze_arg,
                part_bytes,
                window_parts,
                slice,
            })?;
            sift_pg_base::guard::write_opt(out_n, r);
            Ok(())
        };
        run_ffi(eb, _f)
    }
}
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
    unsafe {
        let _f = || {
            *nout = 0;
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
            let _ = merge_segments_rs(MergeSegmentsRsArgs {
                index: idx.cast(),
                schema_in: ptr::null(),
                policy_in: ptr::null(),
                pagg_in: ptr::null(),
                in_segs,
                n,
                format_in: fmt,
                freeze: ptr::null(),
                freeze_arg: ptr::null_mut(),
                part_bytes: 0,
                window_parts: parts,
                slice: &sl,
            })?;
            Ok(())
        };
        run_ffi(eb, _f)
    }
}
pub(crate) fn merge_segments_simple(
    index: *mut HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    part_bytes: u64,
) -> Result<c_int, SiftError> {
    let fmt = sift_col_format_minor.load(Ordering::Relaxed);
    merge_segments_rs(MergeSegmentsRsArgs {
        index,
        schema_in: ptr::null(),
        policy_in: ptr::null(),
        pagg_in: ptr::null(),
        in_segs,
        n,
        format_in: fmt,
        freeze: ptr::null(),
        freeze_arg: ptr::null_mut(),
        part_bytes,
        window_parts: 1,
        slice: ptr::null(),
    })
}
