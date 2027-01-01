use sift_pg_table::host::ManifestHost;
pub static MANIFEST: ManifestHost = ManifestHost {
    blk_new_inner: super::rt::io_meta::blk_new_inner,
    visit_range_inner: super::mf::rt_read::visit_range_inner,
    entry_current_inner: |rel, e, v, out| unsafe {
        super::mf::rt_read::entry_current_inner(rel, e.as_ref(), v, out.as_mut())
    },
    find_key_ver_inner: super::mf::rt_read::find_key_ver_inner,
    new_gen_inner: super::mf::rt_parts::new_gen_inner,
    newlog_end_inner: super::rt::io_meta::newlog_end_inner,
    newlog_page_inner: super::rt::io_meta::newlog_page_inner,
    part_tail_read_captured_inner: super::mf::rt_tail::part_tail_read_captured_inner,
    part_tail_read_chain_inner: super::mf::rt_tail::part_tail_read_chain_inner,
    part_tail_read_inner: super::mf::rt_tail::part_tail_read_inner,
    patch_next: super::col_delta_idx::patch_next,
    read_col_delta_inner: super::mf::rt_parts::read_col_delta_inner,
    read_dir_buf: |rel, blk, lvl| unsafe { super::mf::rt_read::read_dir_buf(&*rel, blk, lvl) },
    read_parts_vec: super::mf::rt_parts::read_parts_vec,
    sift_bulk_abort: |w, holdoff| unsafe { super::rt::bulk::sift_bulk_abort(w.cast(), holdoff) },
    sift_bulk_begin: |w, rel| unsafe { super::rt::bulk::sift_bulk_begin(w.cast(), rel) },
    sift_bulk_end: |w| unsafe { super::rt::bulk::bulk_end_inner(&mut *w.cast()) },
    sift_bulk_extend: |rel, ext, n| {
        super::rt::bulk::bulk_extend_inner(rel, unsafe { sift_pg_base::guard::opt_slice(ext, n.max(0) as usize) })
    },
    sift_bulk_page: |w, blk| {
        super::rt::bulk::bulk_page_inner(unsafe { &mut *w.cast() }, blk).map(|page| page.as_mut_ptr())
    },
    sift_bulk_run_abort: |run| unsafe { super::rt::bulk::sift_bulk_run_abort(run.cast()) },
    sift_bulk_run_begin: |rel, ext, next| unsafe {
        super::rt::bulk::bulk_run_begin_inner(&*rel, sift_pg_base::guard::opt_slice(ext, next.max(0) as usize))
            .map(|p| p.cast())
    },
    sift_bulk_run_end: |run| unsafe { super::rt::bulk::bulk_run_end_inner(run.cast()) },
    sift_bulk_run_fresh: |run, blk| unsafe { super::rt::bulk::sift_bulk_run_fresh(run.cast(), blk) },
    sift_bulk_run_page: |run| {
        super::rt::bulk::bulk_run_page_inner(unsafe { &mut *run.cast() }).map(|page| page.as_mut_ptr())
    },
    sift_bulk_run_write: |run, blk, page| unsafe {
        super::rt::bulk::bulk_run_write_inner(&mut *run.cast(), blk, &mut *page.cast::<[u8; sift_abi::pg::BLCKSZ]>())
    },
    sift_cdi_walk_group: super::fm_entry::sift_cdi_walk_group,
    sift_col_delta_admit: |p| unsafe { super::col_delta::sift_col_delta_admit(&*p) },
    sift_col_delta_apply_cells: |cells, gm, attnum| unsafe {
        super::fm_entry::sift_col_delta_apply_cells(&mut *cells.cast(), gm.as_ref(), attnum)
    },
    sift_col_delta_batch_add: super::fm_entry::sift_col_delta_batch_add,
    sift_col_delta_batch_free: super::col_delta::chain::sift_col_delta_batch_free,
    sift_col_delta_batch_split: |b, room, next, head| unsafe {
        super::fm_entry::sift_col_delta_batch_split(&mut *b, room, next, &mut *head)
    },
    sift_col_delta_build_part_map: |chain, g, n, ops, why| unsafe {
        super::fm_entry::sift_col_delta_build_gran_map_at_cut(chain, g, n, u32::MAX, u64::MAX, ops, why)
    },
    sift_col_delta_chain_append: super::fm_entry::sift_col_delta_chain_append,
    sift_col_delta_chain_free: super::col_delta::chain::sift_col_delta_chain_free,
    sift_col_delta_chain_read_pruned: super::fm_entry::sift_col_delta_chain_read_pruned,
    sift_col_delta_check_link: |p, d, b| unsafe {
        super::col_delta::chain::sift_col_delta_check_link(&*p.cast(), d, b)
            .err()
            .map_or(core::ptr::null(), core::ffi::CStr::as_ptr)
    },
    sift_col_delta_collect_record: |c, rec, h| unsafe {
        super::fm_entry::sift_col_delta_collect_record(
            &mut *c,
            sift_pg_base::guard::opt_slice(rec, usize::from((*h).rec_bytes)),
            &*h,
        )
    },
    sift_col_delta_collected: |c| unsafe { (*c).n },
    sift_col_delta_collector_free: |c| unsafe {
        if let Some(col) = sift_pg_base::pg::PgBox::from_raw(c) {
            super::col_delta_overlay::sift_col_delta_collector_free(col);
        }
    },
    sift_col_delta_collector_new: || unsafe {
        sift_pg_base::pg::frame::global::result_out(core::ptr::null_mut(), |out| {
            super::col_delta_overlay::sift_rs_col_delta_collector_new(
                <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(core::ptr::null_mut()),
            )
            .map(|c| *out = c.into_raw())
        })
    },
    sift_col_delta_collector_page: |c, depth| unsafe { (*c).seq = u32::from(depth) << 16 },
    sift_col_delta_collector_set_cut: |c, cut| unsafe { (*c).cur_cut = cut },
    sift_col_delta_decode_col: super::col_delta::sift_col_delta_decode_col,
    sift_col_delta_decode_move: super::col_delta_batch::sift_col_delta_decode_move,
    sift_col_delta_encode: super::col_delta::sift_col_delta_encode,
    sift_col_delta_find_row: super::col_delta_overlay::iter::sift_col_delta_find_row,
    sift_col_delta_gran_map: super::col_delta_overlay::iter::sift_col_delta_gran_map,
    sift_col_delta_judge: |loc, t, c, last, ops| unsafe {
        super::fm_entry::sift_col_delta_judge(&*loc.cast(), t, c, &*last, &*ops.cast())
    },
    sift_col_delta_page_append: |p, b| unsafe {
        super::col_delta::chain::sift_col_delta_page_append(&mut *p.cast(), &*b)
    },
    sift_col_delta_page_check: super::col_delta::chain::sift_col_delta_page_check,
    sift_col_delta_page_init: |p, g, id, prev, n| unsafe {
        super::col_delta::chain::sift_col_delta_page_init(&mut *p.cast(), g, id, prev, n)
    },
    sift_col_delta_part_map_context: |cx| unsafe {
        sift_pg_base::pg::frame::global::result_out(core::ptr::null_mut(), |out| {
            super::col_delta_overlay::iter::sift_rs_col_delta_part_map_context(
                <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx),
            )
            .map(|owner| *out = owner.into_raw())
        })
    },
    sift_col_delta_part_map_hold_in: |cx, map| unsafe {
        super::fm_entry::sift_col_delta_part_map_hold_in(
            <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx),
            map.as_mut(),
        )
    },
    sift_col_delta_part_map_merge: |old, goes, col, gen_id, n| unsafe {
        use sift_pg_base::pg::{McxtOps as _, McxtRef, xact};
        sift_pg_base::pg::frame::global::result_out(core::ptr::null_mut(), |out| {
            let cx = McxtRef::from_raw(xact::current_context());
            *out = super::col_delta_overlay::map::sift_rs_col_delta_part_map_merge(
                cx,
                old.as_mut(),
                goes,
                &mut *col,
                gen_id,
                n,
            )?
            .into_raw();
            Ok(())
        })
    },
    sift_col_delta_part_map_share: |cx, map| unsafe {
        let owner = sift_pg_base::pg::PgMemCtx::from_owned(cx);
        if let Some(m) = map.as_mut() {
            sift_pg_base::pg::frame::global::result(|| {
                let owner = owner.ok_or_else(|| sift_host::SiftError::invariant("missing column delta map context"))?;
                super::col_delta_overlay::iter::sift_rs_col_delta_part_map_share(owner, m)
            });
        }
        map
    },
    sift_col_delta_patches_all: super::col_delta_overlay::iter::sift_col_delta_patches_all,
    sift_col_delta_patches_of: super::col_delta_overlay::iter::sift_col_delta_patches_of,
    sift_col_delta_payload_bytes: |p, n| unsafe {
        super::col_delta::sift_col_delta_payload_bytes(sift_pg_base::guard::opt_slice(p, n.max(0) as usize))
    },
    sift_col_delta_rec_check: super::col_delta::sift_col_delta_rec_check,
    sift_col_delta_rec_rows: super::col_delta_batch::sift_col_delta_rec_rows,
    sift_col_delta_recs_init: super::col_delta_batch::sift_col_delta_recs_init,
    sift_col_delta_recs_init_hdrs: super::col_delta_batch::sift_col_delta_recs_init_hdrs,
    sift_col_delta_recs_next: super::col_delta_batch::sift_col_delta_recs_next,
    sift_col_delta_run_feed: super::col_delta_batch::sift_col_delta_run_feed,
    sift_col_delta_run_init: super::col_delta_batch::sift_col_delta_run_init,
    sift_col_delta_stage_add: |s, id, key, x, rec| unsafe {
        sift_pg_base::pg::frame::global::result_out(core::ptr::null_mut(), |out| {
            super::col_delta::stage::sift_rs_col_delta_stage_add(&mut *s, id, key, x, rec, out)
        })
    },
    sift_col_delta_stage_book: |s, it, b, n| unsafe { super::fm_entry::sift_col_delta_stage_book(&mut *s, &*it, b, n) },
    sift_col_delta_stage_coalesce: |s| unsafe { super::col_delta_coalesce::sift_col_delta_stage_coalesce(s) },
    sift_col_delta_stage_compact: |s| unsafe { super::fm_entry::sift_col_delta_stage_compact(&mut *s) },
    sift_col_delta_stage_drop_sub: |s, x| unsafe { super::fm_entry::sift_col_delta_stage_drop_sub(&mut *s, x) },
    sift_col_delta_stage_free: |s| unsafe { super::col_delta::stage::sift_col_delta_stage_free(&mut *s) },
    sift_col_delta_stage_holds_in: super::col_delta::stage::sift_col_delta_stage_holds_in,
    sift_col_delta_stage_normalize_top: super::col_delta::stage::sift_col_delta_stage_normalize_top,
};
use sift_pg_table::host::ManifestBHost;
pub static MANIFEST_IO: ManifestBHost = ManifestBHost {
    sift_col_delta_stage_part_bytes: |s, id| unsafe {
        super::col_delta::stage::sift_col_delta_stage_part_bytes(&*s, id)
    },
    sift_col_delta_stage_promote_sub: super::col_delta::stage::sift_col_delta_stage_promote_sub,
    sift_col_delta_stage_release: |s, i| unsafe { super::fm_entry::sift_col_delta_stage_release(&mut *s, i) },
    sift_f2_cddir_handle_error: super::mf::rt_tail::sift_f2_cddir_handle_error,
    sift_f2_inspect_partitions: super::rt::inspect::sift_f2_inspect_partitions,
    sift_f2_pg_blk_read_try: super::core_f2_wrap::sift_f2_pg_blk_read_try,
    sift_f2_pg_buf_blkno: super::core_f2_wrap::sift_f2_pg_buf_blkno,
    sift_f2_pg_buf_page: super::core_f2_wrap::sift_f2_pg_buf_page,
    sift_f2_pg_buf_unlock_release: super::core_f2_wrap::sift_f2_pg_buf_unlock_release,
    sift_f2_pg_col_meta_lock_try: super::core_f2_wrap::sift_f2_pg_col_meta_lock_try,
    sift_f2_pg_col_meta_read_try: super::core_f2_wrap::sift_f2_pg_col_meta_read_try,
    sift_f2_pg_page_expect_try: super::core_f2_wrap::sift_f2_pg_page_expect_try,
    sift_f2_pg_rel_needs_wal: super::core_f2_wrap::sift_f2_pg_rel_needs_wal,
    sift_f2_pg_xlog_finish_try: super::core_f2_wrap::sift_f2_pg_xlog_finish_try,
    sift_f2_pg_xlog_register_try: super::core_f2_wrap::sift_f2_pg_xlog_register_try,
    sift_f2_pg_xlog_start_try: super::core_f2_wrap::sift_f2_pg_xlog_start_try,
    sift_f2_say_table_vacuum: super::prog_vm_rt::sift_f2_say_table_vacuum,
    sift_f2_table_trace_begin: super::prog_vm_rt::sift_f2_table_trace_begin,
    sift_fsm_alloc: super::fsm::rt::sift_fsm_alloc,
    sift_fsm_alloc_meta_page: super::fsm::rt_release::sift_fsm_alloc_meta_page,
    sift_fsm_alloc_stream: super::fsm::rt::sift_fsm_alloc_stream,
    sift_fsm_cache_discard_rel: super::fsm::rt_release::sift_fsm_cache_discard_rel,
    sift_fsm_meta_has_spare: super::fsm::entry::sift_fsm_meta_has_spare,
    sift_fsm_note_orphans: super::fsm::rt_sweep::sift_fsm_note_orphans,
    sift_fsm_reclaim: super::fsm::rt_release::sift_fsm_reclaim,
    sift_fsm_reclaim_exclusive: super::fsm::rt_release::sift_fsm_reclaim_exclusive,
    sift_fsm_release_quiet: super::fsm::release_guard::sift_fsm_release_quiet,
    sift_fsm_stats_fast: super::fsm::entry::sift_fsm_stats_fast,
    sift_fsm_tail_shrink: super::fsm::entry::sift_fsm_tail_shrink,
    sift_manifest_batch_expect: |b, d, n| unsafe { super::batch::sift_manifest_batch_expect(&mut *b.cast(), &*d, n) },
    sift_manifest_batch_put: |b, d| unsafe { super::batch::sift_manifest_batch_put(&mut *b.cast(), &*d) },
    sift_manifest_batch_retire: |b, e, n| unsafe {
        super::batch::sift_manifest_batch_retire(&mut *b.cast(), sift_pg_base::guard::opt_slice(e, n.max(0) as usize))
    },
    sift_manifest_commit: super::mf::rt_write::sift_manifest_commit,
    sift_manifest_read_col_delta: |rel, e| unsafe { super::mf::rt_parts::sift_manifest_read_col_delta(rel, &*e) },
    sift_manifest_walk_close: super::mf::rt_read::sift_manifest_walk_close,
    sift_manifest_walk_open: super::mf::rt_read::sift_manifest_walk_open,
    sift_manifest_walk_partitions: super::mf::rt_read::sift_manifest_walk_partitions,
    sift_mf_pg_page_expect_snap_try: |rel, page, blk, ptype, generation, part_id, snap_ver, err| unsafe {
        super::core_f2_wrap_mf::sift_mf_pg_page_expect_snap_try(super::core_f2_wrap_mf::SiftMfPgPageExpectSnapTryArgs {
            rel,
            page,
            blk,
            ptype,
            generation,
            part_id,
            snap_ver,
            err,
        })
    },
    sift_part_tail_apply: |page, rec| unsafe { super::tail_xlog::part_tail_apply(&mut *page.cast(), &*rec) },
    sift_part_tail_commit_heads: super::mf::rt_parts::sift_part_tail_commit_heads,
    sift_part_tail_page_check: super::mf::rt_tail::sift_part_tail_page_check,
    sift_part_tail_read_chain: |rel, e, v, g, out| unsafe {
        super::mf::rt_tail::sift_part_tail_read_chain(rel, &*e, v, g, &mut *out)
    },
    sift_part_tail_read_chain_at: |r, e, v, g, out| unsafe {
        super::mf::rt_tail::sift_part_tail_read_chain_at(&*r, &mut *e, v, g, &mut *out)
    },
    sift_part_tail_read_current: |r, e, out| unsafe {
        super::mf::rt_tail::sift_part_tail_read_current(&*r, &*e, &mut *out)
    },
    sift_r3_lru_hold: |owner| unsafe { super::core_f2::sift_lru_hold(&*owner.cast(), true) },
    sift_rs_col_delta_batch_add: |b, next, rec| unsafe {
        let bytes = rec.cast::<sift_f2_manifest::col_delta::SiftColDeltaEntryHdr>().read_unaligned().rec_bytes;
        super::col_delta::chain::sift_rs_col_delta_batch_add(
            &mut *b,
            next,
            sift_pg_base::guard::opt_slice(rec, bytes as usize),
        )
    },
    sift_rs_col_delta_collect_page: |c, page, from_used, to_used, part_gen, ngranules, granule, ops, why, out_ok| unsafe {
        super::col_delta_overlay::sift_rs_col_delta_collect_page(
            super::col_delta_overlay::SiftRsColDeltaCollectPageArgs {
                c,
                page,
                from_used,
                to_used,
                part_gen,
                ngranules,
                granule,
                ops,
                why,
                out_ok,
            },
        )
    },
    sift_rs_col_delta_collect_page_by_gen: |page, from, to, ops, cb, ctx| unsafe {
        let for_gen: unsafe extern "C" fn(
            *mut core::ffi::c_void,
            u64,
            u32,
        ) -> *mut super::col_delta_overlay::CSiftColDeltaCollector = *(&raw const cb).cast();
        super::col_delta_overlay::sift_rs_col_delta_collect_page_by_gen(
            &*page.cast(),
            from,
            to,
            &*ops.cast(),
            |g, id, apply| sift_pg_base::pg::pg_try_call(|| for_gen(ctx, g, id))?.as_mut().map_or(Ok(()), apply),
        )
    },
    sift_rs_col_delta_collector_new: |out| unsafe {
        super::col_delta_overlay::sift_rs_col_delta_collector_new(
            <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(core::ptr::null_mut()),
        )
        .map(|c| *out = c.into_raw())
    },
    sift_rs_col_delta_page_cut: |page, from, g, keep, ctx, out| unsafe {
        let keep: unsafe extern "C" fn(*mut core::ffi::c_void, u32) -> bool = *(&raw const keep).cast();
        super::col_delta_overlay::sift_rs_col_delta_page_cut(&*page.cast(), from, g, |xmin| {
            sift_pg_base::pg::pg_try_call(|| keep(ctx, xmin))
        })
        .map(|cut| *out = cut)
    },
    sift_rs_col_delta_page_summary: super::col_delta::chain::sift_rs_col_delta_page_summary,
    sift_rs_col_delta_part_map_free: super::col_delta_overlay::iter::sift_rs_col_delta_part_map_free,
    sift_rs_col_delta_part_map_unref: super::col_delta_overlay::iter::sift_rs_col_delta_part_map_unref,
    sift_rs_col_delta_part_map_take: |c, g, n, out| unsafe {
        use sift_pg_base::pg::{McxtOps as _, McxtRef, xact};
        let cx = McxtRef::from_raw(xact::current_context());
        super::col_delta_overlay::map::sift_rs_col_delta_part_map_take(cx, &mut *c, g, n)
            .map(|map| *out = map.map_or(core::ptr::null_mut(), |m| m.into_raw()))
    },
    sift_rs_col_delta_stage_by_part: super::col_delta::stage::sift_rs_col_delta_stage_by_part,
    sift_rs_col_delta_stage_release: super::col_delta::stage::sift_rs_col_delta_stage_release,
    sift_source_begin: |c, e| unsafe { super::mf::rt_parts::sift_source_begin(&mut *c, &*e) },
    sift_source_close: |c| unsafe {
        if let Some(c) = c.as_mut() {
            super::mf::rt_parts::sift_source_close(c)
        }
    },
    sift_source_next: super::mf::rt_parts::sift_source_next,
    sift_standby_recycled: super::rt::io_meta::sift_standby_recycled,
    sift_vis_f2_manifest_now: super::fm_entry::sift_vis_f2_manifest_now,
    sift_xlog_catch_release: super::rt::io_meta::sift_xlog_catch_release,
    struct_read_end_inner: super::mf::rt_read::struct_read_end_inner,
    struct_read_push_inner: super::mf::rt_read::struct_read_push_inner,
    xlog_done_inner: super::rt::io_meta::xlog_done_inner,
};
