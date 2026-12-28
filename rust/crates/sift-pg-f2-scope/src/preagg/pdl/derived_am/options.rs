use crate::preagg::pdl::derived_am::*;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_derived_async_build(index: *mut sift_abi::HostRel) -> bool {
    derived_async_build_rs(index.cast())
}
pub(crate) unsafe fn sift_derived_refresh_mode(index: *mut sift_abi::HostRel) -> c_int {
    derived_refresh_mode_rs(index.cast())
}
pub unsafe extern "C" fn sift_derived_parse_options(
    opts: u64,
    validate: bool,
    kind: u32,
    size: c_int,
    tab: *const c_void,
    n: c_int,
) -> *mut c_void {
    pg_call_val(|| {
        let a = sift_pdl_pg_build_reloptions(
            tab.cast_mut(),
            opts,
            u64::from(validate),
            u64::from(kind),
            size as u64,
            n as u64,
        )?;
        let out = a;
        if validate && !out.is_null() {
            let sc = unsafe { (*out.cast::<CPdlDerivedOptions>()).scale };
            if sc < 0.0 && sc != -1.0 {
                ereport_err(
                    PDL_ERR_INVALID_PARAM,
                    "refresh_scale_factor must be -1 or between 0 and 1",
                    None,
                    None,
                )?;
            }
        }
        Ok(out)
    })
}
pub unsafe extern "C" fn sift_derived_register_options() -> u32 {
    pg_call_val(|| {
        let a = sift_pdl_pg_add_reloption_kind()?;
        Ok(a as u32)
    })
}
pub(crate) unsafe fn sift_derived_ops(index: *mut sift_abi::HostRel) -> *const CDerivedOps {
    pg_call_val(|| derived_ops_rs(index.cast()))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_part_id(index: *mut sift_abi::HostRel) -> u32 {
    derived_part_id_rs(index.cast())
}
pub unsafe extern "C" fn sift_maintenance_option(name: *const c_char) -> bool {
    let s = unsafe { cstr_to_str(name) };
    matches!(
        s,
        "maintenance_enabled"
            | "maintenance_cost_delay"
            | "maintenance_wal_rate"
            | "refresh_delay"
            | "refresh_threshold"
            | "refresh_scale_factor"
    )
}
pub unsafe extern "C" fn sift_derived_alter_options(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    rebind: bool,
    tuning: bool,
) {
    pg_call(|| {
        if tuning {
            if derived_allows_async_refresh_rs(index)? {
                derived_request_delayed_rs(index)?;
            }
            return Ok(());
        }
        let old = derived_base_oid_rs(heap, rel_oid(index.cast()))?;
        let mut base = if rebind {
            derived_choose_base_rs(heap, index, ptr::null_mut(), true, false)?
        } else {
            derived_bind_rs(heap, index)?
        };
        if !base.rel.is_null() {
            let _ = derived_validate_spec(heap, index, &base, true, false)?;
            derived_depend_rs(index, old, base.rel.cast())?;
            derived_base_close_rs(&mut base, heap)?;
        }
        if derived_refresh_mode_rs(index.cast()) == PDL_DERIVED_ASYNC {
            derived_request_rs(index)?;
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_derived_drop_bases(
    heap: *mut sift_abi::HostRel,
    drop: *mut c_void,
    concurrent: bool,
) -> *mut c_void {
    pg_call_val(|| {
        let mut changed = ptr::null_mut();
        let il = sift_pdl_pg_relation_get_index_list(heap.cast())?;
        let indexes = il;
        for i in 0..list_len(indexes.cast()) {
            let oid = list_nth_oid(indexes.cast(), i);
            let am_a = sift_pdl_pg_relid_relam(u64::from(oid))?;
            let m1 = sift_pdl_pg_list_member_oid(drop, u64::from(oid));
            if !unsafe { sift_am_oid_is_derived(am_a as u32) } || m1 != 0 {
                continue;
            }
            let old = derived_base_oid_rs(heap, oid)?;
            let m2 = sift_pdl_pg_list_member_oid(drop, u64::from(old));
            if m2 == 0 {
                continue;
            }
            let index =
                sift_pdl_pg_index_open(u64::from(oid), PDL_ACCESS_SHARE_LOCK, u64::from(false))?;
            if derived_base_name_ptr(index).is_null() {
                let mut base = derived_choose_base_rs(heap, index.cast(), drop, false, false)?;
                if !base.rel.is_null()
                    && derived_validate_spec(heap, index.cast(), &base, false, false)?
                {
                    derived_depend_rs(index.cast(), old, base.rel.cast())?;
                    if concurrent {
                        let p2 = sift_pdl_pg_list_make2_oid(
                            u64::from(oid),
                            u64::from(rel_oid(base.rel.cast())),
                        )?;
                        let la = sift_pdl_pg_lappend(changed, p2)?;
                        changed = la;
                    } else {
                        derived_request_rs(index.cast())?;
                    }
                }
                derived_base_close_rs(&mut base, heap)?;
            }
            sift_pdl_pg_index_close(index, PDL_ACCESS_SHARE_LOCK)?;
        }
        Ok(changed)
    })
}
pub unsafe fn sift_derived_restore_bases(
    heap: *mut sift_abi::HostRel,
    base: *mut c_void,
    changed: *mut c_void,
) {
    pg_call(|| {
        for i in 0..list_len(changed.cast()) {
            let binding = list_nth_ptr(changed.cast(), i);
            let oid = list_nth_oid(binding.cast(), 0);
            let repl = list_nth_oid(binding.cast(), 1);
            if derived_base_oid_rs(heap, oid)? == repl {
                let index = sift_pdl_pg_index_open(
                    u64::from(oid),
                    PDL_ACCESS_SHARE_LOCK,
                    u64::from(false),
                )?;
                derived_depend_rs(index.cast(), repl, base)?;
                sift_pdl_pg_index_close(index, PDL_ACCESS_SHARE_LOCK)?;
            }
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_derived_renamed_base(heap: *mut sift_abi::HostRel, base: u32) {
    unsafe {
        pg_call(|| {
            let na = sift_pdl_pg_rel_name(u64::from(base))?;
            let name_ptr = na as *const c_char;
            let name_str = cstr_to_str(name_ptr).to_owned();
            let il = sift_pdl_pg_relation_get_index_list(heap.cast())?;
            let indexes = il;
            for i in 0..list_len(indexes.cast()) {
                let oid = list_nth_oid(indexes.cast(), i);
                let am_a = sift_pdl_pg_relid_relam(u64::from(oid))?;
                if !(sift_am_oid_is_derived(am_a as u32)) || derived_base_oid_rs(heap, oid)? != base
                {
                    continue;
                }
                let index = sift_pdl_pg_index_open(
                    u64::from(oid),
                    PDL_SHARE_UPDATE_EXCL_LOCK,
                    u64::from(false),
                )?;
                let opt = derived_base_name_ptr(index);
                if !opt.is_null() {
                    let names = derived_base_names_rs(opt)?;
                    let qualified = list_len(names.cast()) == 2 || name_str == "auto";
                    let schema_ptr = if qualified {
                        let ns = sift_pdl_pg_get_rel_namespace(u64::from(base))?;
                        let nsn = sift_pdl_pg_namespace_name(ns)?;
                        nsn
                    } else {
                        ptr::null_mut()
                    };
                    let qq = sift_pdl_pg_quote_qualified_identifier(
                        schema_ptr,
                        name_ptr.cast_mut().cast(),
                    )?;
                    sift_pdl_pg_col_set_option(index, c"base".as_ptr().cast_mut().cast(), qq)?;
                }
                sift_pdl_pg_index_close(index, PDL_NO_LOCK)?;
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_derived_refresh_now(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) {
    pg_call(|| {
        let mut base = derived_bind_rs(heap, index)?;
        let sync = !derived_async_build_rs(index.cast());
        let mut eb = sift_abi::SiftErrBuf::default();
        let st = unsafe {
            sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                let _ = sift_derived_refresh(
                    heap,
                    index,
                    (&raw const base).cast(),
                    sync,
                    ptr::null(),
                    ptr::null_mut(),
                );
            })
        };
        let _ = derived_base_close_rs(&mut base, heap);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        Ok(())
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_ambulkdelete(
    info: *mut c_void,
    stats: *mut c_void,
) -> *mut c_void {
    pg_call_val(|| {
        let mut vi = [0u64; 3];
        sift_pdl_vacuum_info(info, vi.as_mut_ptr().cast());
        let [index_u, heap_u, flags] = vi;
        let index = index_u as *mut c_void;
        let heap = heap_u as *mut c_void;
        let report_progress = (flags & 1) != 0;
        if report_progress {
            let ops = derived_ops_rs(index)?;
            let cs = sift_pdl_pg_concurrent_validation_start(heap, index)?;
            let custom = cs != 0;
            if !(unsafe { (*ops).prepare_concurrent_scan }).is_null() {
                sift_pdl_pg_prepare_concurrent_scan(ops.cast_mut().cast(), heap, index)?;
                let def = sift_pdl_pg_tbl_defer_derived_build(u64::from(rel_oid(index)))?;
                if !derived_async_build_rs(index) && def == 0 {
                    let mut base = derived_bind_rs(heap.cast(), index.cast())?;
                    let bi = sift_pdl_pg_build_index_info(index)?;
                    let ii = bi;
                    let pw = sift_pdl_pg_plan_create_index_workers(
                        u64::from(rel_oid(heap)),
                        u64::from(rel_oid(index)),
                    )?;
                    sift_pdl_set_workers(ii, pw as usize);
                    let r = populate_index(heap.cast(), index.cast(), &base, true, ii);
                    let _ = derived_base_close_rs(&mut base, heap.cast());
                    r?;
                }
            }
            if custom {
                sift_pdl_pg_concurrent_validation_arm(heap)?;
            }
        }
        Ok(stats)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_amvacuumcleanup(
    info: *mut c_void,
    mut stats: *mut c_void,
) -> *mut c_void {
    unsafe {
        pg_call_val(|| {
            let mut vi = [0u64; 3];
            sift_pdl_vacuum_info(info, vi.as_mut_ptr().cast());
            let [index_u, heap_u, flags] = vi;
            let index = index_u as *mut c_void;
            let heap = heap_u as *mut c_void;
            let analyze_only = (flags & 2) != 0;
            if analyze_only {
                return Ok(stats);
            }
            let sk = sift_pdl_pg_quarantine_skips(index, PDL_SKIP_VACUUM)?;
            let skipped = sk != 0;
            if !skipped && derived_refresh_mode_rs(index) != PDL_DERIVED_MANUAL {
                let mut ctx = VacCheckCtx {
                    kind: 0,
                    needed: false,
                    heap: heap.cast(),
                    index: index.cast(),
                };
                let err = run_subxact_warn(
                    (&raw mut ctx).cast(),
                    index,
                    "could not be checked during vacuum cleanup",
                )?;
                let async_avail = derived_refresh_mode_rs(index) == PDL_DERIVED_ASYNC && {
                    crate::host::sift_maint_here_available()
                };
                if err {
                    if !crate::host::sift_index_quarantined(index.cast()) && async_avail {
                        derived_request_delayed_rs(index.cast())?;
                    }
                } else if ctx.needed {
                    if async_avail {
                        derived_request_delayed_rs(index.cast())?;
                    } else {
                        let vd = sift_pdl_pg_vacuum_defer(info)?;
                        if vd == 0 {
                            let mut sctx = VacStepCtx {
                                kind: 1,
                                indexoid: rel_oid(index),
                            };
                            let _ = run_subxact_warn(
                                (&raw mut sctx).cast(),
                                index,
                                "could not be refreshed during vacuum cleanup",
                            )?;
                        }
                    }
                }
            }
            if stats.is_null() {
                stats = palloc_pg(128, true)?;
            }
            let mut mctx = MetaRowsCtx {
                kind: 2,
                index: index.cast(),
                total_rows: 0,
            };
            if !skipped && !crate::host::sift_index_quarantined(index.cast()) {
                let _ = run_subxact_warn(
                    (&raw mut mctx).cast(),
                    index,
                    "metadata could not be read during vacuum cleanup",
                )?;
            }
            let v = [u64::from(rel_nblocks(index)), mctx.total_rows];
            sift_pdl_vacuum_result(stats, v.as_ptr().cast());
            Ok(stats)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_ambuild(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    info: *mut c_void,
) -> *mut c_void {
    unsafe {
        pg_call_val(|| {
            let ops = derived_ops_rs(index.cast())?;
            let idx_oid = rel_oid(index.cast());
            let heap_oid = rel_oid(heap.cast());
            let old = derived_base_oid_rs(heap, idx_oid)?;
            let mut base = if old != 0 && old != heap_oid {
                derived_bind_rs(heap, index)?
            } else {
                CDerivedBase {
                    rel: ptr::null_mut(),
                    store: ptr::null_mut(),
                    leaf: ptr::null_mut(),
                    required: ptr::null_mut(),
                }
            };
            let result = palloc_pg(64, true)?;
            let sync = !derived_async_build_rs(index.cast());
            let conc = sift_pdl_concurrent(info) != 0;
            if conc {
                sift_pdl_pg_concurrent_validation_remember(heap.cast(), index.cast())?;
            }
            #[cfg(feature = "testing")]
            crate::host::sift_f2_build_stats_reset();
            sift_pdl_pg_f2_progress_parts(index.cast(), 0, 0)?;
            sift_pdl_pg_f2_progress_heap(heap.cast())?;
            if base.rel.is_null() {
                base = derived_choose_base_rs(heap, index, ptr::null_mut(), true, true)?;
            }
            let _ = derived_validate_spec(heap, index, &base, true, !sync)?;
            if !((*ops).prepare_build).is_null() {
                sift_pdl_pg_prepare_build(ops.cast_mut().cast(), heap.cast(), index.cast(), info)?;
            }
            derived_depend_rs(index, old, base.rel.cast())?;
            sift_pdl_pg_col_meta_init(index.cast(), (*ops).kind as u64, PDL_F21_DERIVED_INDEX, 0)?;
            let def = sift_pdl_pg_tbl_defer_derived_build(u64::from(idx_oid))?;
            if def == 0 && (!sync || !conc || ((*ops).prepare_concurrent_scan).is_null()) {
                populate_index(heap, index, &base, sync, info)?;
            }
            if !sync && sift_pdl_async_maintenance() != 0 && {
                crate::host::sift_maint_workers_disabled()
            } {
                ereport_pg(
                    PDL_ELEVEL_WARNING,
                    PDL_ERR_OBJ_NOT_IN_STATE,
                    &format!(
                        "asynchronous population of derived index \"{}\" has no maintenance workers",
                        rel_name(index.cast())
                    ),
                    None,
                    Some("Set sift.max_maint_workers above zero or run sift.maintain()."),
                )?;
            }
            let mut total_rows = 0u64;
            if sync {
                let mut meta = <CColMetaPageData as FromZeros>::new_zeroed();
                sift_pdl_pg_col_meta_read(index.cast(), (&raw mut meta).cast())?;
                total_rows = meta.total_rows;
            } else if !conc {
                derived_request_rs(index)?;
            }
            sift_pdl_build_result(result, total_rows as usize);
            let db = sift_pdl_my_database();
            crate::host::sift_maint_clear_job_err(
                crate::host::sift_maint_table(),
                db,
                idx_oid,
                10, // DERIVED_REFRESH_KIND
            );
            sift_pdl_pg_tbl_track_reindex_build(u64::from(idx_oid), u64::from(conc))?;
            derived_base_close_rs(&mut base, heap)?;
            Ok(result)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_ambuildempty(index: *mut sift_abi::HostRel) {
    pg_call(|| {
        sift_pdl_pg_col_meta_init(
            index.cast(),
            derived_kind_rs(rel_am(index.cast())) as u64,
            PDL_F21_DERIVED_INDEX,
            1,
        )
    });
}
pub unsafe extern "C" fn sift_derived_request(index: *mut sift_abi::HostRel) {
    pg_call(|| derived_request_rs(index));
}
pub unsafe fn sift_derived_options_async_refresh(opts: *const c_void) -> bool {
    opts.is_null() || unsafe { (*opts.cast::<CPdlDerivedOptions>()).refresh == PDL_DERIVED_ASYNC }
}
pub fn sift_derived_allows_async_refresh(index: *mut sift_abi::HostRel) -> bool {
    pg_call_val(|| derived_allows_async_refresh_rs(index))
}
pub unsafe extern "C" fn sift_derived_request_delayed(index: *mut sift_abi::HostRel) {
    pg_call(|| derived_request_delayed_rs(index));
}
pub unsafe extern "C" fn sift_derived_queue_change(
    base: *mut c_void,
    change: c_int,
    sub: u32,
    rows: u64,
    journal: bool,
) {
    pg_call(|| {
        f2c_phase_visit(153);
        if sift_pdl_persistence(base) == PDL_RELPERSISTENCE_TEMP
            || sift_pdl_parallel_worker() != 0
            || !crate::host::sift_maint_here_available()
        {
            return Ok(());
        }
        if sift_derived_demand_open() {
            sift_pdl_pg_register_demand_cleanup()?;
        }
        if sift_derived_demand_note(rel_oid(base), change, sub, rows, journal) {
            #[cfg(feature = "testing")]
            unsafe {
                let p = sift_pdl_request_keys();
                *p += 1;
            }
        }
        if rows != 0 {
            sift_pdl_pg_xact_touch()?;
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_derived_request_for_base_part(
    base: *mut c_void,
    change: c_int,
    dirty: u64,
) {
    let sub = sift_pdl_subxid();
    f2c_phase_visit(154);
    unsafe { sift_derived_queue_change(base, change, sub, dirty, false) };
}
pub unsafe extern "C" fn sift_derived_request_for_base(base: *mut c_void) {
    unsafe { sift_derived_request_for_base_part(base, PDL_BASE_COMPRESSED, 0) };
}
pub unsafe fn sift_derived_base_has_derived(base: *mut c_void) -> bool {
    pg_call_val(|| visit_derived_deps(base, None))
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_preagg_pdl_pg_derived_am_part1: sift_pg_base::FnTable<12> =
    sift_pg_base::FnTable([
        sift_derived_alter_options as *const ::core::ffi::c_void,
        sift_derived_drop_bases as *const ::core::ffi::c_void,
        sift_derived_parse_options as *const ::core::ffi::c_void,
        sift_derived_queue_change as *const ::core::ffi::c_void,
        sift_derived_refresh_now as *const ::core::ffi::c_void,
        sift_derived_register_options as *const ::core::ffi::c_void,
        sift_derived_renamed_base as *const ::core::ffi::c_void,
        sift_derived_request as *const ::core::ffi::c_void,
        sift_derived_request_delayed as *const ::core::ffi::c_void,
        sift_derived_request_for_base as *const ::core::ffi::c_void,
        sift_derived_request_for_base_part as *const ::core::ffi::c_void,
        sift_maintenance_option as *const ::core::ffi::c_void,
    ]);
