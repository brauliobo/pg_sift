pub mod summary_maintenance;
pub use self::summary_maintenance::*;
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
pub(super) use super::slot_abi::{CPlanSnapshot, sift_pg_w5a_part_section};
pub(super) use super::slot_meta_rt::sift_f2s_parts_in_manifest;
pub(super) use super::storage_api::sift_scope_storage_open;
pub(super) use super::{INVALID_BLOCK_NUMBER, SEC_SCOPE_HDR};
pub(super) use crate::c::sift_host_alloc;
pub(super) use crate::f2::consts::SEC_SCOPE_COW_DIR;
pub(super) use crate::f2::cube::abi::SiftScopeMetaC;
pub(super) use crate::f2::cube::route_api::object::sift_scope_meta_close;
pub(super) use crate::f2::scope::common::SIFT_CONN_OK;
pub(super) use crate::scope::store::abi::*;
pub(super) use crate::scope::store::build_cur::{CCowBlockRef, sift_rs_f2b_diff_cow_superseded};
pub(super) use crate::scope::store::cfg::api::{sift_f2s_cfg_options_rs, sift_f2s_predicate_col};
pub(super) use crate::scope::store::cfg::structs::CScopeCfgFull;
pub(super) use crate::scope::store::chunk::cow::{CScopeCowDir, CScopeCowSpan};
pub(super) use crate::scope::store::cow::api::{
    sift_scope_cow_link, sift_scope_cow_needs_repack, sift_scope_cow_open, sift_scope_cow_repack,
};
use crate::scope::store::pg::derived_relations::{start_scope_build, validate_journals};
use crate::scope::store::pg::pg_try_copy;
use crate::scope::store::pg::probe::input_locks::InputLocks;
pub(super) use crate::scope::store::rt::*;
pub(super) use crate::scope::store::types::CManifestRead;
pub(super) use crate::scope::store::unnamed::{sift_f2s_par_bg_workers, sift_f2s_unnamed_named};
pub(super) use crate::shared::SiftPartDesc;
pub(super) use core::cell::RefCell;
pub(super) use core::ffi::c_void;
pub(super) use core::mem::size_of;
pub(super) use core::ptr;
pub(super) use sift_abi::SiftErrBuf;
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
pub(super) unsafe fn read_col_meta_eb(
    rel: &sift_abi::HostRel,
    meta: &mut SiftColMetaPageData,
) -> Result<(), sift_host::SiftError> {
    let mut tlen = 0usize;
    unsafe { sift_pg_col_meta_read_tail(rel, ptr::null_mut(), 0, &mut tlen, core::ptr::from_mut(meta).cast()) }
}
#[inline]
pub(super) unsafe fn read_col_meta(rel: &sift_abi::HostRel) -> SiftColMetaPageData {
    unsafe {
        let mut meta: SiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
        crate::pg_result(rel.as_ptr(), || read_col_meta_eb(rel, &mut meta));
        meta
    }
}
#[inline]
pub(super) unsafe fn delete_mcxt(rel: &sift_abi::HostRel, cx: &sift_abi::HostMemCtx) {
    unsafe { crate::pg_result(rel.as_ptr(), || host_mcxt_delete(cx.as_ptr())) };
}
unsafe fn cached_scope_root(
    index: &sift_abi::HostRel,
    meta: &SiftColMetaPageData,
) -> Result<(SiftDerivedLinkHeader, Option<SiftDerivedRecord>), sift_host::SiftError> {
    let loc = unsafe { sift_pg_rel_locator(Some(index)) };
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
    ref_val: CSiftManifestScopeRef,
    header: SiftDerivedLinkHeader,
    found: bool,
    ok: bool,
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
pub unsafe extern "C" fn sift_rs_f2b_am_covers(index: *mut sift_abi::HostRel, base: *const CDerivedBase) -> bool {
    unsafe {
        let mut opts = CScopeOptions::default();
        let mut cfg = CScopeCfgFull::default();
        crate::pg_result(index, || sift_pg_w6a_am_options_read(&*index, &mut opts));
        let b = &*base;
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
pub unsafe extern "C" fn sift_rs_f2b_am_validate(
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    creating: bool,
) -> bool {
    unsafe {
        let mut attnos = [0i16; 256];
        let (mut nattnos, mut ok) = (0i32, false);
        crate::pg_result(index, || {
            sift_pg_w6a_validate_index_shape(&*index, creating, attnos.as_mut_ptr(), 256, &mut nattnos, &mut ok)
        });
        if !ok {
            return false;
        }
        let mut opts = CScopeOptions::default();
        let mut cfg = CScopeCfgFull::default();
        crate::pg_result(index, || sift_pg_w6a_am_options_read(&*index, &mut opts));
        let b = &*base;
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
pub unsafe extern "C" fn sift_rs_f2b_am_prepare(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    info: *const sift_abi::PgIndexInfo,
) {
    let mut workers = 0i32;
    let mut concurrent = false;
    unsafe {
        sift_pg_w6a_index_info_read(info, &mut workers, &mut concurrent);
        crate::pg_result(index, || start_scope_build(&*heap, &*index, concurrent));
        if !concurrent && sift_pg_w6a_rel_is_tbl_am(heap) {
            sift_f2s_prepare_table_build(&*heap, &*index);
        }
    }
}
pub unsafe extern "C" fn sift_rs_f2b_am_prepare_concurrent(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) {
    unsafe {
        crate::pg_result(index, || validate_journals());
        if sift_pg_w6a_rel_is_tbl_am(heap) {
            sift_f2s_prepare_table_build(&*heap, &*index);
        }
    }
}
pub(crate) unsafe fn sift_scope_am_ref_header(
    storage_ptr: &CScopeStorageFull,
    ref_out: *mut CSiftManifestScopeRef,
    header_out: *mut SiftDerivedLinkHeader,
    found_out: *mut bool,
) -> bool {
    unsafe {
        let st = storage_ptr;
        let key = (sift_pg_rel_oid(st.base.cast()), sift_pg_rel_oid(st.summaries.cast()));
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
                if e.ok && !ref_out.is_null() {
                    *ref_out = e.ref_val;
                }
                sift_pg_base::guard::write_opt(header_out, e.header);
                sift_pg_base::guard::write_opt(found_out, e.found);
                return e.ok;
            }
        }
        let mut store = ptr::null_mut();
        let mut identity = SiftDerivedLinkHeader::default();
        let mut meta: SiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
        crate::pg_result(st.base.cast(), || {
            sift_pg_f2_store_open(st.base.cast::<sift_abi::HostRel>().as_ref(), &mut store)
        });
        crate::pg_result(st.summaries.cast(), || {
            sift_pg_w6a_derived_identity(st.base.cast(), store, st.summaries.cast(), &mut identity)
        });
        crate::pg_result(st.summaries.cast(), || sift_pg_w4_horizon_begin(st.summaries.cast()));
        let res = read_col_meta_eb(sift_pg_base::pg::held(st.summaries.cast::<sift_abi::HostRel>()), &mut meta)
            .and_then(|()| cached_scope_root(&*st.summaries.cast::<sift_abi::HostRel>(), &meta));
        sift_pg_w4_horizon_end(st.summaries.cast());
        let (header, root) = crate::pg_result_val(st.summaries.cast::<sift_abi::HostRel>().as_ref(), || res);
        let found = root.is_some();
        let mut got = CSiftManifestScopeRef::default();
        let mut ok = false;
        if let Some(record) = root
            && header.derived_state == SIFT_DERIVED_READY
            && sift_pg_w6a_derived_same_base(&header, &identity)
        {
            got = summary_ref(&record);
            ok = true;
        }
        if use_memo {
            AM_REF_MEMO.with(|cell| {
                let mut m = cell.borrow_mut();
                if m.plan != plan {
                    m.plan = plan;
                    m.map.clear();
                }
                m.map.insert(key, AmRefMemoEntry { inval, cid, ref_val: got, header, found, ok });
            });
        }
        if ok && !ref_out.is_null() {
            *ref_out = got;
        }
        sift_pg_base::guard::write_opt(header_out, header);
        sift_pg_base::guard::write_opt(found_out, found);
        ok
    }
}
pub unsafe extern "C" fn sift_scope_am_ref(
    storage_ptr: *const CScopeStorageFull,
    ref_out: *mut CSiftManifestScopeRef,
) -> bool {
    let mut header = SiftDerivedLinkHeader::default();
    let ok = unsafe { sift_scope_am_ref_header(&*storage_ptr, ref_out, &mut header, ptr::null_mut()) };
    if !ok {
        let st = unsafe { &*storage_ptr };
        let mut store = ptr::null_mut();
        unsafe {
            crate::pg_result(st.base.cast(), || {
                sift_pg_f2_store_open(st.base.cast::<sift_abi::HostRel>().as_ref(), &mut store)
            });
            crate::pg_result(st.summaries.cast(), || {
                sift_pg_w6a_derived_note_unusable(
                    sift_pg_base::pg::held(st.summaries.cast::<sift_abi::HostRel>()),
                    &*st.base.cast::<sift_abi::HostRel>(),
                    store,
                    &header,
                )
            });
        }
    }
    ok
}
pub unsafe extern "C" fn sift_scope_f2_stamps(
    user: *mut sift_abi::HostRel,
    scope: i32,
    stamps: *mut c_void,
    max_stamps: i32,
) -> bool {
    let st = CScopeStorageFull {
        base: user.cast(),
        summaries: user.cast(),
        summary_gen: 0,
        build: ptr::null_mut(),
        publication_cost: 0,
    };
    let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
    if !unsafe {
        sift_scope_storage_open((&raw const st).cast(), scope, (&raw mut meta).cast(), SIFT_SMETA_OPEN_LAZY_TOPK)
    } {
        return false;
    }
    unsafe {
        for j in 0..max_stamps.max(0) as usize {
            sift_pg_base::guard::copy_opt(meta.hdr.stamps[j].as_ptr(), stamps.cast::<u8>().add(j * 16), 16);
        }
        sift_scope_meta_close(&mut meta);
    }
    true
}
pub unsafe extern "C" fn sift_scope_am_stamps(
    summary: *mut sift_abi::HostRel,
    stamps: *mut c_void,
    max_stamps: i32,
) -> bool {
    let mut col_meta: SiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut ok = false;
    unsafe {
        crate::pg_result(summary.cast(), || sift_pg_w4_horizon_begin(summary.cast()));
        let res = read_col_meta_eb(&*summary.cast::<sift_abi::HostRel>(), &mut col_meta);
        if res.is_err() {
            sift_pg_w4_horizon_end(summary.cast());
            crate::pg_result(summary.cast(), || res);
        }
        let (header, root) = crate::pg_result_val(summary.cast::<sift_abi::HostRel>().as_ref(), || {
            cached_scope_root(&*summary, &col_meta)
        });
        if let Some(root) = root
            && header.derived_state == SIFT_DERIVED_READY
        {
            let r = summary_ref(&root);
            crate::scope::store::cow::api::sift_f2_scope_open_ref(
                &*summary.cast::<sift_abi::HostRel>(),
                &r,
                (&raw mut meta).cast(),
                SIFT_SMETA_OPEN_LAZY_TOPK,
            );
            for j in 0..max_stamps.max(0) as usize {
                sift_pg_base::guard::copy_opt(meta.hdr.stamps[j].as_ptr(), stamps.cast::<u8>().add(j * 16), 16);
            }
            sift_scope_meta_close(&mut meta);
            ok = true;
        }
        sift_pg_w4_horizon_end(summary.cast());
    }
    ok
}
pub(crate) unsafe fn sift_scope_am_delta_only(
    base: Option<&sift_abi::HostRel>,
    index: &sift_abi::HostRel,
    ledger_ptr: &SiftDerivedLedger,
    plan: &CPlanSnapshot,
) -> bool {
    let ledger = ledger_ptr;
    let Some(root) = ledger.records.first() else {
        return false;
    };
    if ledger.header.derived_state != SIFT_DERIVED_READY
        || !unsafe { sift_pg_w6a_derived_record(ledger_ptr, SIFT_SCOPE_STAGING_SRC_GEN) }.is_null()
        || !unsafe {
            sift_f2s_delta_only(base.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), index.as_ptr(), ptr::null(), plan)
        }
    {
        return false;
    }
    let r = summary_ref(root);
    let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
    unsafe {
        crate::scope::store::cow::api::sift_f2_scope_open_ref(
            index,
            &r,
            (&raw mut meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        let cur =
            sift_f2s_delta_only(base.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), index.as_ptr(), &meta, plan);
        sift_scope_meta_close(&mut meta);
        cur
    }
}
pub unsafe extern "C" fn sift_scope_am_current(
    base: *mut sift_abi::HostRel,
    summary: *mut sift_abi::HostRel,
    meta: *const SiftScopeMetaC,
) -> bool {
    unsafe {
        let mut plan = ptr::null();
        let cm = read_col_meta(&*summary);
        let mut ledger: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
        crate::pg_result(base.cast(), || {
            sift_pg_w4_plan_cache_get(base.cast::<sift_abi::HostRel>().as_ref(), &mut plan)
        });
        crate::pg_result(summary.cast(), || sift_pg_w6a_derived_ledger_read(&*summary, &cm, &mut ledger, true));
        let snap = crate::pg_result_val(base.cast::<sift_abi::HostRel>().as_ref(), || Ok(RegisteredSnap::fresh()?));
        let mut has_l0 = false;
        if snap.is_some() && ledger.header.derived_state == SIFT_DERIVED_READY && !sift_pg_w6a_rel_is_index(base.cast())
        {
            crate::pg_result(base.cast(), || sift_pg_w6a_plan_has_l0(&*base, &mut plan, &mut has_l0));
        }
        snap.is_some_and(|snap| {
            ledger.header.derived_state == SIFT_DERIVED_READY
                && (sift_pg_w6a_rel_is_index(base.cast()) || !has_l0)
                && (ledger.header.synced_base_manifest_version == (*plan).manifest_version
                    || sift_f2s_delta_only(base, summary.cast(), meta, &*plan))
                && sift_f2s_pairs_unchanged(summary.cast(), 0, &*meta, snap.as_ptr())
        })
    }
}
pub(crate) unsafe fn sift_scope_am_links_base_rows(index: &sift_abi::HostRel) -> bool {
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
    let mut syn: crate::scope::store::plan_synopsis::CScopePlanSynopsis = sift_pg_base::zero::FromZeros::new_zeroed();
    let (meta, has_syn) =
        sift_scope_plan_synopsis_read_meta_rs(unsafe { sift_pg_base::pg::held(summary) }, Some(&mut syn));
    let bmeta = unsafe { read_col_meta(&*base.cast()) };
    let ready = if has_syn {
        syn.hdr.link_hdr.derived_state == SIFT_DERIVED_READY
    } else {
        let (header, root) = unsafe {
            crate::pg_result_val(summary.cast::<sift_abi::HostRel>().as_ref(), || cached_scope_root(&*summary, &meta))
        };
        root.is_some() && header.derived_state == SIFT_DERIVED_READY
    };
    let covered = if has_syn && unsafe { sift_scope_am_links_base_rows(&*summary) } {
        syn.hdr.covered_base_rows
    } else {
        meta.total_rows
    };
    sift_f2_scope_store::cur_bridge_alg::stored_share_ratio(ready, covered, bmeta.total_rows)
}
pub(super) unsafe fn checkpoint_pairs_changed(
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
pub(super) unsafe fn deltas_unread(
    base: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    previous: &SiftDerivedLedger,
    for_refresh: bool,
) -> bool {
    let Some(root) = previous.records.first().filter(|_| previous.header.derived_state == SIFT_DERIVED_READY) else {
        return false;
    };
    let min_absorb = if !for_refresh
        || (unsafe { sift_pg_w6a_maint_step_active() && sift_pg_w6a_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC })
    {
        SIFT_SCOPE_DUE_PAIR_EDITS
    } else {
        1
    };
    let (mut meta, plan) = unsafe { open_summary_plan(base, index, root) };
    unsafe {
        let mut unread = false;
        crate::pg_try_fn(base.as_ptr().cast(), || {
            crate::scope::store::absorb::sift_rs_f2b_plan_deltas_unread(
                base.as_ptr().cast(),
                index.as_ptr(),
                &*&raw const meta,
                plan.cast(),
                min_absorb.into(),
                &mut unread,
            )
        });
        sift_scope_meta_close(&mut meta);
        unread
    }
}
pub(super) unsafe fn scope_pairs_refresh_needed(
    index: &sift_abi::HostRel,
    previous: &SiftDerivedLedger,
    for_refresh: bool,
    restamp_journal: bool,
) -> bool {
    let prev = previous;
    let Some(root) = prev.records.first() else {
        return true;
    };
    if !unsafe { sift_pg_w6a_derived_record(previous, SIFT_SCOPE_STAGING_SRC_GEN) }.is_null() {
        return true;
    }
    let Some(snap) = (unsafe { crate::pg_result_val(Some(index), || Ok(RegisteredSnap::fresh()?)) }) else {
        return true;
    };
    let r = summary_ref(root);
    let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
    unsafe {
        crate::scope::store::cow::api::sift_f2_scope_open_ref(
            index,
            &r,
            (&raw mut meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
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
pub unsafe extern "C" fn sift_rs_f2b_am_refresh_needed(
    base: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    for_refresh: bool,
) -> bool {
    let prev = unsafe { &*previous };
    if unsafe {
        scope_pairs_refresh_needed(&*index, &*previous, for_refresh, true)
            || !sift_scope_am_links_base_rows(&*index)
            || deltas_unread(&*base, &*index, prev, for_refresh)
    } {
        return true;
    }
    let root = prev.records.first();
    root.is_some_and(|root| unsafe { sift_scope_cow_needs_repack(&*index, (&raw const root.part).cast()) })
}
pub(super) unsafe fn open_summary_plan(
    base: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    root: &SiftDerivedRecord,
) -> (SiftScopeMetaC, *const CPlanSnapshot) {
    let r = summary_ref(root);
    let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut plan: *const CPlanSnapshot = ptr::null();
    unsafe {
        crate::scope::store::cow::api::sift_f2_scope_open_ref(
            index,
            &r,
            (&raw mut meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        crate::pg_result(base.as_ptr(), || {
            sift_pg_w4_plan_cache_get(base.as_ptr().cast::<sift_abi::HostRel>().as_ref(), &mut plan)
        });
    }
    (meta, plan)
}
pub(crate) unsafe fn sift_scope_am_pairs_changed_nowait(index: &sift_abi::HostRel, ledger: &SiftDerivedLedger) -> bool {
    unsafe {
        crate::pg_result_val(Some(index), || {
            let Some(_locks) = InputLocks::of_scope(&*index.as_ptr(), 0)? else {
                return Ok(false);
            };
            pg_try_copy(|| scope_pairs_refresh_needed(index, ledger, false, false))
        })
    }
}
pub unsafe extern "C" fn sift_rs_scope_hash_options(
    index: *mut sift_abi::HostRel,
    spec: *mut sift_abi::ffi::CStringInfoData,
) {
    let cstr_or_null = |p: *const core::ffi::c_char| -> &str {
        if p.is_null() { "(null)" } else { unsafe { core::ffi::CStr::from_ptr(p).to_str().unwrap_or("") } }
    };
    unsafe {
        crate::pg_result(index.cast(), || {
            let mut options = CScopeOptions::default();
            sift_pg_w4_scope_am_options(&*index, &raw mut options)?;
            let pairs = crate::scope::store::pg::sift_scope_am_pairs(index);
            let s = format!(
                " {} {} {} {} {}",
                cstr_or_null(pairs),
                cstr_or_null(options.dims),
                cstr_or_null(options.measures),
                options.topk,
                cstr_or_null(options.ring_cols),
            );
            let cs = std::ffi::CString::new(s).unwrap_or_default();
            crate::preagg::pdl::pg_access::sift_pdl_pg_append_string_info_string(spec.cast(), cs.as_ptr().cast())
        });
    }
}
