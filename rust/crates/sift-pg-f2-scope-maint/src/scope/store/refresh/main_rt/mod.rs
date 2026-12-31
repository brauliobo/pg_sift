mod host;
mod incremental_refresh;
pub(crate) use self::host::*;
pub use self::incremental_refresh::*;
pub(crate) use crate::c::{sift_host_alloc, sift_host_check_interrupts, sift_host_free};
pub(crate) use crate::f2::cube::abi::{
    SiftScopeMetaC, SiftScopePairMapC, SiftScopePartSwapC, SiftScopeRowHitsC, SiftScopeSecEntryC, SiftScopeTrailerC,
    SiftScopeWriteC, StringInfoDataC,
};
pub(crate) use crate::f2::cube::object::sift_scope_null_filter_leaf;
pub(crate) use crate::f2::cube::route_api::object::sift_scope_meta_close;
pub(crate) use crate::f2::cube::route_api::{sift_scope_member_keys_exact, sift_scope_member_pairmap};
pub(crate) use crate::host::sift_conn_keys_free;
pub(crate) use crate::scope::store::abi::*;
pub(crate) use crate::scope::store::absorb::sift_f2s_absorbs;
pub(crate) use crate::scope::store::absorb_rt::{sift_f2s_diff_parts, sift_f2s_view_source, sift_pg_f2_store_open};
pub(crate) use crate::scope::store::bridge_rt::{
    sift_f2s_bridge_build_begin, sift_f2s_bridge_build_end, sift_f2s_bridge_prune,
};
pub(crate) use crate::scope::store::build_rt::{
    ScopeBuilderFn, sift_f2s_build_mem, sift_f2s_build_one, sift_f2s_build_scratch, sift_f2s_buildable,
    sift_f2s_parts_rows, sift_f2s_spec_init,
};
pub(crate) use crate::scope::store::cfg::api::{sift_f2s_cfg, sift_f2s_maps_append};
pub(crate) use crate::scope::store::cfg::maps::{sift_f2s_maps_bind_from, sift_f2s_nscopes};
pub(crate) use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull, sift_pg_store_is_table};
pub(crate) use crate::scope::store::chunk::tree_types::CScopeChunkReader;
pub(crate) use crate::scope::store::cow::api::sift_f2_scope_open_ref;
pub(crate) use crate::scope::store::cur_rt::{
    sift_f2_scope_current, sift_f2s_fresh_snapshot, sift_f2s_object, sift_f2s_range_resume_clear,
    sift_f2s_range_resume_record, sift_f2s_read_bloom, sift_f2s_refresh_edits,
};
pub(crate) use crate::scope::store::dims::rt::{sift_f2s_dims_append, sift_f2s_dims_of};
pub(crate) use crate::scope::store::ent_cb_rt::sift_f2s_source;
pub(crate) use crate::scope::store::handoff_exec_rt::{
    sift_f2s_lineage_compose_handoff, sift_f2s_lineage_plan_free, sift_f2s_lineage_try_handoff,
};
pub(crate) use crate::scope::store::impact_members::{sift_f2s_mark_dirty_chunks, sift_f2s_sorted_members};
pub(crate) use crate::scope::store::io_api::sift_scope_dj_write;
pub(crate) use crate::scope::store::lineage::api::{
    sift_f2s_checkpoint_diff_pairs, sift_f2s_lineage_has_folded, sift_f2s_lineage_retired_lossless,
    sift_f2s_refresh_parts,
};
pub(crate) use crate::scope::store::open::{bind_summary, sift_f2s_cfg_rings_of, sift_f2s_ready};
pub(crate) use crate::scope::store::ops_api::{
    sift_f2s_absorb, sift_f2s_diff_deltas, sift_f2s_diff_parts_with_mode, sift_f2s_mem_open, sift_f2s_mem_translate,
    sift_f2s_parts_meta,
};
pub(crate) use crate::scope::store::pack_open::CSiftManifestScopeRef;
pub(crate) use crate::scope::store::pg_leaf::sift_host_current_mcxt;
pub(crate) use crate::scope::store::refresh::budget::*;
pub(crate) use crate::scope::store::rt::*;
pub(crate) use crate::scope::store::scan_storage::sift_f2s_release_made_quiet;
pub(crate) use crate::scope::store::sibling_preagg_rt::{sift_f2s_sibling_preagg_close, sift_f2s_sibling_preagg_open};
pub(crate) use crate::scope::store::storage_api::{
    sift_f2s_build_pairs, sift_f2s_commit_scopes_cas, sift_f2s_expect_refs, sift_f2s_key_map, sift_f2s_obj_append,
    sift_f2s_obj_close, sift_f2s_obj_read, sift_f2s_publish_borrowed_object, sift_f2s_reserve_publication,
    sift_f2s_write_object,
};
pub(crate) use crate::scope::store::twohop_rt::{CConnKeysFull, sift_f2s_merge_pairs};
pub(crate) use crate::scope::store::types::CManifestRead;
pub(crate) use crate::scope::store::unnamed::{sift_f2s_par_bg_workers, sift_f2s_par_defer_ok};
pub(crate) use crate::scope::store::v3_rt::sift_f2b_hook_refresh_parts_free as sift_f2s_refresh_parts_free;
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
pub(crate) const SIFT_F2S_VIEW_OLD: i32 = 1;
pub(crate) use crate::f2::scope::common::{SIFT_CONN_OK, SIFT_F2S_VIEW_TAKEN};
unsafe extern "C" fn rebuild_smaller(arg: *mut c_void, keys: *const i64, nkeys: u32, reread: u64, live: u64) -> bool {
    if !sift_f2_scope_store::refresh_exec::rebuild_smaller_precheck(reread, live) {
        return false;
    }
    let r = unsafe { &*arg.cast::<CScopeChunkReader>() };
    let dc = unsafe { sift_f2s_mark_dirty_chunks(arg, keys, ptr::null(), nkeys, ptr::null_mut(), ptr::null_mut()) };
    scope_rebuild_cost(reread, live, dc, u32::from(r.nkey_chunks))
}
pub(crate) unsafe fn refresh_object(
    old: &SiftScopeMetaC,
    spec: &mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    diff: &CSiftF2PartDiff,
    changed: &CConnKeysFull,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
) -> *mut bool {
    unsafe {
        let caller_cx = sift_pg_base::pg::mcxt_current();
        let (cx, caller) =
            crate::f2::scope::store::common::mcxt_create_switch(ptr::null_mut(), c"scope refresh rewrite", false);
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
            sift_scope_refresh_combined(old, spec, pm, &swap, dirty, nd, src, ptr::null_mut(), stats);
            if !deferred(spec) {
                with_refreshes(|r| r.combined += 1);
                sift_pg_w6b_scope_note(c"combined", true);
            }
        } else if rmode == RefreshObjMode::Parts {
            sift_scope_refresh_parts(old, spec, pm, &swap, src, ptr::null_mut(), stats);
            if !deferred(spec) {
                with_refreshes(|r| r.parts += 1);
                sift_pg_w6b_scope_note(c"parts", true);
            }
        } else {
            sift_scope_refresh_dirty(old, spec, pm, dirty, nd, src, ptr::null_mut(), stats);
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
            let mut eb = SiftErrBuf::default();
            chunk_dirty =
                sift_host_alloc(caller_cx, ptr::null_mut(), usize::from(ocr.hdr.nchunks).max(1), 1, true, &mut eb)
                    .cast();
            let _ = sift_f2s_mark_dirty_chunks(
                old.chunk_reader,
                part_keys,
                dirty.cast(),
                nkeys,
                chunk_dirty,
                ptr::null_mut(),
            );
        }
        drop(caller);
        sift_pg_w6b_mem_delete_release(cx.cast());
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
pub(crate) fn note_scope_build_ledger(
    storage: &CScopeStorageFull,
    spec: &CScopeBuildSpec,
    ranged: bool,
    partial: bool,
) {
    if storage.build.is_null() || ranged || partial {
        return;
    }
    let build = unsafe { &mut *storage.build };
    build.ledger.header.total_linked_rows = spec.nrows;
    build.ledger.links_base_rows = true;
    build.ledger.scope_absorbed =
        !spec.absorbed.is_null() && unsafe { (*spec.absorbed).nentries > 0 || (*spec.absorbed).seen != 0 };
}
pub(super) unsafe fn scope_meta_packed_bytes(old: &SiftScopeMetaC) -> u64 {
    let mut bytes = old.len;
    if !old.chunk_reader.is_null() {
        let cr = old.chunk_reader.cast::<crate::scope::store::chunk::tree_types::CScopeChunkReader>();
        // SAFETY: `cr` is a valid open chunk reader owned by `old`.
        let nchunks = unsafe { (*cr).hdr.nchunks };
        for c in 0..usize::from(nchunks) {
            // SAFETY: `c < nchunks` is within `(*cr).chunks`.
            let ch = unsafe { &*(*cr).chunks.add(c) };
            bytes = bytes.saturating_add(u64::from(ch.hot_len) + u64::from(ch.cold_len));
        }
    }
    bytes
}
pub(super) unsafe fn scope_rebuild_fits_step(rel: *mut sift_abi::HostRel, old_packed: u64, started: u64) -> bool {
    if !crate::scope::store::types::sift_pg_maint_step_active() || started == 0 || old_packed == 0 {
        return true;
    }
    // SAFETY: `rel` is a valid open relation handle.
    let est_cost = unsafe { crate::scope::store::cow::packed_rt::part_cost(rel, old_packed, false) };
    crate::scope::store::pg_leaf::sift_pg_maint_can_write_since(est_cost, true, started)
}
pub(crate) unsafe fn refresh_write_budgeted(
    storage: &CScopeStorageFull,
    heap: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    of_old: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
    old: &mut SiftScopeMetaC,
    diff: &CSiftF2PartDiff,
    changed: &mut CConnKeysFull,
    pairs: *mut SiftScopePairMapC,
    out_ref: *mut CSiftManifestScopeRef,
    summary: *mut SiftPartDesc,
    budget: &mut CSiftScopeRefreshBudget,
    remapped_compaction: bool,
    ranged: bool,
    fallback_reason_out: &mut Option<&'static CStr>,
) -> bool {
    unsafe {
        let rel = storage.base;
        let owner = sift_scope_am_owner(storage);
        let mut cfg: CScopeCfgFull = ptr::read(of_old);
        let mut spec: CScopeBuildSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut dim_plan = CScopeDimPlan::default();
        let mut pm = pairs;
        let member_cap = budget.member_cap();
        let started = sift_pg_w6a_maint_step_bytes();
        let full_key_rewrite = old.hdr.nkeys > 0 && changed.n >= old.hdr.nkeys;
        if !sift_f2s_reserve_publication(core::ptr::from_ref(storage).cast(), started)
            || (full_key_rewrite
                && !scope_rebuild_fits_step(storage.summaries.cast(), scope_meta_packed_bytes(old), started))
        {
            spm_free(pm);
            *out_ref = sift_pg_base::zero::FromZeros::new_zeroed();
            return true;
        }
        sift_f2s_cfg_rings_of(&mut cfg, store, old);
        sift_f2s_dims_of(&mut cfg, store, old);
        sift_f2s_spec_init(owner.cast(), store, &cfg, snap.cast(), 0, &mut spec);
        if ranged {
            let xmin = crate::host::sift_vis_snap_xmin(snap.cast()) as u32;
            let mut unvouched = [0u8; 16];
            unvouched[8..12].copy_from_slice(&xmin.to_ne_bytes());
            for s in &mut spec.stamps {
                s.raw[..16].copy_from_slice(&unvouched);
            }
        }
        if !summary.is_null() && changed.n == 0 {
            spec.meta_epoch = if old.hdr.meta_epoch != 0 { old.hdr.meta_epoch } else { (*summary).part_gen };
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
            pm = if old.pair_ckpt_v2.len > 0 && sift_pck2_exact(&old.pair_ckpt_v2) {
                sift_pck2_overlay_pairmap(&old.pair_ckpt_v2, ptr::null_mut(), ptr::null(), 0, old.hdr.nkeys)
            } else {
                sift_scope_member_pairmap(old)
            };
        }
        if pm.is_null() {
            cfg.mem = sift_f2s_mem_open(heap, owner.cast(), store.cast(), (&raw const cfg).cast(), true).cast();
            let km = sift_f2s_key_map(heap, owner.cast(), cfg.spec.cast(), true);
            pm = sift_f2s_build_pairs(heap, owner.cast(), (&raw const cfg).cast(), snap.cast(), km).cast();
        }
        (*pm).from_btree &= summary.is_null();
        cfg.mem = sift_f2s_mem_open(heap, owner.cast(), store.cast(), (&raw const cfg).cast(), false).cast();
        if pairs.is_null() && !cfg.mem.is_null() && changed.n > 0 {
            changed.n = sift_f2s_sorted_members(
                sift_pg_base::guard::opt_slice_mut(changed.keys, changed.n as usize),
                changed.n,
            );
            if !sift_f2s_mem_translate((&raw const cfg).cast(), &mut changed.keys, &mut changed.n, member_cap) {
                note_fallback_reason(fallback_reason_out, c"member_translate");
                spm_free(pm);
                return false;
            }
        }
        let p_raw = sift_f2s_refresh_parts(
            heap,
            rel.cast(),
            store.cast(),
            (&raw const cfg).cast(),
            snap.cast(),
            pm.cast(),
            mr.cast(),
            core::ptr::from_ref(old),
            core::ptr::from_ref(diff).cast(),
        );
        let p = &mut *p_raw;
        sift_pg_base::guard::copy_opt(
            mr.cast::<u8>(),
            (&raw mut p.mr_entries).cast::<u8>(),
            size_of::<CManifestRead>(),
        );
        sift_f2s_parts_meta(p_raw, core::ptr::from_ref(old).cast());
        spec.nrows = sift_f2s_parts_rows(p);
        let mut give_up = |why| {
            note_fallback_reason(fallback_reason_out, why);
            spm_free(pm);
            sift_f2s_refresh_parts_free(p_raw);
            false
        };
        if diff.nadded > 0 {
            let mm_ptr = (&raw mut old.map_meas).cast::<crate::scope::store::cfg::structs::CScopeMapMeasures>();
            let had_maps = i32::from((*mm_ptr).n);
            if !sift_f2s_maps_append(p_raw, mm_ptr.cast()) {
                return give_up(c"maps_append");
            }
            if i32::from((*mm_ptr).n) > had_maps {
                sift_f2s_maps_bind_from((&raw mut cfg).cast(), store.cast(), had_maps);
                crate::scope::store::build_rt::spec_copy_shape(&mut spec, &cfg);
            }
            if !sift_f2s_dims_append(p, &raw mut spec, (&raw mut dim_plan).cast()) {
                return give_up(c"dims_append");
            }
        }
        if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
            p.excl_leaf = i32::from(spec.null_filter_leaf);
        }
        let mut held = SiftScopeRowHitsC::default();
        if sift_f2s_absorbs(spec.flags) {
            p.absorbed = sift_f2s_absorb(p_raw, rel.cast(), core::ptr::from_ref(diff).cast(), (&raw mut held).cast());
        }
        spec.absorbed = p.absorbed.cast();
        spec.held = &held;
        let old_src = sift_f2s_view_source(p_raw, SIFT_F2S_VIEW_OLD);
        let taken_src = sift_f2s_view_source(p_raw, SIFT_F2S_VIEW_TAKEN);
        let abs_changed = p.absorbed != p.absorbed_old;
        spec.old_src = if abs_changed { (&raw const old_src).cast() } else { ptr::null() };
        spec.taken_src = if abs_changed { (&raw const taken_src).cast() } else { ptr::null() };
        spec.moves = !p.moved.is_null();
        let src = sift_f2s_source(p);
        let mut defer_rebuild = false;
        let mut defer_reason: *const c_char = ptr::null();
        let nkeys = (*pm).nkeys;
        let mut delta_buf: StringInfoDataC = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut out = [0u64; 185];
        let mut rebuilt = [0u64; 185];
        sift_pg_w6b_si_init_w6b(&mut delta_buf);
        spec.delta_journal_ok = sift_f2_scope_store::refresh_exec::refresh_delta_journal_ok(
            !storage.build.is_null(),
            spec.opt_stream_v2,
            ranged,
            diff.partial,
            changed.n,
            diff.nretired,
            old.excl.len,
            old.hdr.nkeys,
        );
        spec.delta_out = if spec.delta_journal_ok { &mut delta_buf } else { ptr::null_mut() };
        if budget.is_unset() {
            *budget = CSiftScopeRefreshBudget::new(sift_host_current_mcxt(), spec.mem_budget);
        }
        budget.bind(&mut spec);
        budget.attach(out.as_mut_ptr().cast());
        *(out.as_mut_ptr().byte_add(offset_of_borrow_source()).cast::<*mut c_void>()) = old.chunk_reader;
        budget.attach(rebuilt.as_mut_ptr().cast());
        let mut output = SiftScopeWriteC {
            append: (sift_scpool_write_cb as *const u8).cast(),
            arg: out.as_mut_ptr().cast(),
            borrow: (sift_scpool_borrow as *const u8).cast(),
            borrow_source: old.chunk_reader,
            ..Default::default()
        };
        let mut scratch = SiftScopeWriteC {
            append: (sift_f2s_obj_append as *const u8).cast(),
            arg: rebuilt.as_mut_ptr().cast(),
            read: (sift_f2s_obj_read as *const u8).cast(),
            ..Default::default()
        };
        spec.output = &mut output;
        spec.scratch = &mut scratch;
        spec.remapped_compaction = remapped_compaction;
        spec.retired_lossless = diff.nretired > 0
            && diff.nadded > 0
            && sift_f2s_lineage_retired_lossless(rel.cast(), core::ptr::from_ref(diff).cast(), p_raw);
        let sp = sift_f2s_sibling_preagg_open(heap, rel.cast(), store, &cfg, p.excl_leaf);
        let mm_n =
            i32::from((*(&raw const old.map_meas).cast::<crate::scope::store::cfg::structs::CScopeMapMeasures>()).n);
        let par_ok = storage.base == storage.summaries.cast()
            && sift_f2s_par_defer_ok(core::ptr::from_ref(storage).cast(), heap, mm_n);
        if sift_f2_scope_store::refresh_exec::refresh_can_defer_rebuild(
            !sp.is_null(),
            diff.partial,
            storage.base != storage.summaries.cast(),
            par_ok,
        ) {
            spec.defer_rebuild = &mut defer_rebuild;
            spec.defer_rebuild_reason = &mut defer_reason;
        }
        p.sibling_preagg = sp.cast();
        let chunk_dirty = refresh_object(old, &mut spec, pm, diff, changed, (&raw const src).cast());
        p.sibling_preagg = ptr::null_mut();
        sift_f2s_sibling_preagg_close(sp);
        sift_f2s_obj_close(rebuilt.as_mut_ptr().cast());
        spm_free(pm);
        sift_f2s_refresh_parts_free(p_raw);
        let waited = sift_pg_w6a_maint_step_lock_waiter();
        let has_delta = delta_buf.len > 0;
        let journaled = has_delta
            && !defer_rebuild
            && !waited
            && sift_scope_dj_write(
                core::ptr::from_ref(storage).cast(),
                cfg.ord,
                core::ptr::from_ref(old).cast(),
                delta_buf.data.cast(),
                delta_buf.len as u32,
                0,
                0,
                nkeys,
                out_ref.cast(),
                summary.cast(),
                started,
            );
        if !delta_buf.data.is_null() {
            sift_host_free(delta_buf.data);
        }
        if defer_rebuild || waited || has_delta {
            sift_f2s_obj_close(out.as_mut_ptr().cast());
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
                sift_f2s_range_resume_clear(owner, cfg.ord);
            }
        } else {
            *out_ref = sift_f2s_write_object(
                core::ptr::from_ref(storage).cast(),
                cfg.ord,
                out.as_mut_ptr().cast(),
                0,
                nkeys,
                spec.flags,
                old.chunk_reader,
                chunk_dirty,
                false,
                summary.cast(),
                started,
            );
            let out_ref_ref = &*out_ref;
            if (out_ref_ref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                note_scope_build_ledger(storage, &spec, ranged, diff.partial);
                if ranged && changed.n > 0 && (old.hdr.flags & SIFT_SMETA_CODED_MEM) == 0 {
                    let g = if !summary.is_null() { (*summary).part_gen } else { out_ref_ref.meta_gen };
                    sift_f2s_range_resume_record(
                        owner,
                        cfg.ord,
                        g,
                        *changed.keys.add(changed.n as usize - 1),
                        snap.cast(),
                    );
                } else {
                    sift_f2s_range_resume_clear(owner, cfg.ord);
                }
            }
        }
        sift_pg_base::guard::free_opt(chunk_dirty);
        true
    }
}
#[inline]
pub(crate) const fn offset_of_borrow_source() -> usize {
    core::mem::offset_of!(crate::f2::cube::abi::SiftScopePoolC, borrow_source)
}
pub(crate) unsafe fn sift_f2s_refresh_write(
    storage: &CScopeStorageFull,
    heap: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    of_old: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
    old: *mut SiftScopeMetaC,
    diff: *const CSiftF2PartDiff,
    changed: *mut CConnKeysFull,
    pairs: *mut SiftScopePairMapC,
    out_ref: *mut CSiftManifestScopeRef,
    summary: *mut SiftPartDesc,
) -> bool {
    unsafe {
        refresh_write_budgeted(
            &*storage,
            heap,
            store,
            of_old,
            mr,
            snap.cast(),
            &mut *old,
            &*diff,
            &mut *changed,
            pairs,
            out_ref,
            summary,
            &mut CSiftScopeRefreshBudget::default(),
            false,
            false,
            &mut None,
        )
    }
}
pub(crate) unsafe fn sift_f2s_par_maint_ok(storage: *const CScopeStorageFull, heap: *mut sift_abi::HostRel) -> bool {
    unsafe { sift_f2s_par_bg_workers(storage.cast(), heap) > 0 }
}
pub(crate) unsafe fn rebuild_full(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut CF2Store,
    base: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    let storage = CScopeStorageFull {
        base: rel.cast(),
        summaries: rel.cast(),
        summary_gen: 0,
        build: ptr::null_mut(),
        publication_cost: 0,
    };
    let par_run = CF2ScopeRun {
        workers: sift_pg_w6b_max_par_maint_workers(),
        concurrent: true,
        sort_resident: false,
        maintenance: true,
        _pad: 0,
    };
    let mut cfg: CScopeCfgFull = unsafe { ptr::read(base) };
    if cfg.run.is_null() && unsafe { sift_f2s_par_maint_ok(&storage, heap) } {
        cfg.run = (&raw const par_run).cast();
    }
    let built_ref = unsafe { sift_f2s_build_one(heap, rel, store, &cfg, mr, snap) };
    #[cfg(feature = "testing")]
    unsafe {
        let name = sift_pg_base::cstr::cstr_lossy(crate::scope::store::pg::sift_pg_rel_name(rel));
        crate::scope::store::pg_leaf::debug1_str(&format!("sift test: rebuilt scope {} in index \"{name}\"", cfg.ord));
    }
    with_refreshes(|r| r.full += 1);
    unsafe {
        sift_pg_w6b_scope_note(c"full", false);
        sift_pg_w6a_note_full_build(c"full".as_ptr(), (*mr).n.max(0) as u64);
    }
    built_ref
}
pub(crate) unsafe fn free_pair_maps(pairs: *mut SiftScopePairMapC, edits: *mut SiftScopePairMapC) {
    unsafe {
        spm_free(pairs);
        spm_free(edits);
    }
}
pub(crate) fn handoff_cleanup(composed: bool, hplan: &mut CScopeHandoffPlan, handed_off: &mut SiftScopeMetaC) {
    if !composed {
        return;
    }
    if hplan.has_remapped_meta {
        unsafe { sift_scope_meta_close(handed_off) };
    }
    unsafe { sift_f2s_lineage_plan_free(hplan as *mut CScopeHandoffPlan) };
}
pub(crate) unsafe fn refresh_restamp_only(
    storage: &CScopeStorageFull,
    owner: *mut c_void,
    ord: i32,
    old: &SiftScopeMetaC,
    fresh_stamps: &[[u8; 16]; 3],
    budget: &mut CSiftScopeRefreshBudget,
    out_ref: *mut CSiftManifestScopeRef,
    summary: *mut SiftPartDesc,
) -> bool {
    unsafe {
        let mut whole = old.l0;
        let mut tr_raw = [0u8; size_of::<SiftScopeTrailerC>()];
        let mut dir: [SiftScopeSecEntryC; SIFT_SCOPE_SECTIONS_CAP] = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut new_hdr = old.hdr;
        let nj = sift_pg_scope_njournals(sift_pg_scope_spec_at(owner.cast(), ord).cast()).clamp(0, 3) as usize;
        let started = sift_pg_w6a_maint_step_bytes();
        if old.len < (size_of::<crate::f2::cube::abi::SiftScopeMetaHeaderC>() + tr_raw.len()) as u64 {
            return false;
        }
        whole.p = if !old.l0.p.is_null() { old.l0.p.sub(old.l0.off as usize) } else { ptr::null() };
        whole.off = 0;
        whole.len = old.len;
        let hsz = size_of::<crate::f2::cube::abi::SiftScopeMetaHeaderC>() as u64;
        scope_bytes_read(&whole, whole.len - tr_raw.len() as u64, tr_raw.len(), tr_raw.as_mut_ptr().cast());
        let Some((nsec, dir_off)) = parse_restamp_trailer(&tr_raw) else {
            return false;
        };
        let dir_len = nsec as usize * size_of::<SiftScopeSecEntryC>();
        scope_bytes_read(&whole, dir_off, dir_len, dir.as_mut_ptr().cast());
        let dir_bytes = sift_pg_base::guard::opt_slice(dir.as_ptr().cast(), dir_len);
        let Some(hdr_off) = find_restamp_hdr_offset(dir_bytes, nsec, hsz) else {
            return false;
        };
        if !sift_f2s_reserve_publication(core::ptr::from_ref(storage).cast(), started) {
            *out_ref = sift_pg_base::zero::FromZeros::new_zeroed();
            return true;
        }
        for j in 0..nj {
            new_hdr.stamps[j][..16].copy_from_slice(&fresh_stamps[j]);
        }
        if !summary.is_null() {
            new_hdr.meta_epoch = if old.hdr.meta_epoch != 0 { old.hdr.meta_epoch } else { (*summary).part_gen };
        }
        let mut out = [0u64; 185];
        let mut sw = SiftScopeWriteC {
            append: (sift_scpool_write_cb as *const u8).cast(),
            arg: out.as_mut_ptr().cast(),
            borrow: (sift_scpool_borrow as *const u8).cast(),
            borrow_source: old.chunk_reader,
            ..Default::default()
        };
        budget.attach(out.as_mut_ptr().cast());
        *(out.as_mut_ptr().byte_add(offset_of_borrow_source()).cast::<*mut c_void>()) = old.chunk_reader;
        if hdr_off > 0 {
            sift_scope_stream_range(&mut sw, &whole, 0, hdr_off);
        }
        scope_write(&mut sw, (&raw const new_hdr).cast(), hsz);
        if hdr_off + hsz < whole.len {
            sift_scope_stream_range(&mut sw, &whole, hdr_off + hsz, whole.len - (hdr_off + hsz));
        }
        if sift_f2s_publish_borrowed_object(
            core::ptr::from_ref(storage).cast(),
            ord,
            core::ptr::from_ref(old).cast(),
            out.as_mut_ptr().cast(),
            new_hdr.flags,
            true,
            out_ref,
            summary.cast(),
            started,
        ) {
            if ((*out_ref).flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                sift_f2s_range_resume_clear(owner.cast(), ord);
            }
            sift_pg_w6b_scope_note(c"restamp", false);
        }
        true
    }
}
