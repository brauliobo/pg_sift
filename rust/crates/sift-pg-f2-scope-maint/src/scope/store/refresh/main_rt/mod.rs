mod host;
mod incremental_refresh;
pub(crate) use self::host::*;
pub use self::incremental_refresh::*;
pub(crate) use crate::c::{sift_host_alloc, sift_host_check_interrupts, sift_host_free};
use crate::cube::out::OutRef;
use crate::cube::out::ScopeOut;
pub(crate) use crate::f2::cube::abi::{
    SiftScopeMetaC, SiftScopePairMapC, SiftScopePartSwapC, SiftScopeRowHitsC, SiftScopeSecEntryC, SiftScopeTrailerC,
    StringInfoDataC,
};
pub(crate) use crate::f2::cube::object::sift_scope_null_filter_leaf;
pub(crate) use crate::f2::cube::route_api::object::sift_scope_meta_close;
pub(crate) use crate::f2::cube::route_api::{sift_scope_member_keys_exact, sift_scope_member_pairmap};
pub(crate) use crate::f2::scope::common::SIFT_CONN_OK;
pub(crate) use crate::host::sift_conn_keys_free;
pub(crate) use crate::scope::store::abi::*;
pub(crate) use crate::scope::store::absorb::sift_f2s_absorbs;
pub(crate) use crate::scope::store::absorb_rt::sift_pg_f2_store_open;
pub(crate) use crate::scope::store::bridge_rt::{
    sift_f2s_bridge_build_begin, sift_f2s_bridge_build_end, sift_f2s_bridge_prune,
};
pub(crate) use crate::scope::store::build_rt::{
    ScopeBuild, SummaryAction, sift_f2s_build_mem, sift_f2s_parts_rows, sift_f2s_spec_init,
};
pub(crate) use crate::scope::store::cfg::api::sift_f2s_cfg;
pub(crate) use crate::scope::store::cfg::maps::{sift_f2s_maps_bind_from, sift_f2s_nscopes};
pub(crate) use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
pub(crate) use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::ckpt_diff_rt::checkpoint_pairs;
pub(crate) use crate::scope::store::cow::api::sift_f2_scope_open_ref;
pub(crate) use crate::scope::store::cur_rt::{
    PairJournal, clear_range_resume, record_range_resume, sift_f2_scope_current, sift_f2s_object, sift_f2s_read_bloom,
};
use crate::scope::store::delta::journal::write_journal;
pub(crate) use crate::scope::store::dims::rt::{sift_f2s_dims_append, sift_f2s_dims_of};
pub(crate) use crate::scope::store::ent_cb_rt::{changed_sources, sift_f2s_source};
pub(crate) use crate::scope::store::handoff_exec_rt::{
    sift_f2s_lineage_compose_handoff, sift_f2s_lineage_plan_free, sift_f2s_lineage_try_handoff,
};
pub(crate) use crate::scope::store::impact_members::{sift_f2s_mark_dirty_chunks, sift_f2s_sorted_members};
use crate::scope::store::lineage::rt::{lineage_has_folded, lineage_retired_lossless};
pub(crate) use crate::scope::store::open::{bind_summary, sift_f2s_cfg_rings_of, sift_f2s_ready};
pub(crate) use crate::scope::store::ops_api::sift_f2s_mem_open;
pub(crate) use crate::scope::store::pack_open::CSiftManifestScopeRef;
pub(crate) use crate::scope::store::pg_leaf::sift_host_current_mcxt;
pub(crate) use crate::scope::store::refresh::budget::*;
pub(crate) use crate::scope::store::rt::*;
use crate::scope::store::v3_rt::refresh_parts;

pub(crate) use crate::scope::store::sibling_preagg_rt::{sift_f2s_sibling_preagg_close, sift_f2s_sibling_preagg_open};

pub(crate) use crate::scope::store::twohop_rt::sift_f2s_merge_pairs;
pub(crate) use crate::scope::store::types::CManifestRead;
use crate::scope::store::types::CScopeObjectOutput;
pub(crate) use crate::scope::store::unnamed::{sift_f2s_par_bg_workers, sift_f2s_par_defer_ok};
pub(crate) use crate::scope::store::{SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_SECTIONS_CAP};
pub(crate) use crate::shared::{SiftConnKeysC, SiftPartDesc};
pub(crate) use core::ffi::{CStr, c_char, c_void};
pub(crate) use core::mem::size_of;
pub(crate) use core::ptr;
pub(crate) use sift_abi::SiftErrBuf;
use sift_f2_scope_store::refresh_exec::{
    RefreshObjMode, find_restamp_hdr_offset, parse_restamp_trailer, plan_refresh_object,
};
pub(crate) use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
unsafe extern "C" fn rebuild_smaller(arg: *mut c_void, keys: *const i64, nkeys: u32, reread: u64, live: u64) -> bool {
    unsafe {
        if !sift_f2_scope_store::refresh_exec::rebuild_smaller_precheck(reread, live) {
            return false;
        }
        let r = &*arg.cast::<CScopeChunkReader>();
        let dc =
            sift_f2s_mark_dirty_chunks(r, Some(sift_pg_base::guard::opt_slice(keys, nkeys as usize)), None, None, None);
        scope_rebuild_cost(reread, live, dc, u32::from(r.nkey_chunks))
    }
}
pub(crate) fn refresh_object(
    old: &SiftScopeMetaC,
    spec: &mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    diff: &CSiftF2PartDiff,
    changed: &SiftConnKeysC,
    src: &crate::cube::abi::SiftScopeGranSourceC,
) -> *mut bool {
    // SAFETY: `old`, `spec`, `diff`, `changed`, and `src` are live; `pm` is valid for this rewrite.
    unsafe {
        let caller_cx = sift_pg_base::pg::mcxt_current();
        let (cx, caller) = crate::f2::scope::store::common::mcxt_create_switch(None, c"scope refresh rewrite", false);
        let swap = SiftScopePartSwapC {
            old_gens: diff.retired,
            nold: diff.nretired,
            pad0: 0,
            added: diff.added.cast(),
            nadded: diff.nadded,
            pad1: 0,
        };
        let mut dirty = ptr::null_mut();
        let parts = diff.nretired > 0 || diff.nadded > 0;
        let mut nd = 0u32;
        let mut nd_members = 0u32;
        let mut part_keys = ptr::null_mut();
        let mut npart_keys = 0u32;
        let mut chunk_dirty: *mut bool = ptr::null_mut();
        let held_n = if !spec.held.is_null() { (*spec.held).n } else { 0 };
        if changed.n > 0 || held_n > 0 {
            let mut members = vec![0i64; changed.n.max(1) as usize];
            if changed.n > 0 {
                sift_pg_base::guard::copy_opt(changed.keys, members.as_mut_ptr(), changed.n as usize);
            }
            nd_members = sift_f2s_sorted_members(
                sift_pg_base::guard::opt_slice_mut(members.as_mut_ptr(), changed.n as usize),
                changed.n,
            );
            let held_v = if !spec.held.is_null() { (*spec.held).v.cast() } else { ptr::null() };
            nd = sift_scope_dirty_rows(
                old,
                pm,
                members.as_ptr(),
                nd_members,
                held_v,
                held_n,
                spec.shape.ndsets > 0,
                &mut dirty,
            );
        }
        let (rmode, use_rc) = plan_refresh_object(parts, nd, diff.partial, !old.chunk_reader.is_null());
        spec.dirty_keys_out = if parts { &mut part_keys } else { ptr::null_mut() };
        spec.ndirty_keys_out = if parts { &mut npart_keys } else { ptr::null_mut() };
        if use_rc {
            spec.rebuild_cost = Some(rebuild_smaller);
            spec.rebuild_arg = old.chunk_reader;
        }
        let stats = sift_pg_w6b_build_stats_ptr();
        let deferred = |s: &CScopeBuildSpec| !s.defer_rebuild.is_null() && *s.defer_rebuild;
        if rmode == RefreshObjMode::Combined {
            sift_scope_refresh_combined(old, core::ptr::from_ref(spec).cast(), pm, &swap, dirty, nd, src, stats);
            if !deferred(spec) {
                with_refreshes(|r| r.combined += 1);
                sift_pg_w6b_scope_note(c"combined", true);
            }
        } else if rmode == RefreshObjMode::Parts {
            sift_scope_refresh_parts(old, core::ptr::from_ref(spec).cast(), pm, &swap, src, stats);
            if !deferred(spec) {
                with_refreshes(|r| r.parts += 1);
                sift_pg_w6b_scope_note(c"parts", true);
            }
        } else {
            sift_scope_refresh_dirty(old, core::ptr::from_ref(spec).cast(), pm, dirty, nd, src, stats);
            with_refreshes(|r| r.dirty += 1);
            sift_pg_w6b_scope_note(c"dirty", true);
        }
        #[cfg(feature = "testing")]
        if parts {
            sift_pg_w6b_note_rebuilt_parts(crate::scope::store::stats_test::sift_f2_scope_decoded_partition_count());
        }
        sift_pg_w6b_note_dirty(if parts && !part_keys.is_null() { npart_keys } else { nd }, nd_members);
        if !old.chunk_reader.is_null() && (!parts || !part_keys.is_null()) {
            let ocr = &*old.chunk_reader.cast::<CScopeChunkReader>();
            let nkeys = if parts { npart_keys } else { nd };
            let nch = usize::from(ocr.hdr.nchunks).max(1);
            let mut eb = SiftErrBuf::default();
            chunk_dirty = sift_host_alloc(caller_cx, ptr::null_mut(), nch, 1, true, &mut eb).cast();
            let _ = sift_f2s_mark_dirty_chunks(
                ocr,
                (!part_keys.is_null()).then(|| sift_pg_base::guard::opt_slice(part_keys, nkeys as usize)),
                (!dirty.is_null()).then(|| sift_pg_base::guard::opt_slice(dirty.cast(), nkeys as usize)),
                Some(sift_pg_base::guard::opt_slice_mut(chunk_dirty, nch)),
                None,
            );
        }
        drop(caller);
        sift_pg_w6b_mem_delete_release(sift_pg_base::pg::context(cx.cast()));
        chunk_dirty
    }
}
pub(crate) fn note_fallback_reason(out: &mut Option<&'static CStr>, why: &'static CStr) {
    sift_pg_w6b_note_fallback_reason(why);
    if why != c"write_fallback" {
        *out = Some(why);
    }
    out.get_or_insert(why);
}
/// The text of a reason, null or one of the string literals of this module.
pub(crate) unsafe fn reason_text(why: *const c_char) -> Option<&'static CStr> {
    // SAFETY: by contract.
    (!why.is_null()).then(|| unsafe { CStr::from_ptr(why) })
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) note_scope_build_ledger(storage: &CScopeStorageFull, spec: &CScopeBuildSpec, ranged: bool, partial: bool,) => { if storage.build.is_null() || ranged || partial { return; } let build = { &mut *storage.build }; build.ledger.header.total_linked_rows = spec.nrows; build.ledger.links_base_rows = true; build.ledger.scope_absorbed = !spec.absorbed.is_null() && { (*spec.absorbed).nentries > 0 || (*spec.absorbed).seen != 0 }; };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) scope_meta_packed_bytes(old: &SiftScopeMetaC) -> u64 => {
        let mut bytes = old.len;
        if !old.chunk_reader.is_null() {
            let cr = old.chunk_reader.cast::<crate::scope::store::chunk::tree_types::CScopeChunkReader>();
            // SAFETY: `cr` is a valid open chunk reader owned by `old`.
            let nchunks = { (*cr).hdr.nchunks };
            for c in 0..usize::from(nchunks) {
                // SAFETY: `c < nchunks` is within `(*cr).chunks`.
                let ch = &sift_pg_base::guard::opt_slice((*cr).chunks, usize::from(nchunks))[c];
                bytes = bytes.saturating_add(u64::from(ch.hot_len) + u64::from(ch.cold_len));
            }
        }
        bytes
    };
}
pub(super) fn scope_rebuild_fits_step(rel: &sift_abi::HostRel, old_packed: u64, started: u64) -> bool {
    if !crate::scope::store::types::sift_pg_maint_step_active() || started == 0 || old_packed == 0 {
        return true;
    }
    // SAFETY: `rel` is a valid open relation handle.
    let est_cost = crate::scope::store::cow::packed_rt::part_cost(rel, old_packed, false);
    crate::scope::store::pg_leaf::sift_pg_maint_can_write_since(est_cost, true, started)
}
impl RefreshInput<'_> {
    pub(crate) unsafe fn write_budgeted(
        &mut self,
        base: &CScopeCfgFull,
        old: &mut SiftScopeMetaC,
        diff: &CSiftF2PartDiff,
        changed: &mut SiftConnKeysC,
        pairs: *mut SiftScopePairMapC,
        out_ref: &mut CSiftManifestScopeRef,
        budget: &mut CSiftScopeRefreshBudget,
        remapped_compaction: bool,
        ranged: bool,
        fallback_reason_out: &mut Option<&'static CStr>,
    ) -> bool {
        unsafe {
            let Self { storage, heap, store, mr, snap, .. } = *self;
            let rel = storage.base;
            let owner = sift_scope_am_owner(storage);
            let mut cfg: CScopeCfgFull = ptr::read(base);
            let mut spec: CScopeBuildSpec = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut dim_plan = CScopeDimPlan::default();
            let mut pm = pairs;
            let member_cap = budget.member_cap();
            let started = sift_pg_w6a_maint_step_bytes();
            let full_key_rewrite = old.hdr.nkeys > 0 && changed.n >= old.hdr.nkeys;
            if !storage.reserve_publication(started)
                || (full_key_rewrite
                    && !scope_rebuild_fits_step(
                        sift_pg_base::pg::held(storage.summaries.cast::<sift_abi::HostRel>()),
                        scope_meta_packed_bytes(old),
                        started,
                    ))
            {
                spm_free(pm);
                *out_ref = sift_pg_base::zero::FromZeros::new_zeroed();
                return true;
            }
            sift_f2s_cfg_rings_of(&mut cfg, &*store, old);
            sift_f2s_dims_of(&mut cfg, &*store, old);
            sift_f2s_spec_init(
                &*owner.cast::<sift_abi::HostRel>(),
                store,
                &cfg,
                snap.cast::<sift_abi::HostSnap>().as_ref(),
                0,
                &mut spec,
            );
            if ranged {
                let xmin = crate::host::sift_vis_snap_xmin(snap.cast()) as u32;
                let mut unvouched = [0u8; 16];
                unvouched[8..12].copy_from_slice(&xmin.to_ne_bytes());
                for s in &mut spec.stamps {
                    s.raw[..16].copy_from_slice(&unvouched);
                }
            }
            if let Some(summary) = self.summary.as_ref().filter(|_| changed.n == 0) {
                spec.meta_epoch = if old.hdr.meta_epoch != 0 { old.hdr.meta_epoch } else { summary.part_gen };
            }
            spec.flags |= sift_f2_scope_store::refresh_exec::refresh_preserve_flags(old.hdr.flags);
            if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
                spec.null_filter_leaf = sift_scope_null_filter_leaf(old) as i16;
            }
            if old.ndims_meta > 0 {
                let n = usize::from(old.ndims_meta).min(8);
                spec.dim_desc[..n].copy_from_slice(&old.dim_desc[..n]);
            }
            if pm.is_null() && changed.n == 0 && sift_scope_member_keys_exact(old) {
                pm = if old.pair_ckpt_v2.len() > 0 && sift_pck2_exact(old.pair_ckpt_v2.get()) {
                    sift_pck2_overlay_pairmap(old.pair_ckpt_v2.get(), ptr::null_mut(), ptr::null(), 0, old.hdr.nkeys)
                } else {
                    sift_scope_member_pairmap(old)
                };
            }
            if pm.is_null() {
                cfg.mem = sift_f2s_mem_open(
                    sift_pg_base::pg::held(heap),
                    &*owner.cast::<sift_abi::HostRel>(),
                    ptr::from_ref(store).cast(),
                    &cfg,
                    true,
                )
                .cast();
                pm = crate::pg_result_val(owner.cast::<sift_abi::HostRel>().as_ref(), || {
                    super::super::pair_pages_rt::build_pairs(&*heap, &*owner.cast(), &cfg, &*snap.cast())
                });
            }
            (*pm).from_btree &= self.summary.is_none();
            cfg.mem = sift_f2s_mem_open(
                sift_pg_base::pg::held(heap),
                &*owner.cast::<sift_abi::HostRel>(),
                ptr::from_ref(store).cast(),
                &cfg,
                false,
            )
            .cast();
            if pairs.is_null() && !cfg.mem.is_null() && changed.n > 0 {
                changed.n = sift_f2s_sorted_members(
                    sift_pg_base::guard::opt_slice_mut(changed.keys, changed.n as usize),
                    changed.n,
                );
                let ok = crate::pg_result_val(None, || {
                    crate::scope::store::mem_replace::translate(&cfg, changed, member_cap)
                });
                if !ok {
                    note_fallback_reason(fallback_reason_out, c"member_translate");
                    spm_free(pm);
                    return false;
                }
            }
            let parts = crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || {
                refresh_parts(self, &cfg, &mut *pm, old, diff)
            });
            let parts_cx = parts.cx;
            parts.mr = *mr;
            crate::pg_try_fn(parts.relation().as_ptr(), || parts.bind_meta(old));
            spec.nrows = sift_f2s_parts_rows(parts);
            let mut give_up = |why| {
                note_fallback_reason(fallback_reason_out, why);
                spm_free(pm);
                crate::pg_result(rel.cast(), || crate::scope::store::pg::sift_pg_mem_delete_release(parts_cx));
                false
            };
            if diff.nadded > 0 {
                let mm_ptr = (&raw mut old.map_meas).cast::<crate::scope::store::cfg::structs::CScopeMapMeasures>();
                let had_maps = i32::from((*mm_ptr).n);
                let appended = crate::pg_result_val(parts.base_relation(), || {
                    crate::scope::store::cfg::maps::sift_rs_f2b_maps_append(parts, &mut *mm_ptr)
                });
                if !appended {
                    return give_up(c"maps_append");
                }
                if i32::from((*mm_ptr).n) > had_maps {
                    sift_f2s_maps_bind_from(&mut cfg, store, had_maps);
                    parts.bind_cfg(&cfg);
                    crate::scope::store::build_rt::spec_copy_shape(&mut spec, &cfg);
                }
                if !crate::pg_result_val(parts.base_relation(), || {
                    sift_f2s_dims_append(parts, &mut spec, &mut dim_plan)
                }) {
                    return give_up(c"dims_append");
                }
            }
            if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
                parts.excl_leaf = i32::from(spec.null_filter_leaf);
            }
            let mut held = SiftScopeRowHitsC::default();
            if sift_f2s_absorbs(spec.flags) {
                let mut abs = ptr::null_mut();
                crate::pg_try_fn(rel.cast(), || {
                    crate::scope::store::absorb::sift_rs_f2b_absorb(
                        parts,
                        &*rel.cast::<sift_abi::HostRel>(),
                        diff,
                        &mut *(&raw mut held).cast(),
                        &mut abs,
                    )
                });
                parts.absorbed = abs;
            }
            spec.absorbed = parts.absorbed.cast();
            spec.held = &held;
            let mut defer_rebuild = false;
            let mut defer_reason: *const c_char = ptr::null();
            let nkeys = (*pm).nkeys;
            let mut delta_buf: StringInfoDataC = FromZeros::new_zeroed();
            let mut out: CScopeObjectOutput = FromZeros::new_zeroed();
            let mut rebuilt: CScopeObjectOutput = FromZeros::new_zeroed();
            sift_pg_w6b_si_init_w6b(&mut delta_buf);
            spec.delta_journal_ok = sift_f2_scope_store::refresh_exec::refresh_delta_journal_ok(
                !storage.build.is_null(),
                spec.opt_stream_v2,
                ranged,
                diff.partial,
                changed.n,
                diff.nretired,
                old.excl.len(),
                old.hdr.nkeys,
            );
            spec.delta_out = if spec.delta_journal_ok { &mut delta_buf } else { ptr::null_mut() };
            if budget.is_unset() {
                *budget = CSiftScopeRefreshBudget::new(sift_host_current_mcxt(), spec.mem_budget);
            }
            budget.bind(&mut spec);
            budget.attach(&mut out);
            out.pool.borrow_source = old.chunk_reader;
            budget.attach(&mut rebuilt);
            spec.output = OutRef::new(&mut out.pool);
            spec.scratch = &mut rebuilt.pool;
            spec.remapped_compaction = remapped_compaction;
            spec.retired_lossless = diff.nretired > 0
                && diff.nadded > 0
                && crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || {
                    lineage_retired_lossless(&*rel.cast::<sift_abi::HostRel>(), diff, parts)
                });
            let sp = sift_f2s_sibling_preagg_open(
                heap.cast::<sift_abi::HostRel>().as_ref(),
                rel.cast::<sift_abi::HostRel>().as_ref(),
                Some(store),
                Some(&cfg),
                parts.excl_leaf,
            );
            let mm_n = i32::from(
                (*(&raw const old.map_meas).cast::<crate::scope::store::cfg::structs::CScopeMapMeasures>()).n,
            );
            let par_ok = storage.base == storage.summaries.cast()
                && sift_f2s_par_defer_ok(core::ptr::from_ref(storage).cast(), &*heap, mm_n);
            if sift_f2_scope_store::refresh_exec::refresh_can_defer_rebuild(
                !sp.is_null(),
                diff.partial,
                storage.base != storage.summaries.cast(),
                par_ok,
            ) {
                spec.defer_rebuild = &mut defer_rebuild;
                spec.defer_rebuild_reason = &mut defer_reason;
            }
            parts.sibling_preagg = sp.cast();
            let (old_src, taken_src) = changed_sources(parts);
            let abs_changed = ptr::NonNull::new(parts.absorbed.cast()) != parts.absorbed_old;
            spec.old_src = if abs_changed { &old_src } else { ptr::null() };
            spec.taken_src = if abs_changed { &taken_src } else { ptr::null() };
            spec.moves = !parts.moved.get().is_null();
            let src = sift_f2s_source(parts);
            let chunk_dirty = refresh_object(old, &mut spec, pm, diff, changed, &src);
            parts.sibling_preagg = ptr::null_mut();
            sift_f2s_sibling_preagg_close(sp);
            rebuilt.close();
            spm_free(pm);
            crate::pg_result(rel.cast(), || crate::scope::store::pg::sift_pg_mem_delete_release(parts_cx));
            let waited = sift_pg_w6a_maint_step_lock_waiter();
            let has_delta = delta_buf.len > 0;
            let journaled = has_delta
                && !defer_rebuild
                && !waited
                && crate::pg_result_val(storage.summaries.cast::<sift_abi::HostRel>().as_ref(), || {
                    let raw = sift_pg_base::guard::opt_slice(delta_buf.data.cast(), delta_buf.len as usize);
                    write_journal(storage, cfg.ord, old, raw, nkeys, out_ref, self.summary.as_deref_mut(), started)
                });
            if !delta_buf.data.is_null() {
                sift_host_free(delta_buf.data);
            }
            if defer_rebuild || waited || has_delta {
                out.close();
            }
            if defer_rebuild {
                sift_pg_w6b_clear_internal_rebuild_reason();
                note_fallback_reason(fallback_reason_out, reason_text(defer_reason).unwrap_or(c"defer_rebuild"));
            }
            if defer_rebuild || (has_delta && !waited && !journaled) {
                sift_pg_base::guard::free_opt(chunk_dirty);
                return false;
            }
            if waited {
                *out_ref = sift_pg_base::zero::FromZeros::new_zeroed();
            } else if journaled {
                if ((*out_ref).flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                    note_scope_build_ledger(storage, &spec, ranged, diff.partial);
                    clear_range_resume(&*owner, cfg.ord);
                }
            } else {
                *out_ref = crate::pg_result_val(storage.summaries.cast::<sift_abi::HostRel>().as_ref(), || {
                    storage.write_object(
                        cfg.ord,
                        &mut out,
                        0,
                        nkeys,
                        spec.flags,
                        old.chunk_reader.cast(),
                        chunk_dirty,
                        false,
                        self.summary.as_deref_mut(),
                        started,
                    )
                });
                let out_ref_ref = &*out_ref;
                if (out_ref_ref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                    note_scope_build_ledger(storage, &spec, ranged, diff.partial);
                    if ranged && changed.n > 0 && (old.hdr.flags & SIFT_SMETA_CODED_MEM) == 0 {
                        let g = self.summary.as_ref().map_or(out_ref_ref.meta_gen, |s| s.part_gen);
                        record_range_resume(
                            &*owner,
                            cfg.ord,
                            g,
                            sift_pg_base::guard::opt_slice(changed.keys, changed.n as usize)[changed.n as usize - 1],
                            &*snap,
                        );
                    } else {
                        clear_range_resume(&*owner, cfg.ord);
                    }
                }
            }
            sift_pg_base::guard::free_opt(chunk_dirty);
            true
        }
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_par_maint_ok(storage: &CScopeStorageFull, heap: &sift_abi::HostRel) -> bool => { sift_f2s_par_bg_workers(core::ptr::from_ref(storage).cast(), heap) > 0 };
}
impl ScopeBuild<'_> {
    crate::scope::store::pg::pg_safe_methods! {
        pub(super) rebuild_full(self) -> CSiftManifestScopeRef => { let storage = self.storage(); let (heap, mr) = (self.heap, self.mr); #[cfg(feature = "testing")] let rel = self.rel; let par_run = CF2ScopeRun { workers: sift_pg_w6b_max_par_maint_workers(), concurrent: true, sort_resident: false, maintenance: true, _pad: 0, }; let mut cfg: CScopeCfgFull = { ptr::read(self.base) }; if cfg.run.is_null() && { sift_f2s_par_maint_ok(&storage, sift_pg_base::pg::held(heap)) } { cfg.run = (&raw const par_run).cast(); } let built_ref = { ScopeBuild { base: &cfg, ..self }.build(false) }; #[cfg(feature = "testing")] { let name = sift_pg_base::cstr::cstr_lossy(crate::scope::store::pg::sift_pg_rel_name(rel)); crate::scope::store::pg_leaf::debug1_str(&format!( "sift test: rebuilt scope {} in index \"{name}\"", cfg.ord )); } with_refreshes(|r| r.full += 1); sift_pg_w6b_scope_note(c"full", false); sift_pg_w6a_note_full_build(c"full", mr.n.max(0) as u64); built_ref };
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) handoff_cleanup(composed: bool, hplan: &mut CScopeHandoffPlan, handed_off: &mut SiftScopeMetaC) => { if !composed { return; } if hplan.has_remapped_meta { { sift_scope_meta_close(handed_off) }; } sift_f2s_lineage_plan_free(hplan); };
}
impl RefreshInput<'_> {
    crate::scope::store::pg::pg_safe_methods! {
        restamp(
        &mut self,
        ord: i32,
        old: &SiftScopeMetaC,
        fresh_stamps: &[[u8; 16]; 3],
        budget: &mut CSiftScopeRefreshBudget,
        out_ref: &mut CSiftManifestScopeRef,
    ) -> bool => {
            let storage = self.storage;
            let owner = sift_scope_am_owner(storage);
            let mut tr_raw = [0u8; size_of::<SiftScopeTrailerC>()];
            let mut dir = [0u8; SIFT_SCOPE_SECTIONS_CAP * size_of::<SiftScopeSecEntryC>()];
            let mut new_hdr = old.hdr;
            let nj = sift_pg_scope_njournals(sift_pg_scope_spec_at(&*owner.cast::<sift_abi::HostRel>(), ord).cast())
                .clamp(0, 3) as usize;
            let started = sift_pg_w6a_maint_step_bytes();
            if old.len < (size_of::<crate::f2::cube::abi::SiftScopeMetaHeaderC>() + tr_raw.len()) as u64 {
                return false;
            }
            let whole = old.l0.get().whole(old.len);
            let hsz = size_of::<crate::f2::cube::abi::SiftScopeMetaHeaderC>() as u64;
            scope_bytes_read(whole, whole.len() - tr_raw.len() as u64, &mut tr_raw);
            let Some((nsec, dir_off)) = parse_restamp_trailer(&tr_raw) else {
                return false;
            };
            let dir_len = nsec as usize * size_of::<SiftScopeSecEntryC>();
            let dir_bytes = &mut dir[..dir_len];
            scope_bytes_read(whole, dir_off, dir_bytes);
            let Some(hdr_off) = find_restamp_hdr_offset(dir_bytes, nsec, hsz) else {
                return false;
            };
            if !storage.reserve_publication(started) {
                *out_ref = sift_pg_base::zero::FromZeros::new_zeroed();
                return true;
            }
            for j in 0..nj {
                new_hdr.stamps[j][..16].copy_from_slice(&fresh_stamps[j]);
            }
            if let Some(summary) = self.summary.as_ref() {
                new_hdr.meta_epoch = if old.hdr.meta_epoch != 0 { old.hdr.meta_epoch } else { summary.part_gen };
            }
            let mut out: CScopeObjectOutput = FromZeros::new_zeroed();
            budget.attach(&mut out);
            out.pool.borrow_source = old.chunk_reader;
            sift_pg_base::pg::frame::global::result(|| {
                use crate::f2::cube::emit::sections::sift_rs_f2a_scope_stream_range;
                let (to, tail) = (&mut out.pool, hdr_off + hsz);
                sift_rs_f2a_scope_stream_range(to, whole, 0, hdr_off)?;
                (to as &mut dyn ScopeOut).put(&new_hdr)?;
                sift_rs_f2a_scope_stream_range(to, whole, tail, whole.len().saturating_sub(tail))
            });
            if crate::pg_result_val(storage.summaries.cast::<sift_abi::HostRel>().as_ref(), || {
                storage.publish_borrowed(
                    ord,
                    old,
                    &mut out,
                    new_hdr.flags,
                    true,
                    &mut *out_ref,
                    self.summary.as_deref_mut(),
                    started,
                )
            }) {
                if ((*out_ref).flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                    clear_range_resume(&*owner.cast(), ord);
                }
                sift_pg_w6b_scope_note(c"restamp", false);
            }
            true
        };
    }
}
