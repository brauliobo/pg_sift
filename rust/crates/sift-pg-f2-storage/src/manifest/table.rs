use super::{
    batch, col_delta, col_delta_batch, col_delta_coalesce, col_delta_idx, col_delta_overlay as ov, core_f2,
    core_f2_wrap as wrap, fm_entry, fsm, mf, pg_io, prog_vm_rt, rt, tail_xlog,
};
use core::ptr;
use sift_pg_base::guard::{free_opt, opt_slice, run_ffi, status_out, write_opt};
use sift_pg_base::pg::frame::global;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgBox, PgMemCtx, mcxt_current, xact};
use sift_pg_table::host::{ManifestBHost, ManifestHost};
pub static MANIFEST: ManifestHost = ManifestHost {
    blk_new_inner: rt::io_meta::blk_new_inner,
    visit_range_inner: mf::rt_read::visit_range_inner,
    entry_current_inner: |rel, e, v, out| unsafe { mf::rt_read::entry_current_inner(rel, e.as_ref(), v, out.as_mut()) },
    find_key_ver_inner: mf::rt_read::find_key_ver_inner,
    new_gen_inner: mf::rt_parts::new_gen_inner,
    newlog_end_inner: rt::io_meta::newlog_end_inner,
    newlog_page_inner: |nl, blk| rt::io_meta::newlog_page_inner(nl, blk).map(|page| page.as_mut_ptr()),
    part_tail_read_captured_inner: mf::rt_tail::part_tail_read_captured_inner,
    part_tail_read_chain_inner: mf::rt_tail::part_tail_read_chain_inner,
    part_tail_read_inner: mf::rt_tail::part_tail_read_inner,
    patch_next: |it| col_delta_idx::patch_next(it).map_or(ptr::null(), ptr::from_ref),
    read_col_delta_inner: mf::rt_parts::read_col_delta_inner,
    read_dir_buf: |rel, blk, lvl| mf::rt_read::read_dir_buf(rel, blk, lvl),
    read_parts_vec: mf::rt_parts::read_parts_vec,
    sift_bulk_abort: |w, holdoff| unsafe { rt::bulk::sift_bulk_abort(&mut *w.cast(), holdoff) },
    sift_bulk_begin: |w, rel| unsafe { rt::bulk::sift_bulk_begin(&mut *w.cast(), rel) },
    sift_bulk_end: |w| unsafe { rt::bulk::bulk_end_inner(&mut *w.cast()) },
    sift_bulk_extend: |rel, ext, n| rt::bulk::bulk_extend_inner(rel, unsafe { opt_slice(ext, n.max(0) as usize) }),
    sift_bulk_page: |w, blk| rt::bulk::bulk_page_inner(unsafe { &mut *w.cast() }, blk).map(|page| page.as_mut_ptr()),
    sift_bulk_run_abort: |run| unsafe { rt::bulk::sift_bulk_run_abort(run.cast()) },
    sift_bulk_run_begin: |rel, ext, next| unsafe {
        let slice = opt_slice(ext, next.max(0) as usize);
        let run = rt::bulk::bulk_run_begin_inner(&*rel, slice, &*mcxt_current())?;
        Ok(run.map_or(ptr::null_mut(), |r| r.into_raw().cast()))
    },
    sift_bulk_run_end: |run| unsafe {
        let run = run.cast::<rt::bulk::CSiftBulkRun>();
        rt::bulk::bulk_run_end_inner(&mut *run)?;
        drop(PgBox::from_raw(run));
        Ok(())
    },
    sift_bulk_run_fresh: |run, blk| unsafe { rt::bulk::sift_bulk_run_fresh(&*run.cast(), blk) },
    sift_bulk_run_page: |run| rt::bulk::bulk_run_page_inner(unsafe { &mut *run.cast() }).map(|page| page.as_mut_ptr()),
    sift_bulk_run_write: |run, blk, page| unsafe {
        rt::bulk::bulk_run_write_inner(&mut *run.cast(), blk, &mut *page.cast::<[u8; sift_abi::pg::BLCKSZ]>())
    },
    sift_cdi_walk_group: fm_entry::sift_cdi_walk_group,
    sift_col_delta_admit: |p| unsafe { col_delta::sift_col_delta_admit(&*p) },
    sift_col_delta_apply_cells: |cells, gm, attnum| unsafe {
        fm_entry::sift_col_delta_apply_cells(&mut *cells.cast(), gm.as_ref(), attnum)
    },
    sift_col_delta_batch_add: fm_entry::sift_col_delta_batch_add,
    sift_col_delta_batch_free: col_delta::chain::sift_col_delta_batch_free,
    sift_col_delta_batch_split: |b, room, next, head| unsafe {
        fm_entry::sift_col_delta_batch_split(&mut *b, room, next, &mut *head)
    },
    sift_col_delta_build_part_map: |chain, g, n, ops, why| unsafe {
        fm_entry::sift_col_delta_build_gran_map_at_cut(&mut *chain, g, n, u32::MAX, u64::MAX, &*ops, &mut *why)
    },
    sift_col_delta_chain_append: fm_entry::sift_col_delta_chain_append,
    sift_col_delta_chain_free: col_delta::chain::sift_col_delta_chain_free,
    sift_col_delta_chain_read_pruned: |a, r, p, o| unsafe {
        fm_entry::sift_col_delta_chain_read_pruned(
            &*a,
            &*r.cast(),
            p.cast::<sift_pg_table::cd::dir_cov_pg::CSiftColDeltaPrune>().as_ref(),
            &mut *o,
        )
        .map_or(ptr::null(), core::ffi::CStr::as_ptr)
    },
    sift_col_delta_check_link: |p, d, b| unsafe {
        col_delta::chain::sift_col_delta_check_link(&*p.cast(), d, b).err().map_or(ptr::null(), core::ffi::CStr::as_ptr)
    },
    sift_col_delta_collect_record: |c, rec, h| unsafe {
        fm_entry::sift_col_delta_collect_record(&mut *c, opt_slice(rec, usize::from((*h).rec_bytes)), &*h)
    },
    sift_col_delta_collected: |c| unsafe { (*c).n },
    sift_col_delta_collector_free: |c| unsafe {
        if let Some(col) = PgBox::from_raw(c) {
            ov::sift_col_delta_collector_free(col);
        }
    },
    sift_col_delta_collector_new: || unsafe {
        global::result_out(ptr::null_mut(), |out| {
            ov::sift_rs_col_delta_collector_new(McxtRef::from_raw(ptr::null_mut())).map(|c| *out = c.into_raw())
        })
    },
    sift_col_delta_collector_page: |c, depth| unsafe { (*c).seq = u32::from(depth) << 16 },
    sift_col_delta_collector_set_cut: |c, cut| unsafe { (*c).cur_cut = cut },
    sift_col_delta_decode_col: col_delta::sift_col_delta_decode_col,
    sift_col_delta_decode_move: col_delta_batch::sift_col_delta_decode_move,
    sift_col_delta_encode: col_delta::sift_col_delta_encode,
    sift_col_delta_find_row: |gm, a, r| unsafe {
        ov::iter::sift_col_delta_find_row(gm.as_ref(), a, r).map_or(ptr::null(), ptr::from_ref)
    },
    sift_col_delta_gran_map: ov::iter::sift_col_delta_gran_map,
    sift_col_delta_judge: |loc, t, c, last, ops| unsafe {
        fm_entry::sift_col_delta_judge(&*loc.cast(), t, c, &*last, &*ops.cast())
    },
    sift_col_delta_page_append: |p, b| unsafe { col_delta::chain::sift_col_delta_page_append(&mut *p.cast(), &*b) },
    sift_col_delta_page_check: col_delta::chain::sift_col_delta_page_check,
    sift_col_delta_page_init: |p, g, id, prev, n| unsafe {
        col_delta::chain::sift_col_delta_page_init(&mut *p.cast(), g, id, prev, n)
    },
    sift_col_delta_part_map_context: |cx| unsafe {
        global::result_out(ptr::null_mut(), |out| {
            ov::iter::sift_rs_col_delta_part_map_context(McxtRef::from_raw(cx)).map(|owner| *out = owner.into_raw())
        })
    },
    sift_col_delta_part_map_hold_in: |cx, map| unsafe {
        fm_entry::sift_col_delta_part_map_hold_in(McxtRef::from_raw(cx), map.as_mut())
    },
    sift_col_delta_part_map_merge: |old, goes, col, gen_id, n| unsafe {
        global::result_out(ptr::null_mut(), |out| {
            let cx = McxtRef::from_raw(xact::current_context());
            *out = ov::map::sift_rs_col_delta_part_map_merge(cx, old.as_mut(), goes, &mut *col, gen_id, n)?.into_raw();
            Ok(())
        })
    },
    sift_col_delta_part_map_share: |cx, map| unsafe {
        let owner = PgMemCtx::from_owned(cx);
        if let Some(m) = map.as_mut() {
            global::result(|| {
                let owner = owner.ok_or_else(|| sift_host::SiftError::invariant("missing column delta map context"))?;
                ov::iter::sift_rs_col_delta_part_map_share(owner, m)
            });
        }
        map
    },
    sift_col_delta_patches_all: ov::iter::sift_col_delta_patches_all,
    sift_col_delta_patches_of: |it, gm, a| unsafe { ov::iter::sift_col_delta_patches_of(&mut *it, gm.as_ref(), a) },
    sift_col_delta_payload_bytes: |p, n| unsafe {
        col_delta::sift_col_delta_payload_bytes(opt_slice(p, n.max(0) as usize))
    },
    sift_col_delta_rec_check: col_delta::sift_col_delta_rec_check,
    sift_col_delta_rec_rows: col_delta_batch::sift_col_delta_rec_rows,
    sift_col_delta_recs_init: col_delta_batch::sift_col_delta_recs_init,
    sift_col_delta_recs_init_hdrs: col_delta_batch::sift_col_delta_recs_init_hdrs,
    sift_col_delta_recs_next: col_delta_batch::sift_col_delta_recs_next,
    sift_col_delta_run_feed: col_delta_batch::sift_col_delta_run_feed,
    sift_col_delta_run_init: col_delta_batch::sift_col_delta_run_init,
    sift_col_delta_stage_add: |s, id, key, x, rec| unsafe {
        global::result_out(ptr::null_mut(), |out| {
            let len = rec.cast::<sift_f2_manifest::col_delta::SiftColDeltaEntryHdr>().read_unaligned().rec_bytes;
            *out = col_delta::stage::sift_rs_col_delta_stage_add(
                &mut *s,
                id,
                &*key.cast(),
                x,
                opt_slice(rec, usize::from(len)),
            )?;
            Ok(())
        })
    },
    sift_col_delta_stage_book: |s, it, b, n| unsafe { fm_entry::sift_col_delta_stage_book(&mut *s, &*it, b, n) },
    sift_col_delta_stage_coalesce: |s| unsafe { col_delta_coalesce::sift_col_delta_stage_coalesce(s.as_mut()) },
    sift_col_delta_stage_compact: |s| unsafe { fm_entry::sift_col_delta_stage_compact(&mut *s) },
    sift_col_delta_stage_drop_sub: |s, x| unsafe { fm_entry::sift_col_delta_stage_drop_sub(&mut *s, x) },
    sift_col_delta_stage_free: |s| unsafe { col_delta::stage::sift_col_delta_stage_free(&mut *s) },
    sift_col_delta_stage_holds_in: col_delta::stage::sift_col_delta_stage_holds_in,
    sift_col_delta_stage_normalize_top: col_delta::stage::sift_col_delta_stage_normalize_top,
};
pub static MANIFEST_IO: ManifestBHost = ManifestBHost {
    sift_col_delta_stage_part_bytes: |s, id| unsafe { col_delta::stage::sift_col_delta_stage_part_bytes(&*s, id) },
    sift_col_delta_stage_promote_sub: col_delta::stage::sift_col_delta_stage_promote_sub,
    sift_col_delta_stage_release: |s, i| unsafe { fm_entry::sift_col_delta_stage_release(&mut *s, i) },
    sift_f2_cddir_handle_error: |rel, cd, part, ver, blocks, why| unsafe {
        free_opt(blocks);
        if !why.is_null() {
            pg_io::pg_call_res(Some(rel), || {
                mf::rt_tail::cddir_handle_error_inner(rel, &*cd, part, ver, core::ffi::CStr::from_ptr(why))
            });
        }
    },
    sift_f2_inspect_partitions: |rel, read_lists, visit, arg| {
        pg_io::pg_call_res(Some(rel), || {
            rt::inspect::inspect_partitions_with(rel, read_lists, |e, tail, parts| {
                let Some(cb) = visit else { return Ok(true) };
                unsafe {
                    sift_pg_base::pg::pg_try_call(|| {
                        cb(
                            rel.as_ptr(),
                            ptr::from_ref(e).cast(),
                            ptr::from_ref(tail).cast(),
                            parts.as_ptr().cast(),
                            parts.len() as i32,
                            arg,
                        )
                    })
                }
            })
        })
    },
    sift_f2_pg_blk_read_try: |rel, blk, mode, out, page, err| unsafe {
        run_ffi(err, || {
            *out = rt::io_meta::blk_read_inner(rel, blk, mode)?;
            if let Some(page) = page.as_mut() {
                *page = wrap::pinned_page(*out).p0;
            }
            Ok(())
        })
    },
    sift_f2_pg_buf_blkno: wrap::sift_f2_pg_buf_blkno,
    sift_f2_pg_buf_page: |buf| wrap::pinned_page(buf).p0,
    sift_f2_pg_buf_unlock_release: wrap::sift_f2_pg_buf_unlock_release,
    sift_f2_pg_col_meta_lock_try: |rel, mode, out, page, err| unsafe {
        run_ffi(err, || {
            let meta = wrap::lock_meta(rel, mode)?;
            *out = meta.i1 as i32;
            write_opt(page, meta.p1.cast());
            Ok(())
        })
    },
    sift_f2_pg_col_meta_read_try: |rel, out, err| unsafe {
        status_out(wrap::sift_f2_pg_col_meta_read_try(rel), out, err)
    },
    sift_f2_pg_page_expect_try: |rel, page, blk, ty, gen_id, part| unsafe {
        wrap::sift_f2_pg_page_expect_try(rel, &*page.cast(), blk, ty, gen_id, part)
    },
    sift_f2_pg_rel_needs_wal: wrap::sift_f2_pg_rel_needs_wal,
    sift_f2_pg_xlog_finish_try: |x, err| unsafe { run_ffi(err, || wrap::sift_f2_pg_xlog_finish_try(&mut *x)) },
    sift_f2_pg_xlog_register_try: |x, buf, flags, page| unsafe {
        let image = wrap::sift_f2_pg_xlog_register_try(&mut *x, buf, flags)?;
        write_opt(page, image.as_mut_ptr());
        Ok(())
    },
    sift_f2_pg_xlog_start_try: |rel, x| unsafe { wrap::sift_f2_pg_xlog_start_try(rel, &mut *x) },
    sift_f2_say_table_vacuum: prog_vm_rt::sift_f2_say_table_vacuum,
    sift_f2_table_trace_begin: prog_vm_rt::sift_f2_table_trace_begin,
    sift_fsm_alloc: fsm::rt::sift_fsm_alloc,
    sift_fsm_alloc_meta_page: fsm::rt_release::sift_fsm_alloc_meta_page,
    sift_fsm_alloc_stream: fsm::rt::sift_fsm_alloc_stream,
    sift_fsm_cache_discard_rel: fsm::rt_release::sift_fsm_cache_discard_rel,
    sift_fsm_meta_has_spare: fsm::entry::sift_fsm_meta_has_spare,
    sift_fsm_note_orphans: fsm::rt_sweep::sift_fsm_note_orphans,
    sift_fsm_reclaim: fsm::rt_release::sift_fsm_reclaim,
    sift_fsm_reclaim_exclusive: fsm::rt_release::sift_fsm_reclaim_exclusive,
    sift_fsm_release_quiet: |rel, ext, n, xid| unsafe {
        fsm::release_guard::sift_fsm_release_quiet(rel, opt_slice(ext, n.max(0) as usize), xid)
    },
    sift_fsm_stats_fast: fsm::entry::sift_fsm_stats_fast,
    sift_fsm_tail_shrink: fsm::entry::sift_fsm_tail_shrink,
    sift_manifest_batch_expect: |b, d, n| unsafe { batch::sift_manifest_batch_expect(&mut *b.cast(), &*d, n) },
    sift_manifest_batch_put: |b, d| unsafe { batch::sift_manifest_batch_put(&mut *b.cast(), &*d) },
    sift_manifest_batch_retire: |b, e, n| unsafe {
        batch::sift_manifest_batch_retire(&mut *b.cast(), opt_slice(e, n.max(0) as usize))
    },
    sift_manifest_commit: mf::rt_write::sift_manifest_commit,
    sift_manifest_read_col_delta: |rel, e| unsafe { mf::rt_parts::sift_manifest_read_col_delta(rel, &*e) },
    sift_manifest_walk_close: mf::rt_read::sift_manifest_walk_close,
    sift_manifest_walk_open: mf::rt_read::sift_manifest_walk_open,
    sift_manifest_walk_partitions: mf::rt_read::sift_manifest_walk_partitions,
    sift_mf_pg_page_expect_snap_try: |rel, page, blk, ptype, generation, part_id, snap_ver, err| unsafe {
        run_ffi(err, || {
            rt::io_meta::page_expect_snap_inner(rel, &*page.cast(), blk, ptype, generation, part_id, snap_ver)
        })
    },
    sift_part_tail_apply: |page, rec| unsafe { tail_xlog::part_tail_apply(&mut *page.cast(), &*rec) },
    sift_part_tail_commit_heads: |rel, entry, tv, edit| unsafe {
        pg_io::pg_call_res(Some(rel), || mf::rt_parts::part_tail_commit_heads_inner(rel, &*entry, &*tv, &*edit))
    },
    sift_part_tail_page_check: |rel, page, blk, part, ver| unsafe {
        pg_io::pg_call_res(Some(rel), || mf::rt_tail::part_tail_page_check_inner(rel, &*page.cast(), blk, part, ver))
            .map_or(ptr::null(), core::ffi::CStr::as_ptr)
    },
    sift_part_tail_read_chain: |rel, e, v, g, out| unsafe {
        mf::rt_tail::sift_part_tail_read_chain(rel, &*e, v, g, &mut *out)
    },
    sift_part_tail_read_chain_at: |r, e, v, g, out| unsafe {
        mf::rt_tail::sift_part_tail_read_chain_at(&*r, &mut *e, v, g, &mut *out)
    },
    sift_part_tail_read_current: |r, e, out| unsafe { mf::rt_tail::sift_part_tail_read_current(&*r, &*e, &mut *out) },
    sift_r3_lru_hold: |owner| unsafe { core_f2::sift_lru_hold(&*owner.cast(), true) },
    sift_rs_col_delta_batch_add: |b, next, rec| unsafe {
        let bytes = rec.cast::<sift_f2_manifest::col_delta::SiftColDeltaEntryHdr>().read_unaligned().rec_bytes;
        col_delta::chain::sift_rs_col_delta_batch_add(&mut *b, next, opt_slice(rec, bytes as usize))
    },
    sift_rs_col_delta_collect_page: |c, page, from_used, to_used, part_gen, ngranules, granule, ops, why, out_ok| {
        ov::sift_rs_col_delta_collect_page(ov::SiftRsColDeltaCollectPageArgs {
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
        })
    },
    sift_rs_col_delta_collect_page_by_gen: |page, from, to, ops, with_collector| unsafe {
        ov::sift_rs_col_delta_collect_page_by_gen(&*page.cast(), from, to, &*ops.cast(), with_collector)
    },
    sift_rs_col_delta_collector_new: |out| unsafe {
        ov::sift_rs_col_delta_collector_new(McxtRef::from_raw(ptr::null_mut())).map(|c| *out = c.into_raw())
    },
    sift_rs_col_delta_page_cut: |page, from, g, keep, out| unsafe {
        ov::sift_rs_col_delta_page_cut(&*page.cast(), from, g, keep).map(|cut| *out = cut)
    },
    sift_rs_col_delta_page_summary: col_delta::chain::sift_rs_col_delta_page_summary,
    sift_rs_col_delta_part_map_free: ov::iter::sift_rs_col_delta_part_map_free,
    sift_rs_col_delta_part_map_unref: ov::iter::sift_rs_col_delta_part_map_unref,
    sift_rs_col_delta_part_map_take: |c, g, n, out| unsafe {
        let cx = McxtRef::from_raw(xact::current_context());
        ov::map::sift_rs_col_delta_part_map_take(cx, &mut *c, g, n)
            .map(|map| *out = map.map_or(ptr::null_mut(), |m| m.into_raw()))
    },
    sift_rs_col_delta_stage_by_part: col_delta::stage::sift_rs_col_delta_stage_by_part,
    sift_rs_col_delta_stage_release: |s, i| unsafe { col_delta::stage::stage_release_inner(&mut *s, i) },
    sift_source_begin: |c, e| unsafe { mf::rt_parts::sift_source_begin(&mut *c, &*e) },
    sift_source_close: |c| unsafe {
        if let Some(c) = c.as_mut() {
            mf::rt_parts::sift_source_close(c)
        }
    },
    sift_source_next: mf::rt_parts::sift_source_next,
    sift_standby_recycled: rt::io_meta::sift_standby_recycled,
    sift_vis_f2_manifest_now: {
        unsafe extern "C" fn w(rel: *mut sift_abi::HostRel) -> u64 {
            fm_entry::sift_vis_f2_manifest_now(unsafe { &*rel })
        }
        w
    },
    sift_xlog_catch_release: rt::io_meta::sift_xlog_catch_release,
    struct_read_end_inner: mf::rt_read::struct_read_end_inner,
    struct_read_push_inner: mf::rt_read::struct_read_push_inner,
    xlog_done_inner: rt::io_meta::xlog_done_inner,
};
