//! Split submodule of `pdl_pg::derived_am`.

use super::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_policy(
    index: *mut c_void,
    live: u64,
    dirty: u64,
) -> CPdlRefreshPolicy {
    derived_policy_rs(index, live, dirty)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_base_name(index: *mut c_void) -> *const c_char {
    derived_base_name_ptr(index)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_async_build(index: *mut c_void) -> bool {
    derived_async_build_rs(index)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_refresh_mode(index: *mut c_void) -> c_int {
    derived_refresh_mode_rs(index)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_parse_options(
    opts: u64,
    validate: bool,
    kind: u32,
    size: c_int,
    tab: *const c_void,
    n: c_int,
) -> *mut c_void {
    pg_call_val(|| {
        let a = call_a(
            1,
            &[ptr::null_mut(), tab.cast_mut()],
            &[
                opts,
                u64::from(validate),
                u64::from(kind),
                size as u64,
                n as u64,
            ],
            &[0],
        )?;
        let out = a.p[0];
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_register_options() -> u32 {
    pg_call_val(|| {
        let a = call_a(1, &[], &[], &[1])?;
        Ok(a.u[0] as u32)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_ops(index: *mut c_void) -> *const CDerivedOps {
    pg_call_val(|| derived_ops_rs(index))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_part_id(index: *mut c_void) -> u32 {
    derived_part_id_rs(index)
}

#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_alter_options(
    heap: *mut c_void,
    index: *mut c_void,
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
        let old = derived_base_oid_rs(heap, rel_oid(index))?;
        let mut base = if rebind {
            derived_choose_base_rs(heap, index, ptr::null_mut(), true, false)?
        } else {
            derived_bind_rs(heap, index)?
        };
        if !base.rel.is_null() {
            let _ = derived_validate_spec(heap, index, &base, true, false)?;
            derived_depend_rs(index, old, base.rel)?;
            derived_base_close_rs(&mut base, heap)?;
        }
        if derived_refresh_mode_rs(index) == PDL_DERIVED_ASYNC {
            derived_request_rs(index)?;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_drop_bases(
    heap: *mut c_void,
    drop: *mut c_void,
    concurrent: bool,
) -> *mut c_void {
    pg_call_val(|| {
        let mut changed = ptr::null_mut();
        let il = call_a(4, &[heap], &[], &[0])?;
        let indexes = il.u[0] as *mut c_void;
        for i in 0..list_len(indexes) {
            let oid = list_nth_oid(indexes, i);
            let am_a = call_a(4, &[], &[u64::from(oid)], &[2])?;
            let m1 = call_c(7, &[drop], &[u64::from(oid)], &[6, 6])?;
            if !unsafe { sift_am_oid_is_derived(am_a.u[0] as u32) } || m1.u[0] != 0 {
                continue;
            }
            let old = derived_base_oid_rs(heap, oid)?;
            let m2 = call_c(7, &[drop], &[u64::from(old)], &[6, 6])?;
            if m2.u[0] == 0 {
                continue;
            }
            let index = rel_open_op(2, oid, PDL_ACCESS_SHARE_LOCK, false)?;
            if derived_base_name_ptr(index).is_null() {
                let mut base = derived_choose_base_rs(heap, index, drop, false, false)?;
                if !base.rel.is_null() && derived_validate_spec(heap, index, &base, false, false)? {
                    derived_depend_rs(index, old, base.rel)?;
                    if concurrent {
                        let p2 = call_c(
                            7,
                            &[],
                            &[u64::from(oid), u64::from(rel_oid(base.rel))],
                            &[6, 1],
                        )?;
                        let la = call_c(7, &[changed, p2.u[0] as *mut c_void], &[], &[6, 2])?;
                        changed = la.u[0] as *mut c_void;
                    } else {
                        derived_request_rs(index)?;
                    }
                }
                derived_base_close_rs(&mut base, heap)?;
            }
            rel_close_op(3, index, PDL_ACCESS_SHARE_LOCK)?;
        }
        Ok(changed)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_restore_bases(
    heap: *mut c_void,
    base: *mut c_void,
    changed: *mut c_void,
) {
    pg_call(|| {
        for i in 0..list_len(changed) {
            let binding = list_nth_ptr(changed, i);
            let oid = list_nth_oid(binding, 0);
            let repl = list_nth_oid(binding, 1);
            if derived_base_oid_rs(heap, oid)? == repl {
                let index = rel_open_op(2, oid, PDL_ACCESS_SHARE_LOCK, false)?;
                derived_depend_rs(index, repl, base)?;
                rel_close_op(3, index, PDL_ACCESS_SHARE_LOCK)?;
            }
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_renamed_base(heap: *mut c_void, base: u32) {
    pg_call(|| {
        let na = call_a(4, &[], &[u64::from(base)], &[3])?;
        let name_ptr = na.u[0] as *const c_char;
        let name_str = unsafe { cstr_to_str(name_ptr) }.to_owned();
        let il = call_a(4, &[heap], &[], &[0])?;
        let indexes = il.u[0] as *mut c_void;
        for i in 0..list_len(indexes) {
            let oid = list_nth_oid(indexes, i);
            let am_a = call_a(4, &[], &[u64::from(oid)], &[2])?;
            if !unsafe { sift_am_oid_is_derived(am_a.u[0] as u32) }
                || derived_base_oid_rs(heap, oid)? != base
            {
                continue;
            }
            let index = rel_open_op(2, oid, PDL_SHARE_UPDATE_EXCL_LOCK, false)?;
            let opt = derived_base_name_ptr(index);
            if !opt.is_null() {
                let names = derived_base_names_rs(opt)?;
                let qualified = list_len(names) == 2 || name_str == "auto";
                let schema_ptr = if qualified {
                    let ns = call_a(4, &[], &[u64::from(base)], &[4])?;
                    let nsn = call_a(4, &[], &[ns.u[0]], &[5])?;
                    nsn.u[0] as *mut c_void
                } else {
                    ptr::null_mut()
                };
                let qq = call_a(4, &[schema_ptr, name_ptr.cast_mut().cast()], &[], &[15])?;
                let so = call_a(
                    4,
                    &[
                        index,
                        c"base".as_ptr().cast_mut().cast(),
                        qq.u[0] as *mut c_void,
                    ],
                    &[],
                    &[18],
                )?;
            }
            rel_close_op(3, index, PDL_NO_LOCK)?;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_refresh_now(heap: *mut c_void, index: *mut c_void) {
    pg_call(|| {
        let mut base = derived_bind_rs(heap, index)?;
        let sync = !derived_async_build_rs(index);
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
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
        if st != SiftStatus::Ok {
            return Err(crate::guard::err_from_buf(st, &eb));
        }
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
        qa(2, info, vi.as_mut_ptr().cast(), 8);
        let index = vi[0] as *mut c_void;
        let heap = vi[1] as *mut c_void;
        let report_progress = (vi[2] & 1) != 0;
        if report_progress {
            let ops = derived_ops_rs(index)?;
            let cs = call_a(6, &[heap, index], &[], &[8, 1])?;
            let custom = cs.u[0] != 0;
            if !(unsafe { (*ops).prepare_concurrent_scan }).is_null() {
                let pc = call_a(6, &[ops.cast_mut().cast(), heap, index], &[], &[0, 5])?;
                let def = call_a(6, &[], &[u64::from(rel_oid(index))], &[9, 0])?;
                if !derived_async_build_rs(index) && def.i[2] == 0 {
                    let mut base = derived_bind_rs(heap, index)?;
                    let bi = call_a(5, &[index], &[], &[5])?;
                    let ii = bi.u[0] as *mut c_void;
                    let pw = call_a(
                        6,
                        &[],
                        &[u64::from(rel_oid(heap)), u64::from(rel_oid(index))],
                        &[9, 2],
                    )?;
                    qa(2, ii, pw.i[2] as usize as *const c_void, 7);
                    let r = populate_index(heap, index, &base, true, ii);
                    let _ = derived_base_close_rs(&mut base, heap);
                    r?;
                }
            }
            if custom {
                let ca = call_a(6, &[heap], &[], &[8, 2])?;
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
    pg_call_val(|| {
        let mut vi = [0u64; 3];
        qa(2, info, vi.as_mut_ptr().cast(), 8);
        let index = vi[0] as *mut c_void;
        let heap = vi[1] as *mut c_void;
        let analyze_only = (vi[2] & 2) != 0;
        if analyze_only {
            return Ok(stats);
        }
        let sk = call_a(6, &[index], &[PDL_SKIP_VACUUM], &[10, 0])?;
        let skipped = sk.u[0] != 0;
        if !skipped && derived_refresh_mode_rs(index) != PDL_DERIVED_MANUAL {
            let mut ctx = VacCheckCtx {
                kind: 0,
                needed: false,
                heap,
                index,
            };
            let err = run_subxact_warn(
                (&raw mut ctx).cast(),
                index,
                "could not be checked during vacuum cleanup",
            )?;
            let async_avail = derived_refresh_mode_rs(index) == PDL_DERIVED_ASYNC
                && unsafe { crate::maint_pg_ffi::runtime::sift_maint_here_available() };
            if err {
                if !unsafe {
                    crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(index)
                } && async_avail
                {
                    derived_request_delayed_rs(index)?;
                }
            } else if ctx.needed {
                if async_avail {
                    derived_request_delayed_rs(index)?;
                } else {
                    let vd = call_a(6, &[info], &[], &[10, 1])?;
                    if vd.u[0] == 0 {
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
            // sizeof(IndexBulkDeleteResult) <= 64 bytes; allocate generous 128 zeroed bytes
            stats = palloc_pg(128, true)?;
        }
        let mut mctx = MetaRowsCtx {
            kind: 2,
            index,
            total_rows: 0,
        };
        if !skipped
            && !unsafe { crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(index) }
        {
            let _ = run_subxact_warn(
                (&raw mut mctx).cast(),
                index,
                "metadata could not be read during vacuum cleanup",
            )?;
        }
        let v = [u64::from(rel_nblocks(index)), mctx.total_rows];
        qa(2, stats, v.as_ptr().cast(), 9);
        Ok(stats)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_ambuild(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
) -> *mut c_void {
    pg_call_val(|| {
        let ops = derived_ops_rs(index)?;
        let idx_oid = rel_oid(index);
        let heap_oid = rel_oid(heap);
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
        let sync = !derived_async_build_rs(index);
        let conc = qa(2, info, ptr::null(), 5) != 0;
        if conc {
            let a = call_a(6, &[heap, index], &[], &[8, 0])?;
        }
        #[cfg(feature = "testing")]
        unsafe {
            crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_stats_reset();
        }
        let pp = call_a(6, &[index], &[], &[1, 2])?;
        let ph = call_a(6, &[heap], &[], &[1, 3])?;
        if base.rel.is_null() {
            base = derived_choose_base_rs(heap, index, ptr::null_mut(), true, true)?;
        }
        let _ = derived_validate_spec(heap, index, &base, true, !sync)?;
        if !(unsafe { (*ops).prepare_build }).is_null() {
            let pb = call_a(6, &[ops.cast_mut().cast(), heap, index, info], &[], &[0, 4])?;
        }
        derived_depend_rs(index, old, base.rel)?;
        let mi = call_a(
            6,
            &[index],
            &[unsafe { (*ops).kind as u64 }, PDL_F21_DERIVED_INDEX],
            &[6],
        )?;
        let def = call_a(6, &[], &[u64::from(idx_oid)], &[9, 0])?;
        if def.i[2] == 0
            && (!sync || !conc || (unsafe { (*ops).prepare_concurrent_scan }).is_null())
        {
            populate_index(heap, index, &base, sync, info)?;
        }
        if !sync
            && qa(1, ptr::null(), ptr::null(), 20) != 0
            && unsafe { crate::r3_ajsp_ffi::maint_orch_ext::sift_maint_workers_disabled() }
        {
            ereport_pg(
                PDL_ELEVEL_WARNING,
                PDL_ERR_OBJ_NOT_IN_STATE,
                &format!(
                    "asynchronous population of derived index \"{}\" has no maintenance workers",
                    rel_name(index)
                ),
                None,
                Some("Set sift.max_maint_workers above zero or run sift.maintain()."),
            )?;
        }
        let mut total_rows = 0u64;
        if sync {
            let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
            let ma = call_a(6, &[index, (&raw mut meta).cast()], &[], &[7])?;
            total_rows = meta.total_rows;
        } else if !conc {
            derived_request_rs(index)?;
        }
        qa(2, result, total_rows as usize as *const c_void, 10);
        let db = qa(1, ptr::null(), ptr::null(), 8) as u32;
        unsafe {
            crate::tbc_rest_ffi::maint_snapshot::sift_maint_clear_job_err(
                crate::maint_pg_ffi::runtime::sift_maint_table().cast(),
                db,
                idx_oid,
                10, // SIFT_MK_DERIVED_REFRESH
            );
        }
        let tr = call_a(6, &[], &[u64::from(idx_oid), u64::from(conc)], &[9, 1])?;
        derived_base_close_rs(&mut base, heap)?;
        Ok(result)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_ambuildempty(index: *mut c_void) {
    pg_call(|| {
        let mut mi = SiftPdlArgs::default();
        mi.i[0] = 6;
        mi.p[0] = index;
        mi.u[0] = derived_kind_rs(rel_am(index)) as u64;
        mi.u[1] = PDL_F21_DERIVED_INDEX;
        mi.u[2] = 1;
        leaf_a(6, &mut mi)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_request(index: *mut c_void) {
    pg_call(|| derived_request_rs(index));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_options_async_refresh(opts: *const c_void) -> bool {
    opts.is_null() || unsafe { (*opts.cast::<CPdlDerivedOptions>()).refresh == PDL_DERIVED_ASYNC }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_allows_async_refresh(index: *mut c_void) -> bool {
    pg_call_val(|| derived_allows_async_refresh_rs(index))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_request_delayed(index: *mut c_void) {
    pg_call(|| derived_request_delayed_rs(index));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_queue_change(
    base: *mut c_void,
    change: c_int,
    sub: u32,
    rows: u64,
    journal: bool,
) {
    pg_call(|| {
        f2c_phase_visit(153);
        if qa(0, base, ptr::null(), 3) == PDL_RELPERSISTENCE_TEMP
            || qa(1, ptr::null(), ptr::null(), 10) != 0
            || !unsafe { crate::maint_pg_ffi::runtime::sift_maint_here_available() }
        {
            return Ok(());
        }
        if unsafe { sift_derived_demand_open() } {
            let a = call_a(6, &[], &[], &[14, 2])?;
        }
        if unsafe { sift_derived_demand_note(rel_oid(base), change, sub, rows, journal) } {
            #[cfg(feature = "testing")]
            unsafe {
                let p = qc(0, ptr::null(), ptr::null(), 15) as *mut u64;
                *p += 1;
            }
        }
        if rows != 0 {
            let a = call_a(6, &[], &[], &[14, 3])?;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_request_for_base_part(
    base: *mut c_void,
    change: c_int,
    dirty: u64,
) {
    let sub = qa(1, ptr::null(), ptr::null(), 15) as u32;
    f2c_phase_visit(154);
    unsafe { sift_derived_queue_change(base, change, sub, dirty, false) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_request_for_base(base: *mut c_void) {
    unsafe { sift_derived_request_for_base_part(base, PDL_BASE_COMPRESSED, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_base_has_derived(base: *mut c_void) -> bool {
    pg_call_val(|| visit_derived_deps(base, None))
}
