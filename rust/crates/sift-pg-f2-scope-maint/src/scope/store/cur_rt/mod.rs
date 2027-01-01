use super::INVALID_BLOCK_NUMBER;
use super::absorb_rt::sift_pg_f2_store_open;
use super::cur_twohop::resolve_stamps;
use super::impact_members::sift_f2s_sorted_members;
use super::mem_replace::sift_f2s_mem_map;
use super::mem_replace::{translate, translate_stored};
use super::open::{CScopeLayoutFull, sift_f2_scope_layout, sift_f2s_reads_leaf, sift_f2s_storage_cfg};
use super::ops_api::sift_f2s_mem_open;
use super::pack_open::CSiftManifestScopeRef;
#[cfg(feature = "testing")]
use super::pg_leaf::debug1_str;
use super::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use super::scan_storage::CSiftScopeStorage;
use super::slot_abi::CPlanSnapshot;
use super::structs::CScopeParts;
use super::twohop_rt::probe_edited;
use super::v3_rt::sift_pg_pairs_multiset;
use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::f2::cube::route_api::sift_scope_member_keys_exact;
use crate::scope::store::Phase;
use crate::scope::store::cfg::api::{sift_f2s_cfg, sift_f2s_index_attrs};
use crate::scope::store::cfg::maps::{kept, sift_f2s_map_reads};
use crate::scope::store::cfg::structs::{
    CF2Store, CScopeCfgFull, sift_pg_f2_delta_attnum, sift_pg_scope_spec_at, sift_pg_store_is_table,
};
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::cow::api::sift_f2_scope_open_ref;
use crate::scope::store::list::meas_rt::sift_f2s_list_reads;
use crate::scope::store::pg::derived_relations::request_refresh_for_edits;
use crate::scope::store::pg::fact_table::FactTable;
use crate::scope::store::pg::phase_stats::note_fallback;
use crate::scope::store::pg::{
    sift_pg_plan_cache_get, sift_pg_plan_ensure_inputs, sift_pg_w5b_bms_to_bloom, sift_pg_w5b_deltas_clear_ex,
    sift_pg_w5b_rel_is_scope_am, sift_pg_w5b_scope_changed, sift_pg_w5b_scope_stamp_key_of,
};
use crate::scope::store::rt::scope_part_at;
use crate::scope::store::types::{CGenMap, sift_pg_rel_locator_copy};
use crate::shared::SiftConnKeysC;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, HostSnap};
use sift_f2_scope_store::cur_twohop_exec::{JournalStamps, SCOPE_JOURNALS, filter_unkept_edits};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::RegisteredSnap;
pub mod pair_currency;
pub use self::pair_currency::*;
pub(super) use crate::abi::consts::SIFT_CONN_OVERFLOW;
pub(super) use crate::f2::consts::{SIFT_SCOPE_DUE_PAIR_EDITS, SIFT_SMETA_CODED_MEM, SIFT_SMETA_L2_ONLY};
pub(super) use crate::f2::scope::common::{
    SIFT_CONN_OK, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_PREBUILT, SIFT_SMETA_MULTISET,
    SIFT_SMETA_OPEN_LAZY_TOPK,
};
use crate::host::{sift_conn_keys_free, sift_mem_budget_bytes};
use crate::scope::store::rt::{
    sift_pg_horizon_vac_begin as sift_pg_w4_horizon_begin, sift_pg_horizon_vac_end as sift_pg_w4_horizon_end,
    sift_pg_w6a_scope_take, sift_pg_w6b_mcxt_set_parent as sift_pg_w5b_mcxt_reparent,
    sift_pg_w6b_top_xact_mcxt as sift_pg_w5b_top_xact_cx,
};
#[inline]
pub(super) fn sift_pg_w5b_maint_mem_cap() -> u32 {
    sift_mem_budget_bytes(sift_pg_base::pg::BudgetKind::MAINT_MEM.as_raw(), 1, 64).min(super::MAX_ALLOC_SIZE / 64)
        as u32
}
#[inline]
pub(super) unsafe fn sift_pg_w5b_scope_take(
    rel: &HostRel,
    ord: i32,
    snap: &sift_abi::HostSnap,
    st: &mut JournalStamps,
    why_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_w6a_scope_take(rel, ord, Some(snap), st.as_mut_ptr().cast(), why_out) }
}
use super::pack_open::sift_f2_scope_ref as sift_pg_w4_scope_ref;
use crate::f2::cube::api_io::sift_scope_dirty_fast;
use sift_pg_plan_cache_get as sift_pg_w4_plan_cache_get;
use sift_pg_plan_ensure_inputs as sift_pg_w5b_plan_ensure_inputs;
pub(super) unsafe fn object_flagged(
    rel: &HostRel,
    ord: i32,
    flag: u8,
    m: &mut SiftScopeMetaC,
    open_flags: u32,
) -> bool {
    let (mut refs, mut n) = (ptr::null_mut::<CSiftManifestScopeRef>(), 0i32);
    unsafe {
        crate::pg_result(rel.as_ptr(), || {
            crate::scope::store::types::sift_pg_manifest_read_scopes(rel, &mut refs, &mut n)
        })
    };
    for r in unsafe { opt_slice(refs, n.max(0) as usize) } {
        if i32::from(r.scope_ord) == ord && (r.flags & flag) != 0 {
            unsafe { sift_f2_scope_open_ref(rel, r, core::ptr::from_mut(m).cast(), open_flags) };
            return true;
        }
    }
    false
}
pub(crate) unsafe fn sift_f2s_object(rel: &HostRel, ord: i32, m: &mut SiftScopeMetaC, open_flags: u32) -> bool {
    unsafe { object_flagged(rel, ord, SIFT_SCOPEREF_ACTIVE, m, open_flags) }
}
pub(crate) unsafe fn sift_f2s_prebuilt(rel: &HostRel, ord: i32, m: &mut SiftScopeMetaC) -> bool {
    unsafe { object_flagged(rel, ord, SIFT_SCOPEREF_PREBUILT, m, 0) }
}
pub(crate) unsafe fn sift_f2s_meta_map(m: &SiftScopeMetaC, gm: &mut CGenMap) {
    unsafe {
        let np = m.hdr.nparts;
        gm.init(np);
        for e in 0..np {
            let pg = scope_part_at(m, e).part_gen;
            if pg != 0 && gm.find(pg).is_none() {
                gm.insert(pg, e);
            }
        }
    }
}
pub(super) unsafe fn parts_match(
    rel: &HostRel,
    plan: &CPlanSnapshot,
    m: &SiftScopeMetaC,
    snap: &sift_abi::HostSnap,
    settled: bool,
) -> bool {
    unsafe {
        let xmin = sift_pg_vis_snap_xmin(snap.as_ptr());
        let mut gm = CGenMap { gen_arr: ptr::null_mut(), val_arr: ptr::null_mut(), mask: 0, _pad: 0 };
        sift_f2s_meta_map(m, &mut gm);
        let named: u32 = if gm.gen_arr.is_null() {
            0
        } else {
            (0..=gm.mask as usize).filter(|&i| { *gm.gen_arr.add(i) } != 0).count() as u32
        };
        let mut found = 0u32;
        for k in 0..plan.npartitions() {
            if settled {
                if !plan.has_tails() {
                    return false;
                }
                let tail = &plan.tails()[k];
                if tail.l0_head != INVALID_BLOCK_NUMBER || tail.pd_head != INVALID_BLOCK_NUMBER {
                    return false;
                }
            }
            let Ok(flow) = plan.visit_parts(rel, k, |pd| {
                let at_wm = (m.hdr.flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
                if !settled && !at_wm {
                    return core::ops::ControlFlow::Continue(());
                }
                if gm.find(pd.part_gen).is_none() {
                    return core::ops::ControlFlow::Break(());
                }
                if settled && !sift_pg_vis_part_inserts_settled(core::ptr::from_ref(pd).cast(), xmin) {
                    return core::ops::ControlFlow::Break(());
                }
                found += 1;
                core::ops::ControlFlow::Continue(())
            }) else {
                return false;
            };
            if flow.is_break() {
                return false;
            }
        }
        found == named
    }
}
pub(crate) unsafe fn sift_f2s_named_rows(rel: &HostRel, plan_ptr: &CPlanSnapshot, m: &SiftScopeMetaC) -> u64 {
    unsafe {
        let plan = plan_ptr;
        let mut gm = CGenMap { gen_arr: ptr::null_mut(), val_arr: ptr::null_mut(), mask: 0, _pad: 0 };
        sift_f2s_meta_map(m, &mut gm);
        let mut rows = 0u64;
        for k in 0..plan.npartitions() {
            let _ = crate::pg_result_val(rel.as_ptr().cast::<sift_abi::HostRel>().as_ref(), || {
                plan.visit_parts(rel, k, |pd| {
                    if gm.find(pd.part_gen).is_some() {
                        rows += pd.nrows;
                    }
                    core::ops::ControlFlow::Continue::<()>(())
                })
            });
        }
        rows
    }
}
#[inline]
pub(super) fn cd_att_bit(att: i16) -> u64 {
    if att <= 0 { 0 } else { 1u64 << ((att as u32) & 63) }
}
pub(crate) unsafe fn sift_f2s_read_bloom(
    rel: Option<&HostRel>,
    store_ptr: &CF2Store,
    sc_ptr: &CScopeCfgFull,
    layout: *const CScopeLayoutFull,
) -> u64 {
    let sc = sc_ptr;
    if !sc.owner.is_null() {
        return unsafe {
            sift_pg_w5b_bms_to_bloom(
                sift_f2s_index_attrs(
                    rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                    core::ptr::from_ref(store_ptr).cast(),
                    core::ptr::from_ref(sc_ptr).cast(),
                )
                .cast(),
            )
        };
    }
    let store = store_ptr;
    let is_tbl = unsafe { sift_pg_store_is_table(core::ptr::from_ref(store_ptr).cast()) };
    let mut bloom = 0u64;
    for l in 0..store.ncols {
        let reads = if is_tbl {
            l == sc.member_leaf
                || l == sc.time_leaf
                || unsafe { kept(store, sc.spec, l) }
                || unsafe { sift_f2s_map_reads(store, sc, l) }
                || unsafe { sift_f2s_list_reads(store, sc, l) }
        } else {
            unsafe { sift_f2s_reads_leaf(store_ptr, sc, layout.as_ref(), l) }
        };
        if reads {
            bloom |= cd_att_bit(unsafe { sift_pg_f2_delta_attnum(core::ptr::from_ref(store_ptr).cast(), l) });
        }
    }
    bloom
}
pub(crate) unsafe fn sift_f2s_table_deltas_clear(rel: &HostRel, store: &CF2Store, cfg: &CScopeCfgFull) -> bool {
    unsafe {
        let bloom = sift_f2s_read_bloom(Some(rel), store, cfg, ptr::null());
        let mut clear = false;
        crate::pg_result(rel.as_ptr(), || sift_pg_w5b_deltas_clear_ex(Some(rel), 0, bloom, false, &mut clear));
        clear
    }
}
pub(crate) unsafe fn sift_f2s_cfg_deltas_clear(
    rel: Option<&HostRel>,
    store: &CF2Store,
    cfg: &CScopeCfgFull,
    layout: *const CScopeLayoutFull,
    version: u64,
) -> bool {
    unsafe {
        let bloom = sift_f2s_read_bloom(rel, store, cfg, layout);
        let mut clear = false;
        crate::pg_result(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), || {
            sift_pg_w5b_deltas_clear_ex(rel, version, bloom, true, &mut clear)
        });
        clear
    }
}
pub(crate) unsafe fn sift_f2s_deltas_clear(rel: &HostRel, store: &CF2Store, ord: i32, version: u64) -> bool {
    unsafe {
        let mut plan = ptr::null();
        crate::pg_result(rel.as_ptr(), || sift_pg_w4_plan_cache_get(Some(rel), &mut plan));
        let mut l: CScopeLayoutFull = sift_pg_base::zero::FromZeros::new_zeroed();
        let layout = if !sift_pg_w4_scope_ref(plan, ord).is_null() && sift_f2_scope_layout(Some(rel), ord, &mut l) {
            &raw const l
        } else {
            ptr::null()
        };
        let mut sc = CScopeCfgFull::default();
        sift_f2s_cfg(rel, &*core::ptr::from_ref(store).cast(), ord, (&raw mut sc).cast());
        sift_f2s_cfg_deltas_clear(Some(rel), store, &sc, &*layout, version)
    }
}
pub(crate) unsafe fn sift_f2s_route_deltas_clear(
    rel: &HostRel,
    store: &CF2Store,
    cfg: &CScopeCfgFull,
    with_time: bool,
    version: u64,
) -> bool {
    unsafe {
        let mut bms = ptr::null_mut();
        crate::pg_try_fn(rel.as_ptr().cast(), || {
            crate::scope::store::cfg::maps::sift_rs_f2b_cfg_attrs(
                rel.as_ptr().cast(),
                &*core::ptr::from_ref(store).cast(),
                &*core::ptr::from_ref(cfg).cast(),
                true,
                with_time,
                &mut bms,
            )
        });
        let bloom = sift_pg_w5b_bms_to_bloom(bms.cast());
        let mut clear = false;
        crate::pg_result(rel.as_ptr(), || sift_pg_w5b_deltas_clear_ex(Some(rel), version, bloom, true, &mut clear));
        clear
    }
}
pub(crate) unsafe fn sift_f2s_delta_only(
    base: *mut sift_abi::HostRel,
    index: *mut HostRel,
    meta: *const SiftScopeMetaC,
    mut plan: *const CPlanSnapshot,
) -> bool {
    Phase::ScopeDeltaOnly.visit();
    let mut store_raw = ptr::null_mut();
    let snap = unsafe {
        crate::pg_result_val(base.cast::<sift_abi::HostRel>().as_ref(), || {
            sift_pg_f2_store_open(base.cast::<sift_abi::HostRel>().as_ref(), &mut store_raw)?;
            let snap = RegisteredSnap::fresh()?;
            sift_pg_w5b_plan_ensure_inputs(base, &mut plan)?;
            Ok(snap)
        })
    };
    let pl = unsafe { &*plan };
    let mut deltas = false;
    for i in 0..pl.npartitions() {
        deltas |= pl.tails()[i].has_col_delta;
        let Ok(flow) = pl.visit_parts(unsafe { &*base }, i, |d| {
            if d.dv_blk != INVALID_BLOCK_NUMBER {
                core::ops::ControlFlow::Break(())
            } else {
                core::ops::ControlFlow::Continue(())
            }
        }) else {
            return false;
        };
        if flow.is_break() {
            return false;
        }
    }
    if !deltas
        || (!meta.is_null()
            && !snap.is_some_and(|snap| unsafe { parts_match(&*base, pl, &*meta, &*snap.as_ptr(), true) }))
    {
        return false;
    }
    if meta.is_null() {
        return true;
    }
    let storage = CSiftScopeStorage::new(base.cast(), index.cast());
    let mut cfg: CScopeCfgFull = sift_pg_base::zero::FromZeros::new_zeroed();
    unsafe {
        sift_f2s_storage_cfg(&storage, store_raw.cast(), 0, &mut cfg);
        sift_f2s_cfg_deltas_clear(
            base.cast::<sift_abi::HostRel>().as_ref(),
            &*store_raw.cast(),
            &cfg,
            ptr::null(),
            pl.manifest_version,
        )
    }
}
#[inline]
pub(super) unsafe fn meta_part_gen(m: &SiftScopeMetaC) -> u64 {
    unsafe {
        let reader = m.chunk_reader.cast::<CScopeChunkReader>();
        if reader.is_null() { 0 } else { (*(*reader).part).hdr().part_gen }
    }
}
fn journal_count(rel: &HostRel, ord: i32) -> usize {
    let spec = unsafe { crate::scope::store::cfg::structs::sift_pg_scope_spec_at(&*rel.as_ptr(), ord) };
    let count = unsafe { crate::scope::store::rt::sift_pg_scope_njournals(spec.cast()) };
    (count as usize).min(SCOPE_JOURNALS)
}

pub(crate) struct PairJournal<'a> {
    rel: &'a HostRel,
    ord: i32,
    meta: &'a SiftScopeMetaC,
    snap: &'a HostSnap,
}

impl<'a> PairJournal<'a> {
    /// The open metadata and ordinal must belong to this relation for the entire read.
    pub(crate) unsafe fn new(rel: &'a HostRel, ord: i32, meta: &'a SiftScopeMetaC, snap: &'a HostSnap) -> Self {
        Self { rel, ord, meta, snap }
    }
    fn stamps(&self) -> JournalStamps {
        let mut loc = CRelFileLocator::default();
        unsafe {
            sift_pg_rel_locator_copy(self.rel.as_ptr(), &mut loc);
            resolve_stamps(loc, meta_part_gen(self.meta), &self.meta.hdr.stamps[..journal_count(self.rel, self.ord)])
        }
    }
    fn changes(
        &self,
        cap: u32,
        keys: &[i64],
        km: Option<&mut sift_pg_base::abi::engine::CSiftKeyMap>,
        changed: &mut SiftConnKeysC,
    ) -> i32 {
        unsafe {
            let stamp = self.stamps();
            let (rel, ord, snap) = (self.rel.as_ptr(), self.ord, self.snap.as_ptr());
            let tags = !sift_pg_w5b_scope_stamp_key_of(rel, ord);
            let mut why = 0i32;
            crate::pg_result(rel, || {
                sift_pg_w5b_scope_changed(
                    &*rel,
                    ord,
                    stamp.as_flattened().as_ptr(),
                    &*snap,
                    cap,
                    if !keys.is_empty() && tags { keys.as_ptr() } else { ptr::null() },
                    keys.len() as u32,
                    km.map_or(ptr::null_mut(), |map| ptr::from_mut(map)),
                    changed,
                    &mut why,
                )
            });
            why
        }
    }
}
pub(crate) unsafe fn sift_f2s_all_pair_edits(p: &CScopeParts, ch: &mut SiftConnKeysC) -> bool {
    unsafe {
        let sc = p.cfg();
        let rel = if !sc.owner.is_null() { sc.owner } else { p.rel.cast() };
        let journal = PairJournal::new(&*rel.cast(), sc.ord, &*p.meta, &*p.snap);
        journal.changes(SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, &[], None, ch) == SIFT_CONN_OK
            && crate::pg_result_val(None, || translate(sc, ch, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS))
    }
}
#[derive(Debug)]
pub struct SiftF2sPairEditsArgs {
    pub rel: *mut HostRel,
    pub ord: i32,
    pub m: *const SiftScopeMetaC,
    pub snap: *mut sift_abi::HostSnap,
    pub keys: *const i64,
    pub nkeys: u32,
    pub km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub out: *mut *mut i64,
    pub nout: *mut u32,
}
pub unsafe fn sift_f2s_pair_edits(
    SiftF2sPairEditsArgs { rel, ord, m, snap, keys, nkeys, km, out, nout }: SiftF2sPairEditsArgs,
) -> bool {
    unsafe {
        *out = ptr::null_mut();
        *nout = 0;
        let mut ch = SiftConnKeysC::default();
        let journal = PairJournal::new(&*rel, ord, &*m, &*snap);
        let why =
            journal.changes(SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, opt_slice(keys, nkeys as usize), km.as_mut(), &mut ch);
        if why != SIFT_CONN_OK {
            note_fallback(if why == SIFT_CONN_OVERFLOW {
                c"pair edit limit exceeded"
            } else {
                core::ffi::CStr::from_ptr(crate::host::sift_conn_why_name(why))
            });
            if why == SIFT_CONN_OVERFLOW {
                crate::pg_result(rel, || request_refresh_for_edits(&*rel, false));
            }
            return false;
        }
        let keys = opt_slice_mut(ch.keys, ch.n as usize);
        let kept = (!ch.kept.is_null()).then(|| opt_slice(ch.kept, ch.n as usize));
        let n = filter_unkept_edits(keys, kept, nkeys) as u32;
        if n >= SIFT_SCOPE_DUE_PAIR_EDITS {
            if sift_pg_w5b_rel_is_scope_am(rel) && journal.current(false).0 {
                return true;
            }
            crate::pg_result(rel, || request_refresh_for_edits(&*rel, false));
        }
        if n > 0 && sift_pg_pairs_multiset(&*rel.cast(), &*sift_pg_scope_spec_at(sift_pg_base::pg::held(rel), ord).cast()) {
            return false;
        }
        *out = if n > 0 { ch.keys } else { ptr::null_mut() };
        *nout = n;
        true
    }
}
pub unsafe fn sift_f2s_pairs_unchanged(
    rel: *mut HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    let (mut none, mut n) = (ptr::null_mut::<i64>(), 0u32);
    unsafe {
        sift_f2s_pair_edits(SiftF2sPairEditsArgs {
            rel,
            ord,
            m,
            snap,
            keys: ptr::null(),
            nkeys: 0,
            km: ptr::null_mut(),
            out: &mut none,
            nout: &mut n,
        }) && n == 0
    }
}
pub unsafe fn sift_f2s_pairs_unchanged_stamps(
    rel: *mut HostRel,
    ord: i32,
    stamps: *const u8,
    summary_gen: u64,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    let mut loc = CRelFileLocator::default();
    let mut ch = SiftConnKeysC::default();
    let mut why = 0i32;
    unsafe {
        sift_pg_rel_locator_copy(rel, &mut loc);
        let meta = opt_slice(stamps.cast::<[u8; 24]>(), journal_count(&*rel, ord));
        let stamp = resolve_stamps(loc, summary_gen, meta);
        crate::pg_result(rel, || {
            sift_pg_w5b_scope_changed(
                &*rel,
                ord,
                stamp.as_flattened().as_ptr(),
                &*snap,
                SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
                ptr::null(),
                0,
                ptr::null_mut(),
                &mut ch,
                &mut why,
            )
        });
    }
    why == SIFT_CONN_OK && ch.n == 0
}
impl PairJournal<'_> {
    fn changed_pairs(
        &self,
        ch: &mut SiftConnKeysC,
        allow_write: bool,
    ) -> Result<*mut SiftScopePairMapC, &'static core::ffi::CStr> {
        unsafe {
            let owner = self.rel.as_ptr();
            let fact = crate::pg_result_val(owner.cast::<sift_abi::HostRel>().as_ref(), || FactTable::of(self.rel));
            let (heap, ord, old, snap) = (fact.as_ptr(), self.ord, self.meta, self.snap.as_ptr());
            if old.pair_ckpt_v2.len() == 0 && old.member_keys.len() == 0 {
                return Err(c"missing_pair_checkpoint");
            }
            if (old.hdr.flags & SIFT_SMETA_MULTISET) != 0 && !sift_scope_member_keys_exact(old) {
                return Err(c"multiset_inexact_ckpt");
            }
            let spec = sift_pg_scope_spec_at(sift_pg_base::pg::held(owner.cast::<sift_abi::HostRel>()), ord);
            let mut cfg: CScopeCfgFull = sift_pg_base::zero::FromZeros::new_zeroed();
            cfg.owner = owner.cast();
            cfg.spec = spec;
            let mut p: CScopeParts = sift_pg_base::zero::FromZeros::new_zeroed();
            p.snap = snap;
            p.heap = heap;
            p.km = crate::pg_result_val(owner.cast::<sift_abi::HostRel>().as_ref(), || {
                super::pairs_rt::key_map(heap, owner.cast(), &*spec, allow_write)
            });
            let (mut codes, mut ncodes) = (ptr::null_mut::<i64>(), 0u32);
            if (old.hdr.flags & SIFT_SMETA_CODED_MEM) != 0 {
                cfg.mem =
                    sift_f2s_mem_open(&*heap, &*owner.cast::<sift_abi::HostRel>(), ptr::null_mut(), &cfg, false).cast();
                if cfg.mem.is_null() || sift_f2s_mem_map(cfg.mem.cast()).is_null() {
                    return Err(c"coded_member_no_store");
                }
                let words = crate::pg_result_val(owner.cast::<sift_abi::HostRel>().as_ref(), || {
                    super::state::alloc_copy_host(sift_pg_base::guard::opt_slice(ch.keys, ch.n as usize))
                });
                let nwords = sift_f2s_sorted_members(opt_slice_mut(words, ch.n as usize), ch.n);
                let mut all_stored = false;
                let mut result = SiftConnKeysC::default();
                let translated = crate::pg_result_val(None, || {
                    translate_stored(
                        &cfg,
                        sift_pg_base::guard::opt_slice(words, nwords as usize),
                        &mut result,
                        sift_pg_w5b_maint_mem_cap(),
                        &mut all_stored,
                    )
                });
                (codes, ncodes) = (result.keys, result.n);
                sift_pg_base::guard::free_opt(words);
                if !translated {
                    return Err(c"coded_member_limit");
                }
                if !all_stored {
                    sift_pg_base::guard::free_opt(codes);
                    return Err(c"coded_member_unmapped");
                }
                p.pair_changed.set(codes);
                p.npair_changed.set(ncodes);
            } else {
                ch.n = sift_f2s_sorted_members(opt_slice_mut(ch.keys, ch.n as usize), ch.n);
                p.pair_changed.set(ch.keys);
                p.npair_changed.set(ch.n);
            }
            p.bind_cfg(&cfg);
            let edits = crate::pg_result_val(p.rel.cast::<sift_abi::HostRel>().as_ref(), || probe_edited(&p));
            if edits.is_null() {
                sift_pg_base::guard::free_opt(codes);
                return Err(c"no_probe_index");
            }
            if !codes.is_null() {
                sift_host_free(ch.keys);
                ch.keys = codes;
                ch.n = ncodes;
            }
            let mut any_dirty = false;
            let mut rest = sift_pg_base::guard::opt_slice(ch.keys, ch.n as usize);
            let mut step = 1usize;
            while !rest.is_empty() {
                let (batch, tail) = rest.split_at(rest.len().min(step));
                let mut dirty = ptr::null_mut();
                if sift_scope_dirty_fast(old, edits, batch.as_ptr(), batch.len() as u32, &mut dirty) != 0 {
                    any_dirty = true;
                    break;
                }
                rest = tail;
                step = step.saturating_mul(4);
            }
            if !any_dirty {
                ch.n = 0;
            }
            Ok(edits)
        }
    }
}
