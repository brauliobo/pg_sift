use sift_pg_table::host::SysBHost;
pub(super) static TABLE: SysBHost = SysBHost {
    sift_rs_shm_tid_lease_floor: crate::sys::shm::tid::sift_rs_shm_tid_lease_floor,
    sift_shm_dhash_attach: crate::sys::shm::dhash::sift_shm_dhash_attach,
    sift_shm_dhash_ctrl_init: crate::sys::shm::dhash::sift_shm_dhash_ctrl_init,
    sift_shm_dhash_delete: crate::sys::shm::dhash::sift_shm_dhash_delete,
    sift_shm_dhash_delete_if: crate::sys::shm::dhash::sift_shm_dhash_delete_if,
    sift_shm_dhash_insert_capped: crate::sys::shm::dhash::sift_shm_dhash_insert_capped,
    sift_shm_dhash_lookup_copy: crate::sys::shm::dhash::sift_shm_dhash_lookup_copy,
    sift_shm_dhash_mutate: crate::sys::shm::dhash::sift_shm_dhash_mutate,
    sift_shm_dhash_visit: crate::sys::shm::dhash::sift_shm_dhash_visit,
    sift_shm_host_lwlock_try: |a0| unsafe { crate::sys::crt::host::shm::sift_shm_host_lwlock_try(a0.cast()) },
    sift_shm_host_mcxt_delete: crate::sys::crt::host::shm::sift_shm_host_mcxt_delete,
    manifest_invalidate: crate::sys::shm::manifest_epoch::manifest_invalidate,
    sift_shm_manifest_register_drop: crate::sys::shm::manifest_epoch::sift_shm_manifest_register_drop,
    sift_shm_manifest_register_invalidator: crate::sys::shm::manifest_epoch::sift_shm_manifest_register_invalidator,
    sift_shm_register_before_exit: crate::sys::crt::host::shm_budget::sift_shm_register_before_exit,
    sift_shm_tid_lease_acquire: crate::sys::shm::tid::sift_shm_tid_lease_acquire,
    sift_shm_tid_lease_release: crate::sys::shm::tid::sift_shm_tid_lease_release,
    sift_shm_tid_vm_changes: crate::sys::shm::tid::sift_shm_tid_vm_changes,
    sift_standby_safe_horizon: crate::sys::maint::pace_crash::sift_standby_safe_horizon,
    sift_struct_epoch_hold: crate::sys::crt::host::shm::sift_struct_epoch_hold,
    sift_subxact_callback: crate::sys::crt::dispatch::sift_subxact_callback,
    sift_tbl_pop_new_format: crate::sys::crt::meta_peek::sift_tbl_pop_new_format,
    sift_tbl_push_new_format: crate::sys::crt::meta_peek::sift_tbl_push_new_format,
    sift_tbl_vm_active: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_active,
    sift_tbl_vm_fractions: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_fractions,
    sift_tbl_vm_lease_evict_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_evict_cb,
    sift_tbl_vm_lease_exit_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_exit_cb,
    sift_tbl_vm_lease_inval_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_inval_cb,
    sift_tbl_vm_lease_open: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_open,
    sift_tbl_vm_lease_release: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_release,
    sift_tbl_vm_lease_set: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_set,
    sift_tbl_vm_lease_wake: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_wake,
    sift_tbl_vm_lease_xact_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_xact_cb,
    #[cfg(feature = "testing")]
    sift_tid_dyn_test_disable: crate::sys::shm::tid::sift_tid_dyn_test_disable,
    sift_vacuum_rewrite_budget: crate::sys::maint::vacuum::sift_vacuum_rewrite_budget,
    sift_vacuum_rewrite_cap: crate::sys::maint::vacuum::sift_vacuum_rewrite_cap,
    sift_vacuum_say_deferred: crate::sys::maint::vacuum::sift_vacuum_say_deferred,
    sift_worker_nap: crate::sys::crt::worker::sift_worker_nap,
    sift_worker_paced: crate::sys::crt::worker::sift_worker_paced,
    sift_scans_note: |rel, meta| unsafe {
        crate::sys::crt::reads::sift_scans_note(
            rel.as_ref(),
            meta.cast::<sift_abi::handles::SiftMetaPageData>().as_ref(),
        );
    },
    sift_reads_flush_scans: |rel, scans| unsafe {
        crate::sys::crt::host::runtime::sift_reads_flush(
            rel.as_ref(),
            None,
            None,
            scans.cast::<core::mem::MaybeUninit<crate::sys::crt::reads::CMetaReads>>().as_mut(),
        );
    },
    sift_tomb_entries: |rel, dir| unsafe {
        if let Some(r) = rel.as_ref() {
            sift_pg_f1::tomb::page_access::sift_tomb_entries(
                r,
                dir.cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>().as_ref(),
            )
        } else {
            0
        }
    },
    sift_dir_copy: |snap| unsafe { sift_pg_f1::store::directory_exports::sift_dir_copy(snap.cast()).cast() },
    sift_dir_update: |rel, chg| unsafe { sift_pg_f1::store::abi::sift_dir_update(rel, chg.cast()) },
    sift_maint_unlock: |rel| unsafe { crate::sys::maint::core::sift_maint_unlock(rel.as_ref()) },
    sift_check_inspect: crate::sys::crt::host::sql_inspect::sift_check_inspect,
    sift_cbatch_add_ver: |b, row, xmin, cmin, err| unsafe {
        sift_pg_f1::core::batch_copy::sift_rs_cbatch_add_ver(b.cast(), row.cast(), xmin, cmin, err)
    },
    sift_cbatch_create: |mcxt, schema| unsafe {
        sift_pg_f1::core::batch::sift_cbatch_create(mcxt, schema.cast()).cast()
    },
    sift_page_init: crate::sys::crt::host::sql_inspect::sift_page_init,
    sift_col_meta_init: sift_pg_f2_storage::storage::root::rel::meta_api::sift_col_meta_init,
    sift_col_meta_init_fork: sift_pg_f2_storage::storage::root::rel::meta_api::sift_col_meta_init_fork,
    sift_col_meta_init_smgr: |srel, fork, use_wal, am, compat, hash, flags| unsafe {
        sift_pg_f2_storage::storage::root::rel::meta_api::sift_col_meta_init_smgr(
            srel.cast::<sift_pg_base::sys::pg::SMgrRelationData>().as_mut(),
            fork,
            use_wal,
            am,
            compat,
            hash,
            flags,
        );
    },
    sift_col_meta_shm_vm: |rel, m| unsafe {
        let peek = sift_pg_f2_storage::storage::root::rel::meta_api::sift_col_meta_shm(rel, m.cast());
        (peek.vm_total_vblocks, peek.vm_all_visible_vblocks, peek.vm_all_frozen_vblocks)
    },
    sift_fsm_mark_clean_init: |rel| unsafe {
        if let Some(r) = rel.as_ref() {
            sift_pg_f2_storage::manifest::fsm::rt_sweep::sift_fsm_mark_clean_init(r);
        }
    },
    sift_f2_gbuf_load: |rel, store, pin, g| unsafe {
        sift_pg_f2_storage::storage::root::stor::gbuf::sift_f2_gbuf_load(&*rel, store, &*pin.cast(), g).cast()
    },
    sift_f2_gbuf_open_sliced: |rel, store, pin, g, parent| unsafe {
        sift_pg_f2_storage::storage::root::stor::gbuf::sift_f2_gbuf_open_sliced(&*rel, store, &*pin.cast(), g, parent)
            .cast()
    },
    sift_f2_gbuf_load_lazy: |rel, store, pin, g, parent| unsafe {
        sift_pg_f2_storage::storage::root::stor::gbuf::sift_f2_gbuf_load_lazy(rel, store, pin.cast(), g, parent).cast()
    },
    sift_f2_gbuf_hold_ref: |gb| unsafe {
        sift_pg_f2_storage::storage::root::stor::gbuf::sift_f2_gbuf_hold_ref(&*gb.cast()).cast()
    },
    sift_f2_pin_hold: |pin| unsafe {
        sift_pg_f2_storage::storage::root::stor::gbuf::sift_f2_pin_hold(&*pin.cast()).cast()
    },
    sift_f2_cell_of_datum: |store, att, d, row_cx, spill, c| unsafe {
        sift_pg_f2_storage::storage::store::sift_f2_cell_of_datum(
            store.as_ref(),
            att.cast::<sift_abi::handles::FormDataPgAttribute>().as_ref(),
            d,
            row_cx.as_ref(),
            spill,
            c.as_mut(),
        );
    },
    sift_f2_kind_of_attribute: |att| unsafe {
        sift_pg_f2_storage::storage::store::sift_f2_kind_of_attribute(
            att.cast::<sift_abi::handles::FormDataPgAttribute>().as_ref(),
        )
    },
    sift_pd_lock_page: |rel, blk, part_id, mode| unsafe {
        sift_pg_f2_storage::wal_pg::xlog::sift_pd_lock_page(&*rel, blk, part_id, mode)
    },
    sift_vm_apply_set: sift_pg_f2_storage::manifest::vm_xlog_rt::sift_vm_apply_set,
    sift_vm_apply_clear: |rel, vmbuf, vblock| unsafe {
        sift_pg_f2_storage::manifest::vm_xlog_rt::sift_vm_apply_clear(&*rel, vmbuf, vblock)
    },
    sift_vm_apply_clear_words: sift_pg_f2_storage::manifest::vm_xlog_rt::sift_vm_apply_clear_words,
    sift_vm_rmgr_active: || sift_pg_f2_storage::manifest::core_f2::sift_vm_rmgr_active(),
    sift_derived_kind: sift_pg_f2_scope::preagg::pdl::derived_bind::choose::sift_derived_kind,
    sift_f2s_scope_attrs_for: |rel, store, idx, attrs| unsafe {
        let mut sop = [0u64; 16];
        let mut cfg = [0u64; 512];
        sift_pg_base::pg::externs::sift_scope_am_options(idx, sop.as_mut_ptr().cast());
        if sift_pg_f2_scope::scope::store::cfg::api::sift_f2s_cfg_options(
            rel.as_ref(),
            store.as_ref(),
            0,
            sop.as_ptr().cast::<sift_abi::handles::SiftScopeOptions>().as_ref(),
            cfg.as_mut_ptr().cast::<sift_abi::handles::SiftF2ScopeCfg>().as_mut(),
            true,
        ) {
            let add = sift_pg_f2_scope::scope::store::cfg::api::sift_f2s_index_attrs(
                rel.as_ref(),
                store.as_ref(),
                cfg.as_ptr().cast::<sift_abi::handles::SiftF2ScopeCfg>().as_ref(),
            );
            sift_pg_base::sys::pg::bms_join(attrs.cast(), add.cast()).cast()
        } else {
            attrs
        }
    },
    sift_f2_attr_num64: sift_pg_f2_agg::source::store_schema::sift_f2_attr_num64,
    sift_drop_object: |obj| unsafe {
        crate::sys::crt::catalog_callbacks::sift_drop_object(
            obj.cast::<sift_pg_base::sys::pg::ObjectAddress>().as_ref(),
        );
    },
    sift_meta_peek_format_u64: |rel| unsafe {
        let p = crate::sys::crt::host::io_meta::sift_meta_peek_format(rel);
        ((p.status as u32 as u64) << 32) | u64::from(p.major)
    },
    sift_meta_resolve_major: |rel| unsafe { crate::sys::crt::host::io_meta::sift_meta_resolve_major(rel.as_ref()) },
    sift_open_target: crate::sys::crt::host::sql_inspect::sift_open_target,
    sift_require_writable: crate::sys::crt::host::sql_inspect::sift_require_writable,
    sift_tranche_shared: crate::sys::crt::vis_dsm::sift_tranche_shared,
    sift_col_shred_keep_payloads: |a| unsafe {
        crate::sys::root::col::jsonb::sift_col_shred_keep_payloads(
            a.cast::<sift_pg_col::host::types::SiftColShredAdapter>().as_mut(),
        );
    },
    sift_lease_take_vblock: |loc, want, min, grow, arg, got| unsafe {
        struct Ctx {
            grow: unsafe extern "C" fn(*mut u8, u64, *mut u64) -> u64,
            arg: *mut u8,
        }
        unsafe extern "C-unwind" fn tramp(p: *mut core::ffi::c_void, want: u64, got: *mut u64) -> u64 {
            unsafe {
                let c = &*p.cast::<Ctx>();
                (c.grow)(c.arg, want, got)
            }
        }
        let mut ctx = Ctx { grow, arg };
        crate::sys::shm::lease::sift_lease_take(1, loc.cast(), want, min, tramp, (&raw mut ctx).cast(), got)
    },
    #[cfg(feature = "testing")]
    sift_shm_manifest_test_postwal_fault: crate::sys::crt::host::shm::sift_shm_manifest_test_postwal_fault,
    #[cfg(feature = "testing")]
    sift_crash_point: crate::sys::crt::test::root::sift_crash_point,
    sift_xact_callback: crate::sys::crt::dispatch::sift_xact_callback,
    sift_xact_touch: crate::sys::crt::dispatch::sift_xact_touch,
    sift_xact_track_file: crate::sys::crt::ops_inspect::sift_xact_track_file,
    sift_xid_cache_init: crate::sys::crt::xid_cache::sift_xid_cache_init,
    sift_xid_cache_status: crate::sys::crt::xid_cache::sift_xid_cache_status,
    sift_xid_horizon_init: crate::sys::crt::xid_cache::sift_xid_horizon_init,
    sift_xid_horizon_status: crate::sys::crt::xid_cache::sift_xid_horizon_status,
};
