use core::ptr;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_table::host::PageHost;

unsafe extern "C-unwind" {
    fn sift_store_invalidate(oid: u32);
}

pub(super) static TABLE: PageHost = PageHost {
    derived_drop_bases: |rel, list, concurrent| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_am::options::sift_derived_drop_bases(
            &*rel,
            PgRef::from_raw(list),
            concurrent,
        )
    },
    derived_request_for_base_part: |rel| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_am::options::sift_derived_request_for_base_part(&*rel, 1 | 2, 0);
    },
    derived_wants_restart: |rel| unsafe {
        sift_pg_f2_scope::preagg::derived_maint_api::maint_step::sift_derived_wants_restart(rel)
    },
    derived_request: |rel| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_am::options::sift_derived_request(&*rel);
    },
    am_oid_is_derived: |am| sift_pg_f2_scope::preagg::pdl::derived_bind::choose::sift_am_oid_is_derived(am),
    derived_refresh_now: |heap, idx| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_am::options::sift_derived_refresh_now(&*heap, &*idx);
    },
    derived_alter_options: |heap, idx, rebind, tuning| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_am::options::sift_derived_alter_options(&*heap, &*idx, rebind, tuning);
    },
    derived_localize_base: |rel| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_bind::sync::sift_derived_localize_base(&*rel);
    },
    derived_set_options: |rel, list| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_bind::sync::sift_derived_set_options(&*rel, PgRef::from_raw(list));
    },
    derived_sync_parent_depend: |rel| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_bind::sync::sift_derived_sync_parent_depend(&*rel);
    },
    derived_renamed_base: |rel, oid| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_am::options::sift_derived_renamed_base(&*rel, oid);
    },
    derived_sync_index_partitions: |oid| {
        sift_pg_f2_scope::preagg::pdl::derived_bind::sync::sift_derived_sync_index_partitions(oid);
    },
    derived_partition_ddl: |node| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_bind::sync::sift_derived_partition_ddl(PgRef::from_raw(node));
    },
    list_lookup_check_type: |oid, col| unsafe {
        if let Some(col) = PgRef::from_raw(col.cast_mut()) {
            sift_pg_f2_scope::preagg::pdl::lookup::alter::sift_list_lookup_check_type(oid, col);
        }
    },
    maintenance_option: |name| unsafe {
        sift_pg_f2_scope::preagg::pdl::derived_am::options::sift_maintenance_option(PgRef::from_raw(name.cast_mut()))
    },
    require_acl: |oid, mask| {
        crate::sys::crt::host::sql_inspect::sift_require_acl(oid, mask);
    },
    require_writable: |name| unsafe {
        crate::sys::crt::host::sql_inspect::sift_require_writable(name);
    },
    store_invalidate: |oid| unsafe {
        sift_store_invalidate(oid);
    },
    cat_delete: |rel, tid| unsafe {
        crate::sys::crt::catalog_callbacks::sift_cat_delete(rel.cast(), tid.cast());
    },
    cat_insert: |rel, tup| unsafe {
        crate::sys::crt::catalog_callbacks::sift_cat_insert(rel.cast(), tup.cast());
    },
    maint_lock: |rel, wait| unsafe { crate::sys::maint::core::sift_maint_lock(rel.as_ref(), wait) },
    wal_snapshot_conflict: |rel, hor| unsafe {
        let _ = crate::sys::crt::host::misc::sift_wal_snapshot_conflict(rel, u32::MAX, hor);
    },
    lane_grow: |rel, link_fn, arg, blk, gen_, lane, cur, out_cr| unsafe {
        sift_pg_f1::lane::write::sift_lane_grow(
            &*rel,
            gen_,
            blk,
            lane,
            cur,
            32,
            u32::MAX,
            PgRef::from_raw(link_fn.cast()),
            PgRef::from_raw(arg.cast()),
            &mut *out_cr,
        )
    },
    lane_tail: |rel, blk, gen_, out_lane| unsafe {
        let tail = blk;
        sift_pg_f1::lane::write::sift_lane_lock_tail(rel, gen_, &raw const tail, 1, out_lane)
    },
    lane_read_locked: |rel, blk, mode| unsafe { sift_pg_f1::lane::write::sift_lane_read_locked(&*rel, blk, mode) },
    lane_extents: |rel, entry, n| unsafe { sift_pg_f1::tomb::entry::sift_lane_extents(rel, entry.cast(), n) },
    tomb_edit: |a, t, e| unsafe {
        if let Some(t_ref) = PgRef::from_raw(t) {
            sift_pg_f1::tomb::page_access::sift_tomb_edit(&*a.cast(), t_ref, &mut *e);
        }
    },
    tomb_init: |l, p, d| unsafe {
        sift_pg_f1::tomb::page_access::sift_tomb_init(&mut *l.cast(), PgRef::from_raw(p), PgRef::from_raw(d.cast()));
    },
    tomb_segment: |r, e, f, k| unsafe {
        *e.cast() = sift_pg_f1::tomb::page_access::sift_tomb_new_segment(&*r, k as u32, f);
    },
    tomb_prepare: |r, l, a, t| unsafe {
        *a.cast() = sift_pg_f1::tomb::page_access::sift_tomb_prepare_update(&*r, &mut *l.cast(), &*t);
    },
    tomb_release: |r, a| unsafe {
        sift_pg_f1::tomb::page_access::sift_tomb_release_update(&*r, &*a.cast());
    },
    maint_replace: |r, wt, o, n2, e, x, n, s, ts, d| unsafe {
        crate::sys::maint::core_ops_req::sift_maint_replace(r, wt, o, n2, e.cast(), x, n, s, ts, d as i64);
    },
    request_worker: |r, k| unsafe { crate::sys::maint::core_ops_req::sift_maint_request_worker(r, k as u32) },
    worker_connect: |c, d| unsafe {
        crate::sys::maint::core_ops_req::sift_maint_worker_connect(d, (!c.is_null()).then(|| &mut *c.cast()))
    },
    free_stats: |r, fs| unsafe {
        *fs.cast() = sift_pg_f1::store::directory_exports::sift_store_free_stats(r);
    },
    init_meta: |wt, o, s, n| unsafe {
        crate::sys::crt::host::io_stream::sift_store_init_meta(wt, o, n, s);
    },
    net_refresh: |r, t| unsafe {
        sift_pg_f1::store::eng_tbl::sift_tbl_net_refresh(r.cast(), t.cast());
    },
    parallel_enter: |c| crate::sys::crt::host::worker_par::sift_par_enter(c).cast(),
    parallel_setup: |l, s, a, b, n| unsafe {
        crate::sys::crt::host::worker_par::sift_par_setup(l.cast(), s, n, a, b, ptr::null_mut())
    },
    parallel_launch: |l, s, r, n| unsafe {
        crate::sys::crt::host::worker_par::sift_par_launch(l.cast(), s, r, n, ptr::null_mut())
    },
    launch_workers: |l| unsafe { crate::sys::crt::host::worker_par::sift_par_launch_workers(l.cast()) },
    parallel_wait: |l| unsafe {
        crate::sys::crt::host::worker_par::sift_par_wait(l.cast());
    },
    parallel_end: |l| unsafe {
        crate::sys::crt::host::worker_par::sift_par_end(l.cast());
    },
    worker_begin: |w, t| unsafe {
        crate::sys::crt::host::worker_par::sift_par_worker_begin(w, t.cast());
    },
    worker_end: |w| unsafe {
        crate::sys::crt::host::worker_par::sift_par_worker_end(w);
    },
    err_segment: |c, g| unsafe {
        let ctx = &mut *c.cast::<sift_pg_base::abi::engine::CErrCtx>();
        ctx.segment = g;
        ctx.segmented = true;
    },
    page_edit_begin: |e, b, h| unsafe {
        sift_pg_f1::store::page_edit::sift_page_edit_begin(e, b, h);
    },
    page_edit_extra: |e, o, l| unsafe {
        sift_pg_f1::store::page_edit::sift_page_edit_extra(e, o, l);
    },
    page_edit_end: |r, e, n| unsafe {
        sift_pg_f1::store::page_edit::sift_page_edit_end(r, e, n);
    },
    meta_resolve_major: |r| unsafe { crate::sys::crt::host::io_meta::sift_meta_resolve_major(r.as_ref()) },
    owner_sql: |rel, q| unsafe {
        crate::sys::crt::host::misc::sift_owner_sql(rel, q.cast::<sift_abi::handles::SiftOwnerSql>().as_ref())
    },
    recycle: |r, b, a, n| unsafe {
        sift_pg_f1::store::entry::sift_recycle(r);
        sift_pg_f1::store::entry::sift_maint_orphan_sweep(r.cast());
        if b {
            sift_pg_f1::store::entry::sift_maint_space_budget(r.cast(), n, a);
        }
    },
    segment_dirty: |s, n| unsafe {
        sift_pg_f1::leaf::segment_exports::sift_cseg_dirty(s.cast::<sift_pg_f1::seg::SiftColSegmentC>().as_ref(), n)
    },
    unit_sb: |s, n| unsafe {
        let seg = &*s.cast::<sift_pg_f1::seg::SiftColSegmentC>();
        sift_pg_base::guard::opt_slice(seg.sbdir, seg.nsb as usize)[n as usize].id
    },
    zone_preds: |z, p, i, c, pr, cp, n| unsafe {
        sift_pg_f1::core::src_zone::sift_srczone_preds(z.cast(), p, i, c.cast(), pr.cast(), n, cp.cast())
    },
};
