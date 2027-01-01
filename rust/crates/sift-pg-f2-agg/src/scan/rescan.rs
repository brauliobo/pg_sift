use super::layout::{PartPin, ScanState};
use crate::common::{call_eb, closed, sift_f2e_pg_pdel_idx_has};
use crate::leaf::pg::{
    CF2Batch, CSiftLazyGranule, SIFT_COL_TID_IDX, sift_f2agg_mcxt_create, sift_f2as_pg_call_f2_sink,
    sift_f2as_pg_dv_mask64, sift_f2as_pg_err_raise, sift_f2as_pg_gran_read, sift_f2as_pg_lazy_gran_load,
    sift_f2as_pg_lazy_gran_open, sift_f2as_pg_part_tail_read_ver, sift_f2as_pg_pfree, sift_f2as_pg_pin_aux,
    sift_f2as_pg_pin_exc, sift_r3_pg_cache_delete_context,
};
use crate::scan::verdict::sift_f2_row_verdict;
use crate::source::pred::eval::sift_f2_undecided;
use crate::source::pred::{CColView, V_MAYBE, V_NO, V_YES};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
    SIFT_COL_CMP_NOTNULL,
};
use sift_abi::format::{SIFT_DV_MASK_WORDS, SIFT_GRANULE_ROWS, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_agg::scan::{RescanBound, rescan_rows_window};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::{PgMemCtx, error::pg_try, mem::alloc_typed_in};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::structs::{CSiftF2Rel, CSiftPartTailView, CSiftPartitionEntry};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColPred};
use sift_pg_table::col::api::SiftColSchema;
const RC_SLOTS: usize = 64;
const RC_MIN_RESCANS: u32 = 2;
use sift_pg_f2_storage::storage::abi::consts::{SIFT_KEY_PRED_GE, SIFT_KEY_PRED_GT};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct RcCol {
    wide: bool,
    nnull: c_int,
    nulls: *const bool,
    v: *const c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct RcGranule {
    cx: *mut HostMemCtx,
    g: u32,
    leaves: *mut c_void,
    tick: u64,
    n: c_int,
    tid_base: u64,
    tid_wide: bool,
    tid: *const c_void,
    col: *mut RcCol,
}
#[repr(C)]
#[derive(Debug)]
struct SiftRescanPart {
    cx: *mut HostMemCtx,
    manifest_version: u64,
    tail_blk: u32,
    tail_seq: u64,
    slot: [RcGranule; RC_SLOTS],
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftRescanScan {
    cx: *mut HostMemCtx,
    views: *mut CColView,
    none: *mut bool,
    tid: *mut u64,
    vals: *mut *mut i64,
    leaves: *mut sift_abi::PgBitmapset,
    nleaf: c_int,
    leaf: *mut c_int,
    key0: c_int,
    key_pos: c_int,
    desc: bool,
    nulls_first: bool,
    nonnull: bool,
    null_only: bool,
    first: RescanBound,
    last: RescanBound,
}
#[derive(Copy, Clone, Debug)]
struct RescanBeginView {
    eligible: bool,
    nkey: c_int,
    key0: c_int,
    sort_flag0: u32,
    scan_cx: *mut HostMemCtx,
    rescan: *mut SiftRescanScan,
    preds: *const SiftColPred,
    npreds: c_int,
    sink_leaves: *const c_int,
    nsink_leaves: c_int,
    nrowcmp: c_int,
}
#[derive(Copy, Clone, Debug)]
struct RowCmpVal {
    op: u8,
    isnull: bool,
    v0: i64,
}
use crate::leaf::pg_context::{
    sift_r3_pg_bms_add, sift_r3_pg_bms_copy, sift_r3_pg_bms_equal, sift_r3_pg_bms_free, sift_r3_pg_cache_adopt_in,
    sift_r3_pg_mcxt_bytes, sift_r3_pg_mcxt_parent,
};
use sift_pg_f2_storage::storage::root::plan::cost::sift_f2_integer_leaf;
unsafe fn rescan_part_drop(mut pin: PartPin) -> Result<(), SiftError> {
    unsafe {
        let rp = pin.as_ref().rescan.cast::<SiftRescanPart>();
        if let Some(rpr) = rp.as_ref() {
            call_eb(|eb| sift_r3_pg_cache_delete_context(rpr.cx, eb))?;
            sift_f2as_pg_pfree(rp.cast());
            pin.as_mut().rescan = ptr::null_mut();
        }
    }
    Ok(())
}
fn read_rescan_begin_view(state: &ScanState, f_raw: &CSiftF2Rel) -> RescanBeginView {
    let f = f_raw;
    let eligible = state.rescans.get() >= RC_MIN_RESCANS
        && !state.sink.get().is_null()
        && state.bridge.get().is_null()
        && state.router.get().is_null()
        && state.nskip_gens.get() == 0
        && state.n_ext_preds.get() == 0
        && state.part_sink.get().is_null()
        && !state.survey.get()
        && state.morsel.get().is_null()
        && state.pinned_plan.get().is_null();
    let sort_flag0 = u32::from(f.spec.sort_flags[0]);
    RescanBeginView {
        eligible,
        nkey: f.nkey() as c_int,
        key0: if f.nkey() > 0 { c_int::from(f.key_cols()[0]) } else { -1 },
        sort_flag0,
        scan_cx: state.cx.get(),
        rescan: state.rescan.get(),
        preds: state.preds.get(),
        npreds: state.npred.get(),
        sink_leaves: state.sink_leaves.get(),
        nsink_leaves: state.nsink_leaves.get(),
        nrowcmp: state.nrowcmp.get(),
    }
}
#[inline]
fn col_at(c: &RcCol, r: usize) -> i64 {
    unsafe {
        if c.wide {
            core::ptr::read_unaligned(c.v.cast::<i64>().add(r))
        } else {
            i64::from(core::ptr::read_unaligned(c.v.cast::<i32>().add(r)))
        }
    }
}
#[inline]
fn tid_at(gr: &RcGranule, r: usize) -> u64 {
    unsafe {
        if gr.tid_wide {
            core::ptr::read_unaligned(gr.tid.cast::<u64>().add(r))
        } else {
            gr.tid_base.wrapping_add(u64::from(core::ptr::read_unaligned(gr.tid.cast::<u32>().add(r))))
        }
    }
}
#[inline]
fn bound_lower(sc: &mut SiftRescanScan, v: i64, incl: bool) {
    let dst = if sc.desc { &mut sc.last } else { &mut sc.first };
    dst.tighten(true, v, incl);
    sc.nonnull = true;
}
#[inline]
fn bound_upper(sc: &mut SiftRescanScan, v: i64, incl: bool) {
    let dst = if sc.desc { &mut sc.first } else { &mut sc.last };
    dst.tighten(false, v, incl);
    sc.nonnull = true;
}
unsafe fn bound_pred(sc: &mut SiftRescanScan, cols: *const SiftColDef, p: &SiftColPred) {
    unsafe {
        if p.col != sc.key0 {
            return;
        }
        if p.op == SIFT_COL_CMP_ISNULL {
            sc.null_only = true;
        } else if p.op == SIFT_COL_CMP_NOTNULL {
            sc.nonnull = true;
        }
        if p.nvals <= 0 || p.vals.is_null() {
            return;
        }
        let v0 = &*p.vals;
        let undecided = sift_f2_undecided(cols.add(p.col as usize), p);
        if v0.isnull || v0.overflow || undecided {
            return;
        }
        let v = v0.v.i;
        match p.op {
            SIFT_COL_CMP_EQ => {
                bound_lower(sc, v, true);
                bound_upper(sc, v, true);
            }
            SIFT_COL_CMP_GT | SIFT_COL_CMP_GE => bound_lower(sc, v, p.op == SIFT_COL_CMP_GE),
            SIFT_COL_CMP_LT | SIFT_COL_CMP_LE => bound_upper(sc, v, p.op == SIFT_COL_CMP_LE),
            _ => {}
        }
    }
}
unsafe fn keep_wide_or_narrow<W: Copy, N: Copy>(
    cx: &HostMemCtx,
    wide: bool,
    src: &[W],
    narrow: impl Fn(W) -> N,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        if wide {
            let p = alloc_typed_in::<W>(cx.as_ptr(), src.len(), false)?;
            sift_pg_base::guard::write_slice(p, src.as_ref());
            Ok(p.cast())
        } else {
            let p = alloc_typed_in::<N>(cx.as_ptr(), src.len(), false)?;
            for (dst, &val) in opt_slice_mut(p, src.len()).iter_mut().zip(src) {
                *dst = narrow(val);
            }
            Ok(p.cast())
        }
    }
}
unsafe fn col_keep(cx: &HostMemCtx, c: &mut RcCol, iv: &[i64], nl: &[bool]) -> Result<(), SiftError> {
    unsafe {
        let n = iv.len();
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        let mut nnull = 0i32;
        for r in 0..n {
            lo = lo.min(iv[r]);
            hi = hi.max(iv[r]);
            if nl[r] {
                nnull += 1;
            }
        }
        c.nnull = nnull;
        c.wide = lo < i64::from(i32::MIN) || hi > i64::from(i32::MAX);
        if nnull > 0 {
            let p = alloc_typed_in::<bool>(cx.as_ptr(), n, false)?;
            sift_pg_base::guard::copy_opt(nl.as_ptr(), p, n);
            c.nulls = p;
        } else {
            c.nulls = ptr::null();
        }
        c.v = keep_wide_or_narrow(cx, c.wide, iv, |v| v as i32)?;
        Ok(())
    }
}
unsafe fn tids_keep(cx: &HostMemCtx, gr: &mut RcGranule, tv: &[u64]) -> Result<(), SiftError> {
    let mut lo = u64::MAX;
    let mut hi = 0u64;
    for &t in tv {
        lo = lo.min(t);
        hi = hi.max(t);
    }
    gr.tid_base = lo;
    gr.tid_wide = hi.saturating_sub(lo) > u64::from(u32::MAX);
    gr.tid = unsafe { keep_wide_or_narrow(cx, gr.tid_wide, tv, |t| (t - lo) as u32) }?;
    Ok(())
}
pub(crate) unsafe fn rescan_begin_impl(
    state: &ScanState,
    f: *const CSiftF2Rel,
    schema: Option<&SiftColSchema>,
) -> Result<*mut SiftRescanScan, SiftError> {
    unsafe {
        let _ = RC_MIN_RESCANS;
        let Some(sch) = schema.filter(|_| !f.is_null()) else {
            return Ok(ptr::null_mut());
        };
        let bv = read_rescan_begin_view(state, &*f);
        if !bv.eligible || bv.nkey == 0 {
            return Ok(ptr::null_mut());
        }

        let ncols = sch.ncols_raw().max(1) as usize;
        let cols = sch.cols_ptr();
        let mut sc_ptr = bv.rescan;
        if sc_ptr.is_null() {
            let parent = sift_r3_pg_mcxt_parent(bv.scan_cx);
            let cx = call_eb(|eb| sift_f2agg_mcxt_create(parent, c"sift f2 rescan scan".as_ptr(), eb))?;
            let Some(owner) = PgMemCtx::from_owned(cx) else {
                return Ok(ptr::null_mut());
            };
            sc_ptr = alloc_typed_in::<SiftRescanScan>(cx, 1, true)?;
            let sc = &mut *sc_ptr;

            sc.leaf = alloc_typed_in::<c_int>(cx, ncols, false)?;
            sc.vals = alloc_typed_in::<*mut i64>(cx, ncols, true)?;
            sc.views = alloc_typed_in::<CColView>(cx, ncols, true)?;
            sc.cx = owner.into_raw();
            state.rescan.set(sc_ptr);
        }
        let sc = &mut *sc_ptr;
        if !sc.leaves.is_null() {
            sift_r3_pg_bms_free(sc.leaves);
            sc.leaves = ptr::null_mut();
        }
        sc.nonnull = false;
        sc.null_only = false;
        sc.first = RescanBound::default();
        sc.last = RescanBound::default();
        sc.key0 = bv.key0;
        sc.desc = (bv.sort_flag0 & SIFT_KEY_DESC) != 0;
        sc.nulls_first = (bv.sort_flag0 & SIFT_KEY_NULLS_FIRST) != 0;
        let add_leaf = |sc: &mut SiftRescanScan, leaf: c_int| -> Result<bool, SiftError> {
            if leaf < 0 || leaf >= sch.ncols_raw() {
                return Ok(false);
            }
            if !sift_f2_integer_leaf(&*cols.add(leaf as usize)) {
                return Ok(false);
            }
            sc.leaves = call_eb(|eb| sift_r3_pg_bms_add(sc.cx, sc.leaves, leaf, eb))?;
            Ok(true)
        };
        let preds = opt_slice(bv.preds, bv.npreds.max(0) as usize);
        for pr in preds {
            if !add_leaf(sc, pr.col)? {
                return Ok(ptr::null_mut());
            }
        }
        for &leaf in opt_slice(bv.sink_leaves, bv.nsink_leaves.max(0) as usize) {
            if !add_leaf(sc, leaf)? {
                return Ok(ptr::null_mut());
            }
        }
        if !add_leaf(sc, sc.key0)? {
            return Ok(ptr::null_mut());
        }
        sc.nleaf = 0;
        let sc_leaves = opt_slice_mut(sc.leaf, ncols);
        for leaf in sift_pg_base::pg::ast::bms_iter(sc.leaves.cast()) {
            if leaf == sc.key0 {
                sc.key_pos = sc.nleaf;
            }
            if let Some(slot) = sc_leaves.get_mut(sc.nleaf as usize) {
                *slot = leaf;
            }
            sc.nleaf += 1;
        }
        for pr in preds {
            bound_pred(sc, cols, pr);
        }
        for rb in &state.rowcmp[..bv.nrowcmp.max(0) as usize] {
            let rb = &*rb.as_ptr();
            let rcv = RowCmpVal { op: rb.op as u8, isnull: rb.vals[0].isnull, v0: rb.vals[0].i };
            if rcv.isnull {
                continue;
            }
            if rcv.op == SIFT_KEY_PRED_GT || rcv.op == SIFT_KEY_PRED_GE {
                bound_lower(sc, rcv.v0, true);
            } else {
                bound_upper(sc, rcv.v0, true);
            }
        }
        Ok(sc_ptr)
    }
}
pub(crate) unsafe fn rescan_end_impl(state: &ScanState) -> Result<(), SiftError> {
    unsafe {
        if let Some(sc) = state.rescan.get().as_ref() {
            host_mcxt_delete(sc.cx)?;
            state.rescan.set(ptr::null_mut::<SiftRescanScan>());
        }
    }
    Ok(())
}
pub(crate) unsafe fn rescan_part_ok_impl(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    snap_manifest_ver: u64,
    pin: PartPin,
    sc: Option<&SiftRescanScan>,
    schema: Option<&SiftColSchema>,
    snap: *mut sift_abi::HostSnap,
) -> Result<bool, SiftError> {
    unsafe {
        let mut local_tv: CSiftPartTailView = FromZeros::new_zeroed();
        let use_tv = if tv.is_null() {
            if !call_eb(|eb| sift_f2as_pg_part_tail_read_ver(rel.as_ptr(), e, snap_manifest_ver, &mut local_tv, eb))? {
                rescan_part_drop(pin)?;
                return Ok(false);
            }
            &local_tv
        } else {
            &*tv
        };
        if use_tv.has_col_delta {
            let mut touched = true;
            if let (Some(scr), Some(sch)) = (sc, schema)
                && !snap.is_null()
            {
                let mut want_bloom = 1u64 << ((crate::consts::SIFT_CD_ATT_TID_REMAP as u32) & 63);
                let mut ok_leaves = true;
                let cols = sch.cols();
                for &leaf in opt_slice(scr.leaf, scr.nleaf.max(0) as usize) {
                    let mut root = leaf;
                    while root >= 0
                        && let Some(cd) = cols.get(root as usize)
                        && cd.parent >= 0
                    {
                        root = i32::from(cd.parent);
                    }
                    if root < 0 {
                        ok_leaves = false;
                        break;
                    }
                    want_bloom |= 1u64 << (((root + 1) as u32) & 63);
                }
                if ok_leaves {
                    let mut vis: sift_pg_table::types::CSiftTblVis = sift_pg_base::zero::FromZeros::new_zeroed();
                    pg_try(|eb| {
                        crate::leaf::pg_req::scan::sift_pg_f2scan_tbl_f2_vis_begin(
                            (&raw mut vis).cast(),
                            rel.as_ptr(),
                            snap.cast(),
                            eb,
                        )
                    })?;
                    let mut bloom = want_bloom;
                    let desc_ptr = &raw const (*pin.as_ptr()).desc;
                    pg_try(|eb| {
                        crate::leaf::pg_req::scan::sift_pg_f2scan_col_delta_part_att_bloom(
                            rel.as_ptr(),
                            crate::common::host_arg(e),
                            crate::common::host_arg(core::ptr::from_ref(use_tv)),
                            crate::common::host_arg(desc_ptr),
                            (&raw mut vis).cast(),
                            false,
                            snap_manifest_ver,
                            &raw mut bloom,
                            eb,
                        )
                    })?;
                    touched = (bloom & want_bloom) != 0;
                }
            }
            if touched {
                rescan_part_drop(pin)?;
                return Ok(false);
            }
        }
        let rp = pin.as_ref().rescan.cast::<SiftRescanPart>();
        if pin.as_ref().uncached.get() || !pin.as_ref().col_map.is_null() {
            return Ok(false);
        }
        if let Some(r) = rp.as_ref()
            && (r.tail_blk != use_tv.tail_blk
                || r.tail_seq != use_tv.tail_seq
                || (snap_manifest_ver != 0 && r.manifest_version != snap_manifest_ver))
        {
            rescan_part_drop(pin)?;
        }
        let mut nexc = 0i32;
        call_eb(|eb| sift_f2as_pg_pin_exc(rel.as_ptr(), pin.as_ptr(), &mut nexc, eb))?;
        Ok(nexc == 0)
    }
}
unsafe fn slot_for(rp: &mut SiftRescanPart, g: u32, leaves: *const sift_abi::PgBitmapset) -> (usize, bool) {
    let mut victim = 0usize;
    for i in 0..RC_SLOTS {
        let gr = &rp.slot[i];
        if !gr.cx.is_null() && gr.g == g && unsafe { sift_r3_pg_bms_equal(gr.leaves, leaves) } {
            return (i, true);
        }
        if gr.cx.is_null() || (!rp.slot[victim].cx.is_null() && gr.tick < rp.slot[victim].tick) {
            victim = i;
        }
    }
    (victim, false)
}
unsafe fn fill_granule(
    rel: &HostRel,
    sc: &SiftRescanScan,
    pin: PartPin,
    g: u32,
    context: &HostMemCtx,
) -> Result<RcGranule, SiftError> {
    unsafe {
        let cx = context.as_ptr();
        let tmp_cx = call_eb(|eb| sift_f2agg_mcxt_create(ptr::null_mut(), c"sift f2 rescan decode".as_ptr(), eb))?;
        let _tmp =
            PgMemCtx::from_owned(tmp_cx).ok_or_else(|| SiftError::oom("cannot create rescan decode context", ""))?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp_cx);
        let mut lg = CSiftLazyGranule::default();
        let mut gv = [0u8; 64];
        call_eb(|eb| {
            sift_f2as_pg_lazy_gran_open(
                rel.as_ptr(),
                pin.as_ref().part_ptr(),
                g,
                &pin.as_ref().granules()[g as usize],
                &mut lg,
                gv.as_mut_ptr().cast(),
                eb,
            )
        })?;
        let nleaf = sc.nleaf.max(0) as usize;
        let sc_leaves = opt_slice(sc.leaf, nleaf);
        let mut chunks = Vec::with_capacity(nleaf + 1);
        chunks.push(SIFT_COL_TID_IDX);
        chunks.extend(sc_leaves.iter().map(|&lf| lf + 1));
        call_eb(|eb| sift_f2as_pg_lazy_gran_load(rel.as_ptr(), &mut lg, chunks.as_ptr(), chunks.len() as i32, eb))?;
        let n = c_int::from(lg.gd.nrows);
        let nu = n as usize;
        let tids = alloc_typed_in::<u64>(tmp_cx, nu.max(1), false)?;
        let vals = alloc_typed_in::<i64>(tmp_cx, nu.max(1), false)?;
        let nulls = alloc_typed_in::<bool>(tmp_cx, nu.max(1), false)?;
        call_eb(|eb| sift_f2as_pg_gran_read(gv.as_ptr().cast(), 0, 0, tids.cast(), ptr::null_mut(), 0, eb))?;
        let mut gr = RcGranule {
            cx,
            g,
            n,
            leaves: call_eb(|eb| sift_r3_pg_bms_copy(cx, sc.leaves, eb))?,
            tick: 0,
            tid_base: 0,
            tid_wide: false,
            tid: ptr::null(),
            col: alloc_typed_in(cx, nleaf.max(1), true)?,
        };
        tids_keep(context, &mut gr, opt_slice(tids, nu))?;
        for (&lf, rc) in sc_leaves.iter().zip(opt_slice_mut(gr.col, nleaf)) {
            call_eb(|eb| sift_f2as_pg_gran_read(gv.as_ptr().cast(), lf, 3, vals.cast(), nulls.cast(), 0, eb))?;
            col_keep(context, rc, opt_slice(vals, nu), opt_slice(nulls, nu))?;
        }
        Ok(gr)
    }
}
pub(crate) unsafe fn rescan_granule_impl(
    rel: &HostRel,
    s: &sift_abi::HostF2Scan,
    sc_ptr: *mut SiftRescanScan,
    schema: &SiftColSchema,
    mut pin: PartPin,
    tv: *const CSiftPartTailView,
    snap_manifest_ver: u64,
    g: u32,
    px: *const sift_abi::HostPendingIndex,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<(), SiftError> {
    unsafe {
        let state = ScanState::of(s);
        if sc_ptr.is_null() {
            return Ok(());
        }
        let sc = &mut *sc_ptr;
        let mut rp_raw = pin.as_ref().rescan.cast::<SiftRescanPart>();
        if rp_raw.is_null() {
            let pin_cx = pin.as_ref().cx;
            let rcx = call_eb(|eb| sift_f2agg_mcxt_create(pin_cx, c"sift cache f2 rescan granules".as_ptr(), eb))?;
            let owner =
                PgMemCtx::from_owned(rcx).ok_or_else(|| SiftError::oom("cannot create rescan cache context", ""))?;
            rp_raw = alloc_typed_in::<SiftRescanPart>(pin_cx, 1, true)?;
            let rpr = &mut *rp_raw;
            rpr.cx = owner.into_raw();
            if let Some(tv_ref) = tv.as_ref() {
                rpr.tail_blk = tv_ref.tail_blk;
                rpr.tail_seq = tv_ref.tail_seq;
            }
            rpr.manifest_version = snap_manifest_ver;
            pin.as_mut().rescan = rp_raw.cast();
        }
        let rp = &mut *rp_raw;
        let (slot_idx, found) = slot_for(rp, g, sc.leaves);
        let mut temporary = None;
        let gr_copy: RcGranule;
        if found {
            rp.slot[slot_idx].tick = (crate::host().sift_cache_tick)();
            gr_copy = rp.slot[slot_idx];
        } else {
            let cx =
                call_eb(|eb| sift_f2agg_mcxt_create(ptr::null_mut(), c"sift cache f2 rescan granule".as_ptr(), eb))?;
            let owner =
                PgMemCtx::from_owned(cx).ok_or_else(|| SiftError::oom("cannot create rescan granule context", ""))?;
            let gr_val = fill_granule(rel, sc, pin, g, owner.mcxt())?;
            let bytes = sift_r3_pg_mcxt_bytes(gr_val.cx);
            let fits = !pin.as_ref().uncached.get() && (crate::host().sift_cache_room)(bytes);
            if !fits {
                temporary = Some(owner);
                gr_copy = gr_val;
            } else {
                if !rp.slot[slot_idx].cx.is_null() {
                    let old_cx = rp.slot[slot_idx].cx;
                    rp.slot[slot_idx].cx = ptr::null_mut();
                    call_eb(|eb| sift_r3_pg_cache_delete_context(old_cx, eb))?;
                }
                owner.into_raw();
                rp.slot[slot_idx] = gr_val;
                rp.slot[slot_idx].tick = (crate::host().sift_cache_tick)();
                sift_r3_pg_cache_adopt_in(rp.slot[slot_idx].cx, rp.cx);
                gr_copy = rp.slot[slot_idx];
            }
        }
        let result = (|| -> Result<(), SiftError> {
            let nleaf = sc.nleaf.max(0) as usize;
            let gr_cols = opt_slice(gr_copy.col, nleaf);
            let Some(key_col) = gr_cols.get(sc.key_pos as usize) else {
                return Ok(());
            };
            let (lo, hi) = rescan_rows_window(
                gr_copy.n.max(0) as usize,
                key_col.nnull.max(0) as usize,
                sc.desc,
                sc.nulls_first,
                sc.null_only,
                sc.nonnull,
                sc.first,
                sc.last,
                |idx| col_at(key_col, idx),
            );
            if sc.tid.is_null() {
                (sc.tid, sc.none) =
                    (alloc_typed_in(sc.cx, SIFT_GRANULE_ROWS, false)?, alloc_typed_in(sc.cx, SIFT_GRANULE_ROWS, true)?);
            }
            let tid_s = opt_slice_mut(sc.tid, hi);
            for (r, slot) in tid_s.iter_mut().enumerate().skip(lo) {
                *slot = tid_at(&gr_copy, r);
            }
            let vals_s = opt_slice_mut(sc.vals, nleaf);
            let leaves_s = opt_slice(sc.leaf, nleaf);
            let views_s = opt_slice_mut(sc.views, schema.ncols());
            for ((c, val_slot), &leaf) in gr_cols.iter().zip(vals_s).zip(leaves_s) {
                if val_slot.is_null() {
                    *val_slot = alloc_typed_in::<i64>(sc.cx, SIFT_GRANULE_ROWS, false)?;
                }
                let dsts = opt_slice_mut(*val_slot, hi);
                for (r, dst) in dsts.iter_mut().enumerate().skip(lo) {
                    *dst = col_at(c, r);
                }
                if let Some(view) = views_s.get_mut(leaf as usize) {
                    *view = CColView {
                        kind: SIFT_CELL_INT,
                        i: *val_slot,
                        f: ptr::null(),
                        s: ptr::null(),
                        slen: ptr::null(),
                        dcode: ptr::null(),
                        dict: ptr::null(),
                        isnull: if !c.nulls.is_null() { c.nulls } else { sc.none },
                        tag: ptr::null(),
                        xpay: ptr::null(),
                        xplen: ptr::null(),
                        keyp: ptr::null(),
                    };
                }
            }
            let mut dead = [0u64; SIFT_DV_MASK_WORDS];
            let npreds = state.npred.get();
            let dg = call_eb(|eb| sift_f2as_pg_pin_aux(rel.as_ptr(), pin.as_ptr(), 1, g, eb))?;
            let has_dead = !dg.is_null()
                && call_eb(|eb| {
                    sift_f2as_pg_dv_mask64(
                        dg,
                        snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr),
                        &mut dead,
                        eb,
                    )
                })? > 0;
            let words = hi.div_ceil(64) + 1;
            let mut live = vec![0u64; words];
            let mut maybe = vec![0u64; words];
            let decided = vec![false; npreds.max(1) as usize];
            let sink_maybe = state.sink_maybe.get();
            for (r, &tid) in tid_s.iter().enumerate().skip(lo) {
                if has_dead && ((dead[r >> 6] >> (r & 63)) & 1) != 0 {
                    continue;
                }
                if !px.is_null() && sift_f2e_pg_pdel_idx_has(px, tid) {
                    continue;
                }
                let v = sift_f2_row_verdict(schema, s, sc.views, decided.as_ptr(), r as i32)?;
                if v != V_NO {
                    if v == V_MAYBE && !sink_maybe {
                        return call_eb(|eb| {
                            sift_f2as_pg_err_raise(
                                0,
                                ptr::null_mut(),
                                0,
                                c"a qual of the aggregate cannot be decided on the stored values".as_ptr(),
                                c"Run the statement with sift.enable_agg = off: the heap decides such a qual.".as_ptr(),
                                eb,
                            )
                        });
                    }
                    if v == V_YES {
                        live[r >> 6] |= 1u64 << (r & 63);
                    } else if v == V_MAYBE {
                        maybe[r >> 6] |= 1u64 << (r & 63);
                    }
                }
            }
            let batch = CF2Batch {
                views: sc.views,
                tid: sc.tid,
                live: live.as_ptr(),
                scores: ptr::null(),
                maybe: maybe.as_ptr(),
                part: state.part.get(),
                n: hi as i32,
                batch_flags: 0,
                load_leaves: ptr::null(),
                load_elems: ptr::null(),
                leaf_zone: ptr::null(),
                load_ctx: ptr::null_mut(),
            };
            call_eb(|eb| sift_f2as_pg_call_f2_sink(state, &batch, eb))
        })();
        if let Some(owner) = temporary { closed(result, host_mcxt_delete(owner.into_raw())) } else { result }
    }
}
