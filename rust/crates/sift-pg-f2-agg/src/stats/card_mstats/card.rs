pub(super) use super::card_abi::{CCardRel, CF2CardPart, CSiftVariantExcSummary};
pub use super::card_abi::{CF2CardView, CSiftPlanPartList, CSiftPlanSnapshot};
use super::card_leaf::{
    copy_chosen_parts, count_and_choose_parts, sample_unheld, sift_f2_card_ensure_col,
};
use super::{
    CF2CardMStatsSrc, F2ColCardStats, card_fill_col_stats_impl, card_fold_mstats_joints_impl,
};
use crate::abi_readers::{part_hdr_dims, sec_len};
use crate::common::{call_eb, host_alloc_in};
pub(super) use crate::consts::SIFT_AGG_CARD_PARTS;
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, ScanRelation, mcxt_cur, sift_host_pg_mcxt_create_small,
    sift_host_pg_mcxt_delete, sift_pg_scan_rel_meta, sift_pg_sf_stat_op,
};
use crate::stats::card_shm::{
    CCardShmKey, CSiftPlanCardPart, CSiftSampleGranule, card_shm_load_impl, card_shm_make_key_impl,
    card_shm_store_impl,
};
use crate::stats::colstat::CRelFileLocator;
use crate::stats::synopsis::{
    CSiftCardPartition, synopsis_load_meta_view_impl, synopsis_load_view_impl,
};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::{CSiftCardZone, CSiftGranuleDesc};
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_EXT_REMOTE};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_agg::card_fold::{StratifiedPartPick, card_view_alloc_size, choose_stratified_parts};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_agg_plan::plan::cost::model::SiftCardStatsView;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::consts::{SIFT_CARD_SAMPLE_GRANULES, SIFT_COL_SYNOPSIS_MAX_COLS};
use sift_pg_f2_storage::storage::abi::consts::{
    SEC_COL_STATS, SEC_MERGEABLE_STATS, SEC_PREAGG, SEC_VARIANT_EXC,
};
use sift_pg_f2_storage::storage::abi::structs::CSiftPartitionEntry;
use sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_part_granule_dir;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::meta::mstats::{SiftMStatsC, sift_mstats_open};
use sift_pg_f2_storage::storage::meta::stats::{SiftColStatsC, sift_col_stats_open};
use sift_pg_f2_storage::storage::part::base::format_exports::sift_r3_part_open_desc;
use sift_pg_f2_storage::storage::part::base::read::{sift_part_section, sift_r3_part_read_section};
use sift_pg_table::col_am::rel::sift_rs_col_plan_memo;
use std::collections::HashMap;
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
struct CardPartMemoState {
    epoch: u64,
    map: HashMap<(u32, u32, u32, u32, u64), usize>,
}
struct CardViewMemoState {
    epoch: u64,
    map: HashMap<(u32, bool), (u64, u32, usize)>,
}
sift_pg_base::pg_backend_local! {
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
    (
        sift_pg_base::zero::FromZeros::new_zeroed(),
        sift_pg_base::zero::FromZeros::new_zeroed(),
    )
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
) -> Option<(
    *mut CF2CardView,
    *mut F2ColCardStats,
    *mut CSiftCardPartition,
    *mut CSiftSampleGranule,
)> {
    unsafe {
        let sz = sift_f2_card_view_size(ncols, nparts, nsample);
        let base = host_alloc_in(card_cx, sz, 8, true).cast::<u8>();
        if base.is_null() {
            return None;
        }
        let fv_ptr = base.cast::<CF2CardView>();
        let fv = &mut *fv_ptr;
        let mut off = maxalign(size_of::<CF2CardView>());
        let cols: *mut F2ColCardStats = base.add(off).cast();
        fv.view.cols = cols.cast();
        off += maxalign((ncols as usize) * size_of::<F2ColCardStats>());
        let parts: *mut CSiftCardPartition = base.add(off).cast();
        fv.view.parts = parts.cast();
        off += maxalign((nparts as usize) * size_of::<CSiftCardPartition>());
        let sample: *mut CSiftSampleGranule = base.add(off).cast();
        fv.view.sample = sample.cast();
        off += maxalign((nsample as usize) * size_of::<CSiftSampleGranule>());
        fv.col_loaded = base.add(off);
        off += maxalign(ncols as usize);
        fv.col_zones = base.add(off).cast();
        fv.view.col_zones = fv.col_zones.cast();
        fv.view.ensure_col = Some(sift_f2_card_ensure_col);
        fv.cx = card_cx;
        fv.relid = relid;
        Some((fv_ptr, cols, parts, sample))
    }
}
pub(super) unsafe fn card_open_part(
    rel: *mut HostRel,
    locator: CRelFileLocator,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<*mut c_void, sift_host::SiftError> {
    unsafe {
        let mut plan = 0u64;
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        if (d.ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
            call_eb(|eb| {
                let _ = sift_rs_col_plan_memo(&mut plan, ptr::addr_of_mut!(cx), eb);
            })?;
        }
        if cx.is_null() {
            let mut part = ptr::null_mut();
            call_eb(|eb| {
                let _ =
                    sift_r3_part_open_desc(rel, ptr::from_ref(d).cast(), part_id, &mut part, eb);
            })?;
            return Ok(part.cast());
        }
        let key = (
            locator.spc_oid,
            locator.db_oid,
            locator.rel_number,
            d.header_blk,
            d.part_gen,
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
            return Ok((addr as *mut u8).cast());
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let mut part = ptr::null_mut();
        let res = call_eb(|eb| {
            let _ = sift_r3_part_open_desc(rel, ptr::from_ref(d).cast(), part_id, &mut part, eb);
        });
        drop(_old_mcxt);
        res?;
        if part.is_null() {
            return Ok(ptr::null_mut());
        }
        call_eb(|eb| {
            let _ = leaf::preaggregate::PartSetReadPage::new(part.cast(), cx.cast()).call(eb);
        })?;
        CARD_PART_MEMO.with(|m| {
            m.borrow_mut().map.insert(key, part as usize);
        });
        Ok(part.cast())
    }
}
pub(super) unsafe fn choose_parts(
    index: *mut HostRel,
    locator: CRelFileLocator,
    store: *const sift_pg_table::types::CSiftF2Store,
    plan: &crate::views::PlanView<'_>,
    out: &mut [CardPart; SIFT_AGG_CARD_PARTS],
    total: u32,
    read_rows: &mut u64,
    read_stats: bool,
) -> Result<usize, sift_host::SiftError> {
    unsafe {
        let mut nrows = Vec::with_capacity(total as usize);
        for i in 0..plan.npartitions() {
            for desc in plan.part_descs(i) {
                nrows.push(desc.nrows);
            }
        }
        let mut picks = [StratifiedPartPick::default(); SIFT_AGG_CARD_PARTS];
        let n = choose_stratified_parts(
            &nrows,
            SIFT_AGG_CARD_PARTS,
            SIFT_GRANULE_ROWS as u64,
            &mut picks,
        );
        let (mut seq, mut k) = (0u32, 0usize);
        for (i, part_e) in plan.partitions().iter().enumerate() {
            if k >= n {
                break;
            }
            for desc in plan.part_descs(i) {
                if k >= n {
                    break;
                }
                if seq == picks[k].part_seq {
                    out[k].pi = i as c_int;
                    out[k].d = ptr::from_ref(desc);
                    out[k].part_id = part_e.part_id;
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
            let desc = &*p.d;
            p.part = card_open_part(index, locator, desc, p.part_id as u32)?;
            let (ncols, ng) = part_hdr_dims(p.part.cast());
            p.ng = ng;
            let mut dir = ptr::null_mut();
            call_eb(|eb| {
                let _ = sift_r3_part_granule_dir(index, p.part.cast(), &mut dir, eb);
            })?;
            p.dir = dir.cast();
            if !store.is_null() {
                let mut a = leaf::preaggregate::F2StorePartPhys::new(
                    index,
                    store.cast_mut().cast(),
                    p.part.cast(),
                );
                sift_pg_base::pg::error::pg_try(|eb| a.call(eb))?;
                p.phys = a.arg0.cast();
            }
            *read_rows += desc.nrows;
            if read_stats {
                let (mut len, mut mlen, mut blob) = (0u64, 0u64, ptr::null_mut());
                let mut mblob = ptr::null_mut();
                call_eb(|eb| {
                    let _ = sift_r3_part_read_section(
                        index,
                        p.part.cast(),
                        SEC_COL_STATS,
                        &mut len,
                        &mut blob,
                        eb,
                    );
                })?;
                call_eb(|eb| {
                    let _ = sift_r3_part_read_section(
                        index,
                        p.part.cast(),
                        SEC_MERGEABLE_STATS,
                        &mut mlen,
                        &mut mblob,
                        eb,
                    );
                })?;
                p.has_cs = !blob.is_null()
                    && sift_col_stats_open(blob, len, ncols as u16, p.ng, ptr::addr_of_mut!(p.cs))
                        .is_null();
                p.has_ms = !mblob.is_null()
                    && sift_mstats_open(mblob, mlen, ncols as u16, p.ng, ptr::addr_of_mut!(p.ms))
                        .is_null();
                let (mut elen, mut exc) = (0u64, ptr::null_mut());
                call_eb(|eb| {
                    let _ = sift_r3_part_read_section(
                        index,
                        p.part.cast(),
                        SEC_VARIANT_EXC,
                        &mut elen,
                        &mut exc,
                        eb,
                    );
                })?;
                p.exc = exc.cast();
                p.nexc = if exc.is_null() {
                    0
                } else {
                    (elen as usize / size_of::<CSiftVariantExcSummary>()) as u32
                };
            }
        }
        Ok(n)
    }
}
fn column_bytes(plan: &CSiftPlanSnapshot, chosen: &[CardPart]) -> u64 {
    let (mut cubes, mut bytes) = (0.0f64, 0.0f64);
    for ch in chosen {
        unsafe {
            let cube = sift_part_section(ch.part.cast(), SEC_PREAGG);
            if !cube.is_null() {
                cubes += (sec_len(cube.cast()) as f64) * f64::from(ch.parts);
            }
            let d = &*ch.d;
            bytes += (d.nbytes as f64) * f64::from(ch.parts);
        }
    }
    if bytes > 0.0 {
        ((plan.total_bytes as f64) * (1.0 - (cubes / bytes).min(1.0))) as u64
    } else {
        plan.total_bytes
    }
}
unsafe fn build_view(
    index: *mut HostRel,
    meta: &CF2ScanRelMeta,
    plan: &CSiftPlanSnapshot,
    has_l0: bool,
    card_cx: *mut HostMemCtx,
    sampled: *mut CSiftPlanCardPart,
    nsampled: &mut c_int,
) -> Result<*mut SiftCardStatsView, sift_host::SiftError> {
    unsafe {
        let mut work = ptr::null_mut();
        let cur_cx = mcxt_cur();
        call_eb(|eb| {
            let _ =
                sift_host_pg_mcxt_create_small(cur_cx, c"sift card view".as_ptr(), &mut work, eb);
        })?;
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(work);
        let res = (|| -> Result<*mut SiftCardStatsView, sift_host::SiftError> {
            let live = plan.total_rows.saturating_sub(plan.total_dead);
            let mut chosen = [CardPart::default(); SIFT_AGG_CARD_PARTS];
            let plan_view = crate::views::PlanView::from_ref(plan);
            let (total_parts, nchosen, read_rows) = count_and_choose_parts(
                index,
                meta.locator,
                meta.store,
                &plan_view,
                &mut chosen,
                true,
            )?;
            *nsampled = nchosen as c_int;
            let (mut represented_rows, mut granules, mut full_granules) = (0u64, 0u64, 0u64);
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
            let (mut k, mut g) = (0usize, 0u32);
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
            sample_unheld(index, &chosen[..nchosen], &at, ncols, &mut unheld)?;
            let Some((fv_ptr, v_cols, v_parts, v_samp)) = card_view_alloc(
                ncols as u32,
                plan.npartitions as u32,
                nsample,
                card_cx,
                meta.relid,
            ) else {
                return Ok(ptr::null_mut());
            };
            let fv = &mut *fv_ptr;
            fv.nchosen = nchosen as u32;
            fv.granules = granules as u32;
            fv.stride = stride;
            fv.live = live;
            fv.represented_rows = represented_rows;
            let _ = copy_chosen_parts(fv, &chosen[..nchosen], ncols);
            fv.view.total_live_rows = live;
            fv.view.total_granules = full_granules;
            fv.view.total_bytes = column_bytes(plan, &chosen[..nchosen]);
            fv.view.ncols = ncols as u32;
            fv.view.nparts = plan.npartitions as u32;
            fv.view.nfiles = total_parts;
            fv.view.n_sample = nsample;
            fv.view.has_l0 = has_l0;
            for (i, e) in plan_view.partitions().iter().enumerate() {
                let timed = meta.timed && partentry_bounds_time0(e);
                *v_parts.add(i) = CSiftCardPartition {
                    rows: e.total_rows.saturating_sub(e.total_dead),
                    lo: if timed { e.time_min[0] } else { i64::MIN },
                    hi: if timed { e.time_max[0] } else { i64::MAX },
                };
            }
            fv.all_parts = (nchosen as u32) == total_parts && !has_l0;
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
                fv.joints.as_mut_ptr(),
            );
            fv.view.n_joints = nj;
            fv.view.joints = if nj > 0 {
                fv.joints.as_ptr().cast()
            } else {
                ptr::null()
            };
            let rep_f = (represented_rows as f64).max(1.0);
            for (c, &unh) in unheld.iter().enumerate().take(ncols) {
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
                    ((unh * f64::from(stride) * (live as f64) / rep_f) as u64).min(live);
            }
            Ok(ptr::addr_of_mut!(fv.view))
        })();
        drop(old_mcxt);
        let del = call_eb(|eb| {
            let _ = sift_host_pg_mcxt_delete(work, eb);
        });
        let v = res?;
        del?;
        Ok(v)
    }
}
pub unsafe extern "C" fn sift_f2_card_build_full(
    rel: *mut HostRel,
    is_table: bool,
    plan: *const CSiftPlanSnapshot,
    card_cx: *mut HostMemCtx,
    schema_hash_out: *mut u32,
) -> *mut CF2CardView {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let mut meta = CF2ScanRelMeta::default();
            if !call_eb(|eb| sift_pg_scan_rel_meta(rel, is_table, &mut meta, eb))? {
                return Ok(());
            }
            sift_pg_base::guard::write_opt(schema_hash_out, meta.schema_hash);
            if meta.ncols <= 0 || meta.ncols > SIFT_COL_SYNOPSIS_MAX_COLS as i32 {
                return Ok(());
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
            )?;
            if v.is_null() {
                return Ok(());
            }
            let fv = &mut *v.cast::<CF2CardView>();
            fv.is_table = is_table;
            for c in 0..fv.view.ncols {
                sift_f2_card_ensure_col(v, c);
            }
            *out = ptr::from_mut(fv);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_agg_card_view(
    relid: u32,
    is_table: bool,
) -> *const SiftCardStatsView {
    unsafe {
        pg_global::result_out(ptr::null(), |result| {
            let mut memo_plan = 0u64;
            let mut cx: *mut HostMemCtx = ptr::null_mut();
            call_eb(|eb| {
                let _ = sift_rs_col_plan_memo(&mut memo_plan, ptr::addr_of_mut!(cx), eb);
            })?;
            let mut cat = leaf::primitives::Catalog230::default();
            let _ = call_eb(|eb| cat.call(eb));
            let (inval, cid, leaf_plan) = (cat.value0, cat.oid0, cat.value4);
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
                    *result = v;
                    return Ok(());
                }
            }
            let rel = call_eb(|eb| ScanRelation::Relation.open(relid, eb))?;
            let body = (|| -> Result<*const SiftCardStatsView, sift_host::SiftError> {
                let mut meta = CF2ScanRelMeta::default();
                if !call_eb(|eb| sift_pg_scan_rel_meta(rel.cast(), is_table, &mut meta, eb))? {
                    return Ok(ptr::null());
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
                    return Ok(syn_view);
                }
                let mut pc = leaf::preaggregate::PlanCacheGetPlan {
                    arg0: rel.cast(),
                    ..Default::default()
                };
                sift_pg_base::pg::error::pg_try(|eb| pc.call(eb))?;
                let mut plan_ptr = pc.arg0.cast::<CSiftPlanSnapshot>();
                let mut pts = leaf::preaggregate::PlanTailStats::new(
                    rel.cast(),
                    ptr::addr_of_mut!(plan_ptr).cast(),
                    target_cx.cast(),
                );
                let has_l0 =
                    sift_pg_base::pg::error::pg_try(|eb| pts.call(eb)).map(|()| pts.flag0)?;
                let mut cached_p: *mut c_void = plan_ptr.cast();
                let mut cached = call_eb(|eb| {
                    if leaf::preaggregate::plan_card_get(&mut cached_p, eb).is_ok() {
                        cached_p.cast::<SiftCardStatsView>()
                    } else {
                        ptr::null_mut()
                    }
                })
                .unwrap_or(ptr::null_mut());
                let plan = &mut *plan_ptr;
                if leaf_plan == 0 || plan.checked_plan != leaf_plan {
                    sift_pg_sf_stat_op(2, SIFT_STAT_LEAF_CHECKED, 1, 0);
                    plan.checked_plan = leaf_plan;
                }
                let mut built_flag = false;
                let built = call_eb(|eb| {
                    leaf::preaggregate::plan_card_built(
                        plan_ptr.cast(),
                        meta.schema_hash,
                        &mut built_flag,
                        eb,
                    ) == sift_abi::SiftStatus::Ok
                        && built_flag
                })
                .unwrap_or(false);
                if !built || cached.as_ref().is_some_and(|c| c.has_l0 != has_l0) {
                    let mut card_cx: *mut HostMemCtx = ptr::null_mut();
                    let mut sampled = [CSiftPlanCardPart::default(); SIFT_AGG_CARD_PARTS];
                    let mut nsampled: c_int = 0;
                    let mut view: *mut SiftCardStatsView = ptr::null_mut();
                    if plan.total_rows > plan.total_dead {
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
                            plan_ptr.cast(),
                            has_l0,
                            &mut shm_key,
                        );
                        let mut cc = leaf::primitives::CacheCreateContextIn {
                            arg1: c"sift cache card stats".as_ptr().cast_mut().cast(),
                            ..Default::default()
                        };
                        sift_pg_base::pg::error::pg_try(|eb| cc.call(eb))?;
                        card_cx = cc.arg0.cast();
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
                                plan_ptr.cast(),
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
                                    plan,
                                    has_l0,
                                    card_cx,
                                    sampled.as_mut_ptr(),
                                    &mut nsampled,
                                )?;
                                (*view.cast::<CF2CardView>()).is_table = is_table;
                            }
                            if can_shm {
                                let fv = &mut *view.cast::<CF2CardView>();
                                fv.has_shm_key = true;
                                fv.shm_key = shm_key;
                                card_shm_store_impl(
                                    rel.cast(),
                                    &shm_key,
                                    ptr::from_ref(fv).cast(),
                                    sampled.as_ptr(),
                                    nsampled,
                                );
                            }
                            sift_pg_sf_stat_op(2, SIFT_STAT_LEAF_BUILT, 1, 0);
                        }
                    }
                    let mut put = leaf::preaggregate::PlanCardPut::new(
                        meta.schema_hash,
                        nsampled,
                        plan_ptr.cast(),
                        view.cast(),
                        card_cx.cast(),
                        sampled.as_mut_ptr().cast(),
                    );
                    sift_pg_base::pg::error::pg_try(|eb| put.call(eb))?;
                }
                let mut cached_p: *mut c_void = plan_ptr.cast();
                cached = call_eb(|eb| {
                    if leaf::preaggregate::plan_card_get(&mut cached_p, eb).is_ok() {
                        cached_p.cast::<SiftCardStatsView>()
                    } else {
                        ptr::null_mut()
                    }
                })
                .unwrap_or(ptr::null_mut());
                if !cx.is_null() {
                    CARD_VIEW_MEMO.with(|m| {
                        m.borrow_mut()
                            .map
                            .insert((relid, is_table), (inval, cid, cached as usize));
                    });
                }
                Ok(cached)
            })();
            let close_res = call_eb(|eb| ScanRelation::Relation.close(rel.cast(), true, eb));
            *result = body?;
            close_res?;
            Ok(())
        })
    }
}
