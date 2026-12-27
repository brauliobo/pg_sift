//! Rust migration of `src/col/f2/agg/card.c`:
//! Planner cardinality statistics folded from a stratified sample of Format 2.0 parts,
//! lazy per-column zone folding, per-plan memoization, SHM cache, and synopsis loading.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::collections::HashMap;

use sift_abi::ffi::{CSiftCardZone, CSiftGranuleDesc};
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_EXT_REMOTE};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_f2_agg::card_fold::{StratifiedPartPick, card_view_alloc_size, choose_stratified_parts};

pub(super) use super::card_abi::{CCardRel, CF2CardPart, CSiftVariantExcSummary};
pub use super::card_abi::{CF2CardView, CSiftPlanPartList, CSiftPlanSnapshot};
use super::card_leaf::{
    copy_chosen_parts, count_and_choose_parts, sample_unheld, sift_f2_card_ensure_col,
};
use super::{
    CF2CardMStatsSrc, F2ColCardStats, card_fill_col_stats_impl, card_fold_mstats_joints_impl,
};
use crate::abi_readers::{part_hdr_dims, sec_len};
use crate::common::{err_failed, err_status, host_alloc_in};
use crate::scan::fill::pg_scan::CF2ScanRelMeta;
use crate::scan::fill::pg_scan::ScanRelation;
use crate::scan::fill::pg_scan::mcxt_cur;
use crate::scan::fill::pg_scan::mcxt_switch;
use crate::scan::fill::pg_scan::sift_host_pg_mcxt_create_small;
use crate::scan::fill::pg_scan::sift_host_pg_mcxt_delete;
use crate::scan::fill::pg_scan::sift_pg_card_op;
use crate::scan::fill::pg_scan::sift_pg_scan_rel_meta;
use crate::scan::fill::pg_scan::sift_pg_sf_stat_op;
use crate::stats::card_shm::{
    CCardShmKey, CSiftPlanCardPart, CSiftSampleGranule, card_shm_load_impl, card_shm_make_key_impl,
    card_shm_store_impl,
};
use crate::stats::colstat::CRelFileLocator;
use crate::stats::synopsis::{
    CSiftCardPartition, synopsis_load_meta_view_impl, synopsis_load_view_impl,
};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_agg_plan::plan::cost::model::SiftCardStatsView;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartitionEntry;
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_part_granule_dir;
use sift_pg_f2_storage::storage::meta::mstats::{SiftMStatsC, sift_mstats_open};
use sift_pg_f2_storage::storage::meta::stats::{SiftColStatsC, sift_col_stats_open};
use sift_pg_f2_storage::storage::part::base::format_exports::sift_r3_part_open_desc;
use sift_pg_f2_storage::storage::part::base::read::{sift_part_section, sift_r3_part_read_section};
use sift_pg_table::col_am::rel::sift_rs_col_plan_memo;

pub(super) use crate::consts::SIFT_AGG_CARD_PARTS;

use sift_pg_f2_storage::consts::SIFT_CARD_SAMPLE_GRANULES;

use sift_pg_f2_storage::consts::SIFT_COL_SYNOPSIS_MAX_COLS;

use sift_pg_f2_storage::storage::abi::consts::{
    SEC_COL_STATS, SEC_MERGEABLE_STATS, SEC_PREAGG, SEC_VARIANT_EXC,
};

const SIFT_STAT_LEAF_BUILT: c_int = 21;
const SIFT_STAT_LEAF_SHARED: c_int = 22;
const SIFT_STAT_LEAF_CHECKED: c_int = 23;
use sift_pg_f2_storage::storage::abi::consts::{
    SIFT_PARTENTRY_HAS_TIME0, SIFT_PARTENTRY_TAIL_BACKED,
};

#[inline]
const fn partentry_bounds_time0(e: &CSiftPartitionEntry) -> bool {
    let no_tail = if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
        e.l0_slab_blk == INVALID_BLOCK_NUMBER
    } else {
        e.pend_del_blk == INVALID_BLOCK_NUMBER
    };
    no_tail && (e.flags & SIFT_PARTENTRY_HAS_TIME0) != 0
}

// Per-plan memoization tables (replaces static PG HTABs in card.c)
struct CardPartMemoState {
    epoch: u64,
    map: HashMap<(u32, u32, u32, u32, u64), usize>,
}

struct CardViewMemoState {
    epoch: u64,
    map: HashMap<(u32, bool), (u64, u32, usize)>,
}

thread_local! {
    static CARD_PART_MEMO: RefCell<CardPartMemoState> = RefCell::new(CardPartMemoState {
        epoch: 0,
        map: HashMap::new(),
    });
    static CARD_VIEW_MEMO: RefCell<CardViewMemoState> = RefCell::new(CardViewMemoState {
        epoch: 0,
        map: HashMap::new(),
    });
}

#[derive(Copy, Clone)]
pub(super) struct CardPart {
    pub pi: c_int,
    pub d: *const CSiftPartDesc,
    pub part_id: u64,
    pub part: *mut c_void,
    pub dir: *mut CSiftGranuleDesc,
    pub cs: SiftColStatsC,
    pub has_cs: bool,
    pub ms: SiftMStatsC,
    pub has_ms: bool,
    pub exc: *const CSiftVariantExcSummary,
    pub nexc: u32,
    pub phys: *const i16,
    pub ng: u32,
    pub parts: u32,
    pub rows: u64,
    pub min_granules: u64,
    pub granule_weight: f64,
}

fn empty_stats() -> (SiftColStatsC, SiftMStatsC) {
    // SAFETY: `SiftColStatsC` and `SiftMStatsC` are C POD structs.
    unsafe { (core::mem::zeroed(), core::mem::zeroed()) }
}

impl Default for CardPart {
    fn default() -> Self {
        let (cs, ms) = empty_stats();
        Self {
            pi: 0,
            d: ptr::null(),
            part_id: 0,
            part: ptr::null_mut(),
            dir: ptr::null_mut(),
            cs,
            has_cs: false,
            ms,
            has_ms: false,
            exc: ptr::null(),
            nexc: 0,
            phys: ptr::null(),
            ng: 0,
            parts: 0,
            rows: 0,
            min_granules: 0,
            granule_weight: 0.0,
        }
    }
}

#[derive(Copy, Clone, Default)]
pub(super) struct CardSample {
    pub part: usize,
    pub g: u32,
    pub weight: f64,
}

#[inline]
const fn maxalign(v: usize) -> usize {
    (v + 7) & !7
}

/// Direct C-ABI export of `sift_f2_card_view_size` (called by `card_int.h:sift_f2_card_view_alloc`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_card_view_size(ncols: u32, nparts: u32, nsample: u32) -> usize {
    card_view_alloc_size(
        ncols,
        nparts,
        nsample,
        size_of::<CF2CardView>(),
        size_of::<F2ColCardStats>(),
        size_of::<CSiftCardPartition>(),
        size_of::<CSiftSampleGranule>(),
        size_of::<*const CSiftCardZone>(),
    )
}

unsafe fn card_view_alloc(
    ncols: u32,
    nparts: u32,
    nsample: u32,
    card_cx: *mut HostMemCtx,
    relid: u32,
) -> *mut CF2CardView {
    // SAFETY: allocates zeroed `F2CardView` + trailing arrays in `card_cx`.
    unsafe {
        let sz = sift_f2_card_view_size(ncols, nparts, nsample);
        let base = host_alloc_in(card_cx, sz, 8, true).cast::<u8>();
        if base.is_null() {
            return ptr::null_mut();
        }
        let fv = base.cast::<CF2CardView>();
        let v = ptr::addr_of_mut!((*fv).view);
        let mut off = maxalign(size_of::<CF2CardView>());
        (*v).cols = base.add(off).cast();
        off += maxalign((ncols as usize) * size_of::<F2ColCardStats>());
        (*v).parts = base.add(off).cast();
        off += maxalign((nparts as usize) * size_of::<CSiftCardPartition>());
        (*v).sample = base.add(off).cast();
        off += maxalign((nsample as usize) * size_of::<CSiftSampleGranule>());
        (*fv).col_loaded = base.add(off);
        off += maxalign(ncols as usize);
        (*fv).col_zones = base.add(off).cast();
        (*v).col_zones = (*fv).col_zones.cast();
        (*v).ensure_col = Some(sift_f2_card_ensure_col);
        (*fv).cx = card_cx;
        (*fv).relid = relid;
        fv
    }
}

pub(super) unsafe fn card_open_part(
    rel: *mut HostRel,
    locator: CRelFileLocator,
    d: *const CSiftPartDesc,
    part_id: u32,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `rel` and `d` are valid.
    unsafe {
        let mut plan = 0u64;
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        if ((*d).ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
            let _ = sift_rs_col_plan_memo(&mut plan, ptr::addr_of_mut!(cx), err);
            return_on_error!(err, ptr::null_mut());
        }
        if cx.is_null() {
            let mut part = ptr::null_mut();
            let _ = sift_r3_part_open_desc(rel, d.cast(), part_id, &mut part, err);
            return part.cast();
        }
        let key = (
            locator.spc_oid,
            locator.db_oid,
            locator.rel_number,
            (*d).header_blk,
            (*d).part_gen,
        );
        let cached = CARD_PART_MEMO.with(|m| {
            let mut st = m.borrow_mut();
            if st.epoch != plan {
                st.map.clear();
                st.epoch = plan;
            }
            st.map.get(&key).copied()
        });
        if let Some(addr) = cached {
            return addr as *mut c_void;
        }
        let old = mcxt_switch(cx);
        let mut part = ptr::null_mut();
        let _ = sift_r3_part_open_desc(rel, d.cast(), part_id, &mut part, err);
        mcxt_switch(old);
        if err_failed(err) || part.is_null() {
            return ptr::null_mut();
        }
        let _ = sift_pg_card_op(
            8,
            rel,
            part.cast(),
            ptr::null_mut(),
            0,
            cx.cast(),
            ptr::null_mut(),
            0,
            err,
        );
        if !err_failed(err) {
            CARD_PART_MEMO.with(|m| {
                m.borrow_mut().map.insert(key, part as usize);
            });
        }
        part.cast()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn choose_parts(
    index: *mut HostRel,
    locator: CRelFileLocator,
    store: *const sift_pg_table::types::CSiftF2Store,
    plan: &CSiftPlanSnapshot,
    out: &mut [CardPart; SIFT_AGG_CARD_PARTS],
    total: u32,
    read_rows: &mut u64,
    read_stats: bool,
    err: *mut SiftErrBuf,
) -> usize {
    // SAFETY: `plan` partition lists cover `plan.npartitions`.
    unsafe {
        let mut nrows = Vec::with_capacity(total as usize);
        for i in 0..(plan.npartitions.max(0) as usize) {
            let pl = &*plan.partlists.add(i);
            for j in 0..(pl.nparts.max(0) as usize) {
                nrows.push((*pl.parts.add(j)).nrows);
            }
        }
        let mut picks = [StratifiedPartPick::default(); SIFT_AGG_CARD_PARTS];
        let n = choose_stratified_parts(
            &nrows,
            SIFT_AGG_CARD_PARTS,
            SIFT_GRANULE_ROWS as u64,
            &mut picks,
        );
        let mut seq = 0u32;
        let mut k = 0usize;
        for i in 0..(plan.npartitions.max(0) as usize) {
            if k >= n {
                break;
            }
            let pl = &*plan.partlists.add(i);
            for j in 0..(pl.nparts.max(0) as usize) {
                if k >= n {
                    break;
                }
                if seq == picks[k].part_seq {
                    out[k].pi = i as c_int;
                    out[k].d = pl.parts.add(j).cast_const();
                    out[k].part_id = (*plan.partitions.add(i)).part_id;
                    out[k].parts = picks[k].parts_in_stratum;
                    out[k].rows = picks[k].rows;
                    out[k].min_granules = picks[k].min_granules;
                    k += 1;
                }
                seq += 1;
            }
        }
        *read_rows = 0;
        for p in out.iter_mut().take(n) {
            p.part = card_open_part(index, locator, p.d, p.part_id as u32, err);
            return_on_error!(err, 0);
            let (ncols, ng) = part_hdr_dims(p.part);
            p.ng = ng;
            let mut dir = ptr::null_mut();
            let _ = sift_r3_part_granule_dir(index, p.part.cast(), &mut dir, err);
            return_on_error!(err, 0);
            p.dir = dir.cast();
            if !store.is_null() {
                p.phys = sift_pg_card_op(
                    0,
                    index,
                    store.cast_mut().cast(),
                    p.part,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    err,
                )
                .cast();
                return_on_error!(err, 0);
            }
            *read_rows += (*p.d).nrows;
            if read_stats {
                let mut len = 0u64;
                let mut mlen = 0u64;
                let mut blob = ptr::null_mut();
                let mut mblob = ptr::null_mut();
                let _ = sift_r3_part_read_section(
                    index,
                    p.part.cast(),
                    SEC_COL_STATS,
                    &mut len,
                    &mut blob,
                    err,
                );
                return_on_error!(err, 0);
                let _ = sift_r3_part_read_section(
                    index,
                    p.part.cast(),
                    SEC_MERGEABLE_STATS,
                    &mut mlen,
                    &mut mblob,
                    err,
                );
                return_on_error!(err, 0);
                p.has_cs = !blob.is_null()
                    && sift_col_stats_open(blob, len, ncols as u16, p.ng, ptr::addr_of_mut!(p.cs))
                        .is_null();
                p.has_ms = !mblob.is_null()
                    && sift_mstats_open(mblob, mlen, ncols as u16, p.ng, ptr::addr_of_mut!(p.ms))
                        .is_null();
                let mut elen = 0u64;
                let mut exc = ptr::null_mut();
                let _ = sift_r3_part_read_section(
                    index,
                    p.part.cast(),
                    SEC_VARIANT_EXC,
                    &mut elen,
                    &mut exc,
                    err,
                );
                return_on_error!(err, 0);
                p.exc = exc.cast();
                p.nexc = if exc.is_null() {
                    0
                } else {
                    (elen as usize / size_of::<CSiftVariantExcSummary>()) as u32
                };
            }
        }
        n
    }
}

fn column_bytes(plan: &CSiftPlanSnapshot, chosen: &[CardPart]) -> u64 {
    let mut cubes = 0.0f64;
    let mut bytes = 0.0f64;
    for ch in chosen {
        // SAFETY: `ch.part` and `ch.d` are valid.
        unsafe {
            let cube = sift_part_section(ch.part.cast(), SEC_PREAGG);
            if !cube.is_null() {
                cubes += (sec_len(cube.cast()) as f64) * f64::from(ch.parts);
            }
            bytes += ((*ch.d).nbytes as f64) * f64::from(ch.parts);
        }
    }
    if bytes > 0.0 {
        ((plan.total_bytes as f64) * (1.0 - (cubes / bytes).min(1.0))) as u64
    } else {
        plan.total_bytes
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_view(
    index: *mut HostRel,
    meta: &CF2ScanRelMeta,
    plan: &CSiftPlanSnapshot,
    has_l0: bool,
    card_cx: *mut HostMemCtx,
    sampled: *mut CSiftPlanCardPart,
    nsampled: &mut c_int,
    err: *mut SiftErrBuf,
) -> *mut SiftCardStatsView {
    // SAFETY: `index`, `plan`, `card_cx`, `sampled`, `nsampled` are valid.
    unsafe {
        let mut work = ptr::null_mut();
        let cur_cx = mcxt_cur();
        let _ = sift_host_pg_mcxt_create_small(cur_cx, c"sift card view".as_ptr(), &mut work, err);
        return_on_error!(err, ptr::null_mut());
        let old = mcxt_switch(work);
        let live = plan.total_rows.saturating_sub(plan.total_dead);
        let mut chosen = [CardPart::default(); SIFT_AGG_CARD_PARTS];
        let (total_parts, nchosen, read_rows) = count_and_choose_parts(
            index,
            meta.locator,
            meta.store,
            plan,
            &mut chosen,
            true,
            err,
        );
        if err_failed(err) {
            mcxt_switch(old);
            let _ = sift_host_pg_mcxt_delete(work, err);
            return ptr::null_mut();
        }
        *nsampled = nchosen as c_int;
        let mut represented_rows = 0u64;
        let mut granules = 0u64;
        let mut full_granules = 0u64;
        for (k, p) in chosen.iter_mut().take(nchosen).enumerate() {
            let d = &*p.d;
            let min_g = d.nrows.div_ceil(SIFT_GRANULE_ROWS as u64);
            let extra = u64::from(p.ng).saturating_sub(min_g);
            let estimate = p.min_granules + extra * u64::from(p.parts);
            *sampled.add(k) = CSiftPlanCardPart {
                part_gen: d.part_gen,
                header_blk: d.header_blk,
                pad: 0,
            };
            granules += u64::from(p.ng);
            full_granules += estimate;
            p.granule_weight = (estimate as f64) / f64::from(p.ng.max(1));
            represented_rows += p.rows;
        }
        let stride = (granules.saturating_add(SIFT_CARD_SAMPLE_GRANULES as u64 - 1)
            / SIFT_CARD_SAMPLE_GRANULES as u64)
            .max(1) as u32;
        let nsample = granules.div_ceil(u64::from(stride)) as u32;
        let mut at = vec![CardSample::default(); nsample as usize];
        let mut k = 0usize;
        let mut g = 0u32;
        for (s, slot) in at.iter_mut().enumerate() {
            let mut left = u64::from(stride).min(granules - (s as u64) * u64::from(stride));
            while g == chosen[k].ng {
                k += 1;
                g = 0;
            }
            slot.part = k;
            slot.g = g;
            while left > 0 {
                let take = left.min(u64::from(chosen[k].ng - g)) as u32;
                slot.weight += f64::from(take) * chosen[k].granule_weight;
                left -= u64::from(take);
                g += take;
                if g == chosen[k].ng {
                    k += 1;
                    g = 0;
                }
            }
        }
        let ncols = meta.ncols.max(0) as usize;
        let mut unheld = vec![0.0f64; ncols.max(1)];
        sample_unheld(index, &chosen[..nchosen], &at, ncols, &mut unheld, err);
        if err_failed(err) {
            mcxt_switch(old);
            let _ = sift_host_pg_mcxt_delete(work, err);
            return ptr::null_mut();
        }
        let fv = card_view_alloc(
            ncols as u32,
            plan.npartitions as u32,
            nsample,
            card_cx,
            meta.relid,
        );
        let v = ptr::addr_of_mut!((*fv).view);
        (*fv).nchosen = nchosen as u32;
        (*fv).granules = granules as u32;
        (*fv).stride = stride;
        (*fv).live = live;
        (*fv).represented_rows = represented_rows;
        let _ = copy_chosen_parts(fv, &chosen[..nchosen], ncols);
        (*v).total_live_rows = live;
        (*v).total_granules = full_granules;
        (*v).total_bytes = column_bytes(plan, &chosen[..nchosen]);
        (*v).ncols = ncols as u32;
        (*v).nparts = plan.npartitions as u32;
        (*v).nfiles = total_parts;
        (*v).n_sample = nsample;
        (*v).has_l0 = has_l0;
        let v_parts = (*v).parts.cast_mut().cast::<CSiftCardPartition>();
        for i in 0..(plan.npartitions.max(0) as usize) {
            let e = &*plan.partitions.add(i);
            let timed = meta.timed && partentry_bounds_time0(e);
            *v_parts.add(i) = CSiftCardPartition {
                rows: e.total_rows.saturating_sub(e.total_dead),
                lo: if timed { e.time_min[0] } else { i64::MIN },
                hi: if timed { e.time_max[0] } else { i64::MAX },
            };
        }
        (*fv).all_parts = (nchosen as u32) == total_parts && !has_l0;
        let v_samp = (*v).sample.cast_mut().cast::<CSiftSampleGranule>();
        for (s, item) in at.iter().enumerate() {
            let gd = &*chosen[item.part].dir.add(item.g as usize);
            *v_samp.add(s) = CSiftSampleGranule {
                part_idx: chosen[item.part].pi as u32,
                nrows: gd.nrows,
                pad: 0,
                weight: item.weight as f32,
                pad2: 0,
                tid_min: gd.tid_min,
                tid_max: gd.tid_max,
            };
        }
        let (ecs, ems) = empty_stats();
        let mut msrcs = [CF2CardMStatsSrc {
            cs: ecs,
            has_cs: false,
            ms: ems,
            has_ms: false,
            weight: 0.0,
            part_rows: 0,
            phys: ptr::null(),
        }; SIFT_AGG_CARD_PARTS];
        for (k, ch) in chosen.iter().take(nchosen).enumerate() {
            let pr = (*ch.d).nrows;
            msrcs[k] = CF2CardMStatsSrc {
                cs: ch.cs,
                has_cs: ch.has_cs,
                ms: ch.ms,
                has_ms: ch.has_ms,
                weight: (ch.rows as f64) / (pr.max(1) as f64),
                part_rows: pr,
                phys: ch.phys,
            };
        }
        let nj = card_fold_mstats_joints_impl(
            msrcs.as_ptr(),
            nchosen as c_int,
            ncols as c_int,
            read_rows,
            live,
            (*fv).joints.as_mut_ptr(),
        );
        (*v).n_joints = nj;
        (*v).joints = if nj > 0 {
            (*fv).joints.as_ptr().cast()
        } else {
            ptr::null()
        };
        let v_cols = (*v).cols.cast_mut().cast::<F2ColCardStats>();
        let rep_f = (represented_rows as f64).max(1.0);
        for c in 0..ncols {
            let cs = &mut *v_cols.add(c);
            cs.col = c as u16;
            cs.total_rows = live;
            card_fill_col_stats_impl(
                cs,
                msrcs.as_ptr(),
                nchosen as c_int,
                c as c_int,
                read_rows,
                represented_rows,
                live,
            );
            cs.avg_dec_bytes_row = cs.avg_comp_bytes_row.max(8.0);
            cs.unheld_rows =
                ((unheld[c] * f64::from(stride) * (live as f64) / rep_f) as u64).min(live);
        }
        mcxt_switch(old);
        let _ = sift_host_pg_mcxt_delete(work, err);
        v
    }
}

/// Direct C-ABI export of `sift_f2_card_build_full` (called by `f2_agg_pg_f2e_stats.c`).
///
/// # Safety
/// All pointers must match `sift_f2_card_build_full` in `col/f2/agg/card_int.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_card_build_full(
    rel: *mut HostRel,
    is_table: bool,
    plan: *const CSiftPlanSnapshot,
    card_cx: *mut HostMemCtx,
    schema_hash_out: *mut u32,
) -> *mut CF2CardView {
    let mut out = ptr::null_mut();
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut meta = CF2ScanRelMeta::default();
            if !sift_pg_scan_rel_meta(rel, is_table, &mut meta, eb) || err_failed(eb) {
                return err_status(eb);
            }
            sift_pg_base::guard::write_opt(schema_hash_out, meta.schema_hash);
            if meta.ncols <= 0 || meta.ncols > SIFT_COL_SYNOPSIS_MAX_COLS as i32 {
                return err_status(eb);
            }
            let mut sampled = [CSiftPlanCardPart::default(); SIFT_AGG_CARD_PARTS];
            let mut nsampled: c_int = 0;
            let v = build_view(
                rel,
                &meta,
                &*plan,
                false,
                card_cx,
                sampled.as_mut_ptr(),
                &mut nsampled,
                eb,
            );
            if err_failed(eb) || v.is_null() {
                return err_status(eb);
            }
            let fv = v.cast::<CF2CardView>();
            (*fv).is_table = is_table;
            for c in 0..(*v).ncols {
                sift_f2_card_ensure_col(v, c);
            }
            out = fv;
            err_status(eb)
        });
    }
    out
}

/// Direct C-ABI export of `sift_f2_agg_card_view` (called by `f2as_qual_hooks.c`, `f2as_store_hooks.c`, `alloc_test.c`).
///
/// # Safety
/// `relid` must refer to a valid Format 2.0 relation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_card_view(
    relid: u32,
    is_table: bool,
) -> *const SiftCardStatsView {
    let mut result: *const SiftCardStatsView = ptr::null();
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut memo_plan = 0u64;
            let mut cx: *mut HostMemCtx = ptr::null_mut();
            let _ = sift_rs_col_plan_memo(&mut memo_plan, ptr::addr_of_mut!(cx), eb);
            sift_pg_base::try_status!(err_status(eb));
            let mut inval = 0u64;
            let mut cid = 0u32;
            let mut leaf_plan = 0u64;
            let _ = sift_pg_card_op(
                9,
                ptr::null_mut(),
                ptr::addr_of_mut!(inval).cast(),
                ptr::addr_of_mut!(cid).cast(),
                0,
                ptr::addr_of_mut!(leaf_plan).cast(),
                ptr::null_mut(),
                0,
                eb,
            );
            if !cx.is_null() {
                let hit = CARD_VIEW_MEMO.with(|m| {
                    let mut st = m.borrow_mut();
                    if st.epoch != memo_plan {
                        st.map.clear();
                        st.epoch = memo_plan;
                    }
                    st.map
                        .get(&(relid, is_table))
                        .copied()
                        .and_then(|(iv, c, v)| {
                            (iv == inval && c == cid).then_some(v as *const SiftCardStatsView)
                        })
                });
                if let Some(v) = hit {
                    result = v;
                    return err_status(eb);
                }
            }
            let rel = ScanRelation::Relation.open(relid, eb);
            sift_pg_base::try_status!(err_status(eb));
            let mut meta = CF2ScanRelMeta::default();
            if !sift_pg_scan_rel_meta(rel.cast(), is_table, &mut meta, eb) || err_failed(eb) {
                ScanRelation::Relation.close(rel.cast(), true, eb);
                return err_status(eb);
            }
            let cur_cx = mcxt_cur();
            let target_cx = if cx.is_null() { cur_cx } else { cx };
            let syn_view = synopsis_load_meta_view_impl(
                rel.cast(),
                meta.schema_hash,
                meta.ncols as u32,
                meta.timed,
                is_table,
                target_cx,
            )
            .cast::<SiftCardStatsView>();
            if !syn_view.is_null() {
                if !cx.is_null() {
                    CARD_VIEW_MEMO.with(|m| {
                        m.borrow_mut()
                            .map
                            .insert((relid, is_table), (inval, cid, syn_view as usize));
                    });
                }
                ScanRelation::Relation.close(rel.cast(), true, eb);
                result = syn_view;
                return err_status(eb);
            }
            let mut plan = sift_pg_card_op(
                2,
                rel.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                eb,
            )
            .cast::<CSiftPlanSnapshot>();
            if err_failed(eb) {
                ScanRelation::Relation.close(rel.cast(), true, eb);
                return err_status(eb);
            }
            let has_l0 = !sift_pg_card_op(
                3,
                rel.cast(),
                ptr::addr_of_mut!(plan).cast(),
                target_cx.cast(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                eb,
            )
            .is_null();
            if err_failed(eb) {
                ScanRelation::Relation.close(rel.cast(), true, eb);
                return err_status(eb);
            }
            let mut cached = sift_pg_card_op(
                5,
                rel.cast(),
                plan.cast(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                eb,
            )
            .cast::<SiftCardStatsView>();
            if leaf_plan == 0 || (*plan).checked_plan != leaf_plan {
                sift_pg_sf_stat_op(2, SIFT_STAT_LEAF_CHECKED, 1, 0);
                (*plan).checked_plan = leaf_plan;
            }
            let built = !sift_pg_card_op(
                4,
                rel.cast(),
                plan.cast(),
                ptr::null_mut(),
                meta.schema_hash,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                eb,
            )
            .is_null();
            if !built || (!cached.is_null() && (*cached).has_l0 != has_l0) {
                let mut card_cx: *mut HostMemCtx = ptr::null_mut();
                let mut sampled = [CSiftPlanCardPart::default(); SIFT_AGG_CARD_PARTS];
                let mut nsampled: c_int = 0;
                let mut view: *mut SiftCardStatsView = ptr::null_mut();
                if (*plan).total_rows > (*plan).total_dead {
                    let cr = CCardRel {
                        ncols: meta.ncols,
                        timed: meta.timed,
                        schema_hash: meta.schema_hash,
                        store: meta.store,
                    };
                    let mut shm_key = CCardShmKey::default();
                    let can_shm = card_shm_make_key_impl(
                        rel.cast(),
                        ptr::addr_of!(cr).cast(),
                        is_table,
                        plan.cast(),
                        has_l0,
                        &mut shm_key,
                    );
                    card_cx = sift_pg_card_op(
                        7,
                        rel.cast(),
                        c"sift cache card stats".as_ptr().cast_mut().cast(),
                        ptr::null_mut(),
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        eb,
                    )
                    .cast();
                    if err_failed(eb) {
                        ScanRelation::Relation.close(rel.cast(), true, eb);
                        return err_status(eb);
                    }
                    if can_shm {
                        view = card_shm_load_impl(
                            rel.cast(),
                            &shm_key,
                            card_cx,
                            sampled.as_mut_ptr(),
                            &mut nsampled,
                        )
                        .cast();
                    }
                    if !view.is_null() {
                        sift_pg_sf_stat_op(2, SIFT_STAT_LEAF_SHARED, 1, 0);
                    } else {
                        view = synopsis_load_view_impl(
                            rel.cast(),
                            plan.cast(),
                            meta.schema_hash,
                            meta.ncols as u32,
                            meta.timed,
                            has_l0,
                            is_table,
                            card_cx,
                        )
                        .cast();
                        if view.is_null() {
                            view = build_view(
                                rel.cast(),
                                &meta,
                                &*plan,
                                has_l0,
                                card_cx,
                                sampled.as_mut_ptr(),
                                &mut nsampled,
                                eb,
                            );
                            if err_failed(eb) {
                                ScanRelation::Relation.close(rel.cast(), true, eb);
                                return err_status(eb);
                            }
                            (*view.cast::<CF2CardView>()).is_table = is_table;
                        }
                        if can_shm {
                            let fv = view.cast::<CF2CardView>();
                            (*fv).has_shm_key = true;
                            (*fv).shm_key = shm_key;
                            card_shm_store_impl(
                                rel.cast(),
                                &shm_key,
                                fv.cast(),
                                sampled.as_ptr(),
                                nsampled,
                            );
                        }
                        sift_pg_sf_stat_op(2, SIFT_STAT_LEAF_BUILT, 1, 0);
                    }
                }
                let _ = sift_pg_card_op(
                    6,
                    rel.cast(),
                    plan.cast(),
                    view.cast(),
                    meta.schema_hash,
                    card_cx.cast(),
                    sampled.as_mut_ptr().cast(),
                    nsampled,
                    eb,
                );
                if err_failed(eb) {
                    ScanRelation::Relation.close(rel.cast(), true, eb);
                    return err_status(eb);
                }
            }
            cached = sift_pg_card_op(
                5,
                rel.cast(),
                plan.cast(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                eb,
            )
            .cast::<SiftCardStatsView>();
            ScanRelation::Relation.close(rel.cast(), true, eb);
            if !cx.is_null() {
                CARD_VIEW_MEMO.with(|m| {
                    m.borrow_mut()
                        .map
                        .insert((relid, is_table), (inval, cid, cached as usize));
                });
            }
            result = cached;
            err_status(eb)
        });
    }
    result
}
