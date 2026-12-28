use super::*;
use crate::f2::scope::store::common::mcxt_create_switch;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(crate) struct RefreshIncrementalArgs<'a0, 'a1, 'a2> {
    pub(crate) storage: &'a0 CScopeStorageFull,
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) store: *mut CF2Store,
    pub(crate) base: *const CScopeCfgFull,
    pub(crate) mr: *const CManifestRead,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) old_in: &'a1 mut SiftScopeMetaC,
    pub(crate) mode: i32,
    pub(crate) cap: u64,
    pub(crate) allow_v3_skip: bool,
    pub(crate) frontier: u64,
    pub(crate) partial_out: *mut bool,
    pub(crate) held_out: *mut bool,
    pub(crate) out_ref: &'a2 mut CSiftManifestScopeRef,
    pub(crate) summary: *mut SiftPartDesc,
    pub(crate) fallback_reason_out: *mut *const c_char,
}
pub(crate) unsafe fn refresh_incremental(
    RefreshIncrementalArgs {
        storage,
        heap,
        store,
        base,
        mr,
        snap,
        old_in,
        mode,
        cap,
        allow_v3_skip,
        frontier,
        partial_out,
        held_out,
        out_ref,
        summary,
        fallback_reason_out,
    }: RefreshIncrementalArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let rel = storage.base;
        let owner = sift_scope_am_owner(storage);
        let mut edits: *mut SiftScopePairMapC = ptr::null_mut();
        let mut pairs: *mut SiftScopePairMapC = ptr::null_mut();
        let mut changed = CConnKeysFull::default();
        let mut diff = CF2PartDiff::default();
        let mut cfg: CScopeCfgFull = ptr::read(base);
        let mut rbudget: CScopeRefreshBudget = FromZeros::new_zeroed();
        let mut fresh_stamps = [[0u8; 16]; 3];
        let (mut can_restamp, mut composed, mut ranged, mut journal_lagged) =
            (false, false, false, false);
        let mut hplan: CScopeHandoffPlan = FromZeros::new_zeroed();
        let mut handed_off: SiftScopeMetaC = FromZeros::new_zeroed();
        let mut pair_fallback: *const c_char = ptr::null();
        let mut old: *mut SiftScopeMetaC = old_in;
        let cur = sift_host_current_mcxt();
        sift_f2s_refresh_budget_prepare((&raw mut rbudget).cast(), cur, sift_f2s_build_mem(&cfg));
        let member_cap = sift_f2s_refresh_member_cap((&raw const rbudget).cast());
        {
            let hash_eq = (*old).hdr.schema_hash == u64::from((*(*store).schema).hash);
            let bins_ok = hash_eq && sift_f2s_base_bins_match(base, old);
            let maps_ok =
                bins_ok && sift_f2s_maps_of((&raw mut cfg).cast(), store.cast(), old.cast());
            let lists_ok = maps_ok && sift_f2s_lists_of(&mut cfg, store, old);
            let stored_m = if lists_ok {
                u16::from(sift_f2s_stored_measures(&cfg, old))
            } else {
                0
            };
            let cuts_ok = lists_ok
                && sift_f2s_map_cuts_match(base.cast(), (&raw const (*old).map_meas).cast());
            let bkts_ok = lists_ok && sift_f2s_lists_buckets_match(&*store, base, &*old);
            if !sift_f2_scope_store::refresh_exec::refresh_schema_compatible(
                sift_f2_scope_store::refresh_exec::RefreshSchemaCompatibleArgs {
                    schema_hash_eq: hash_eq,
                    base_bins_ok: bins_ok,
                    maps_ok,
                    lists_ok,
                    stored_measures: stored_m,
                    cfg_nmeas: cfg.shape.nmeas,
                    map_cuts_ok: cuts_ok,
                    lists_buckets_ok: bkts_ok,
                    old_has_dsets: ((*old).hdr.flags & SIFT_SMETA_DSETS) != 0,
                    cfg_ndsets: cfg.shape.ndsets,
                    old_dset_filter: sift_scope_dset_filter_meas(&*old),
                    cfg_dset_filter: cfg.dset_filter_meas,
                },
            ) {
                note_fallback_reason(fallback_reason_out, c"schema_mismatch".as_ptr());
                return false;
            }
        }
        if allow_v3_skip {
            sift_f2s_diff_parts(rel.cast(), old, mr.cast(), (&raw mut diff).cast());
        } else {
            diff.no_v3_skip = true;
            sift_f2s_diff_parts_with_mode(
                rel.cast(),
                old,
                mr.cast(),
                false,
                (&raw mut diff).cast(),
            );
        }
        sift_f2s_diff_deltas(
            rel.cast(),
            store.cast(),
            (&raw const cfg).cast(),
            old.cast(),
            mr.cast(),
            (&raw mut diff).cast(),
        );
        if sift_f2s_refresh_hold_after((&raw mut diff).cast(), frontier) && !held_out.is_null() {
            *held_out = true;
        }
        let ord = (*base).ord;
        if !sift_f2s_refresh_edits(SiftF2sRefreshEditsArgs {
            rel: owner.cast(),
            ord,
            m: old,
            snap,
            cap: member_cap,
            changed: &mut changed,
            edits: &mut edits,
            allow_write: true,
            fb: &mut pair_fallback,
            journal_lagged: &mut journal_lagged,
        }) {
            let mut ckpt_reason = ptr::null();
            let mn = (*mr).n.max(0) as usize;
            let mut ebytes = vec![0u64; mn.max(1)];
            for k in 0..mn {
                ebytes[k] = *((*mr).entries.byte_add(k * 192 + 136).cast::<u64>());
            }
            let rebuild_steps = sift_rs_f2b_refresh_rebuild_steps(
                opt_slice(ebytes.as_ptr(), (mn as u32) as usize),
                cap,
            );
            if !sift_f2s_checkpoint_diff_pairs(SiftF2sCheckpointDiffPairsArgs {
                storage: core::ptr::from_ref(storage).cast(),
                heap,
                store: store.cast(),
                cfg: (&raw mut cfg).cast(),
                snap,
                old: old.cast(),
                rb: (&raw mut rbudget).cast(),
                live_rows: diff.kept_rows + diff.added_rows,
                rebuild_steps,
                changed: (&raw mut changed).cast(),
                edits_out: (&raw mut edits).cast(),
                ranged: &mut ranged,
                fallback_reason_out: &mut ckpt_reason,
            }) {
                sift_f2s_range_resume_clear(owner, ord);
                note_fallback_reason(
                    fallback_reason_out,
                    if !ckpt_reason.is_null() {
                        ckpt_reason
                    } else {
                        c"journal_unavailable".as_ptr()
                    },
                );
                return false;
            }
            if !ranged {
                let mut why = 0i32;
                pg_rs_call(owner.cast(), |eb| {
                    sift_pg_w6a_scope_take(
                        owner.cast(),
                        ord,
                        snap,
                        fresh_stamps.as_mut_ptr().cast(),
                        &mut why,
                        eb,
                    )
                });
                can_restamp = why == SIFT_CONN_OK;
            }
        } else if !edits.is_null()
            && (*edits).npairs > sift_f2s_refresh_pair_cap((&raw const rbudget).cast())
        {
            free_pair_maps(ptr::null_mut(), edits);
            sift_conn_keys_free((&raw mut changed).cast::<SiftConnKeysC>());
            note_fallback_reason(fallback_reason_out, c"journal_unavailable".as_ptr());
            return false;
        } else if changed.n == 0 && journal_lagged && !ranged {
            let mut why = 0i32;
            pg_rs_call(owner.cast(), |eb| {
                sift_pg_w6a_scope_take(
                    owner.cast(),
                    ord,
                    snap,
                    fresh_stamps.as_mut_ptr().cast(),
                    &mut why,
                    eb,
                )
            });
            if why == SIFT_CONN_OK {
                let nj = sift_pg_scope_njournals(sift_pg_scope_spec_at(owner.cast(), ord).cast())
                    .clamp(0, 3) as usize;
                let mut oraw = [[0u8; 16]; 3];
                for j in 0..nj {
                    let st_row = (*old).hdr.stamps[j];
                    oraw[j].copy_from_slice(&st_row[..16]);
                }
                can_restamp = sift_rs_f2b_refresh_stamps_differ(
                    opt_slice(fresh_stamps.as_ptr(), (nj as u32) as usize),
                    opt_slice(oraw.as_ptr(), (nj as u32) as usize),
                    nj as u32,
                );
            }
        }
        if changed.n > 0 && !storage.build.is_null() {
            (*storage.build).trigger = SIFT_DTRIG_SCOPE_PAIRS;
        }
        if sift_f2s_diff_unchanged((&raw const diff).cast(), changed.n) {
            if !summary.is_null() && !can_restamp {
                free_pair_maps(pairs, edits);
                return true;
            }
            if can_restamp
                && refresh_restamp_only(RefreshRestampOnlyArgs {
                    storage,
                    owner: owner.cast(),
                    ord,
                    old: &*old,
                    fresh_stamps: &fresh_stamps,
                    rbudget: &mut rbudget,
                    out_ref,
                    summary,
                })
            {
                free_pair_maps(pairs, edits);
                return true;
            }
        }
        if diff.nretired > 0 {
            let read_bloom = sift_f2s_read_bloom(rel.cast(), store, &cfg, ptr::null());
            if changed.n == 0 {
                let mut handoff_old = *old;
                if can_restamp {
                    let nj =
                        sift_pg_scope_njournals(sift_pg_scope_spec_at(owner.cast(), ord).cast())
                            .clamp(0, 3) as usize;
                    for j in 0..nj {
                        handoff_old.hdr.stamps[j][..16].copy_from_slice(&fresh_stamps[j]);
                    }
                }
                if sift_f2s_lineage_try_handoff(
                    core::ptr::from_ref(storage).cast(),
                    rel.cast(),
                    &handoff_old,
                    (&raw const diff).cast(),
                    read_bloom,
                    out_ref,
                    summary.cast(),
                ) {
                    if ((*out_ref).flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                        sift_pg_w6a_progress_build_inputs(
                            u64::from(diff.nkept) + u64::from(diff.nadded),
                            0,
                        );
                    }
                    free_pair_maps(pairs, edits);
                    return true;
                }
            }
            hplan.pool_budget = (&raw mut rbudget.pool_budget).cast();
            if sift_f2s_lineage_compose_handoff(
                rel.cast(),
                old,
                (&raw mut diff).cast(),
                read_bloom,
                &raw mut hplan,
                &mut handed_off,
            ) {
                old = &mut handed_off;
                composed = true;
            }
        }
        let has_folded = !composed
            && !can_restamp
            && !ranged
            && mode != SCOPE_REFRESH_FORCED
            && !(mode == SCOPE_REFRESH_MERGED && diff.nretired > 0)
            && sift_f2s_lineage_has_folded(
                rel.cast(),
                diff.retired,
                diff.nretired,
                false,
                ptr::null_mut(),
            );
        if sift_f2_scope_store::refresh_exec::refresh_overlay_skippable(
            composed,
            can_restamp,
            ranged,
            mode,
            diff.nretired,
            has_folded,
            sift_f2s_due((&raw const diff).cast(), changed.n),
        ) {
            free_pair_maps(pairs, edits);
            sift_pg_w6b_scope_note(c"overlay_skipped".as_ptr(), false);
            return true;
        }
        if pairs.is_null() && !edits.is_null() && changed.n > 0 {
            if (*old).pair_ckpt_v2.len > 0 && sift_pck2_exact(&(*old).pair_ckpt_v2) {
                pairs = sift_pck2_overlay_pairmap(
                    &(*old).pair_ckpt_v2,
                    edits,
                    changed.keys,
                    changed.n,
                    (*old).hdr.nkeys,
                );
            } else {
                let old_pm = sift_scope_member_pairmap(old);
                pairs = sift_f2s_merge_pairs(
                    old_pm,
                    edits,
                    &changed,
                    ((*old).hdr.flags & SIFT_SMETA_MULTISET) != 0,
                );
            }
        }
        if pairs.is_null() && changed.n > 0 && !pair_fallback.is_null() {
            #[cfg(feature = "testing")]
            crate::scope::store::pg_leaf::debug1_str(&format!(
                "scope pair refresh fallback: reason={}",
                CStr::from_ptr(pair_fallback).to_string_lossy()
            ));
            note_fallback_reason(fallback_reason_out, pair_fallback);
        }
        if summary.is_null() && diff.kept_rows == 0 && diff.nadded > 0 {
            free_pair_maps(pairs, ptr::null_mut());
            handoff_cleanup(composed, &mut hplan, &mut handed_off);
            note_fallback_reason(fallback_reason_out, c"no_kept_rows".as_ptr());
            return false;
        }
        let total_added = diff.nadded;
        if cap > 0 && sift_f2s_refresh_cap_diff((&raw mut diff).cast(), cap) {
            if diff.nretired > 0 {
                free_pair_maps(pairs, ptr::null_mut());
                handoff_cleanup(composed, &mut hplan, &mut handed_off);
                note_fallback_reason(fallback_reason_out, c"rebuild_cost".as_ptr());
                return false;
            }
            sift_pg_base::guard::write_opt(partial_out, true);
        } else if ranged && !partial_out.is_null() {
            *partial_out = true;
        }
        if !refresh_write_budgeted(RefreshWriteBudgetedArgs {
            storage,
            heap,
            store,
            of_old: &cfg,
            mr,
            snap: snap.cast(),
            old: &mut *old,
            diff: &diff,
            changed: &mut changed,
            pairs,
            out_ref,
            summary,
            rb_in: &mut rbudget,
            remapped_compaction: composed,
            ranged,
            fallback_reason_out,
        }) {
            handoff_cleanup(composed, &mut hplan, &mut handed_off);
            note_fallback_reason(fallback_reason_out, c"write_fallback".as_ptr());
            return false;
        }
        if ((*out_ref).flags & SIFT_SCOPEREF_ACTIVE) != 0 {
            sift_pg_w6a_progress_build_inputs(
                u64::from(diff.nkept) + u64::from(diff.nadded),
                u64::from(total_added - diff.nadded),
            );
        }
        #[cfg(feature = "testing")]
        {
            let mut folded_rows = 0u64;
            if sift_f2s_lineage_has_folded(
                rel.cast(),
                diff.retired,
                diff.nretired,
                false,
                &mut folded_rows,
            ) {
                sift_pg_w6b_note_folded_rows(folded_rows);
            }
        }
        handoff_cleanup(composed, &mut hplan, &mut handed_off);
        true
    }
}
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
pub(crate) struct SiftScopeStorageRefreshArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) storage: &'a0 CScopeStorageFull,
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) store: *mut CF2Store,
    pub(crate) cfg: &'a1 CScopeCfgFull,
    pub(crate) mr: &'a2 CManifestRead,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) summary: &'a3 mut SiftPartDesc,
    pub(crate) cap: u64,
    pub(crate) building: bool,
    pub(crate) frontier: u64,
}
pub(crate) unsafe fn sift_scope_storage_refresh(
    SiftScopeStorageRefreshArgs {
        storage,
        heap,
        store,
        cfg,
        mr,
        snap,
        summary,
        cap,
        building,
        frontier,
    }: SiftScopeStorageRefreshArgs<'_, '_, '_, '_>,
) -> i32 {
    unsafe {
        let (cx, parent) = mcxt_create_switch(
            storage.summaries.cast(),
            c"sift scope summary refresh",
            false,
        );
        let mut mem = CMemTracker::default();
        let mut out_ref = CSiftManifestScopeRef {
            scope_ord: (*cfg).ord as u16,
            flags: SIFT_SCOPEREF_ACTIVE,
            pad: 0,
            header_blk: (*summary).header_blk,
            meta_gen: (*summary).part_gen,
        };
        let mut old: SiftScopeMetaC = FromZeros::new_zeroed();
        let (mut partial, mut held) = (false, false);
        let mut fallback_reason = ptr::null();
        let mode = if !building
            && sift_pg_w6a_maint_step_active()
            && sift_pg_w6a_derived_refresh_mode(storage.summaries.cast()) == SIFT_DERIVED_ASYNC
        {
            SCOPE_REFRESH_DUE
        } else {
            SCOPE_REFRESH_FORCED
        };
        sift_pg_w6b_mem_init_maint(&mut mem, c"scope_refresh".as_ptr(), cx.cast());
        sift_f2_scope_open_ref(
            storage.summaries.cast(),
            &out_ref,
            (&raw mut old).cast(),
            SIFT_SMETA_OPEN_NO_CACHE_PUT | SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        cap_maint_reader_lru(&mut old);
        let patched = !sift_pg_w6a_maint_step_lock_waiter()
            && refresh_incremental(RefreshIncrementalArgs {
                storage,
                heap,
                store,
                base: cfg,
                mr,
                snap,
                old_in: &mut old,
                mode,
                cap: sift_f2_scope_store::refresh_exec::compute_storage_refresh_cap(
                    cap,
                    storage.publication_cost,
                ),
                allow_v3_skip: !building,
                frontier,
                partial_out: &mut partial,
                held_out: &mut held,
                out_ref: &mut out_ref,
                summary,
                fallback_reason_out: &mut fallback_reason,
            });
        sift_scope_meta_close(&mut old);
        let _ = sift_pg_w6b_mem_used(&mut mem);
        sift_pg_w6b_mem_end(&mut mem);
        let _ = sift_pg_mcxt_switch(parent);
        sift_pg_w6b_mem_delete_release(cx.cast());
        let res = sift_f2_scope_store::refresh_exec::classify_storage_refresh_result(
            sift_pg_w6a_maint_step_lock_waiter(),
            patched,
            (out_ref.flags & SIFT_SCOPEREF_ACTIVE) != 0,
            partial,
            held,
        );
        if res == SIFT_SCOPE_REFRESH_REBUILD {
            sift_pg_w6b_log_refresh_fallback(storage.summaries.cast(), fallback_reason);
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
    mode: i32,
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
        if !sift_f2s_object(
            rel,
            cfg.ord,
            &mut old,
            SIFT_SMETA_OPEN_NO_CACHE_PUT | SIFT_SMETA_OPEN_LAZY_TOPK,
        ) {
            sift_pg_w6b_note_fallback_reason(c"no_previous".as_ptr());
            return rebuild_full(heap, rel, store, base, mr, snap);
        }
        cap_maint_reader_lru(&mut old);
        let patched = refresh_incremental(RefreshIncrementalArgs {
            storage: &storage,
            heap,
            store,
            base,
            mr,
            snap,
            old_in: &mut old,
            mode,
            cap: 0,
            allow_v3_skip: true,
            frontier: 0,
            partial_out: ptr::null_mut(),
            held_out: ptr::null_mut(),
            out_ref: &mut out_ref,
            summary: ptr::null_mut(),
            fallback_reason_out: ptr::null_mut(),
        });
        if !patched
            && old.hdr.schema_hash == u64::from((*(*store).schema).hash)
            && !cfg.explicit_rings
        {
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
    unsafe { refresh_one(heap, rel, store, cfg, mr, snap, SCOPE_REFRESH_DUE) }
}
unsafe fn refresh_merged(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    cfg: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    unsafe { refresh_one(heap, rel, store, cfg, mr, snap, SCOPE_REFRESH_MERGED) }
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
    unsafe { refresh_one(heap, rel, store, cfg, mr, snap, SCOPE_REFRESH_FORCED) }
}
pub(crate) unsafe fn refresh_scopes(rel: *mut sift_abi::HostRel, build: ScopeBuilderFn) -> i32 {
    unsafe {
        let mut store = ptr::null_mut();
        pg_rs_call(rel, |eb| sift_pg_f2_store_open(rel, &mut store, eb));
        let nscope = sift_f2s_nscopes(store).min(crate::abi::consts::SIFT_SCOPE_MAX as i32);
        if nscope <= 0 {
            return 0;
        }
        let heap = if sift_pg_store_is_table(store) {
            rel
        } else {
            let mut h = ptr::null_mut();
            pg_rs_call(rel, |eb| {
                sift_pg_w6b_table_open_fact_nowait(rel, &mut h, eb)
            });
            if h.is_null() {
                return 0;
            }
            h
        };
        let mut keystores_ensured = heap == rel;
        let budget = sift_pg_w6a_f2_step_budget();
        let mut nnews = 0i32;
        let mut attempt = 0;
        while attempt < 16 {
            let mut mr: CManifestRead = FromZeros::new_zeroed();
            let mut news: [CSiftManifestScopeRef; crate::abi::consts::SIFT_SCOPE_MAX] =
                FromZeros::new_zeroed();
            let mut expect: [CSiftManifestScopeRef; crate::abi::consts::SIFT_SCOPE_MAX] =
                FromZeros::new_zeroed();
            let mut n_built: usize = 0;
            let mut needs_refresh = [false; crate::abi::consts::SIFT_SCOPE_MAX];
            let mut stale = 0i32;
            let mut no_snap = false;
            let mut snap: *mut sift_abi::HostSnap = ptr::null_mut();
            pg_rs_call(rel, |eb| sift_host_check_interrupts(eb));
            pg_rs_call(rel, |eb| sift_pg_w6b_fsm_reclaim(rel, eb));
            let bridge_pin = sift_f2s_bridge_build_begin(rel);
            pg_rs_call(rel, |eb| sift_pg_w4_horizon_begin(rel, eb));
            for s in 0..nscope {
                needs_refresh[s as usize] =
                    sift_f2s_ready(rel, store.cast(), s) && !sift_f2_scope_current(rel, s);
                if needs_refresh[s as usize] {
                    stale += 1;
                }
            }
            let mut got_mr = false;
            if stale > 0 {
                pg_rs_call(rel, |eb| {
                    sift_pg_w6b_try_settled_manifest(
                        rel,
                        store.cast(),
                        budget,
                        &mut mr,
                        &mut got_mr,
                        eb,
                    )
                });
            }
            if stale > 0 && got_mr {
                snap = sift_f2s_fresh_snapshot();
                if snap.is_null() {
                    no_snap = true;
                } else {
                    let expect_all = sift_f2s_expect_refs(rel, nscope);
                    if !keystores_ensured {
                        pg_rs_call(rel, |eb| sift_pg_w6b_scope_keystores(heap, rel, eb));
                        keystores_ensured = true;
                    }
                    for s in 0..nscope {
                        if sift_pg_w6b_maint_step_spent(budget) {
                            break;
                        }
                        if !needs_refresh[s as usize] {
                            continue;
                        }
                        let mut sc = CScopeCfgFull::default();
                        sift_pg_w6b_maint_stage(SCOPE_REFRESH_PHASE, s, nscope);
                        pg_rs_call(rel, |eb| sift_pg_w6b_vacuum_delay_point(eb));
                        sift_f2s_cfg(rel, store, s, (&raw mut sc).cast());
                        let built =
                            sift_f2s_build_scratch(build, heap, rel, store.cast(), &sc, &mr, snap);
                        pg_rs_call(rel, |eb| sift_pg_w6b_pace_pay(eb));
                        if (built.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                            expect[n_built] = *expect_all.add(s as usize);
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
                break;
            }
            if no_snap {
                sift_f2s_bridge_build_end(bridge_pin, false);
                if !mr.entries.is_null() {
                    sift_host_free(mr.entries.cast_mut());
                }
                pg_rs_call(rel, |eb| sift_pg_w6b_maint_request_refresh(rel, eb));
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
            let applied = n_built == 0
                || sift_f2s_commit_scopes_cas(
                    rel,
                    news.as_mut_ptr(),
                    expect.as_ptr(),
                    n_built as i32,
                );
            sift_f2s_bridge_build_end(bridge_pin, false);
            if !mr.entries.is_null() {
                sift_host_free(mr.entries.cast_mut());
            }
            if applied {
                nnews = n_built as i32;
                break;
            }
            attempt += 1;
        }
        if attempt == 16 || sift_pg_w6b_is_autovacuum() && sift_pg_w6b_maint_step_spent(budget) {
            pg_rs_call(rel, |eb| sift_pg_w6b_maint_request_refresh(rel, eb));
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
