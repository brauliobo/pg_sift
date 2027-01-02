use sift_pg_f1::host::{F1Host, RefusalRow, register_host};
#[cfg(feature = "host-pg")]
use {
    core::{cell::Cell, ptr},
    sift_pg_base::{
        guard::{call_host, free_opt, host_out, opt_slice, opt_slice_mut},
        pg::borrow::PgListRef,
    },
    sift_pg_col::host::types::*,
    sift_pg_f1::seg::points_read::CachedPoints,
    sift_pg_runtime::{
        crt::{
            cachebudget_evict, cachebudget_ops, catalog_callbacks, dispatch, errctx_extlock, host, memtrack, meta_peek,
            ops_inspect, reader, reads, verify, writer,
        },
        csys::{dsmreg_entry, shm_dsmreg, sql_api, vis_entry},
        maint::pace_crash,
        root::col::{cluster, dictcache_api, types},
    },
};
/// Runs a call that gives a palloc'd list of extents, and takes the list.
#[cfg(feature = "host-pg")]
macro_rules! extents {
    (|$n:ident, $ext:ident, $eb:ident| $call:expr) => {{
        let (mut $n, mut $ext) = (0, ptr::null_mut::<verify::CExtent>());
        call_host(|$eb| {
            let ($n, $ext) = (&mut $n, &mut $ext);
            $call
        })?;
        let list = opt_slice($ext, $n.max(0) as usize).to_vec();
        free_opt($ext);
        Ok(list)
    }};
}
fn refusal_row(i: i32) -> Option<RefusalRow> {
    crate::agg::plan::ir::shape_refuse::sift_agg_refusal_row(i).map(|r| RefusalRow {
        slug: r.slug,
        text: r.text,
        action: r.action,
        limit: r.limit,
    })
}
#[cfg(not(feature = "host-pg"))]
static TABLE: F1Host = F1Host { sift_agg_refusal_row: refusal_row };
macro_rules! pg_services {
    ($($($module:ident)::+ => [$($name:ident),+ $(,)?]),+ $(,)?; $($(#[$m:meta])* $field:ident: $bind:expr),+ $(,)?) => {
        $(
            #[cfg(feature = "host-pg")]
            use $($module)::+::{$($name),+};
        )+
        #[cfg(feature = "host-pg")]
        static TABLE: F1Host = unsafe { F1Host {
            sift_agg_refusal_row: refusal_row,
            #[cfg(feature = "testing")]
            sift_stream_dict_count: sift_pg_runtime::root::col::dictcache_api::sift_stream_dict_count,
            $($($name,)+)+
            $($field: $bind),+
        } };
    };
}
// SAFETY: each binding passes on what its entry borrows; where the runtime keeps one, the entry is unsafe.
pg_services! {
    crate::agg::plan::bridge::support => [sift_agg_class],
    crate::agg::plan::maint::orch => [sift_rs_mops_promote_locked, sift_mops_register],
    crate::agg::plan::maint::entry => [sift_index_quarantined, sift_mops_of, sift_mops_rewrite_ex, sift_quarantine_skips],
    crate::agg::plan::quarantine::orch => [sift_index_known_out],
    crate::agg::plan::scope::col_keys => [sift_keymap_type],
    crate::agg::plan::scope::plan_driver => [scope_upper_paths],
    crate::agg::plan::scope::keymap => [sift_member_hash, sift_keymap_batch_codes],
    sift_pg_runtime::crt::cachebudget_evict => [
        sift_cache_limit_bytes, sift_cache_scan_bytes, sift_cache_tick, sift_cache_used_in_xact,
    ],
    sift_pg_runtime::crt::cachebudget_ops => [sift_cache_delete_context],
    sift_pg_runtime::crt::dispatch => [sift_xact_touch, sift_xact_keep_for_statement, sift_syscache_register],
    sift_pg_runtime::crt::host::misc => [sift_wal_snapshot_conflict],
    sift_pg_runtime::crt::host::worker_par => [sift_worker_ok],
    sift_pg_runtime::crt::host::io_stream => [sift_wt_publish, sift_wt_pace_worker],
    sift_pg_runtime::crt::host::io_meta => [sift_store_extent_map],
    sift_pg_runtime::crt::host::sql_inspect => [sift_inspect_expect, sift_check_inspect, sift_require_writable],
    sift_pg_runtime::csys::dsmreg_entry => [sift_dsm_try],
    sift_pg_runtime::maint::core_ops_req => [
        sift_maint_promote_n, sift_maint_replace_partitions, sift_maint_request_worker,
        sift_maint_register_worker, sift_maint_worker_connect, sift_maint_stay_begin,
        sift_maint_worker_stay, sift_mops_open, sift_mops_open_maintain,
        sift_mops_cut_free_end, sift_try_open_index,
    ],
    sift_pg_runtime::maint::vacuum => [sift_mops_bulkdelete, sift_mops_vacuumcleanup],
    sift_pg_bm25::planner_maintenance::exports => [bm25_run_step],
    sift_pg_runtime::crt::errctx_extlock => [sift_extension_any_held, sift_extension_unlock],
    sift_pg_runtime::crt::host::cache_prog => [
        sift_cache_adopt, sift_cache_adopt_in, sift_cache_commit, sift_cache_create_context_in,
        sift_cache_resync_context, sift_cache_room,
    ],
    sift_pg_runtime::crt::host::io_reader => [sift_sr_get],
    sift_pg_runtime::crt::host::io_stream => [sift_wt_expect],
    sift_pg_runtime::crt::host::memory_transactions => [sift_mem_allocset_create],
    sift_pg_runtime::crt::host::worker_par => [sift_worker_register, sift_worker_subject_db],
    sift_pg_runtime::crt::worker => [sift_worker_nap],
    sift_pg_runtime::csys::vis_entry => [sift_vis_count],
    sift_pg_runtime::crt::catalog_callbacks => [sift_undepend],
    sift_pg_runtime::crt::horizon => [sift_horizon_removable],
    sift_pg_runtime::crt::host::shm_budget => [sift_shm_register_before_exit],
    sift_pg_runtime::crt::memtrack => [sift_mem_budget_bytes, sift_mem_maint_kb, sift_mem_trim_os],
    sift_pg_runtime::crt::ops_inspect => [sift_warn_due],
    sift_pg_runtime::crt::reads => [
        sift_col_marks_note, sift_col_marks_take, sift_cwbuf_decoded_note, sift_reads_pending, sift_scans_note,
    ],
    sift_pg_runtime::crt::small => [sift_wait_event],
    sift_pg_runtime::maint::core => [sift_maint_unlock],
    sift_pg_runtime::maint::pacer => [sift_pacer_note_lock_yield],
    sift_pg_runtime::maint::vacuum => [sift_vacuum_rewrite_cap],
    sift_pg_runtime::root::col::dictcache_api => [sift_cdict_cache_budget, sift_cdict_parsed_bytes],
    sift_pg_runtime::root::col::jsonb => [sift_col_shred_leaf],
    sift_pg_runtime::root::col::types => [sift_col_key_numeric, sift_col_leaf_store, sift_col_type_of_oid, sift_col_leaf_path, sift_col_leaf_type],
    crate::f1_store_pg => [
        store_pg_interrupts, store_pg_blocks, store_pg_buffer, store_pg_wal, store_pg_lock, store_pg_tomb,
        store_pg_transaction, store_pg_callback, store_pg_report, store_pg_gate, store_pg_bitmap,
        store_pg_catalog, store_pg_column,
    ];
    sift_scope_key_code: |typid, d| crate::agg::plan::scope::keymap::sift_scope_key_code(typid, ptr::null_mut(), d),
    sift_scope_key_datum: |typid, code| crate::agg::plan::scope::keymap::sift_scope_key_datum(typid, ptr::null_mut(), code),
    sift_keymap_column_refusal: |typid, collation| {
        let why = crate::agg::plan::scope::keymap::sift_keymap_column_refusal(typid, collation);
        (!why.is_null()).then(|| core::ffi::CStr::from_ptr(why))
    },
    sift_keymap_hold: |m| crate::agg::plan::scope::keymap::sift_keymap_hold(m),
    sift_keymap_member_hash: |m, code| crate::agg::plan::scope::keymap::sift_keymap_member_hash(m, code),
    sift_keymap_release: |m| crate::agg::plan::scope::keymap::sift_keymap_release(m),
    sift_member_hash_bytes: |s| crate::agg::plan::scope::col_keys::sift_member_hash_bytes(s),
    sift_agg_spec_cubeable: |spec| crate::agg::plan::node::misc::sift_agg_spec_cubeable(spec, false, false, false),
    sift_agg_bq_text: |bq, next, attno| {
        let bq=&*ptr::from_ref(bq?).cast::<crate::agg::plan::qual::batch_pipe::RustBq<'_>>();
        let (qual,att)=crate::agg::plan::qual::batch::bq_text(bq,next)?;
        *attno=att;
        qual.as_ptr().cast::<sift_abi::handles::SiftTextQual>().as_ref()
    },
    sift_agg_elem_leaf_pred: |el, eq, p, v| crate::agg::plan::unnest::test_eval::sift_agg_elem_leaf_pred(
            ptr::from_ref(el).cast(),
            eq.as_ptr().cast(),
            ptr::from_mut(p).cast(),
            ptr::from_mut(v).cast(),
        ),
    sift_agg_ext_required_elems: |x, calls| {
        let list = crate::agg::plan::unnest::test_eval::sift_agg_ext_required_elems(ptr::from_ref(x).cast(), 0, calls);
        PgListRef::from_raw(list.cast())
    },
    sift_agg_json_float_int: |ty, f| {
        let mut d = 0u64;
        let kind = crate::agg::plan::pb::exports::join::sift_agg_json_float_int(ty, f, &mut d);
        (kind, d as usize)
    },
    sift_unnest_float_int: crate::agg::plan::unnest::cursor::unnest_float_to_int,
    sift_maint_inputs: |index, segs| crate::agg::plan::maint::entry::sift_maint_inputs(index.as_ptr(), segs.as_ptr(), segs.len() as i32),
    sift_cache_register: |kind| cachebudget_evict::sift_cache_register(kind),
    sift_rs_r3_cache_commit: || host_out(false, |ok, eb| cachebudget_evict::sift_rs_r3_cache_commit(ok, eb)),
    sift_rs_r3_cache_room: |need| {
        host_out(false, |ok, eb| cachebudget_evict::sift_rs_r3_cache_room(need, ok, eb))
    },
    sift_rs_r3_cache_adopt_in: |cx, parent| {
        call_host(|eb| cachebudget_ops::sift_rs_r3_cache_adopt_in(cx, parent, eb))
    },
    sift_cache_free: |buf| host::cache_prog::sift_cache_free(buf.into_raw().cast()),
    sift_subxact_callback: |f| dispatch::sift_subxact_callback(f, ptr::null_mut()),
    sift_xact_callback: |f| dispatch::sift_xact_callback(f, ptr::null_mut()),
    sift_extension_lock: |rel| sift_pg_runtime::crt::host::memory_transactions::sift_extension_lock(rel.as_ref()),
    sift_sr_init: |sr, idx, ext, n, gen_id| sift_pg_runtime::crt::host::io_reader::sift_sr_init(sr, idx, ext.cast(), n, gen_id),
    sift_store_init_meta_ex: |wt, k1, b, hash, flags| sift_pg_runtime::crt::host::io_stream::sift_store_init_meta_ex(wt.as_mut(), k1, b, hash, flags),
    sift_sw_begin: |wt, gen_id| sift_pg_runtime::crt::host::io_stream::sift_sw_begin(wt, gen_id).cast(),
    sift_sw_write: |sw, data, len| sift_pg_runtime::crt::host::io_stream::sift_sw_write(sw.cast(), data, len),
    sift_sw_finish: |sw, n| sift_pg_runtime::crt::host::io_stream::sift_sw_finish(sw.cast(), n).cast(),
    sift_wt_write_seghdr: |wt, h, ext, n, extra, elen| sift_pg_runtime::runtime::stream::sift_wt_write_seghdr(wt, h.cast(), ext, n, extra, elen),
    sift_drop_object: |obj| sift_pg_runtime::crt::catalog_callbacks::sift_drop_object(obj.cast::<sift_pg_base::sys::pg::ObjectAddress>().as_ref()),
    sift_depend: |dep, refd, dt| sift_pg_runtime::crt::catalog_callbacks::sift_depend(dep.cast::<sift_pg_base::sys::pg::ObjectAddress>().as_ref(), refd.cast::<sift_pg_base::sys::pg::ObjectAddress>().as_ref(), dt),
    sift_maint_worker_options: |rel| sift_pg_runtime::maint::pacer::sift_maint_worker_options(rel.as_ref()),
    sift_meta_peek_format_major: |rel| sift_pg_runtime::crt::host::io_meta::sift_meta_peek_format(rel).major,
    sift_list_lookup_format1: |idx| if let Some(r) = idx.as_ref() { sift_pg_f2_scope::preagg::pdl::lookup_ddl::predicate::sift_list_lookup_format1(r); },
    sift_catalog: || *catalog_callbacks::sift_catalog(),
    sift_mem_delete_release: |cx| crate::sys::crt::memtrack::sift_mem_delete_release(cx.cast()),
    sift_inspect_lock_busy: |tag, mode| crate::sys::crt::host::sql::sift_inspect_lock_busy(tag.cast(), mode),
    sift_in_backoff: |meta| {
        crate::sys::maint::core_ops_req::in_backoff(if meta.is_null() { None } else { Some(&*meta.cast()) })
    },
    sift_stats_share: |s, n| sift_pg_agg_exec::pipe::sql::sift_stats_share(s, n),
    sift_scope_specs_present: |idx| !sift_pg_agg_plan::plan::pb::exports::sift_scope_specs(idx).is_null(),
    sift_errctx_pop: |ctx| errctx_extlock::sift_errctx_pop(ctx),
    sift_errctx_push: |ctx, relid| errctx_extlock::sift_errctx_push(ctx, relid),
    sift_errctx_push_diagnostic: |ctx, relid| errctx_extlock::sift_errctx_push_diagnostic(ctx, relid),
    sift_rs_r3_check_step: |ck, segment, step, arg| {
        let ck = ck.map_or(ptr::null_mut(), |ck| ptr::from_mut(ck).cast());
        host_out(false, |ok, eb| errctx_extlock::sift_rs_r3_check_step(ck, segment, step, arg, ok, eb))
    },
    sift_rs_r3_extension_lock: |rel| {
        call_host(|eb| errctx_extlock::sift_rs_r3_extension_lock(rel.as_ptr(), eb))
    },
    sift_wt_abort: |wt| host::io_stream::sift_wt_abort(wt.as_ptr()),
    sift_mem_init_sub: |t, name, cx, owns_cx, slice| memtrack::sift_mem_init_sub(t.as_mut_ptr().cast(), name.as_ptr(), cx, owns_cx, slice),
    sift_mem_pressure: |t, exact| memtrack::sift_mem_pressure(ptr::from_mut(t).cast(), exact),
    sift_mem_used: |t| memtrack::sift_mem_used(ptr::from_mut(t).cast()),
    sift_rs_r3_meta_resolve_major: |rel| {
        host_out(0, |major, eb| meta_peek::sift_rs_r3_meta_resolve_major(rel.as_ptr(), major, eb))
    },
    sift_log_maint: |index, what, start, docs, bytes| ops_inspect::sift_log_maint(index.as_ptr(), what.as_ptr(), start, docs, bytes),
    sift_rs_r3_sr_get: |sr, off, dst| {
        let (len, out) = (dst.len(), dst.as_mut_ptr().cast::<u8>());
        let mut src = ptr::null();
        call_host(|eb| reader::sift_rs_r3_sr_get(sr, off, len, out.cast(), &mut src, eb))?;
        sift_pg_base::guard::copy_opt(src.cast::<u8>(), out, len);
        Ok(())
    },
    sift_rs_r3_sr_init: |sr, index, extents, gen_id| {
        let n = extents.len() as i32;
        call_host(|eb| reader::sift_rs_r3_sr_init(sr, index.as_ptr(), extents.as_ptr().cast(), n, gen_id, eb))
    },
    sift_rs_r3_sr_read_ranges: |sr, r| {
        host_out(0, |reads, eb| reader::sift_rs_r3_sr_read_ranges(sr, r.as_ptr(), r.len() as i32, reads, eb))
    },
    sift_sr_ahead: |sr, next, arg, upto| reader::sift_sr_ahead(sr, next, arg.as_ptr(), upto),
    sift_sr_point: |sr| reader::sift_sr_point(sr),
    sift_sr_release: |sr| reader::sift_sr_release(sr),
    sift_sr_unlock: |sr| reader::sift_sr_unlock(sr),
    sift_scans_paid: |index, meta| reads::sift_scans_paid(index.as_ptr(), meta.as_ptr().cast()),
    sift_rs_r3_store_immutable_extents: |index, s| {
        extents!(|n, ext, eb| verify::sift_rs_r3_store_immutable_extents(index.as_ptr(), ptr::from_ref(s).cast(), n, ext, eb))
    },
    sift_rs_r3_store_orphans: sift_pg_runtime::crt::verify::sift_rs_r3_store_orphans,
    sift_rs_r3_store_segment_blocks_since: sift_pg_runtime::crt::verify::sift_rs_r3_store_segment_blocks_since,
    sift_rs_r3_sw_finish: |sw| {
        let (mut n, mut ext) = (0, ptr::null_mut());
        call_host(|eb| writer::sift_rs_r3_sw_finish(sw, &mut n, &mut ext, eb))?;
        Ok(opt_slice_mut(ext.cast(), n.max(0) as usize))
    },
    sift_rs_r3_sw_write: |sw, data| {
        call_host(|eb| writer::sift_rs_r3_sw_write(sw, data.as_ptr(), data.len(), eb))
    },
    sift_dsm_unmap: |name, size| dsmreg_entry::sift_dsm_unmap(name.as_ptr(), size),
    sift_dsm_why: || sift_pg_base::cstr::cstr_lossy(shm_dsmreg::sift_dsm_why()).into_owned(),
    sift_api_shrink_blocked_by: |blocked| {
        let why = sql_api::sift_api_shrink_blocked_by(blocked);
        (!why.is_null()).then(|| core::ffi::CStr::from_ptr(why))
    },
    sift_inspect_set_busy: |space, busy| sql_api::sift_inspect_set_busy(space, busy),
    vis_begin: |v, heap, snapshot, index, dir_version| vis_entry::vis_begin(v, heap, snapshot, index, dir_version),
    vis_visible_blocks: |v, blocks, bits| vis_entry::vis_visible_blocks(v, blocks, bits),
    vis_range_visible: |v, lo, hi| vis_entry::vis_range_visible(v, lo, hi),
    sift_maint_standby_info: || pace_crash::sift_maint_standby_info(ptr::null_mut(), ptr::null_mut()),
    sift_col_leaf_clustering: |za, nbad, width| {
        let mut out = sift_pg_f1::root::SiftLeafClustC::default();
        let (n, zones, into) = (za.len() as i64, za.as_mut_ptr().cast(), ptr::from_mut(&mut out).cast());
        cluster::sift_col_leaf_clustering(zones, n, nbad, width, into);
        out
    },
    sift_cdict_retire: |index, snap| dictcache_api::sift_cdict_retire(Some(index), Some(snap)),
    sift_cseg_bisect: |seg, col| {
        dictcache_api::sift_cseg_bisect(Some(&*ptr::from_ref(seg).cast()), col).cast::<SiftCBisectC>().as_ref()
    },
    sift_cseg_bisect_find: |seg, col| {
        dictcache_api::sift_cseg_bisect_find(Some(&*ptr::from_ref(seg).cast()), col).cast::<SiftCBisectC>().as_ref()
    },
    sift_cseg_bisect_slots: |seg, col, n| {
        let slots =
            dictcache_api::sift_cseg_bisect_slots(Some(&*ptr::from_ref(seg).cast()), col, n).cast::<SiftCBisectSlotsC>();
        slots.as_ref().map(|head| opt_slice(slots.add(1).cast::<Cell<BisectSlotC>>(), head.mask as usize + 1))
    },
    sift_cseg_dict_asked: |seg, col| dictcache_api::sift_cseg_dict_asked(Some(&*ptr::from_ref(seg).cast()), col),
    sift_cseg_dict_heavy: |seg, col, spent| {
        dictcache_api::sift_cseg_dict_heavy(Some(&*ptr::from_ref(seg).cast()), col, spent)
    },
    sift_cseg_dict_nokeep: |seg, col| dictcache_api::sift_cseg_dict_nokeep(Some(&*ptr::from_ref(seg).cast()), col),
    sift_cseg_dict_peek: |seg, col| {
        dictcache_api::sift_cseg_dict_peek(Some(&*ptr::from_ref(seg).cast()), col).cast::<Cell<SiftCDictC>>().as_ref()
    },
    sift_cseg_dict_spent: |seg, col, add| {
        dictcache_api::sift_cseg_dict_spent(Some(&*ptr::from_ref(seg).cast()), col, add)
    },
    sift_cseg_gordh_find: |seg, col| {
        dictcache_api::sift_cseg_gordh_find(Some(&*ptr::from_ref(seg).cast()), col).cast::<Cell<SegGOrdHeadC>>().as_ref()
    },
    sift_cseg_gordh_grew: |seg, col, bytes| {
        dictcache_api::sift_cseg_gordh_grew(Some(&*ptr::from_ref(seg).cast()), col, bytes)
    },
    sift_cseg_gordh_keep: |seg, col, cx, h| {
        dictcache_api::sift_cseg_gordh_keep(Some(&*ptr::from_ref(seg).cast()), col, cx.as_ref(), h.as_ptr().cast())
    },
    sift_cseg_head_find: |index, entry, h, mcxt| {
        dictcache_api::sift_cseg_head_find(
            Some(index),
            Some(&*ptr::from_ref(entry).cast()),
            Some(&*ptr::from_ref(h).cast()),
            mcxt.as_ref(),
        )
        .cast::<SegHeadC>()
        .as_ref()
    },
    sift_cseg_head_keep: |index, entry, cx, hd, mcxt| {
        let hd = ptr::from_ref(hd).cast_mut().cast();
        dictcache_api::sift_cseg_head_keep(
            Some(index),
            Some(&*ptr::from_ref(entry).cast()),
            cx.as_ref(),
            hd,
            mcxt.as_ref(),
        )
    },
    sift_cseg_lens_find: |seg, unit, col, arena| {
        dictcache_api::sift_cseg_lens_find(seg, unit, col, arena.as_ref()).cast::<SiftCLensC>().as_ref()
    },
    sift_cseg_lens_keep: |seg, unit, col, counts, nelems| dictcache_api::sift_cseg_lens_keep(seg, unit, col, counts, nelems),
    sift_cseg_pts_find: |seg| {
        dictcache_api::sift_cseg_pts_find(Some(&*ptr::from_ref(seg).cast())).cast::<CachedPoints>().as_ref()
    },
    sift_cseg_pts_keep: |seg, cx, p| {
        let p = ptr::from_ref(p).cast_mut().cast();
        dictcache_api::sift_cseg_pts_keep(Some(&*ptr::from_ref(seg).cast()), cx.as_ref(), p)
    },
    sift_cseg_sets_find: |seg, col| {
        dictcache_api::sift_cseg_sets_find(Some(&*ptr::from_ref(seg).cast()), col).cast::<OpenSets<'_>>().as_ref()
    },
    sift_cseg_sets_keep: |seg, col, cx, sets| {
        let sets = ptr::from_ref(sets).cast_mut().cast();
        dictcache_api::sift_cseg_sets_keep(Some(&*ptr::from_ref(seg).cast()), col, cx.as_ref(), sets)
    },
    sift_cseg_zones_find: |seg, col| {
        dictcache_api::sift_cseg_zones_find(Some(&*ptr::from_ref(seg).cast()), col).cast::<Zones<'_>>().as_ref()
    },
    sift_cseg_zones_keep: |seg, col, cx, z| {
        let z = ptr::from_ref(z).cast_mut().cast();
        dictcache_api::sift_cseg_zones_keep(Some(&*ptr::from_ref(seg).cast()), col, cx.as_ref(), z)
    },
    sift_col_def_typid: |desc, def| types::sift_col_def_typid(Some(desc), Some(def)),
    sift_col_int_datum: |typid, d| {
        let mut out = 0;
        types::sift_col_int_datum(typid, d, Some(&mut out)).then_some(out)
    },
    sift_col_numeric_scale: |att| {
        let mut scale = 0;
        types::sift_col_numeric_scale(Some(att), Some(&mut scale)).then_some(scale)
    },
    agg_rel_security_ok: |root, rel| sift_pg_agg_plan::ile::safety::agg_rel_security_ok(root, rel),
    agg_unplanned_node_may_raise: |node| sift_pg_agg_plan::ile::safety::agg_unplanned_node_may_raise(node),
    sift_default_btree_opclass: |t| sift_pg_runtime::crt::host::misc::sift_default_btree_opclass(t),
    sift_mem_assert_within: |t| sift_pg_runtime::crt::test::mem_leak::sift_mem_assert_within(t),
    sift_meta_peek_format: |r| sift_pg_runtime::crt::host::io_meta::sift_meta_peek_format(r),
    sift_scope_specs: |ix| sift_pg_agg_plan::plan::pb::exports::sift_scope_specs(ix),
    sift_wt_release: |wt, ext, n| sift_pg_runtime::crt::host::io_stream::sift_wt_release(wt, ext.cast(), n),
    sift_maint_enqueue_here: |req| sift_pg_runtime::maint::runtime::sift_maint_enqueue_here((!req.is_null()).then(|| &*req.cast())),
    sift_merge_pick: |index, pol, snap, force, sel| {
        sift_pg_bm25::merge::sift_merge_pick(index, pol.cast(), snap.cast(), force, sel.cast())
    },
    sift_merge_pick_dead: |index, pol, snap, sel| {
        sift_pg_bm25::merge::sift_merge_pick_dead(index, pol.cast(), snap.cast(), sel.cast())
    },
    sift_reads_flush: |index, wbuf_met, marks_met| {
        sift_pg_runtime::crt::host::runtime::sift_reads_flush(index, wbuf_met, marks_met, None)
    },
    sift_maint_worker_failed_err: |kind, oid, name, cx, err| {
        sift_pg_bm25::planner_maintenance::hook_callbacks::report_worker_sift_error(kind, oid, name, cx, err)
    },
    sift_col_datum_values: |def, d, name, v| {
        sift_pg_runtime::root::col::types::sift_col_datum_values(def.cast(), d, name, v.cast())
    },
    sift_mops_make_room: |ops, index| {
        sift_pg_base::pg::pg_try_call(|| crate::agg::plan::maint::entry::sift_mops_make_room(ops, index.as_ptr().cast()))
    },
    sift_mops_after_seal: |ops, index, allow| {
        sift_pg_base::pg::pg_try_call(|| crate::agg::plan::maint::entry::sift_mops_after_seal(ops, index.as_ptr().cast(), allow))
    },
    sift_mops_promote: |ops, index, wait, limit| {
        sift_pg_base::pg::pg_try_call(|| crate::agg::plan::maint::entry::sift_mops_promote(ops, index.as_ptr().cast(), wait, limit))
    },
    sift_mops_merge_step: |ops, index, wait| {
        sift_pg_base::pg::pg_try_call(|| crate::agg::plan::maint::entry::sift_mops_merge_step(ops, index.as_ptr().cast(), wait))
    },
    sift_mops_rewrite: |ops, index| {
        sift_pg_base::pg::pg_try_call(|| crate::agg::plan::maint::entry::sift_mops_rewrite(ops, index.as_ptr().cast()))
    },
}
pub fn register() {
    register_host(&TABLE);
}
#[cfg(feature = "host-pg")]
const _: () = {
    use crate::agg::plan::{abi::unnest, consts};
    use core::mem::{align_of, offset_of, size_of};
    use sift_pg_f1::engine as f1;
    macro_rules! layout {
        ($a:ty, $b:ty, $($field:ident),+) => {
            assert!(size_of::<$a>() == size_of::<$b>());
            assert!(align_of::<$a>() == align_of::<$b>());
            $(assert!(offset_of!($a, $field) == offset_of!($b, $field));)+
        };
    }
    assert!(f1::ELEM_UNNEST == unnest::SAGG_E_UNNEST);
    assert!(f1::ELEM_PATH == unnest::SAGG_E_PATH);
    assert!(f1::ELEM_INT_ARRAY == unnest::SAGG_E_ELEMS_INT);
    assert!(f1::ELEM_MEMBERS == unnest::SAGG_E_MEMBERS);
    assert!(f1::ELEM_EACH == unnest::SAGG_E_EACH);
    assert!(f1::ELEM_EACH_TEXT == unnest::SAGG_E_EACH_TEXT);
    assert!(f1::UNNEST_JOIN == unnest::SIFT_UN_FN_JOIN);
    assert!(f1::UNNEST_EXISTS == unnest::SIFT_UN_FN_EXISTS);
    assert!(f1::UNNEST_GROUPS == unnest::SIFT_UN_FN_GROUPS);
    assert!(f1::NO_GATHER == consts::SIFT_GATHER_NONE);
    assert!(f1::INNER_VARNO == consts::INNER_VAR);
    assert!(f1::DEFAULT_COLLATION == consts::DEFAULT_COLLATION_OID);
    layout!(
        f1::HybridScan,
        crate::agg::plan::hybrid::state::CSiftHybridScan,
        heap,
        index,
        snap,
        keys,
        nkeys,
        ext_preds,
        n_ext_preds,
        leaves,
        nleaves,
        bridge,
        granules_seen,
        granules_skipped,
        parts_skipped,
        heap_decide,
        quals
    );
    layout!(f1::ScanArm, sift_pg_agg_abi::CSiftAggScanArm, spec, group, stats, gate, star);
    layout!(f1::PathBound, unnest::CSiftAggPathBound, stream, slot, value);
    layout!(f1::UnnestColumn, unnest::CSiftUnColumn, r#type, month, nan_refused);
};
