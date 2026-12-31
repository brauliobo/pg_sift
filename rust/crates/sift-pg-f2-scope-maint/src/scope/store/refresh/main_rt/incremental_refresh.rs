use super::*;
use crate::f2::scope::store::common::mcxt_create_switch;
use sift_f2_scope_store::refresh::{Mode, RefreshRequest, Refreshed};
use sift_pg_base::zero::FromZeros;
pub(crate) fn cap_maint_reader_lru(m: &mut SiftScopeMetaC) {
    if !m.chunk_reader.is_null() {
        let cr = unsafe { &mut *m.chunk_reader.cast::<CScopeChunkReader>() };
        cr.nlru = sift_f2_scope_store::refresh_exec::compute_maint_lru_slots(
            (sift_pg_w6b_mem_raw_maint() / 8) as usize,
            SIFT_SCOPE_CHUNK_BYTES,
            SIFT_SCOPE_SUB_LRU_SLOTS as u32,
        );
    }
}
pub(crate) unsafe fn sift_scope_storage_refresh(
    storage: &CScopeStorageFull,
    heap: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    cfg: &CScopeCfgFull,
    mr: &CManifestRead,
    snap: *mut sift_abi::HostSnap,
    summary: &mut SiftPartDesc,
    cap: u64,
    building: bool,
    frontier: u64,
) -> i32 {
    unsafe {
        let (cx, parent) = mcxt_create_switch(storage.summaries.cast(), c"sift scope summary refresh", false);
        let mut mem = CMemTracker::default();
        let mut out_ref = CSiftManifestScopeRef {
            scope_ord: (*cfg).ord as u16,
            flags: SIFT_SCOPEREF_ACTIVE,
            pad: 0,
            header_blk: (*summary).header_blk,
            meta_gen: (*summary).part_gen,
        };
        let mut old: SiftScopeMetaC = FromZeros::new_zeroed();
        let mode = if !building
            && sift_pg_w6a_maint_step_active()
            && sift_pg_w6a_derived_refresh_mode(storage.summaries.cast()) == SIFT_DERIVED_ASYNC
        {
            Mode::Due
        } else {
            Mode::Forced
        };
        sift_pg_w6b_mem_init_maint(&mut mem, c"scope_refresh".as_ptr(), cx.cast());
        sift_f2_scope_open_ref(
            storage.summaries.cast(),
            &out_ref,
            (&raw mut old).cast(),
            SIFT_SMETA_OPEN_NO_CACHE_PUT | SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        cap_maint_reader_lru(&mut old);
        let input =
            RefreshInput { storage, heap, store, base: cfg, mr, snap, summary, skip_parts: !building, frontier };
        let cap = sift_f2_scope_store::refresh_exec::compute_storage_refresh_cap(cap, storage.publication_cost);
        let request = RefreshRequest { mode, separate: true, cap };
        let outcome = if sift_pg_w6a_maint_step_lock_waiter() {
            Ok(None)
        } else {
            refresh_incremental(input, &mut old, &request, &mut out_ref).map(Some)
        };
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(e) => {
                drop(parent);
                crate::pg_result(storage.summaries.cast(), || Err(e));
                return SIFT_SCOPE_REFRESH_DEFERRED;
            }
        };
        sift_scope_meta_close(&mut old);
        let _ = sift_pg_w6b_mem_used(&mut mem);
        sift_pg_w6b_mem_end(&mut mem);
        drop(parent);
        sift_pg_w6b_mem_delete_release(cx.cast());
        let (refreshed, held, reason) =
            outcome.map_or((Refreshed::Rebuild, false, None), |o| (o.refreshed, o.held, o.reason));
        let res = sift_f2_scope_store::refresh_exec::classify_storage_refresh_result(
            sift_pg_w6a_maint_step_lock_waiter(),
            refreshed != Refreshed::Rebuild,
            (out_ref.flags & SIFT_SCOPEREF_ACTIVE) != 0,
            refreshed == Refreshed::Done { partial: true },
            held,
        );
        if res == SIFT_SCOPE_REFRESH_REBUILD {
            sift_pg_w6b_log_refresh_fallback(storage.summaries.cast(), reason.map_or(ptr::null(), CStr::as_ptr));
        }
        res
    }
}
pub(crate) unsafe fn refresh_one(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    base: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
    mode: Mode,
) -> CSiftManifestScopeRef {
    unsafe {
        let storage = CScopeStorageFull {
            base: rel.cast(),
            summaries: rel.cast(),
            summary_gen: 0,
            build: ptr::null_mut(),
            publication_cost: 0,
        };
        let mut old: SiftScopeMetaC = FromZeros::new_zeroed();
        let mut out_ref = CSiftManifestScopeRef::default();
        let mut cfg: CScopeCfgFull = ptr::read(base);
        if !sift_f2s_buildable(heap, rel, store.cast(), base, mr, snap) {
            return out_ref;
        }
        if !sift_f2s_object(rel, cfg.ord, &mut old, SIFT_SMETA_OPEN_NO_CACHE_PUT | SIFT_SMETA_OPEN_LAZY_TOPK) {
            sift_pg_w6b_note_fallback_reason(c"no_previous");
            return rebuild_full(heap, rel, store, base, mr, snap);
        }
        cap_maint_reader_lru(&mut old);
        let input = RefreshInput {
            storage: &storage,
            heap,
            store,
            base: &*base,
            mr: &*mr,
            snap,
            summary: ptr::null_mut(),
            skip_parts: true,
            frontier: 0,
        };
        let request = RefreshRequest { mode, separate: false, cap: 0 };
        let mut patched = false;
        crate::pg_result(rel, || {
            let outcome = refresh_incremental(input, &mut old, &request, &mut out_ref)?;
            patched = outcome.refreshed != Refreshed::Rebuild;
            Ok(())
        });
        if !patched && old.hdr.schema_hash == u64::from((*(*store).schema).hash) && !cfg.explicit_rings {
            sift_f2s_cfg_rings_of(&mut cfg, store, &old);
            cfg.topk = (*base).topk;
            cfg.explicit_rings = true;
        }
        let old_packed = scope_meta_packed_bytes(&old);
        sift_scope_meta_close(&mut old);
        if patched {
            out_ref
        } else {
            // Defer early when a partly spent step cannot fit the previous summary's write+WAL
            // cost, avoiding a wasted multi-second rebuild that packed_rt would discard.
            let started = sift_pg_w6a_maint_step_bytes();
            if !scope_rebuild_fits_step(rel, old_packed, started) {
                return out_ref;
            }
            rebuild_full(heap, rel, store, &cfg, mr, snap)
        }
    }
}
unsafe fn refresh_due(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    cfg: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    unsafe { refresh_one(heap, rel, store, cfg, mr, snap, Mode::Due) }
}
unsafe fn refresh_merged(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    cfg: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    unsafe { refresh_one(heap, rel, store, cfg, mr, snap, Mode::Merged) }
}
#[cfg(feature = "testing")]
unsafe fn refresh_stale_for_test(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    cfg: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    unsafe { refresh_one(heap, rel, store, cfg, mr, snap, Mode::Forced) }
}
pub(crate) unsafe fn refresh_scopes(rel: *mut sift_abi::HostRel, build: ScopeBuilderFn) -> i32 {
    unsafe {
        let mut store = ptr::null_mut();
        crate::pg_result(rel, || sift_pg_f2_store_open(rel, &mut store));
        let nscope = sift_f2s_nscopes(store).min(crate::abi::consts::SIFT_SCOPE_MAX as i32);
        if nscope <= 0 {
            return 0;
        }
        let heap = if sift_pg_store_is_table(store) {
            rel
        } else {
            let mut h = ptr::null_mut();
            crate::pg_result(rel, || {
                h = sift_pg_w6b_table_open_fact_nowait(rel)?;
                Ok(())
            });
            if h.is_null() {
                return 0;
            }
            h
        };
        let mut keystores_ensured = heap == rel;
        let budget = sift_pg_w6a_f2_step_budget();
        let mut nnews = 0i32;
        let mut run_again = true;
        for _ in 0..16 {
            let mut mr: CManifestRead = FromZeros::new_zeroed();
            let mut news: [CSiftManifestScopeRef; crate::abi::consts::SIFT_SCOPE_MAX] = FromZeros::new_zeroed();
            let mut expect: [CSiftManifestScopeRef; crate::abi::consts::SIFT_SCOPE_MAX] = FromZeros::new_zeroed();
            let mut n_built: usize = 0;
            let mut needs_refresh = [false; crate::abi::consts::SIFT_SCOPE_MAX];
            let mut stale = 0i32;
            let mut no_snap = false;
            let mut snap: *mut sift_abi::HostSnap = ptr::null_mut();
            pg_rs_call(rel, |eb| sift_host_check_interrupts(eb));
            crate::pg_result(rel, || sift_pg_w6b_fsm_reclaim(rel));
            let bridge_pin = sift_f2s_bridge_build_begin(rel);
            crate::pg_result(rel, || sift_pg_w4_horizon_begin(rel));
            for s in 0..nscope {
                needs_refresh[s as usize] = sift_f2s_ready(rel, store.cast(), s) && !sift_f2_scope_current(rel, s);
                if needs_refresh[s as usize] {
                    stale += 1;
                }
            }
            let mut got_mr = false;
            if stale > 0 {
                crate::pg_result(rel, || {
                    sift_pg_w6b_try_settled_manifest(rel, store.cast(), budget, &mut mr, &mut got_mr)
                });
            }
            if stale > 0 && got_mr {
                snap = sift_f2s_fresh_snapshot();
                if snap.is_null() {
                    no_snap = true;
                } else {
                    let expect_all = sift_f2s_expect_refs(rel, nscope);
                    if !keystores_ensured {
                        crate::pg_result(rel, || sift_pg_w6b_scope_keystores(heap, rel));
                        keystores_ensured = true;
                    }
                    let expect_all_s = sift_pg_base::guard::opt_slice(expect_all, (nscope) as usize);
                    for s in 0..nscope {
                        if sift_pg_w6b_maint_step_spent(budget) {
                            break;
                        }
                        if !needs_refresh[s as usize] {
                            continue;
                        }
                        let mut sc = CScopeCfgFull::default();
                        sift_pg_w6b_maint_stage(SCOPE_REFRESH_PHASE, s, nscope);
                        crate::pg_result(rel, || sift_pg_w6b_vacuum_delay_point());
                        sift_f2s_cfg(rel, store, s, (&raw mut sc).cast());
                        let built = sift_f2s_build_scratch(build, heap, rel, store.cast(), &sc, &mr, snap);
                        crate::pg_result(rel, || sift_pg_w6b_pace_pay());
                        if (built.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                            expect[n_built] = expect_all_s[s as usize];
                            news[n_built] = built;
                            n_built += 1;
                        }
                    }
                    sift_pg_base::guard::free_opt(expect_all);
                }
            }
            if !snap.is_null() {
                sift_pg_base::pg::frame::pg_result(rel, || {
                    sift_pg_w5b_unregister_snapshot(snap);
                    Ok(())
                });
            }
            sift_pg_w4_horizon_end(rel);
            if stale == 0 {
                sift_f2s_bridge_build_end(bridge_pin, false);
                run_again = false;
                break;
            }
            if no_snap {
                sift_f2s_bridge_build_end(bridge_pin, false);
                if !mr.entries.is_null() {
                    sift_host_free(mr.entries.cast_mut());
                }
                break;
            }
            #[cfg(feature = "testing")]
            if n_built > 0 {
                let cm = &mut *crate::scope::store::abi::SIFT_TEST_F2_SCOPE_CAS_MISSES.as_ptr();
                if *cm > 0 {
                    expect[0].flags = SIFT_SCOPEREF_ACTIVE;
                    expect[0].meta_gen = 0;
                    *cm -= 1;
                }
            }
            let applied =
                n_built == 0 || sift_f2s_commit_scopes_cas(rel, news.as_mut_ptr(), expect.as_ptr(), n_built as i32);
            sift_f2s_bridge_build_end(bridge_pin, false);
            if !mr.entries.is_null() {
                sift_host_free(mr.entries.cast_mut());
            }
            if applied {
                nnews = n_built as i32;
                run_again = false;
                break;
            }
        }
        if run_again || sift_pg_w6b_is_autovacuum() && sift_pg_w6b_maint_step_spent(budget) {
            crate::pg_result(rel, || sift_pg_w6b_maint_request_refresh(rel));
        }
        sift_f2s_bridge_prune(rel);
        if heap != rel {
            sift_pg_w4_table_close_nolock(heap);
        }
        let _ = sift_f2s_release_made_quiet;
        nnews
    }
}
pub unsafe fn sift_f2_scope_refresh(rel: *mut sift_abi::HostRel) -> i32 {
    unsafe { refresh_scopes(rel, refresh_due) }
}
pub unsafe fn sift_f2_scope_refresh_merged(rel: *mut sift_abi::HostRel) -> i32 {
    unsafe { refresh_scopes(rel, refresh_merged) }
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_f2_scope_refresh_stale(rel: *mut sift_abi::HostRel) -> i32 {
    unsafe { refresh_scopes(rel, refresh_stale_for_test) }
}
