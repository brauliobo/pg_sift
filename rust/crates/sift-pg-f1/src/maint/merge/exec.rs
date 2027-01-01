use crate::abi::bm::{SIFT_CPOINT_BUILD_ROWS, SIFT_SCOPE_JOURNALS, SIFT_SEG_IMMUTABLE, SiftConnStampC};
pub(crate) use crate::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_SEG_SCOPE, SIFT_WRITE_SHARED};
use crate::bm25::SiftSegEntry;
use crate::build::run::sift_rs_colb_budget;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_ereport_msg, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_mem_alloc_rec,
    sift_cpg_mcxt_register_drop, sift_cpg_mem_budget, sift_cpg_now_ts, sift_cpg_palloc,
};
use crate::common::host_out;
pub(crate) use crate::consts::{PG_ERROR, SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX, SIFT_SEG_ROOTS, SIFT_SLICE_SLACK_PCT};
use crate::consts::{
    SIFT_COL_FORMAT_PRESENCE, SIFT_COL_FORMAT_TAGS, SIFT_SEG_KEYED, SIFT_SEG_XPENDING, SIFT_SEG_XSTAMP,
};
use crate::core::batch::sift_cbatch_create;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::core::xstamp::{SiftXStampC, sift_xstamp_union};
pub(crate) use crate::dml::leaf::SIFT_SB_PAGES;
use crate::guard::run_ffi;
use crate::keycols::report::sift_rs_col_pagg_rewrite;
use crate::leaf::helpers::create_context;
#[cfg(feature = "testing")]
use crate::maint::maint_after_build;
use crate::maint::merge::driver::merge_switch_impl;
use crate::maint::merge::orch::{MergeOpenInputsSpec, maint_merge_open_inputs, sift_rs_maint_set_unordered};
use crate::maint::merge::out::{MergeOutRs, TidInRs, TidMergeRs, out_next_rs};
use crate::maint::orch::{sift_rs_mw_begin, sift_rs_mw_context, sift_rs_mw_free};
use crate::maint::{
    SIFT_COL_UNIT_FLOOR, sift_rs_maint_merge_parts, sift_rs_maint_overlay_rows, sift_rs_maint_rows_sparse,
    sift_rs_maint_segs_roots, sift_rs_maint_unit_floor_applies,
};
use crate::order::SiftColWindowC;
use crate::order::merge::colk_merge_rs;
use crate::order::streams::sift_rs_colk_streams;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::scope::fill::sift_scope_stamp_older;
use crate::seg::SiftColSegmentC;
use crate::seg::core::cseg_close_impl;
use crate::seg::core_exports::{live_rows, sift_rs_col_dir_read};
use crate::seg::maint::decode_unit;
use crate::seg::segment::Segment;
use crate::table::col::api::{SiftColSchema, sift_cschema_nconn, sift_cschema_nscope};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f1_col::merge_plan::merge_by_superblock;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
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
    pub from: *mut HostRel,
    pub nfrom: c_int,
    pub nparticipants: c_int,
    pub nmax: c_int,
}
#[derive(Copy, Clone, Debug)]
pub struct MergeRelInfoC<'a> {
    pub is_index: bool,
    pub key_cut: bool,
    pub r: *const c_void,
    pub schema: Option<&'a SiftColSchema>,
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
impl Default for MergeRelInfoC<'_> {
    fn default() -> Self {
        Self {
            is_index: false,
            key_cut: false,
            r: ptr::null(),
            schema: None,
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
        SiftXStampC { next: e.reserved, base: 0, open: 0 }
    } else if (e.flags & SIFT_SEG_XPENDING) != 0 {
        SiftXStampC { next: e.reserved, base: e.pad, open: e.sum_dl }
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
fn maint_floor_rows_rs(info: &MergeRelInfoC<'_>) -> u32 {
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
/// RAII guard for a `sift_rs_col_dir_read` snapshot.
struct MergeDirSnap(*mut c_void);
impl Drop for MergeDirSnap {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { sift_cpg_dir_free(self.0.cast()) };
        }
    }
}
struct MergeExecOpts<'a> {
    schema_in: Option<&'a SiftColSchema>,
    policy_in: *const c_void,
    pagg_in: Option<&'a SiftCPaggSpecC>,
    format_in: c_int,
    freeze: *const c_void,
    freeze_arg: *mut c_void,
    part_bytes: u64,
    window_parts: c_int,
    slice: Option<&'a MergeSliceC>,
}
fn merge_segments_ref(index: &HostRel, in_sl: &[SiftSegEntry], opts: MergeExecOpts<'_>) -> Result<c_int, SiftError> {
    unsafe {
        let index_p = index.as_ptr();
        let n = in_sl.len() as c_int;
        let caller = sift_cpg_mcxt_current();
        let (mut cx_raw, mut icx_raw) = (ptr::null_mut(), ptr::null_mut());
        host_result!(sift_cpg_mcxt_create(caller, c"sift_col merge".as_ptr(), false, &mut cx_raw))?;
        let cx_guard = PgMemCtx::from_owned(cx_raw);
        host_result!(sift_cpg_mcxt_create(cx_raw, c"sift_col merge inputs".as_ptr(), false, &mut icx_raw))?;
        let cx_ref = cx_raw.as_ref().ok_or_else(|| SiftError::invalid("null merge context"))?;
        let icx_ref = icx_raw.as_ref().ok_or_else(|| SiftError::invalid("null merge inputs context"))?;
        let old = sift_cpg_mcxt_current();
        let work = (|| -> Result<c_int, SiftError> {
            let _mcxt = PgMcxtGuard::switch(cx_raw);
            let info = sift_cpg_mrg_rel_info(index, sift_pg_base::pg::context(cx_raw))?;
            let (schema, policy, pagg_init) = if info.is_index && opts.schema_in.is_none() {
                let schema = info.schema.ok_or_else(|| SiftError::invalid("missing index merge schema"))?;
                (schema, info.policy, info.pagg.as_ref())
            } else {
                let schema = opts.schema_in.or(info.schema).ok_or_else(|| SiftError::invalid("no merge schema"))?;
                (schema, opts.policy_in, opts.pagg_in)
            };
            let slice_r = opts.slice;
            let np = slice_r.map_or(1, |s| if s.nparticipants > 0 { s.nparticipants } else { 1 });
            let mb = sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, np, 1);
            let in_b: u64 = in_sl.iter().map(|e| e.bytes).sum();
            let has_from = slice_r.is_some_and(|s| !s.from.is_null());
            let mi_bytes = if has_from {
                in_b
            } else {
                crate::leaf::pg::run(|eb| {
                    crate::leaf::pg::raw::maint_inputs_read(index_p.cast(), in_sl.as_ptr().cast(), i64::from(n), eb)
                })?
                .0
            };
            let wcx = create_context(cx_raw, c"sift_col merge window", false)?;
            let win = sift_rs_mw_begin(sift_pg_base::pg::context(wcx), schema, n, mb / 5);
            let _drop_slot = host_out(ptr::null_mut(), |output, err| {
                sift_cpg_mcxt_register_drop(wcx, win, sift_rs_mw_free, output, err)
            })?;
            let nscope = sift_cschema_nscope(Some(schema));
            let scope = !in_sl.is_empty() && (in_sl[0].flags & SIFT_SEG_SCOPE) != 0;
            let build = has_from && info.key_cut;
            let part = slice_r.filter(|s| s.nslices > 0);
            let mut rw: SiftCPaggSpecC = FromZeros::new_zeroed();
            let mut o = MergeOutRs {
                index,
                schema,
                policy,
                pagg: pagg_init,
                format: opts.format_in,
                parts: 1,
                scope: if scope { in_sl[0].pad as i32 } else { -1 },
                ncut: 0,
                nconn: sift_cschema_nconn(Some(schema)),
                aim_rows: info.aim_rows,
                cx: cx_ref,
                pcx: None,
                pcx_raw: ptr::null_mut(),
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
                roots: info.is_index && sift_rs_maint_segs_roots(in_sl, n),
                budget: merge_writer_budget(np),
                held: 0,
                fill: None,
                wt: None,
                w: None,
                neu: Vec::new(),
                lo: Vec::new(),
                first_lo: FromZeros::new_zeroed(),
                xstamp: if info.is_index { xstamp_inputs(in_sl) } else { SiftXStampC::default() },
                cut: [0; SIFT_COL_CUT_MAX],
                carry: [[SiftConnStampC::default(); SIFT_SCOPE_JOURNALS]; SIFT_SCOPE_MAX],
            };
            let start = sift_cpg_now_ts();
            let kc = scope || (info.is_index && info.key_cut);
            if info.is_index {
                if has_from {
                    if let Some(p) = pagg_init {
                        rw = *p;
                    }
                } else {
                    sift_rs_col_pagg_rewrite(&*index_p, in_sl, &mut rw)?;
                }
            }
            let dir_rel = if has_from { slice_r.map_or(index_p, |s| s.from) } else { index_p };
            let dir_snap = MergeDirSnap(host_out(ptr::null_mut(), |output, err| {
                sift_rs_col_dir_read(
                    sift_pg_base::pg::held(dir_rel.cast::<sift_abi::HostRel>()),
                    0,
                    scope,
                    ptr::null(),
                    output,
                    err,
                )
            })?);
            let mut d_n = 0;
            let d_segs = crate::leaf::segment_callbacks::sift_r3_dir_segs(dir_snap.0.cast(), &mut d_n);
            let d_sl = opt_slice(d_segs, d_n.max(0) as usize);
            let (mut largest, mut nimm) = (0u64, 0 as c_int);
            for &e in d_sl {
                if e.kind == SIFT_SEG_IMMUTABLE {
                    o.index_rows += e.ndocs;
                    largest = largest.max(e.ndocs);
                    nimm += i32::from((e.flags & SIFT_SEG_SCOPE) == 0);
                }
            }
            let ovr = sift_rs_maint_overlay_rows(d_sl, d_n, in_sl, n);
            drop(dir_snap);
            let mut seg = vec![ptr::null_mut::<SiftColSegmentC>(); in_sl.len()];
            let nsc = (nscope.max(0) as usize).min(SIFT_SCOPE_MAX);
            let (exact, mut lb, mut lu, mut lr) = maint_merge_open_inputs(
                &MergeOpenInputsSpec {
                    index,
                    from: slice_r.and_then(|s| s.from.as_ref()),
                    nfrom: slice_r.map_or(0, |s| s.nfrom),
                    icx: icx_ref,
                    cx: cx_ref,
                    mb,
                    schema,
                    in_ents: in_sl,
                },
                &mut seg,
                sift_cpg_mrg_same_leaves_cb,
                sift_scope_stamp_older,
                &mut o.carry[..nsc],
            )?;
            let (mt_i, mt_w) = crate::maint::merge::hooks::allocate_trackers(
                sift_pg_base::pg::context(cx_raw),
                sift_pg_base::pg::context(icx_raw),
                sift_pg_base::pg::context(sift_rs_mw_context(win.cast()).cast()),
                mb,
            )?;
            if let Some(pr) = part
                && !pr.win.is_null()
                && pr.bytes > 0
                && pr.bytes < lb
            {
                let sh = (pr.bytes as f64) / (lb as f64);
                lu = ((lu as f64) * sh) as u64;
                lr = (((lr as f64) * sh) as u64).max(1);
                lb = pr.bytes;
            }
            #[cfg(feature = "testing")]
            {
                let skb_t = crate::build::SIFT_TEST_COL_SEGMENT_KB.load(Ordering::Relaxed);
                if skb_t > 0 && !maint_after_build.load(Ordering::Relaxed) && slice_r.is_none() {
                    o.budget = (skb_t as usize) * 1024;
                }
            }
            if part.is_some_and(|pr| !pr.win.is_null()) && opts.part_bytes == 0 {
                o.parts = opts.window_parts;
            } else if build && lr > 0 {
                let pcx = create_context(cx_raw, c"sift_col merge row probe", false)?;
                let pcx_g = PgMemCtx::from_owned(pcx);
                let b = sift_cbatch_create(pcx, (&*seg[0]).schema);
                let ii = (0..in_sl.len().saturating_sub(1))
                    .find(|&k| (&*seg[k]).nsb != 0)
                    .unwrap_or(in_sl.len().saturating_sub(1));
                if (&*seg[ii]).nsb > 0 {
                    decode_unit(Segment::from_raw(seg[ii]), 0, b, None, (ptr::null(), ptr::null_mut()))?;
                }
                let rb = (sift_cpg_mcxt_mem_alloc_rec(pcx, true) as f64) / ((&*b).nrows.max(1) as f64);
                drop(pcx_g);
                let b1 = sift_rs_colb_budget(1) as f64;
                let p1 = (((lr as f64) * rb / b1).ceil().max(1.0) as usize).min(DIR_ENTRY_LIMIT);
                let p2 = (((lr + SIFT_CPOINT_BUILD_ROWS - 1) / SIFT_CPOINT_BUILD_ROWS) as usize).min(DIR_ENTRY_LIMIT);
                o.parts = p1.max(p2) as i32;
            } else {
                o.parts = sift_rs_maint_merge_parts(lb, lr, opts.part_bytes, kc);
            }
            o.live_rows = match part {
                Some(pr) if pr.win.is_null() => lr / (pr.nslices as u64),
                _ => lr,
            };
            if info.is_index {
                rw.lean = lr.saturating_mul(2) < largest;
                sift_rs_maint_set_unordered(&mut rw, schema, lr + ovr, o.index_rows);
                o.pagg = Some(&rw);
            }
            o.units_left = lu;
            if !exact {
                o.format = o.format.min(SIFT_COL_FORMAT_TAGS);
            }
            let div = part.map_or(o.parts as u64, |pr| pr.nslices as u64);
            o.expect = mi_bytes / div.max(1);
            let unit = if scope { 0 } else { maint_floor_rows_rs(&info) };
            let hsbs = if unit > 0 { info.heap_sbs } else { 0 };
            let mut by_tid = o.parts == 1 && sift_rs_maint_unit_floor_applies(unit, lr, hsbs);
            for (i, &sg) in seg.iter().enumerate() {
                if !by_tid {
                    break;
                }
                let live_r = live_rows(Segment::from_raw(sg))?;
                let sbs = if (in_sl[i].flags & SIFT_SEG_KEYED) != 0 { hsbs } else { u64::from((&*sg).nsb) };
                by_tid = sift_rs_maint_rows_sparse(live_r, sbs, unit);
            }
            let mut cut: [c_int; SIFT_COL_CUT_MAX] = [0; SIFT_COL_CUT_MAX];
            let mut ncut: c_int = 0;
            let mut stream = vec![false; in_sl.len().max(1)];
            let mut by_key = false;
            if lr > 0 {
                if scope {
                    ncut = crate::scope::fill::sift_scope_cut(info.r.cast_mut(), o.scope, cut.as_mut_ptr());
                } else if kc {
                    ncut = info.ncut;
                    cut = info.cut;
                }
                sift_rs_colk_streams(stream.as_mut_ptr(), seg.as_ptr(), n, cut.as_ptr(), ncut, &*cx_raw, &mut by_key)?;
            }
            let mut cur = vec![0u32; in_sl.len().max(1)];
            let mut tin: Vec<TidInRs> = (0..in_sl.len()).map(|_| TidInRs::default()).collect();
            if kc || by_tid || by_key {
                if lr > 0 {
                    o.cut = cut;
                    o.ncut = ncut;
                    o.keyed = true;
                    if part.is_none() {
                        o.begin()?;
                    }
                    let aim_u = sift_colk_unit_rows(info.aim_rows);
                    let urows = if by_tid && !kc { unit } else { aim_u };
                    let mkb = (sift_cpg_mem_budget(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024) as u64;
                    let (sl_i, sl_n, ubase, win_p) = match part {
                        None => (0, 1, 0u32, ptr::null()),
                        Some(pr) => {
                            let ub = if !pr.win.is_null() {
                                (&*pr.win)._tail as u32
                            } else if kc {
                                (lr * (pr.i as u64) / (pr.nslices as u64) / u64::from(aim_u)) as u32
                            } else {
                                0
                            };
                            (pr.i, pr.nslices, ub, pr.win)
                        }
                    };
                    let _ = colk_merge_rs(
                        o.writer_ptr(),
                        in_sl.as_ptr(),
                        seg.as_ptr(),
                        n,
                        opts.freeze,
                        opts.freeze_arg,
                        schema,
                        cut.as_ptr(),
                        ncut,
                        urows,
                        mkb,
                        &*cx_raw,
                        Some(out_next_rs),
                        (&raw mut o).cast(),
                        sl_i,
                        sl_n,
                        ubase,
                        stream.as_ptr(),
                        win_p,
                        None,
                        mt_i.cast(),
                    )?;
                }
                for (c_slot, &sg) in cur.iter_mut().zip(&seg) {
                    *c_slot = (&*sg).nsb;
                }
            } else {
                for (i, &sg) in seg.iter().enumerate() {
                    if (in_sl[i].flags & SIFT_SEG_KEYED) != 0 {
                        tin[i].seg = NonNull::new(sg);
                        tin[i].win = NonNull::new(win);
                    }
                }
            }
            let mut tids = TidMergeRs {
                win,
                tin,
                seg: &seg,
                cur,
                o: &mut o,
                freeze: opts.freeze,
                freeze_arg: opts.freeze_arg,
                inputs_mt: mt_i,
                window_mt: mt_w,
            };
            merge_by_superblock(&mut tids, in_sl.len())?;
            for &sg in &seg {
                cseg_close_impl(sg)?;
            }
            if o.w.is_some() {
                o.finish()?;
            }
            let nneu = o.neu.len() as i32;
            if let Some(sl) = slice_r {
                if !sl.made.is_null() {
                    let dst = host_out(ptr::null_mut(), |output, err| {
                        sift_cpg_palloc(old, o.neu.len().max(1) * size_of::<SiftSegEntry>(), false, output, err)
                    })?;
                    if !o.neu.is_empty() {
                        sift_pg_base::guard::copy_opt(o.neu.as_ptr(), dst.cast::<SiftSegEntry>(), o.neu.len());
                    }
                    *sl.made = dst.cast();
                } else if o.neu.is_empty() {
                    *sl.out = SiftSegEntry::default();
                } else {
                    if sl.nmax > 0 && nneu > sl.nmax {
                        host_result!(sift_cpg_ereport_msg(
                            PG_ERROR,
                            c"a slice of the merge of a sift_col build writes more segments than it has room for"
                                .as_ptr(),
                            ptr::null(),
                            c"Raise maintenance_work_mem: a segment is cut when its writer holds its share of the memory."
                                .as_ptr()
                        ))?;
                        return Ok(0);
                    }
                    sift_pg_base::guard::copy_opt(o.neu.as_ptr(), sl.out, o.neu.len());
                }
                sift_pg_base::guard::write_opt(sl.nout, nneu);
                #[cfg(feature = "testing")]
                crate::leaf::pg::run(|eb| crate::leaf::pg::raw::refresh_gate(part.is_some_and(|pr| pr.i == 0), eb))?;
                return Ok(nneu);
            }
            #[cfg(feature = "testing")]
            crate::leaf::pg::run(|eb| crate::leaf::pg::raw::rollup_gate(eb))?;
            let pn = if opts.part_bytes > 0 && kc && !scope && info.is_index && n == nimm { nneu } else { 0 };
            let known = if o.lo_known { o.lo.as_ptr() } else { ptr::null() };
            merge_switch_impl(index, in_sl.as_ptr(), n, o.neu.as_ptr(), nneu, start, 0, pn, ptr::null(), known)?;
            crate::maint::merge::hooks::check_memory(mt_w, ptr::null_mut())?;
            Ok(nneu)
        })();
        drop(cx_guard);
        work
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_merge_segments(
    index: &HostRel,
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
    unsafe {
        run_ffi(eb, || {
            let r = merge_segments_ref(
                &*index.as_ptr(),
                opt_slice(in_segs, n.max(0) as usize),
                MergeExecOpts {
                    schema_in: schema.as_ref(),
                    policy_in: policy,
                    pagg_in: pagg.as_ref(),
                    format_in: format,
                    freeze,
                    freeze_arg,
                    part_bytes,
                    window_parts,
                    slice: slice.as_ref(),
                },
            )?;
            sift_pg_base::guard::write_opt(out_n, r);
            Ok(())
        })
    }
}
pub(crate) fn roll_write_segments(
    index: &HostRel,
    in_segs: &[SiftSegEntry],
    win: &crate::maint::pick_orch::SiftColWindowFullC,
    bytes: u64,
    parts: c_int,
    out: &mut [SiftSegEntry],
) -> Result<c_int, SiftError> {
    let mut nout: c_int = 0;
    let sl = MergeSliceC {
        i: 0,
        nslices: 1,
        nparticipants: 0,
        nmax: 0,
        out: out.as_mut_ptr(),
        made: ptr::null_mut(),
        nout: &mut nout,
        from: ptr::null_mut(),
        nfrom: 0,
        win: ptr::from_ref(win).cast(),
        bytes,
    };
    let _ = merge_segments_ref(
        index,
        in_segs,
        MergeExecOpts {
            schema_in: None,
            policy_in: ptr::null(),
            pagg_in: None,
            format_in: sift_col_format_minor.load(Ordering::Relaxed),
            freeze: ptr::null(),
            freeze_arg: ptr::null_mut(),
            part_bytes: 0,
            window_parts: parts,
            slice: Some(&sl),
        },
    )?;
    Ok(nout)
}
pub(crate) fn merge_segments_simple(
    index: &HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    part_bytes: u64,
) -> Result<c_int, SiftError> {
    unsafe {
        merge_segments_ref(
            index,
            opt_slice(in_segs, n.max(0) as usize),
            MergeExecOpts {
                schema_in: None,
                policy_in: ptr::null(),
                pagg_in: None,
                format_in: sift_col_format_minor.load(Ordering::Relaxed),
                freeze: ptr::null(),
                freeze_arg: ptr::null_mut(),
                part_bytes,
                window_parts: 1,
                slice: None,
            },
        )
    }
}
