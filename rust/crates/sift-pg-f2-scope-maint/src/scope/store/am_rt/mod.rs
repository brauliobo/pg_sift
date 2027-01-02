pub mod summary_maintenance;
pub use self::summary_maintenance::*;
pub(super) use super::INVALID_BLOCK_NUMBER;
pub(super) use super::absorb_rt::sift_pg_f2_store_open;
pub(super) use super::build_rt::{ScopeBuild, sift_f2s_prepare_table_build};
pub(super) use super::cur_rt::{PairJournal, sift_f2s_delta_only, sift_f2s_named_rows, sift_f2s_pairs_unchanged};
use super::cur_twohop::SCOPE_ROOT_CACHE;
use super::delta::journal::journal_header;
pub(super) use super::io_api::sift_scope_plan_synopsis_read_meta_rs;
pub(super) use super::open::sift_f2s_storage_cfg;
pub(super) use super::ops_api::sift_f2s_mem_open;
pub(super) use super::pack_open::CSiftManifestScopeRef;
pub(super) use super::pg_leaf::{sift_host_current_mcxt, sift_pg_col_meta_read_tail, sift_pg_mcxt_create};
pub(super) use super::slot_abi::CPlanSnapshot;
pub(super) use super::storage_api::sift_scope_storage_open;
pub(super) use crate::f2::cube::abi::SiftScopeMetaC;
pub(super) use crate::f2::cube::route_api::object::sift_scope_meta_close;
pub(super) use crate::f2::scope::common::SIFT_CONN_OK;
pub(super) use crate::scope::store::abi::*;
use sift_pg_base::pg::RelFields as _;

pub(super) use crate::scope::store::cfg::api::{sift_f2s_cfg_options_rs, sift_f2s_predicate_col};
pub(super) use crate::scope::store::cfg::structs::CScopeCfgFull;
pub(super) use crate::scope::store::cow::api::sift_scope_cow_needs_repack;
use crate::scope::store::pg::derived_relations::{start_scope_build, validate_journals};
use crate::scope::store::pg::pg_try_copy;
use crate::scope::store::pg::probe::input_locks::InputLocks;
pub(super) use crate::scope::store::rt::*;
pub(super) use crate::scope::store::types::CManifestRead;
pub(super) use crate::scope::store::unnamed::{mark_published, sift_f2s_par_bg_workers};
pub(super) use crate::shared::SiftPartDesc;
pub(super) use core::cell::RefCell;
pub(super) use core::ffi::c_void;
pub(super) use core::ptr;
pub(super) use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_pg_base::pg::RegisteredSnap;
pub(super) use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
pub(super) use std::collections::HashMap;
#[inline]
pub(super) fn summary_ref(record: &SiftDerivedRecord) -> CSiftManifestScopeRef {
    CSiftManifestScopeRef {
        scope_ord: 0,
        flags: SIFT_SCOPEREF_ACTIVE,
        pad: 0,
        header_blk: record.part.header_blk,
        meta_gen: record.part.part_gen,
    }
}
#[inline]
pub(super) fn read_col_meta_eb(
    rel: &sift_abi::HostRel,
    meta: &mut SiftColMetaPageData,
) -> Result<(), sift_host::SiftError> {
    let mut tlen = 0usize;
    unsafe { sift_pg_col_meta_read_tail(rel, ptr::null_mut(), 0, &mut tlen, core::ptr::from_mut(meta).cast()) }
}
#[inline]
pub(super) fn read_col_meta(rel: &sift_abi::HostRel) -> SiftColMetaPageData {
    unsafe {
        let mut meta: SiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
        crate::pg_result(rel.as_ptr(), || read_col_meta_eb(rel, &mut meta));
        meta
    }
}
#[inline]
pub(super) fn delete_mcxt(rel: &sift_abi::HostRel, cx: &sift_abi::HostMemCtx) {
    unsafe { crate::pg_result(rel.as_ptr(), || host_mcxt_delete(cx.as_ptr())) };
}
fn cached_scope_root(
    index: &sift_abi::HostRel,
    meta: &SiftColMetaPageData,
) -> Result<(SiftDerivedLinkHeader, Option<SiftDerivedRecord>), sift_host::SiftError> {
    let loc = index.locator();
    let blk = meta.derived_link_blk;
    let links = meta.nderived_links;
    let generation = meta.derived_link_gen;
    if let Some(entry) = SCOPE_ROOT_CACHE.with(|c| c.borrow().lookup(loc, blk, links, generation)) {
        return Ok(entry);
    }
    let mut header = SiftDerivedLinkHeader::default();
    let mut root: SiftDerivedRecord = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut found = false;
    unsafe { sift_pg_w6a_derived_scope_root(index.as_ptr(), meta, &mut header, &mut root, &mut found)? };
    let record = found.then_some(root);
    SCOPE_ROOT_CACHE.with(|c| c.borrow_mut().insert(loc, blk, links, generation, header, record));
    Ok((header, record))
}
#[derive(Copy, Clone)]
pub(super) struct AmRefMemoEntry {
    inval: u64,
    cid: u32,
    pub(super) reference: Option<CSiftManifestScopeRef>,
    pub(super) header: SiftDerivedLinkHeader,
    pub(super) found: bool,
}
pub(super) struct AmRefMemoState {
    plan: u64,
    map: HashMap<(u32, u32), AmRefMemoEntry>,
}
sift_pg_base::pg_backend_local! {
    static AM_REF_MEMO: RefCell<AmRefMemoState> = RefCell::new(AmRefMemoState {
        plan: 0,
        map: HashMap::new(),
    });
}
pub extern "C" fn sift_rs_f2b_am_covers(index: Option<&sift_abi::HostRel>, base: Option<&CDerivedBase>) -> bool {
    let (Some(index), Some(b)) = (index, base) else {
        return false;
    };
    unsafe {
        let mut opts = CScopeOptions::default();
        let mut cfg = CScopeCfgFull::default();
        crate::pg_result(index.as_ptr(), || sift_pg_w6a_am_options_read(index, &mut opts));
        sift_f2s_cfg_options_rs(
            b.rel.cast::<sift_abi::HostRel>().as_ref(),
            &*b.store.cast(),
            0,
            &*(&raw const opts).cast(),
            &mut cfg,
            true,
        )
    }
}
pub extern "C" fn sift_rs_f2b_am_validate(
    index: Option<&sift_abi::HostRel>,
    base: Option<&CDerivedBase>,
    creating: bool,
) -> bool {
    let (Some(index), Some(b)) = (index, base) else {
        return false;
    };
    unsafe {
        let mut attnos = [0i16; 256];
        let (mut nattnos, mut ok) = (0i32, false);
        crate::pg_result(index.as_ptr(), || {
            sift_pg_w6a_validate_index_shape(index, creating, &mut attnos, &mut nattnos, &mut ok)
        });
        if !ok {
            return false;
        }
        let mut opts = CScopeOptions::default();
        let mut cfg = CScopeCfgFull::default();
        crate::pg_result(index.as_ptr(), || sift_pg_w6a_am_options_read(index, &mut opts));
        {
            let _ = sift_f2s_cfg_options_rs(
                b.rel.cast::<sift_abi::HostRel>().as_ref(),
                &*b.store.cast(),
                0,
                &*(&raw const opts).cast(),
                &mut cfg,
                false,
            );
            for i in 0..nattnos.max(0) as usize {
                let _ = sift_f2s_predicate_col(b.rel.cast::<sift_abi::HostRel>().as_ref(), &*b.store.cast(), attnos[i]);
            }
        }
        true
    }
}
pub extern "C" fn sift_rs_f2b_am_prepare(
    heap: Option<&sift_abi::HostRel>,
    index: Option<&sift_abi::HostRel>,
    info: Option<&sift_abi::PgIndexInfo>,
) {
    let (Some(heap), Some(index), Some(info)) = (heap, index, info) else {
        return;
    };
    let mut workers = 0i32;
    let mut concurrent = false;
    unsafe {
        sift_pg_w6a_index_info_read(info, &mut workers, &mut concurrent);
        crate::pg_result(index.as_ptr(), || start_scope_build(heap, index, concurrent));
        if !concurrent && sift_pg_w6a_rel_is_tbl_am(heap.as_ptr()) {
            sift_f2s_prepare_table_build(heap, index);
        }
    }
}
pub extern "C" fn sift_rs_f2b_am_prepare_concurrent(
    heap: Option<&sift_abi::HostRel>,
    index: Option<&sift_abi::HostRel>,
) {
    let (Some(heap), Some(index)) = (heap, index) else {
        return;
    };
    unsafe {
        crate::pg_result(index.as_ptr(), || validate_journals());
        if sift_pg_w6a_rel_is_tbl_am(heap.as_ptr()) {
            sift_f2s_prepare_table_build(heap, index);
        }
    }
}
pub(super) fn summary_header(
    base: &sift_abi::HostRel,
    summary: &sift_abi::HostRel,
) -> Result<AmRefMemoEntry, sift_host::SiftError> {
    unsafe {
        let key = (base.oid(), summary.oid());
        let (mut plan, mut inval, mut cid) = (0u64, 0u64, 0u32);
        let use_memo = sift_pg_w6a_plan_memo_ctx(&mut plan, &mut inval, &mut cid);
        if use_memo {
            let hit = AM_REF_MEMO.with(|cell| {
                let mut m = cell.borrow_mut();
                if m.plan != plan {
                    m.plan = plan;
                    m.map.clear();
                    return None;
                }
                m.map.get(&key).copied().filter(|e| e.inval == inval && e.cid == cid)
            });
            if let Some(e) = hit {
                return Ok(e);
            }
        }
        let mut store = ptr::null_mut();
        let mut identity = SiftDerivedLinkHeader::default();
        let mut meta: SiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_f2_store_open(Some(base), &mut store)?;
        sift_pg_w6a_derived_identity(base.as_ptr(), store, summary.as_ptr(), &mut identity)?;
        sift_pg_w4_horizon_begin(summary.as_ptr())?;
        let res = read_col_meta_eb(summary, &mut meta).and_then(|()| cached_scope_root(summary, &meta));
        sift_pg_w4_horizon_end(summary.as_ptr());
        let (header, root) = res?;
        let reference = root
            .as_ref()
            .filter(|_| header.derived_state == SIFT_DERIVED_READY && sift_pg_w6a_derived_same_base(&header, &identity))
            .map(summary_ref);
        let entry = AmRefMemoEntry { inval, cid, reference, header, found: root.is_some() };
        if use_memo {
            AM_REF_MEMO.with(|cell| {
                let mut m = cell.borrow_mut();
                if m.plan != plan {
                    m.plan = plan;
                    m.map.clear();
                }
                m.map.insert(key, entry);
            });
        }
        Ok(entry)
    }
}
pub(super) fn summary_reference(
    base: &sift_abi::HostRel,
    summary: &sift_abi::HostRel,
) -> Result<Option<CSiftManifestScopeRef>, sift_host::SiftError> {
    let entry = summary_header(base, summary)?;
    if entry.reference.is_none() {
        let mut store = ptr::null_mut();
        unsafe {
            sift_pg_f2_store_open(Some(base), &mut store)?;
            sift_pg_w6a_derived_note_unusable(summary, base, store.as_mut(), &entry.header)?;
        }
    }
    Ok(entry.reference)
}
pub extern "C" fn sift_scope_am_ref(
    storage_ptr: Option<&CScopeStorageFull>,
    ref_out: Option<&mut CSiftManifestScopeRef>,
) -> bool {
    let Some(st) = storage_ptr else {
        return false;
    };
    unsafe {
        let base = &*st.base.cast::<sift_abi::HostRel>();
        let summary = &*st.summaries.cast::<sift_abi::HostRel>();
        let Some(reference) = crate::pg_result_val(Some(summary), || summary_reference(base, summary)) else {
            return false;
        };
        if let Some(out) = ref_out {
            *out = reference;
        }
        true
    }
}
fn copy_stamps(meta: &SiftScopeMetaC, stamps: &mut [[u8; 16]]) {
    for (dst, src) in stamps.iter_mut().zip(meta.hdr.stamps.iter()) {
        dst.copy_from_slice(&src[..16]);
    }
}
pub extern "C" fn sift_scope_f2_stamps(
    user: Option<&sift_abi::HostRel>,
    scope: i32,
    stamps: Option<&mut c_void>,
    max_stamps: i32,
) -> bool {
    unsafe {
        let (Some(user), Some(stamps)) = (user, stamps) else {
            return false;
        };
        let st = CScopeStorageFull {
            base: user.as_ptr().cast(),
            summaries: user.as_ptr().cast(),
            summary_gen: 0,
            build: ptr::null_mut(),
            publication_cost: 0,
        };
        let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
        if !{
            sift_scope_storage_open((&raw const st).cast(), scope, (&raw mut meta).cast(), SIFT_SMETA_OPEN_LAZY_TOPK)
        } {
            return false;
        }
        {
            let stamps_p: *mut [u8; 16] = ptr::from_mut(stamps).cast();
            copy_stamps(&meta, sift_pg_base::guard::opt_slice_mut(stamps_p, max_stamps.max(0) as usize));
            sift_scope_meta_close(&mut meta);
        }
        true
    }
}
pub extern "C" fn sift_scope_am_stamps(
    summary: Option<&sift_abi::HostRel>,
    stamps: Option<&mut c_void>,
    max_stamps: i32,
) -> bool {
    let (Some(summary), Some(stamps)) = (summary, stamps) else {
        return false;
    };
    let mut col_meta: SiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut ok = false;
    unsafe {
        crate::pg_result(summary.as_ptr(), || sift_pg_w4_horizon_begin(summary.as_ptr()));
        let res = read_col_meta_eb(summary, &mut col_meta);
        if res.is_err() {
            sift_pg_w4_horizon_end(summary.as_ptr());
            crate::pg_result(summary.as_ptr(), || res);
        }
        let (header, root) = crate::pg_result_val(Some(summary), || cached_scope_root(summary, &col_meta));
        if let Some(root) = root
            && header.derived_state == SIFT_DERIVED_READY
        {
            let r = summary_ref(&root);
            crate::scope::store::cow::api::sift_f2_scope_open_ref(summary, &r, &mut meta, SIFT_SMETA_OPEN_LAZY_TOPK);
            let stamps_p: *mut [u8; 16] = ptr::from_mut(stamps).cast();
            copy_stamps(&meta, sift_pg_base::guard::opt_slice_mut(stamps_p, max_stamps.max(0) as usize));
            sift_scope_meta_close(&mut meta);
            ok = true;
        }
        sift_pg_w4_horizon_end(summary.as_ptr());
    }
    ok
}
pub(crate) fn sift_scope_am_delta_only(
    base: Option<&sift_abi::HostRel>,
    index: &sift_abi::HostRel,
    ledger_ptr: &SiftDerivedLedger,
    plan: &CPlanSnapshot,
) -> bool {
    let Some(base) = base else {
        return false;
    };
    let ledger = ledger_ptr;
    let Some(root) = ledger.records.first() else {
        return false;
    };
    if ledger.header.derived_state != SIFT_DERIVED_READY
        || !{ sift_pg_w6a_derived_record(ledger_ptr, SIFT_SCOPE_STAGING_SRC_GEN) }.is_null()
        || !{ sift_f2s_delta_only(base, index, None, plan) }
    {
        return false;
    }
    let r = summary_ref(root);
    let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
    unsafe {
        crate::scope::store::cow::api::sift_f2_scope_open_ref(index, &r, &mut meta, SIFT_SMETA_OPEN_LAZY_TOPK);
        let cur = sift_f2s_delta_only(base, index, Some(&meta), plan);
        sift_scope_meta_close(&mut meta);
        cur
    }
}
pub extern "C" fn sift_scope_am_current(
    base: Option<&sift_abi::HostRel>,
    summary: Option<&sift_abi::HostRel>,
    meta: Option<&SiftScopeMetaC>,
) -> bool {
    let (Some(base), Some(summary), Some(meta)) = (base, summary, meta) else {
        return false;
    };
    unsafe {
        let mut plan = ptr::null();
        let cm = read_col_meta(summary);
        let mut ledger: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
        crate::pg_result(base.as_ptr(), || sift_pg_w4_plan_cache_get(Some(base), &mut plan));
        crate::pg_result(summary.as_ptr(), || sift_pg_w6a_derived_ledger_read(summary, &cm, &mut ledger, true));
        let snap = crate::pg_result_val(Some(base), || Ok(RegisteredSnap::fresh()?));
        let mut has_l0 = false;
        if snap.is_some()
            && ledger.header.derived_state == SIFT_DERIVED_READY
            && !sift_pg_w6a_rel_is_index(base.as_ptr())
        {
            crate::pg_result(base.as_ptr(), || sift_pg_w6a_plan_has_l0(base, &mut plan, &mut has_l0));
        }
        snap.is_some_and(|snap| {
            ledger.header.derived_state == SIFT_DERIVED_READY
                && (sift_pg_w6a_rel_is_index(base.as_ptr()) || !has_l0)
                && (ledger.header.synced_base_manifest_version == (*plan).manifest_version
                    || sift_f2s_delta_only(base, summary, Some(meta), &*plan))
                && sift_f2s_pairs_unchanged(summary.as_ptr(), 0, meta, snap.as_ptr())
        })
    }
}
pub(crate) fn sift_scope_am_links_base_rows(index: &sift_abi::HostRel) -> bool {
    let mut flags = 0u32;
    unsafe {
        crate::pg_result(index.as_ptr(), || {
            flags = sift_pg_w6a_col_meta_ro_compat(index)?;
            Ok(())
        })
    };
    (flags & SIFT_ROCOMPAT_SCOPE_BASE_ROWS as u32) != 0
}
pub unsafe fn sift_scope_am_stored_share(base: *mut u8, summary: *mut sift_abi::HostRel) -> f64 {
    unsafe {
        let mut syn: crate::scope::store::plan_synopsis::CScopePlanSynopsis =
            sift_pg_base::zero::FromZeros::new_zeroed();
        let (meta, has_syn) =
            sift_scope_plan_synopsis_read_meta_rs({ sift_pg_base::pg::held(summary) }, Some(&mut syn));
        let bmeta = { read_col_meta(&*base.cast()) };
        let ready = if has_syn {
            syn.hdr.link_hdr.derived_state == SIFT_DERIVED_READY
        } else {
            let (header, root) = {
                crate::pg_result_val(summary.cast::<sift_abi::HostRel>().as_ref(), || {
                    cached_scope_root(&*summary, &meta)
                })
            };
            root.is_some() && header.derived_state == SIFT_DERIVED_READY
        };
        let covered = if has_syn && { sift_scope_am_links_base_rows(&*summary) } {
            syn.hdr.covered_base_rows
        } else {
            meta.total_rows
        };
        sift_f2_scope_store::cur_bridge_alg::stored_share_ratio(ready, covered, bmeta.total_rows)
    }
}
pub(super) fn checkpoint_pairs_changed(
    index: &sift_abi::HostRel,
    old: &SiftScopeMetaC,
    snap: &sift_abi::HostSnap,
    for_refresh: bool,
) -> bool {
    unsafe {
        let sp = sift_pg_scope_spec_at(index, 0);
        if sp.is_null() {
            return true;
        }
        let (mut heap_oid, mut heap, mut locked) = (0u32, ptr::null_mut(), false);
        crate::pg_result(index.as_ptr(), || sift_pg_w6a_lock_heap_nowait(index, &mut heap_oid, &mut heap, &mut locked));
        if heap.is_null() {
            return true;
        }
        let mut cfg = CScopeCfgFull::default();
        cfg.spec = sp;
        if ((*old).hdr.flags & SIFT_SMETA_CODED_MEM) != 0 {
            cfg.mem = (sift_f2s_mem_open(sift_pg_base::pg::held(heap), index, ptr::null(), &cfg, false)).cast();
        }
        let differ = PairJournal::new(&*index.as_ptr(), cfg.ord, &*old, &*snap.as_ptr()).checkpoint_changed(
            &*heap,
            &cfg,
            for_refresh,
        );
        sift_pg_w6a_unlock_heap(heap_oid, heap.cast::<sift_abi::HostRel>().as_ref(), locked);
        differ
    }
}
pub(super) fn deltas_unread(
    base: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    previous: &SiftDerivedLedger,
    for_refresh: bool,
) -> bool {
    unsafe {
        let Some(root) = previous.records.first().filter(|_| previous.header.derived_state == SIFT_DERIVED_READY)
        else {
            return false;
        };
        let min_absorb = if !for_refresh
            || ({ sift_pg_w6a_maint_step_active() && sift_pg_w6a_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC })
        {
            SIFT_SCOPE_DUE_PAIR_EDITS
        } else {
            1
        };
        let (mut meta, plan) = { open_summary_plan(base, index, root) };
        {
            let mut unread = false;
            crate::pg_try_fn(base.as_ptr().cast(), || {
                crate::scope::store::absorb::sift_rs_f2b_plan_deltas_unread(
                    base,
                    index,
                    &meta,
                    &*plan.cast(),
                    min_absorb.into(),
                    &mut unread,
                )
            });
            sift_scope_meta_close(&mut meta);
            unread
        }
    }
}
pub(super) fn scope_pairs_refresh_needed(
    index: &sift_abi::HostRel,
    previous: &SiftDerivedLedger,
    for_refresh: bool,
    restamp_journal: bool,
) -> bool {
    unsafe {
        let prev = previous;
        let Some(root) = prev.records.first() else {
            return true;
        };
        if !{ sift_pg_w6a_derived_record(previous, SIFT_SCOPE_STAGING_SRC_GEN) }.is_null() {
            return true;
        }
        let Some(snap) = ({ crate::pg_result_val(Some(index), || Ok(RegisteredSnap::fresh()?)) }) else {
            return true;
        };
        let r = summary_ref(root);
        let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
        {
            crate::scope::store::cow::api::sift_f2_scope_open_ref(index, &r, &mut meta, SIFT_SMETA_OPEN_LAZY_TOPK);
            let (current, journal_lagged) = PairJournal::new(&*index.as_ptr(), 0, &meta, &snap).current(for_refresh);
            let mut changed = !current || (restamp_journal && journal_lagged);
            if changed {
                let mut tmp = [CScopeStampImage::default(); 3];
                let mut why = 0i32;
                crate::pg_result(index.as_ptr(), || {
                    sift_pg_w6a_scope_take(
                        index,
                        0,
                        snap.as_ptr().cast::<sift_abi::HostSnap>().as_ref(),
                        tmp.as_mut_ptr().cast(),
                        &mut why,
                    )
                });
                if why != SIFT_CONN_OK {
                    changed = checkpoint_pairs_changed(index, &meta, &*snap.as_ptr(), for_refresh);
                }
            }
            sift_scope_meta_close(&mut meta);
            changed
        }
    }
}
pub extern "C" fn sift_rs_f2b_am_refresh_needed(
    base: Option<&sift_abi::HostRel>,
    index: Option<&sift_abi::HostRel>,
    previous: Option<&SiftDerivedLedger>,
    for_refresh: bool,
) -> bool {
    let (Some(base), Some(index), Some(prev)) = (base, index, previous) else {
        return false;
    };
    if scope_pairs_refresh_needed(index, prev, for_refresh, true)
        || !sift_scope_am_links_base_rows(index)
        || deltas_unread(base, index, prev, for_refresh)
    {
        return true;
    }
    let root = prev.records.first();
    root.is_some_and(|root| unsafe { sift_scope_cow_needs_repack(index, &root.part) })
}
pub(super) fn open_summary_plan(
    base: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    root: &SiftDerivedRecord,
) -> (SiftScopeMetaC, *const CPlanSnapshot) {
    let r = summary_ref(root);
    let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut plan: *const CPlanSnapshot = ptr::null();
    unsafe {
        crate::scope::store::cow::api::sift_f2_scope_open_ref(index, &r, &mut meta, SIFT_SMETA_OPEN_LAZY_TOPK);
        crate::pg_result(base.as_ptr(), || {
            sift_pg_w4_plan_cache_get(base.as_ptr().cast::<sift_abi::HostRel>().as_ref(), &mut plan)
        });
    }
    (meta, plan)
}
pub(crate) fn sift_scope_am_pairs_changed_nowait(index: &sift_abi::HostRel, ledger: &SiftDerivedLedger) -> bool {
    unsafe {
        crate::pg_result_val(Some(index), || {
            let Some(_locks) = InputLocks::of_scope(&*index.as_ptr(), 0)? else {
                return Ok(false);
            };
            pg_try_copy(|| scope_pairs_refresh_needed(index, ledger, false, false))
        })
    }
}
pub extern "C" fn sift_rs_scope_hash_options(
    index: Option<&sift_abi::HostRel>,
    spec: Option<&mut sift_abi::ffi::CStringInfoData>,
) {
    unsafe {
        let (Some(index), Some(spec)) = (index, spec) else {
            return;
        };
        let cstr_or_null = |p: *const core::ffi::c_char| -> &str {
            if p.is_null() { "(null)" } else { core::ffi::CStr::from_ptr(p).to_str().unwrap_or("") }
        };
        {
            crate::pg_result(index.as_ptr(), || {
                let mut options = CScopeOptions::default();
                sift_pg_w4_scope_am_options(index, &mut options)?;
                let pairs = crate::scope::store::pg::sift_scope_am_pairs(index.as_ptr());
                let s = format!(
                    " {} {} {} {} {}",
                    cstr_or_null(pairs),
                    cstr_or_null(options.dims),
                    cstr_or_null(options.measures),
                    options.topk,
                    cstr_or_null(options.ring_cols),
                );
                let cs = std::ffi::CString::new(s).unwrap_or_default();
                crate::preagg::pdl::pg_access::sift_pdl_pg_append_string_info_string(
                    core::ptr::from_mut(spec).cast(),
                    cs.as_ptr().cast(),
                )
            });
        }
    }
}
