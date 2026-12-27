//! Pure-Rust `sift_scope` access method orchestration
//! (replaces 100% of domain logic in `src/col/f2/scope/am.c`).

pub mod summary_maintenance;
pub use self::summary_maintenance::*;

pub(super) use super::absorb_rt::sift_pg_f2_store_open;
pub(super) use super::build_rt::{
    sift_f2s_input_buildable, sift_f2s_prepare_table_build, sift_scope_storage_build,
};
pub(super) use super::cur_rt::{
    sift_f2s_checkpoint_changed, sift_f2s_delta_only, sift_f2s_fresh_snapshot, sift_f2s_named_rows,
    sift_f2s_pair_journals_current, sift_f2s_pairs_unchanged, sift_f2s_scope_tables_lock_nowait,
    sift_f2s_scope_tables_unlock,
};
pub(super) use super::cur_twohop::{sift_rs_f2b_am_root_cache_get, sift_rs_f2b_am_root_cache_put};
pub(super) use super::io_api::{sift_scope_dj_read_hdr, sift_scope_plan_synopsis_read_meta};
pub(super) use super::ops_api::{
    sift_f2s_input_slice_budget, sift_f2s_mem_open, sift_f2s_plan_deltas_unread,
};
pub(super) use super::pack_open::CSiftManifestScopeRef;
pub(super) use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_col_meta_read_tail,
    sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
pub(super) use super::scope_open_rt::sift_f2s_storage_cfg;
pub(super) use super::slot_abi::{CPlanSnapshot, sift_pg_w5a_part_section};
pub(super) use super::slot_meta_rt::sift_f2s_parts_in_manifest;
pub(super) use super::storage_api::sift_scope_storage_open;
pub(super) use super::{CScopeDeltaJournalHdr, INVALID_BLOCK_NUMBER, SEC_SCOPE_HDR};
pub(super) use crate::c::sift_host_alloc;
pub(super) use crate::f2::cube::abi::SiftScopeMetaC;
pub(super) use crate::f2::cube::route_api::object::sift_scope_meta_close;
pub(super) use crate::scope::store::abi::*;
pub(super) use crate::scope::store::build_cur::CCowBlockRef;
pub(super) use crate::scope::store::build_cur::sift_rs_f2b_diff_cow_superseded;
pub(super) use crate::scope::store::build_cur::sift_rs_f2b_stored_share;
pub(super) use crate::scope::store::cfg::api::sift_f2s_cfg_options;
pub(super) use crate::scope::store::cfg::api::sift_f2s_predicate_col;
pub(super) use crate::scope::store::cfg::structs::CScopeCfgFull;
pub(super) use crate::scope::store::chunk::cow::CScopeCowDir;
pub(super) use crate::scope::store::chunk::cow::CScopeCowSpan;
pub(super) use crate::scope::store::cow::api::sift_scope_cow_link;
pub(super) use crate::scope::store::cow::api::sift_scope_cow_needs_repack;
pub(super) use crate::scope::store::cow::api::sift_scope_cow_open;
pub(super) use crate::scope::store::cow::api::sift_scope_cow_repack;
pub(super) use crate::scope::store::refresh::main_rt::sift_scope_storage_refresh;
pub(super) use crate::scope::store::rt::*;
pub(super) use crate::scope::store::types::CManifestRead;
pub(super) use crate::scope::store::unnamed::sift_f2s_par_bg_workers;
pub(super) use crate::scope::store::unnamed::sift_f2s_unnamed_named;
pub(super) use crate::shared::SiftPartDesc;
pub(super) use core::cell::RefCell;
pub(super) use core::ffi::{c_char, c_void};
pub(super) use core::mem::size_of;
pub(super) use core::ptr;
pub(super) use sift_abi::{SiftErrBuf, SiftStatus};
pub(super) use sift_f2_manifest::wire::SiftColMetaPageData;
pub(super) use sift_pg_base::pg::frame::pg_rs_call;
pub(super) use std::collections::HashMap;

pub(super) use crate::f2::consts::SEC_SCOPE_COW_DIR;
pub(super) use crate::f2::scope::common::SIFT_CONN_OK;

#[inline]
pub(super) fn summary_ref(record: &CDerivedRecord) -> CSiftManifestScopeRef {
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
    rel: *mut sift_abi::HostRel,
    meta: &mut SiftColMetaPageData,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tlen = 0usize;
    unsafe {
        sift_pg_col_meta_read_tail(
            rel,
            ptr::null_mut(),
            0,
            &mut tlen,
            core::ptr::from_mut(meta).cast(),
            eb,
        )
    }
}

#[inline]
pub(super) unsafe fn read_col_meta(rel: *mut sift_abi::HostRel) -> SiftColMetaPageData {
    let mut meta: SiftColMetaPageData = unsafe { core::mem::zeroed() };
    unsafe { pg_rs_call(rel, |eb| read_col_meta_eb(rel, &mut meta, eb)) };
    meta
}

#[inline]
pub(super) unsafe fn delete_mcxt(rel: *mut sift_abi::HostRel, cx: *mut sift_abi::HostMemCtx) {
    unsafe { pg_rs_call(rel, |eb| sift_host_pg_mcxt_delete(cx, eb)) };
}

#[inline]
pub(super) unsafe fn cached_scope_root(
    index: *mut sift_abi::HostRel,
    meta: &SiftColMetaPageData,
    header: &mut CDerivedLinkHeader,
    root: &mut CDerivedRecord,
) -> bool {
    let loc = unsafe { sift_pg_rel_locator(index) };
    let mut found = false;
    if unsafe {
        sift_rs_f2b_am_root_cache_get(
            loc,
            meta.derived_link_blk,
            meta.nderived_links,
            meta.derived_link_gen,
            core::ptr::from_mut(header).cast(),
            size_of::<CDerivedLinkHeader>(),
            core::ptr::from_mut(root).cast(),
            size_of::<CDerivedRecord>(),
            &mut found,
        )
    } {
        return found;
    }
    unsafe {
        pg_rs_call(index, |eb| {
            sift_pg_w6a_derived_scope_root(index, meta, header, root, &mut found, eb)
        });
        sift_rs_f2b_am_root_cache_put(
            loc,
            meta.derived_link_blk,
            meta.nderived_links,
            meta.derived_link_gen,
            found,
            core::ptr::from_ref(header).cast(),
            size_of::<CDerivedLinkHeader>(),
            core::ptr::from_ref(root).cast(),
            size_of::<CDerivedRecord>(),
        );
    }
    found
}

#[derive(Copy, Clone)]
pub(super) struct AmRefMemoEntry {
    inval: u64,
    cid: u32,
    ref_val: CSiftManifestScopeRef,
    header: CDerivedLinkHeader,
    found: bool,
    ok: bool,
}

pub(super) struct AmRefMemoState {
    plan: u64,
    map: HashMap<(u32, u32), AmRefMemoEntry>,
}

thread_local! {
    static AM_REF_MEMO: RefCell<AmRefMemoState> = RefCell::new(AmRefMemoState {
        plan: 0,
        map: HashMap::new(),
    });
}

pub unsafe extern "C" fn sift_rs_f2b_am_covers(
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
) -> bool {
    let mut opts: CScopeOptions = unsafe { core::mem::zeroed() };
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(index, |eb| {
            sift_pg_w6a_am_options_read(index, &mut opts, eb)
        })
    };
    let b = unsafe { &*base };
    unsafe {
        sift_f2s_cfg_options(
            b.rel.cast(),
            b.store.cast(),
            0,
            (&raw const opts).cast(),
            (&raw mut cfg).cast(),
            true,
        )
    }
}

pub unsafe extern "C" fn sift_rs_f2b_am_validate(
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    creating: bool,
) -> bool {
    let mut attnos = [0i16; 256];
    let mut nattnos = 0i32;
    let mut ok = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_pg_w6a_validate_index_shape(
                index,
                creating,
                attnos.as_mut_ptr(),
                256,
                &mut nattnos,
                &mut ok,
                eb,
            )
        });
    }
    if !ok {
        return false;
    }
    let mut opts: CScopeOptions = unsafe { core::mem::zeroed() };
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(index, |eb| {
            sift_pg_w6a_am_options_read(index, &mut opts, eb)
        })
    };
    let b = unsafe { &*base };
    unsafe {
        let _ = sift_f2s_cfg_options(
            b.rel.cast(),
            b.store.cast(),
            0,
            (&raw const opts).cast(),
            (&raw mut cfg).cast(),
            false,
        );
        for i in 0..nattnos.max(0) as usize {
            let _ = sift_f2s_predicate_col(b.rel, b.store.cast(), attnos[i]);
        }
    }
    true
}

pub unsafe extern "C" fn sift_rs_f2b_am_prepare(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    info: *const c_void,
) {
    let mut workers = 0i32;
    let mut concurrent = false;
    unsafe {
        sift_pg_w6a_index_info_read(info, &mut workers, &mut concurrent);
        pg_rs_call(index, |eb| {
            sift_pg_w6a_scope_resolve_start(heap, index, concurrent, eb)
        });
        if !concurrent && sift_pg_w6a_rel_is_tbl_am(heap) {
            sift_f2s_prepare_table_build(heap, index);
        }
    }
}

pub unsafe extern "C" fn sift_rs_f2b_am_prepare_concurrent(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) {
    unsafe {
        pg_rs_call(index, |eb| sift_pg_w6a_journals_validate(eb));
        if sift_pg_w6a_rel_is_tbl_am(heap) {
            sift_f2s_prepare_table_build(heap, index);
        }
    }
}

/// Replaces `sift_scope_am_ref_header` (`src/col/f2/scope/am.c`).
pub(crate) unsafe fn sift_scope_am_ref_header(
    storage_ptr: *const CScopeStorageFull,
    ref_out: *mut CSiftManifestScopeRef,
    header_out: *mut CDerivedLinkHeader,
    found_out: *mut bool,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = &*storage_ptr;
        let key = (
            sift_pg_rel_oid(st.base.cast()),
            sift_pg_rel_oid(st.summaries.cast()),
        );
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
                m.map
                    .get(&key)
                    .copied()
                    .filter(|e| e.inval == inval && e.cid == cid)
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
        let mut identity: CDerivedLinkHeader = core::mem::zeroed();
        let mut meta: SiftColMetaPageData = core::mem::zeroed();
        let mut header: CDerivedLinkHeader = core::mem::zeroed();
        let mut root: CDerivedRecord = core::mem::zeroed();
        let mut got = CSiftManifestScopeRef::default();
        let mut found = false;
        let mut ok = false;

        pg_rs_call(st.base.cast(), |eb| {
            sift_pg_f2_store_open(st.base.cast(), &mut store, eb)
        });
        pg_rs_call(st.summaries.cast(), |eb| {
            sift_pg_w6a_derived_identity(st.base, store, st.summaries, &mut identity, eb)
        });
        pg_rs_call(st.summaries.cast(), |eb| {
            sift_pg_w4_horizon_begin(st.summaries.cast(), eb)
        });
        let mut eb = SiftErrBuf::zeroed();
        let st_meta = read_col_meta_eb(st.summaries.cast(), &mut meta, &mut eb);
        if st_meta == SiftStatus::Ok {
            let loc = sift_pg_rel_locator(st.summaries.cast());
            if sift_rs_f2b_am_root_cache_get(
                loc,
                meta.derived_link_blk,
                meta.nderived_links,
                meta.derived_link_gen,
                (&raw mut header).cast(),
                size_of::<CDerivedLinkHeader>(),
                (&raw mut root).cast(),
                size_of::<CDerivedRecord>(),
                &mut found,
            ) {
                if found
                    && header.derived_state == SIFT_DERIVED_READY
                    && sift_pg_w6a_derived_same_base(&header, &identity)
                {
                    got = summary_ref(&root);
                    ok = true;
                }
            } else {
                let st_root = sift_pg_w6a_derived_scope_root(
                    st.summaries.cast(),
                    &meta,
                    &mut header,
                    &mut root,
                    &mut found,
                    &mut eb,
                );
                if st_root == SiftStatus::Ok {
                    sift_rs_f2b_am_root_cache_put(
                        loc,
                        meta.derived_link_blk,
                        meta.nderived_links,
                        meta.derived_link_gen,
                        found,
                        (&raw const header).cast(),
                        size_of::<CDerivedLinkHeader>(),
                        (&raw const root).cast(),
                        size_of::<CDerivedRecord>(),
                    );
                    if found
                        && header.derived_state == SIFT_DERIVED_READY
                        && sift_pg_w6a_derived_same_base(&header, &identity)
                    {
                        got = summary_ref(&root);
                        ok = true;
                    }
                } else {
                    sift_pg_w4_horizon_end(st.summaries.cast());
                    pg_rs_call(st.summaries.cast(), |e| {
                        *e = eb;
                        st_root
                    });
                }
            }
            sift_pg_w4_horizon_end(st.summaries.cast());
        } else {
            sift_pg_w4_horizon_end(st.summaries.cast());
            pg_rs_call(st.summaries.cast(), |e| {
                *e = eb;
                st_meta
            });
        }

        if use_memo {
            AM_REF_MEMO.with(|cell| {
                let mut m = cell.borrow_mut();
                if m.plan != plan {
                    m.plan = plan;
                    m.map.clear();
                }
                m.map.insert(
                    key,
                    AmRefMemoEntry {
                        inval,
                        cid,
                        ref_val: got,
                        header,
                        found,
                        ok,
                    },
                );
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

/// Replaces `sift_scope_am_ref` (`src/col/f2/scope/am.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_am_ref(
    storage_ptr: *const CScopeStorageFull,
    ref_out: *mut CSiftManifestScopeRef,
) -> bool {
    let mut header: CDerivedLinkHeader = unsafe { core::mem::zeroed() };
    let ok =
        unsafe { sift_scope_am_ref_header(storage_ptr, ref_out, &mut header, ptr::null_mut()) };
    if !ok {
        let st = unsafe { &*storage_ptr };
        let mut store = ptr::null_mut();
        unsafe {
            pg_rs_call(st.base.cast(), |eb| {
                sift_pg_f2_store_open(st.base.cast(), &mut store, eb)
            });
            pg_rs_call(st.summaries.cast(), |eb| {
                sift_pg_w6a_derived_note_unusable(st.summaries, st.base, store, &header, eb)
            });
        }
    }
    ok
}

/// Replaces `sift_scope_f2_stamps` (`src/col/f2/scope/am.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_f2_stamps(
    user: *mut c_void,
    scope: i32,
    stamps: *mut c_void,
    max_stamps: i32,
) -> bool {
    let st = CScopeStorageFull {
        base: user,
        summaries: user,
        summary_gen: 0,
        build: ptr::null_mut(),
        publication_cost: 0,
    };
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    if !unsafe {
        sift_scope_storage_open(
            (&raw const st).cast(),
            scope,
            (&raw mut meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        )
    } {
        return false;
    }
    unsafe {
        for j in 0..max_stamps.max(0) as usize {
            ptr::copy_nonoverlapping(
                meta.hdr.stamps[j].as_ptr(),
                stamps.cast::<u8>().add(j * 16),
                16,
            );
        }
        sift_scope_meta_close(&mut meta);
    }
    true
}

/// Replaces `sift_scope_am_stamps` (`src/col/f2/scope/am.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_am_stamps(
    summary: *mut c_void,
    stamps: *mut c_void,
    max_stamps: i32,
) -> bool {
    let mut col_meta: SiftColMetaPageData = unsafe { core::mem::zeroed() };
    let mut header: CDerivedLinkHeader = unsafe { core::mem::zeroed() };
    let mut root: CDerivedRecord = unsafe { core::mem::zeroed() };
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let mut ok = false;
    unsafe {
        pg_rs_call(summary.cast(), |eb| {
            sift_pg_w4_horizon_begin(summary.cast(), eb)
        });
        let mut eb = SiftErrBuf::zeroed();
        let st_meta = read_col_meta_eb(summary.cast(), &mut col_meta, &mut eb);
        if st_meta != SiftStatus::Ok {
            sift_pg_w4_horizon_end(summary.cast());
            pg_rs_call(summary.cast(), |e| {
                *e = eb;
                st_meta
            });
        }
        let found = cached_scope_root(summary.cast(), &col_meta, &mut header, &mut root);
        if found && header.derived_state == SIFT_DERIVED_READY {
            let r = summary_ref(&root);
            crate::scope::store::cow::api::sift_f2_scope_open_ref(
                summary.cast(),
                &r,
                (&raw mut meta).cast(),
                SIFT_SMETA_OPEN_LAZY_TOPK,
            );
            for j in 0..max_stamps.max(0) as usize {
                ptr::copy_nonoverlapping(
                    meta.hdr.stamps[j].as_ptr(),
                    stamps.cast::<u8>().add(j * 16),
                    16,
                );
            }
            sift_scope_meta_close(&mut meta);
            ok = true;
        }
        sift_pg_w4_horizon_end(summary.cast());
    }
    ok
}

/// Replaces `sift_scope_am_delta_only` (`src/col/f2/scope/am.c`).
pub(crate) unsafe fn sift_scope_am_delta_only(
    base: *mut c_void,
    index: *mut sift_abi::HostRel,
    ledger_ptr: *const CDerivedLedger,
    plan: *const CPlanSnapshot,
) -> bool {
    let ledger = unsafe { &*ledger_ptr };
    if ledger.n == 0
        || ledger.header.derived_state != SIFT_DERIVED_READY
        || !unsafe { sift_pg_w6a_derived_record(ledger_ptr, SIFT_SCOPE_STAGING_SRC_GEN) }.is_null()
        || !unsafe { sift_f2s_delta_only(base, index, ptr::null(), plan) }
    {
        return false;
    }
    let r = summary_ref(unsafe { &*ledger.records });
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    unsafe {
        crate::scope::store::cow::api::sift_f2_scope_open_ref(
            index,
            &r,
            (&raw mut meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        let cur = sift_f2s_delta_only(base, index, &meta, plan);
        sift_scope_meta_close(&mut meta);
        cur
    }
}

/// Replaces `sift_scope_am_current` (`src/col/f2/scope/am.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_am_current(
    base: *mut c_void,
    summary: *mut c_void,
    meta: *const SiftScopeMetaC,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut plan = ptr::null();
        let cm = read_col_meta(summary.cast());
        let mut ledger: CDerivedLedger = core::mem::zeroed();

        pg_rs_call(base.cast(), |eb| {
            sift_pg_w4_plan_cache_get(base.cast(), &mut plan, eb)
        });
        pg_rs_call(summary.cast(), |eb| {
            sift_pg_w6a_derived_ledger_read(summary, &cm, &mut ledger, true, eb)
        });

        let snap = sift_f2s_fresh_snapshot();
        let mut has_l0 = false;
        if !snap.is_null()
            && ledger.header.derived_state == SIFT_DERIVED_READY
            && !sift_pg_w6a_rel_is_index(base.cast())
        {
            pg_rs_call(base.cast(), |eb| {
                sift_pg_w6a_plan_has_l0(base, &mut plan, &mut has_l0, eb)
            });
        }
        let current = !snap.is_null()
            && ledger.header.derived_state == SIFT_DERIVED_READY
            && (sift_pg_w6a_rel_is_index(base.cast()) || !has_l0)
            && (ledger.header.synced_base_manifest_version == (*plan).manifest_version
                || sift_f2s_delta_only(base, summary.cast(), meta, plan))
            && sift_f2s_pairs_unchanged(summary.cast(), 0, meta, snap);
        if !snap.is_null() {
            sift_pg_base::pg::frame::pg_result(summary.cast(), || {
                sift_pg_w5b_unregister_snapshot(snap);
                Ok(())
            });
        }
        current
    }
}

/// Replaces `sift_scope_am_links_base_rows` (`src/col/f2/scope/am.c`).
pub(crate) unsafe fn sift_scope_am_links_base_rows(index: *mut sift_abi::HostRel) -> bool {
    let mut flags = 0u32;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_pg_w6a_col_meta_ro_compat(index, &mut flags, eb)
        })
    };
    (flags & SIFT_ROCOMPAT_SCOPE_BASE_ROWS as u32) != 0
}

/// Replaces `sift_scope_am_stored_share` (`src/col/f2/scope/am.c`).
pub unsafe fn sift_scope_am_stored_share(base: *mut c_void, summary: *mut c_void) -> f64 {
    let mut syn = [0u8; 2032];
    let mut has_syn = false;
    let meta = unsafe {
        sift_scope_plan_synopsis_read_meta(summary.cast(), syn.as_mut_ptr().cast(), &mut has_syn)
    };
    let bmeta = unsafe { read_col_meta(base.cast()) };
    let mut header: CDerivedLinkHeader = unsafe { core::mem::zeroed() };
    let mut root: CDerivedRecord = unsafe { core::mem::zeroed() };
    let ready = if has_syn {
        syn[48] == SIFT_DERIVED_READY
    } else {
        unsafe {
            cached_scope_root(summary.cast(), &meta, &mut header, &mut root)
                && header.derived_state == SIFT_DERIVED_READY
        }
    };
    let covered = if has_syn {
        u64::from_ne_bytes(syn[88..96].try_into().unwrap_or([0; 8]))
    } else {
        meta.total_rows
    };
    sift_rs_f2b_stored_share(ready, covered, bmeta.total_rows)
}

pub(super) unsafe fn checkpoint_pairs_changed(
    index: *mut sift_abi::HostRel,
    old: &SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    for_refresh: bool,
) -> bool {
    let sp = unsafe { sift_pg_scope_spec_at(index, 0) };
    if sp.is_null() {
        return true;
    }
    let (mut heap_oid, mut heap, mut locked) = (0u32, ptr::null_mut(), false);
    unsafe {
        pg_rs_call(index, |eb| {
            sift_pg_w6a_lock_heap_nowait(index, &mut heap_oid, &mut heap, &mut locked, eb)
        });
    }
    if heap.is_null() {
        return true;
    }
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    cfg.spec = sp;
    if ((*old).hdr.flags & SIFT_SMETA_CODED_MEM) != 0 {
        cfg.mem =
            unsafe { sift_f2s_mem_open(heap, index, ptr::null(), (&raw const cfg).cast(), false) }
                .cast();
    }
    let differ =
        unsafe { sift_f2s_checkpoint_changed(index.cast(), heap, &cfg, old, snap, for_refresh) };
    unsafe { sift_pg_w6a_unlock_heap(heap_oid, heap, locked) };
    differ
}

pub(super) unsafe fn deltas_unread(
    base: *mut c_void,
    index: *mut sift_abi::HostRel,
    previous: &CDerivedLedger,
    for_refresh: bool,
) -> bool {
    if previous.n == 0 || previous.header.derived_state != SIFT_DERIVED_READY {
        return false;
    }
    let min_absorb = if !for_refresh
        || (unsafe {
            sift_pg_w6a_maint_step_active()
                && sift_pg_w6a_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC
        }) {
        SIFT_SCOPE_DUE_PAIR_EDITS
    } else {
        1
    };
    let r = summary_ref(unsafe { &*previous.records });
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let mut plan: *const CPlanSnapshot = ptr::null();
    unsafe {
        crate::scope::store::cow::api::sift_f2_scope_open_ref(
            index,
            &r,
            (&raw mut meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        pg_rs_call(base.cast(), |eb| {
            sift_pg_w4_plan_cache_get(base.cast(), &mut plan, eb)
        });
        let unread = sift_f2s_plan_deltas_unread(
            base,
            index,
            (&raw const meta),
            plan.cast(),
            min_absorb.into(),
        );
        sift_scope_meta_close(&mut meta);
        unread
    }
}

pub(super) unsafe fn scope_pairs_refresh_needed(
    index: *mut sift_abi::HostRel,
    previous: *const CDerivedLedger,
    for_refresh: bool,
    restamp_journal: bool,
) -> bool {
    let prev = unsafe { &*previous };
    if prev.n == 0
        || !unsafe { sift_pg_w6a_derived_record(previous, SIFT_SCOPE_STAGING_SRC_GEN) }.is_null()
    {
        return true;
    }
    let snap = unsafe { sift_f2s_fresh_snapshot() };
    if snap.is_null() {
        return true;
    }
    let r = summary_ref(unsafe { &*prev.records });
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let mut journal_lagged = false;
    unsafe {
        crate::scope::store::cow::api::sift_f2_scope_open_ref(
            index,
            &r,
            (&raw mut meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        let mut changed = !sift_f2s_pair_journals_current(
            index,
            0,
            &meta,
            snap,
            for_refresh,
            &mut journal_lagged,
        );
        if !changed && restamp_journal && journal_lagged {
            changed = true;
        }
        if changed {
            let mut tmp = [CScopeStampImage::default(); 3];
            let mut why = 0i32;
            pg_rs_call(index, |eb| {
                sift_pg_w6a_scope_take(index, 0, snap, tmp.as_mut_ptr().cast(), &mut why, eb)
            });
            if why != SIFT_CONN_OK {
                changed = checkpoint_pairs_changed(index, &meta, snap, for_refresh);
            }
        }
        sift_scope_meta_close(&mut meta);
        sift_pg_base::pg::frame::pg_result(index, || {
            sift_pg_w5b_unregister_snapshot(snap);
            Ok(())
        });
        changed
    }
}

pub unsafe extern "C" fn sift_rs_f2b_am_refresh_needed(
    base: *mut c_void,
    index: *mut sift_abi::HostRel,
    previous: *const CDerivedLedger,
    for_refresh: bool,
) -> bool {
    let prev = unsafe { &*previous };
    if unsafe {
        scope_pairs_refresh_needed(index, previous, for_refresh, true)
            || !sift_scope_am_links_base_rows(index)
            || deltas_unread(base, index, prev, for_refresh)
    } {
        return true;
    }
    prev.n > 0
        && unsafe { sift_scope_cow_needs_repack(index, (&raw const (*prev.records).part).cast()) }
}

/// Replaces `sift_scope_am_pairs_changed_nowait` (`src/col/f2/scope/am.c`).
pub(crate) unsafe fn sift_scope_am_pairs_changed_nowait(
    index: *mut sift_abi::HostRel,
    ledger: *const CDerivedLedger,
) -> bool {
    let mut locks = ptr::null_mut();
    let changed = unsafe {
        sift_f2s_scope_tables_lock_nowait(index, 0, &mut locks)
            && scope_pairs_refresh_needed(index, ledger, false, false)
    };
    unsafe { sift_f2s_scope_tables_unlock(locks) };
    changed
}
