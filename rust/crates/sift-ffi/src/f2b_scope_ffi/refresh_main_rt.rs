//! Pure-Rust incremental scope refresh orchestration
//! (replaces 100% of `src/col/f2/scope/refresh.c`).

#![allow(private_interfaces)]

#[path = "refresh_main_rt_b.rs"]
mod b;
#[allow(unused_imports)]
pub use self::b::*;

pub(super) use core::ffi::{CStr, c_char, c_void};
pub(super) use core::mem::size_of;
pub(super) use core::ptr;

pub(super) use sift_abi::SiftErrBuf;

pub(super) use crate::c_host::{sift_host_alloc, sift_host_check_interrupts, sift_host_free};
pub(super) use crate::f2_derived_compact_ffi::SiftPartDesc;
pub(super) use crate::f2a_cube_ffi::abi::{
    SiftScopeMetaC, SiftScopePairMapC, SiftScopePartSwapC, SiftScopeRowHitsC, SiftScopeSecEntryC,
    SiftScopeTrailerC, SiftScopeWriteC, StringInfoDataC,
};
pub(super) use crate::f2a_cube_ffi::object::{
    sift_scope_dset_filter_meas, sift_scope_null_filter_leaf,
};
pub(super) use crate::f2a_cube_ffi::route_api::object::sift_scope_meta_close;
pub(super) use crate::f2a_cube_ffi::route_api::{
    sift_scope_member_keys_exact, sift_scope_member_pairmap,
};
pub(super) use crate::r3_f1_bm_ffi::conn::{SiftConnKeysC, sift_conn_keys_free};
pub(super) use crate::r3_f2_pc_ffi::pg_rs_call;

pub(super) use super::absorb_ffi::sift_f2s_absorbs;
pub(super) use super::absorb_rt::{
    sift_f2s_diff_parts, sift_f2s_view_source, sift_pg_f2_store_open,
};
pub(super) use super::bridge_rt::{
    sift_f2s_bridge_build_begin, sift_f2s_bridge_build_end, sift_f2s_bridge_prune,
};
pub(super) use super::build_rt::{
    ScopeBuilderFn, sift_f2s_build_mem, sift_f2s_build_one, sift_f2s_build_scratch,
    sift_f2s_buildable, sift_f2s_parts_rows, sift_f2s_spec_init,
};
pub(super) use super::cfg_maps_ffi::{
    sift_f2s_map_cuts_match, sift_f2s_maps_bind_from, sift_f2s_maps_of, sift_f2s_nscopes,
};
pub(super) use super::cfg_structs::{CF2Store, CScopeCfgFull, sift_pg_store_is_table};
pub(super) use super::chunk_tree_types::CScopeChunkReader;
pub(super) use super::cur_rt::{
    sift_f2_scope_current, sift_f2s_fresh_snapshot, sift_f2s_object, sift_f2s_range_resume_clear,
    sift_f2s_range_resume_record, sift_f2s_read_bloom, sift_f2s_refresh_edits,
};
pub(super) use super::dims_rt::{sift_f2s_dims_append, sift_f2s_dims_of};
pub(super) use super::ent_cb_rt::sift_f2s_source;
pub(super) use super::fuse_refresh_ffi::*;
pub(super) use super::handoff_exec_rt::{
    sift_f2s_lineage_compose_handoff, sift_f2s_lineage_plan_free, sift_f2s_lineage_try_handoff,
};
pub(super) use super::impact_members::{sift_f2s_mark_dirty_chunks, sift_f2s_sorted_members};
pub(super) use super::list_meas_rt::{sift_f2s_lists_buckets_match, sift_f2s_lists_of};
pub(super) use super::misc_utils::{sift_f2s_par_bg_workers, sift_f2s_par_defer_ok};
pub(super) use super::pack_open::CSiftManifestScopeRef;
pub(super) use super::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create, sift_pg_mcxt_switch};
pub(super) use super::refresh_budget::*;
pub(super) use super::refresh_exec_ffi::*;
pub(super) use super::refresh_parts_ffi::sift_f2s_refresh_parts_free;
pub(super) use super::scan_storage_ffi::sift_f2s_release_made_quiet;
pub(super) use super::scope_cfg_api::{sift_f2s_cfg, sift_f2s_maps_append};
pub(super) use super::scope_cow_api::sift_f2_scope_open_ref;
pub(super) use super::scope_io_api::sift_scope_dj_write;
pub(super) use super::scope_lineage_api::{
    sift_f2s_checkpoint_diff_pairs, sift_f2s_lineage_has_folded, sift_f2s_lineage_retired_lossless,
    sift_f2s_refresh_parts,
};
pub(super) use super::scope_open_rt::{
    sift_f2s_base_bins_match, sift_f2s_cfg_rings_of, sift_f2s_ready, sift_f2s_stored_measures,
};
pub(super) use super::scope_ops_api::{
    sift_f2s_absorb, sift_f2s_diff_deltas, sift_f2s_diff_parts_with_mode, sift_f2s_mem_open,
    sift_f2s_mem_translate, sift_f2s_parts_meta, sift_f2s_refresh_budget_attach,
};
pub(super) use super::scope_storage_api::{
    sift_f2s_build_pairs, sift_f2s_commit_scopes_cas, sift_f2s_expect_refs, sift_f2s_key_map,
    sift_f2s_obj_append, sift_f2s_obj_close, sift_f2s_obj_read, sift_f2s_publish_borrowed_object,
    sift_f2s_reserve_publication, sift_f2s_write_object,
};
pub(super) use super::scope_structs::CScopeParts;
pub(super) use super::sibling_preagg_rt::{
    sift_f2s_sibling_preagg_close, sift_f2s_sibling_preagg_open,
};
pub(super) use super::store_structs::CManifestRead;
pub(super) use super::twohop_rt::{CConnKeysFull, sift_f2s_merge_pairs};
pub(super) use super::w6_externs::*;
pub(super) use super::w6_structs::*;
pub(super) use super::{SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_SECTIONS_CAP};

pub(super) const SIFT_F2S_VIEW_OLD: i32 = 1;
pub(super) const SIFT_F2S_VIEW_TAKEN: i32 = 2;
pub(super) const SIFT_CONN_OK: i32 = 0;
pub(super) const SCOPE_REFRESH_DUE: i32 = 0;
pub(super) const SCOPE_REFRESH_FORCED: i32 = 1;
pub(super) const SCOPE_REFRESH_MERGED: i32 = 2;

unsafe extern "C" fn rebuild_smaller(
    arg: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    reread: u64,
    live: u64,
) -> bool {
    if !sift_rs_f2b_rebuild_smaller_precheck(reread, live) {
        return false;
    }
    let r = unsafe { &*arg.cast::<CScopeChunkReader>() };
    let dc = unsafe {
        sift_f2s_mark_dirty_chunks(
            arg,
            keys,
            ptr::null(),
            nkeys,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    scope_rebuild_cost(reread, live, dc, u32::from(r.nkey_chunks))
}

pub(super) unsafe fn refresh_object(
    old: &SiftScopeMetaC,
    spec: &mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    diff: &CF2PartDiff,
    changed: &CConnKeysFull,
    src: *const c_void,
) -> *mut bool {
    let mut cx: *mut c_void = ptr::null_mut();
    let caller = unsafe {
        let cur = sift_host_current_mcxt();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_mcxt_create(
                cur.cast(),
                c"scope refresh rewrite".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        });
        sift_pg_mcxt_switch(cx)
    };
    let swap = SiftScopePartSwapC {
        old_gens: diff.retired,
        nold: diff.nretired,
        pad0: 0,
        added: diff.added.cast(),
        nadded: diff.nadded,
        pad1: 0,
    };
    let mut dirty: *mut c_void = ptr::null_mut();
    let parts = diff.nretired > 0 || diff.nadded > 0;
    let mut nd = 0u32;
    let mut nd_members = 0u32;
    let mut part_keys: *mut i64 = ptr::null_mut();
    let mut npart_keys = 0u32;
    let mut chunk_dirty: *mut bool = ptr::null_mut();
    let held_n = if !spec.held.is_null() {
        unsafe { (*spec.held).n }
    } else {
        0
    };
    if changed.n > 0 || held_n > 0 {
        let mut members = vec![0i64; changed.n.max(1) as usize];
        if changed.n > 0 {
            unsafe {
                ptr::copy_nonoverlapping(changed.keys, members.as_mut_ptr(), changed.n as usize)
            };
        }
        nd_members = unsafe { sift_f2s_sorted_members(members.as_mut_ptr(), changed.n) };
        let held_v = if !spec.held.is_null() {
            unsafe { (*spec.held).v.cast() }
        } else {
            ptr::null()
        };
        nd = unsafe {
            sift_scope_dirty_rows(
                old,
                pm,
                members.as_ptr(),
                nd_members,
                held_v,
                held_n,
                spec.shape.ndsets > 0,
                &mut dirty,
            )
        };
    }
    let mut use_rc = false;
    let rmode = unsafe {
        sift_rs_f2b_refresh_obj_plan(
            parts,
            nd,
            diff.partial,
            !old.chunk_reader.is_null(),
            &mut use_rc,
        )
    };
    spec.dirty_keys_out = if parts {
        &mut part_keys
    } else {
        ptr::null_mut()
    };
    spec.ndirty_keys_out = if parts {
        &mut npart_keys
    } else {
        ptr::null_mut()
    };
    if use_rc {
        spec.rebuild_cost = Some(rebuild_smaller);
        spec.rebuild_arg = old.chunk_reader;
    }
    let stats = unsafe { sift_pg_w6b_build_stats_ptr() };
    let deferred = |s: &CScopeBuildSpec| !s.defer_rebuild.is_null() && unsafe { *s.defer_rebuild };
    if rmode == 2 {
        unsafe {
            sift_scope_refresh_combined(
                old,
                spec,
                pm,
                &swap,
                dirty,
                nd,
                src,
                ptr::null_mut(),
                stats,
            )
        };
        if !deferred(spec) {
            with_refreshes(|r| r.combined += 1);
            unsafe { sift_pg_w6b_scope_note(c"combined".as_ptr(), true) };
        }
    } else if rmode == 1 {
        unsafe { sift_scope_refresh_parts(old, spec, pm, &swap, src, ptr::null_mut(), stats) };
        if !deferred(spec) {
            with_refreshes(|r| r.parts += 1);
            unsafe { sift_pg_w6b_scope_note(c"parts".as_ptr(), true) };
        }
    } else {
        unsafe { sift_scope_refresh_dirty(old, spec, pm, dirty, nd, src, ptr::null_mut(), stats) };
        with_refreshes(|r| r.dirty += 1);
        unsafe { sift_pg_w6b_scope_note(c"dirty".as_ptr(), true) };
    }
    #[cfg(feature = "testing")]
    if parts {
        unsafe {
            sift_pg_w6b_note_rebuilt_parts(
                super::stats_test_ffi::sift_f2_scope_decoded_partition_count(),
            )
        };
    }
    unsafe {
        sift_pg_w6b_note_dirty(
            if parts && !part_keys.is_null() {
                npart_keys
            } else {
                nd
            },
            nd_members,
        )
    };
    if !old.chunk_reader.is_null() && (!parts || !part_keys.is_null()) {
        let ocr = unsafe { &*old.chunk_reader.cast::<CScopeChunkReader>() };
        let nkeys = if parts { npart_keys } else { nd };
        let mut eb = SiftErrBuf::zeroed();
        chunk_dirty = unsafe {
            sift_host_alloc(
                caller.cast(),
                ptr::null_mut(),
                usize::from(ocr.hdr.nchunks).max(1),
                1,
                true,
                &mut eb,
            )
        }
        .cast();
        let _ = unsafe {
            sift_f2s_mark_dirty_chunks(
                old.chunk_reader,
                part_keys,
                dirty.cast(),
                nkeys,
                chunk_dirty,
                ptr::null_mut(),
            )
        };
    }
    unsafe {
        let prev = sift_pg_mcxt_switch(caller);
        sift_pg_w6b_mem_delete_release(prev);
    }
    chunk_dirty
}

pub(super) unsafe fn note_fallback_reason(out: *mut *const c_char, reason: *const c_char) {
    if reason.is_null() {
        return;
    }
    unsafe { sift_pg_w6b_note_fallback_reason(reason) };
    if !out.is_null() {
        let cur = unsafe { *out };
        let is_wf = unsafe { CStr::from_ptr(reason).to_bytes() == b"write_fallback" };
        if cur.is_null() || !is_wf {
            unsafe { *out = reason };
        }
    }
}

pub(super) fn note_scope_build_ledger(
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
    build.ledger.scope_absorbed = !spec.absorbed.is_null()
        && unsafe { (*spec.absorbed).nentries > 0 || (*spec.absorbed).seen != 0 };
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn refresh_write_budgeted(
    storage: &CScopeStorageFull,
    heap: *mut c_void,
    store: *mut CF2Store,
    of_old: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut c_void,
    old: &mut SiftScopeMetaC,
    diff: &CF2PartDiff,
    changed: &mut CConnKeysFull,
    pairs: *mut SiftScopePairMapC,
    out_ref: *mut CSiftManifestScopeRef,
    summary: *mut SiftPartDesc,
    rb_in: *mut CScopeRefreshBudget,
    remapped_compaction: bool,
    ranged: bool,
    fallback_reason_out: *mut *const c_char,
) -> bool {
    let rel = storage.base;
    let owner = unsafe { sift_scope_am_owner(storage) };
    let mut cfg: CScopeCfgFull = unsafe { ptr::read(of_old) };
    let mut spec: CScopeBuildSpec = unsafe { core::mem::zeroed() };
    let mut dim_plan: CScopeDimPlan = unsafe { core::mem::zeroed() };
    let mut pm = pairs;
    let member_cap = unsafe { sift_f2s_refresh_member_cap(rb_in.cast()) };
    let started = unsafe { sift_pg_w6a_maint_step_bytes() };
    if !unsafe {
        sift_f2s_reserve_publication((storage as *const CScopeStorageFull).cast(), started)
    } {
        unsafe { spm_free(pm) };
        unsafe { *out_ref = core::mem::zeroed() };
        return true;
    }
    unsafe {
        sift_f2s_cfg_rings_of(&mut cfg, store, old);
        sift_f2s_dims_of(&mut cfg, store, old);
        sift_f2s_spec_init(owner, store, &cfg, snap, 0, &mut spec);
    }
    if ranged {
        let xmin = unsafe { *(snap.cast::<u8>().add(4).cast::<u32>()) };
        let mut unvouched = [0u8; 16];
        unvouched[8..12].copy_from_slice(&xmin.to_ne_bytes());
        for s in &mut spec.stamps {
            s.raw[..16].copy_from_slice(&unvouched);
        }
    }
    if !summary.is_null() && changed.n == 0 {
        spec.meta_epoch = if old.hdr.meta_epoch != 0 {
            old.hdr.meta_epoch
        } else {
            unsafe { (*summary).part_gen }
        };
    }
    spec.flags |= sift_rs_f2b_refresh_preserve_flags(old.hdr.flags);
    if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
        spec.null_filter_leaf = unsafe { sift_scope_null_filter_leaf(old) } as i16;
    }
    if old.ndims_meta > 0 {
        let n = usize::from(old.ndims_meta).min(8);
        spec.dim_desc[..n].copy_from_slice(&old.dim_desc[..n]);
    }
    if pm.is_null() && changed.n == 0 && unsafe { sift_scope_member_keys_exact(old) } {
        pm = if old.pair_ckpt_v2.len > 0 && unsafe { sift_pck2_exact(&old.pair_ckpt_v2) } {
            unsafe {
                sift_pck2_overlay_pairmap(
                    &old.pair_ckpt_v2,
                    ptr::null_mut(),
                    ptr::null(),
                    0,
                    old.hdr.nkeys,
                )
            }
        } else {
            unsafe { sift_scope_member_pairmap(old) }
        };
    }
    if pm.is_null() {
        unsafe {
            cfg.mem =
                sift_f2s_mem_open(heap, owner, store.cast(), (&raw const cfg).cast(), true).cast();
            let km = sift_f2s_key_map(heap, owner, cfg.spec.cast(), true);
            pm = sift_f2s_build_pairs(heap, owner, (&raw const cfg).cast(), snap, km).cast();
        }
    }
    unsafe {
        (*pm).from_btree &= summary.is_null();
        cfg.mem =
            sift_f2s_mem_open(heap, owner, store.cast(), (&raw const cfg).cast(), false).cast();
    }
    if pairs.is_null() && !cfg.mem.is_null() && changed.n > 0 {
        changed.n = unsafe { sift_f2s_sorted_members(changed.keys, changed.n) };
        if !unsafe {
            sift_f2s_mem_translate(
                (&raw const cfg).cast(),
                &mut changed.keys,
                &mut changed.n,
                member_cap,
            )
        } {
            unsafe {
                note_fallback_reason(fallback_reason_out, c"member_translate".as_ptr());
                spm_free(pm);
            }
            return false;
        }
    }
    let p_raw = unsafe {
        sift_f2s_refresh_parts(
            heap,
            rel,
            store.cast(),
            (&raw const cfg).cast(),
            snap,
            pm.cast(),
            mr.cast(),
            (old as *const SiftScopeMetaC).cast(),
            (diff as *const CF2PartDiff).cast(),
        )
    };
    let p = unsafe { &mut *p_raw.cast::<CScopeParts>() };
    unsafe {
        ptr::copy_nonoverlapping(
            mr.cast::<u8>(),
            (&raw mut p.mr_entries).cast::<u8>(),
            size_of::<CManifestRead>(),
        );
        sift_f2s_parts_meta(p_raw, (old as *const SiftScopeMetaC).cast());
    }
    spec.nrows = unsafe { sift_f2s_parts_rows(p) };
    if diff.nadded > 0 {
        let mm_ptr = (&raw mut old.map_meas).cast::<super::cfg_structs::CScopeMapMeasures>();
        let had_maps = i32::from(unsafe { (*mm_ptr).n });
        if !unsafe { sift_f2s_maps_append(p_raw, mm_ptr.cast()) } {
            unsafe {
                note_fallback_reason(fallback_reason_out, c"maps_append".as_ptr());
                spm_free(pm);
                sift_f2s_refresh_parts_free(p_raw);
            }
            return false;
        }
        if i32::from(unsafe { (*mm_ptr).n }) > had_maps {
            unsafe { sift_f2s_maps_bind_from((&raw mut cfg).cast(), store.cast(), had_maps) };
            super::build_rt::spec_copy_shape(&mut spec, &cfg);
        }
        if !unsafe { sift_f2s_dims_append(p, (&raw mut spec).cast(), (&raw mut dim_plan).cast()) } {
            unsafe {
                note_fallback_reason(fallback_reason_out, c"dims_append".as_ptr());
                spm_free(pm);
                sift_f2s_refresh_parts_free(p_raw);
            }
            return false;
        }
    }
    if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
        p.excl_leaf = i32::from(spec.null_filter_leaf);
    }
    let mut held: SiftScopeRowHitsC = unsafe { core::mem::zeroed() };
    if sift_f2s_absorbs(spec.flags) {
        p.absorbed = unsafe {
            sift_f2s_absorb(
                p_raw,
                rel,
                (diff as *const CF2PartDiff).cast(),
                (&raw mut held).cast(),
            )
        };
    }
    spec.absorbed = p.absorbed.cast();
    spec.held = &held;
    let old_src = unsafe { sift_f2s_view_source(p_raw, SIFT_F2S_VIEW_OLD) };
    let taken_src = unsafe { sift_f2s_view_source(p_raw, SIFT_F2S_VIEW_TAKEN) };
    let abs_changed = p.absorbed != p.absorbed_old;
    spec.old_src = if abs_changed {
        (&raw const old_src).cast()
    } else {
        ptr::null()
    };
    spec.taken_src = if abs_changed {
        (&raw const taken_src).cast()
    } else {
        ptr::null()
    };
    spec.moves = !p.moved.is_null();
    let src = unsafe { sift_f2s_source(p) };

    let mut local_rb: CScopeRefreshBudget = unsafe { core::mem::zeroed() };
    let rbudget = if !rb_in.is_null() {
        rb_in
    } else {
        &mut local_rb
    };
    let mut defer_rebuild = false;
    let mut defer_reason: *const c_char = ptr::null();
    let nkeys = unsafe { (*pm).nkeys };
    let mut delta_buf: StringInfoDataC = unsafe { core::mem::zeroed() };
    let mut out = [0u64; 185];
    let mut rebuilt = [0u64; 185];
    unsafe { sift_pg_w6b_si_init_w6b(&mut delta_buf) };
    spec.delta_journal_ok = sift_rs_f2b_refresh_delta_journal_ok(
        !storage.build.is_null(),
        spec.opt_stream_v2,
        ranged,
        diff.partial,
        changed.n,
        diff.nretired,
        old.excl.len,
        old.hdr.nkeys,
    );
    spec.delta_out = if spec.delta_journal_ok {
        &mut delta_buf
    } else {
        ptr::null_mut()
    };
    unsafe {
        if !rb_in.is_null() {
            sift_f2s_refresh_budget_bind(rbudget.cast(), (&raw mut spec).cast());
        } else {
            let cur = sift_host_current_mcxt();
            sift_f2s_refresh_budget_init(
                rbudget.cast(),
                cur.cast(),
                spec.mem_budget,
                (&raw mut spec).cast(),
            );
        }
        sift_f2s_refresh_budget_attach(rbudget.cast(), out.as_mut_ptr().cast());
        // out.pool.borrow_source offset inside SiftScopePoolC
        *(out
            .as_mut_ptr()
            .cast::<u8>()
            .add(offset_of_borrow_source())
            .cast::<*mut c_void>()) = old.chunk_reader;
        sift_f2s_refresh_budget_attach(rbudget.cast(), rebuilt.as_mut_ptr().cast());
    }
    let mut output: SiftScopeWriteC = unsafe { core::mem::zeroed() };
    output.append = sift_scpool_write_cb as *const c_void;
    output.arg = out.as_mut_ptr().cast();
    output.borrow = sift_scpool_borrow as *const c_void;
    output.borrow_source = old.chunk_reader;
    let mut scratch: SiftScopeWriteC = unsafe { core::mem::zeroed() };
    scratch.append = sift_f2s_obj_append as *const c_void;
    scratch.arg = rebuilt.as_mut_ptr().cast();
    scratch.read = sift_f2s_obj_read as *const c_void;
    spec.output = &mut output;
    spec.scratch = &mut scratch;
    spec.remapped_compaction = remapped_compaction;
    spec.retired_lossless = diff.nretired > 0
        && diff.nadded > 0
        && unsafe {
            sift_f2s_lineage_retired_lossless(rel, (diff as *const CF2PartDiff).cast(), p_raw)
        };
    let sp = unsafe { sift_f2s_sibling_preagg_open(heap, rel, store, &cfg, p.excl_leaf) };
    let mm_n = i32::from(unsafe {
        (*(&raw const old.map_meas).cast::<super::cfg_structs::CScopeMapMeasures>()).n
    });
    let par_ok = storage.base == storage.summaries
        && unsafe {
            sift_f2s_par_defer_ok((storage as *const CScopeStorageFull).cast(), heap, mm_n)
        };
    if sift_rs_f2b_refresh_can_defer_rebuild(
        !sp.is_null(),
        diff.partial,
        storage.base != storage.summaries,
        par_ok,
    ) {
        spec.defer_rebuild = &mut defer_rebuild;
        spec.defer_rebuild_reason = &mut defer_reason;
    }
    p.sibling_preagg = sp.cast();
    let chunk_dirty =
        unsafe { refresh_object(old, &mut spec, pm, diff, changed, (&raw const src).cast()) };
    p.sibling_preagg = ptr::null_mut();
    unsafe {
        sift_f2s_sibling_preagg_close(sp);
        sift_f2s_obj_close(rebuilt.as_mut_ptr().cast());
        spm_free(pm);
        sift_f2s_refresh_parts_free(p_raw);
    }
    if defer_rebuild {
        let dreason = if !defer_reason.is_null() {
            defer_reason
        } else {
            c"defer_rebuild".as_ptr()
        };
        unsafe {
            sift_pg_w6b_clear_internal_rebuild_reason();
            note_fallback_reason(fallback_reason_out, dreason);
            if !delta_buf.data.is_null() {
                sift_host_free(delta_buf.data.cast());
            }
            sift_f2s_obj_close(out.as_mut_ptr().cast());
            if !chunk_dirty.is_null() {
                sift_host_free(chunk_dirty.cast());
            }
        }
        return false;
    }
    if unsafe { sift_pg_w6a_maint_step_lock_waiter() } {
        unsafe {
            if !delta_buf.data.is_null() {
                sift_host_free(delta_buf.data.cast());
            }
            sift_f2s_obj_close(out.as_mut_ptr().cast());
            *out_ref = core::mem::zeroed();
        }
    } else if delta_buf.len > 0
        && unsafe {
            sift_scope_dj_write(
                (storage as *const CScopeStorageFull).cast(),
                cfg.ord,
                (old as *const SiftScopeMetaC).cast(),
                delta_buf.data.cast(),
                delta_buf.len as u32,
                0,
                0,
                nkeys,
                out_ref.cast(),
                summary.cast(),
                started,
            )
        }
    {
        unsafe {
            if !delta_buf.data.is_null() {
                sift_host_free(delta_buf.data.cast());
            }
            sift_f2s_obj_close(out.as_mut_ptr().cast());
            if ((*out_ref).flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                note_scope_build_ledger(storage, &spec, ranged, diff.partial);
                sift_f2s_range_resume_clear(owner, cfg.ord);
            }
        }
    } else {
        let dj_fallback = delta_buf.len > 0;
        unsafe {
            if !delta_buf.data.is_null() {
                sift_host_free(delta_buf.data.cast());
            }
        }
        if dj_fallback {
            unsafe {
                sift_f2s_obj_close(out.as_mut_ptr().cast());
                if !chunk_dirty.is_null() {
                    sift_host_free(chunk_dirty.cast());
                }
            }
            return false;
        }
        unsafe {
            *out_ref = sift_f2s_write_object(
                (storage as *const CScopeStorageFull).cast(),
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
            if ((*out_ref).flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                note_scope_build_ledger(storage, &spec, ranged, diff.partial);
                if ranged && changed.n > 0 && (old.hdr.flags & SIFT_SMETA_CODED_MEM) == 0 {
                    let g = if !summary.is_null() {
                        (*summary).part_gen
                    } else {
                        (*out_ref).meta_gen
                    };
                    sift_f2s_range_resume_record(
                        owner,
                        cfg.ord,
                        g,
                        *changed.keys.add(changed.n as usize - 1),
                        snap,
                    );
                } else {
                    sift_f2s_range_resume_clear(owner, cfg.ord);
                }
            }
        }
    }
    if !chunk_dirty.is_null() {
        unsafe { sift_host_free(chunk_dirty.cast()) };
    }
    true
}

#[inline]
pub(super) const fn offset_of_borrow_source() -> usize {
    core::mem::offset_of!(crate::f2a_cube_ffi::abi::SiftScopePoolC, borrow_source)
}

/// Replaces `sift_f2s_refresh_write` (`src/col/f2/scope/refresh.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_refresh_write(
    storage: *const CScopeStorageFull,
    heap: *mut c_void,
    store: *mut CF2Store,
    of_old: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut c_void,
    old: *mut SiftScopeMetaC,
    diff: *const CF2PartDiff,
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
            snap,
            &mut *old,
            &*diff,
            &mut *changed,
            pairs,
            out_ref,
            summary,
            ptr::null_mut(),
            false,
            false,
            ptr::null_mut(),
        )
    }
}

/// Replaces `sift_f2s_par_maint_ok` (`src/col/f2/scope/refresh.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_par_maint_ok(
    storage: *const CScopeStorageFull,
    heap: *mut c_void,
) -> bool {
    unsafe { sift_f2s_par_bg_workers(storage.cast(), heap) > 0 }
}

pub(super) unsafe fn rebuild_full(
    heap: *mut c_void,
    rel: *mut c_void,
    store: *mut CF2Store,
    base: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut c_void,
) -> CSiftManifestScopeRef {
    let storage = CScopeStorageFull {
        base: rel,
        summaries: rel,
        _pad0: 0,
        build: ptr::null_mut(),
        publication_cost: 0,
    };
    let par_run = CF2ScopeRun {
        workers: unsafe { sift_pg_w6b_max_par_maint_workers() },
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
    with_refreshes(|r| r.full += 1);
    unsafe {
        sift_pg_w6b_scope_note(c"full".as_ptr(), false);
        sift_pg_w6a_note_full_build(c"full".as_ptr(), (*mr).n.max(0) as u64);
    }
    built_ref
}

pub(super) unsafe fn free_pair_maps(pairs: *mut SiftScopePairMapC, edits: *mut SiftScopePairMapC) {
    unsafe {
        spm_free(pairs);
        spm_free(edits);
    }
}
pub(super) unsafe fn handoff_cleanup(
    composed: bool,
    hplan: &mut CScopeHandoffPlan,
    handed_off: &mut SiftScopeMetaC,
) {
    if !composed {
        return;
    }
    if hplan.has_remapped_meta {
        unsafe { sift_scope_meta_close(handed_off) };
    }
    unsafe { sift_f2s_lineage_plan_free((hplan as *mut CScopeHandoffPlan).cast()) };
}

pub(super) unsafe fn refresh_restamp_only(
    storage: &CScopeStorageFull,
    owner: *mut c_void,
    ord: i32,
    old: &SiftScopeMetaC,
    fresh_stamps: &[[u8; 16]; 3],
    rbudget: *mut CScopeRefreshBudget,
    out_ref: *mut CSiftManifestScopeRef,
    summary: *mut SiftPartDesc,
) -> bool {
    let mut whole = old.l0;
    let mut tr_raw = [0u8; size_of::<SiftScopeTrailerC>()];
    let mut dir: [SiftScopeSecEntryC; SIFT_SCOPE_SECTIONS_CAP] = unsafe { core::mem::zeroed() };
    let mut new_hdr = old.hdr;
    let nj = unsafe { sift_pg_scope_njournals(sift_pg_scope_spec_at(owner, ord).cast()) }
        .clamp(0, 3) as usize;
    let started = unsafe { sift_pg_w6a_maint_step_bytes() };
    if old.len < (size_of::<crate::f2a_cube_ffi::abi::SiftScopeMetaHeaderC>() + tr_raw.len()) as u64
    {
        return false;
    }
    whole.p = if !old.l0.p.is_null() {
        unsafe { old.l0.p.sub(old.l0.off as usize) }
    } else {
        ptr::null()
    };
    whole.off = 0;
    whole.len = old.len;
    let (mut nsec, mut dir_off, mut hdr_off) = (0u32, 0u64, 0u64);
    unsafe {
        scope_bytes_read(
            &whole,
            whole.len - tr_raw.len() as u64,
            tr_raw.len(),
            tr_raw.as_mut_ptr().cast(),
        )
    };
    if !unsafe { sift_rs_f2b_restamp_parse_trailer(tr_raw.as_ptr(), &mut nsec, &mut dir_off) } {
        return false;
    }
    unsafe {
        scope_bytes_read(
            &whole,
            dir_off,
            nsec as usize * size_of::<SiftScopeSecEntryC>(),
            dir.as_mut_ptr().cast(),
        )
    };
    if !unsafe {
        sift_rs_f2b_restamp_find_hdr(
            dir.as_ptr().cast(),
            nsec,
            size_of::<crate::f2a_cube_ffi::abi::SiftScopeMetaHeaderC>() as u64,
            &mut hdr_off,
        )
    } {
        return false;
    }
    if !unsafe {
        sift_f2s_reserve_publication((storage as *const CScopeStorageFull).cast(), started)
    } {
        unsafe { *out_ref = core::mem::zeroed() };
        return true;
    }
    for j in 0..nj {
        new_hdr.stamps[j][..16].copy_from_slice(&fresh_stamps[j]);
    }
    if !summary.is_null() {
        new_hdr.meta_epoch = if old.hdr.meta_epoch != 0 {
            old.hdr.meta_epoch
        } else {
            unsafe { (*summary).part_gen }
        };
    }
    let mut out = [0u64; 185];
    let mut sw: SiftScopeWriteC = unsafe { core::mem::zeroed() };
    sw.append = sift_scpool_write_cb as *const c_void;
    sw.arg = out.as_mut_ptr().cast();
    sw.borrow = sift_scpool_borrow as *const c_void;
    sw.borrow_source = old.chunk_reader;
    unsafe {
        sift_f2s_refresh_budget_attach(rbudget.cast(), out.as_mut_ptr().cast());
        *(out
            .as_mut_ptr()
            .cast::<u8>()
            .add(offset_of_borrow_source())
            .cast::<*mut c_void>()) = old.chunk_reader;
        if hdr_off > 0 {
            sift_scope_stream_range(&mut sw, &whole, 0, hdr_off);
        }
        let hsz = size_of::<crate::f2a_cube_ffi::abi::SiftScopeMetaHeaderC>() as u64;
        scope_write(&mut sw, (&raw const new_hdr).cast(), hsz);
        if hdr_off + hsz < whole.len {
            sift_scope_stream_range(&mut sw, &whole, hdr_off + hsz, whole.len - (hdr_off + hsz));
        }
        if sift_f2s_publish_borrowed_object(
            (storage as *const CScopeStorageFull).cast(),
            ord,
            (old as *const SiftScopeMetaC).cast(),
            out.as_mut_ptr().cast(),
            new_hdr.flags,
            true,
            out_ref,
            summary.cast(),
            started,
        ) {
            if ((*out_ref).flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                sift_f2s_range_resume_clear(owner, ord);
            }
            sift_pg_w6b_scope_note(c"restamp".as_ptr(), false);
        }
    }
    true
}
