//! Split submodule of `pdl_pg::derived_par`.

use super::*;
#[cfg(feature = "testing")]
unsafe extern "C" {
    #[link_name = "sift_spool_temp_bytes"]
    fn pdl_spool_temp_bytes(sp: *const c_void) -> u64;
    #[link_name = "sift_spool_spilled"]
    fn pdl_spool_spilled(sp: *const c_void) -> bool;
}

pub(super) fn run_schedule(
    s: *mut CSchedule,
    walk: *const c_void,
    walk_rel: *mut c_void,
    info: *const c_void,
    rp: &SiftScheduleRunPlanC,
) -> Result<(), SiftError> {
    f2c_phase_visit(150);
    let p = unsafe { &raw mut (*s).leader };
    let concurrent = !info.is_null() && qa(2, info, ptr::null(), 5) != 0;
    let heap = rel_oid(unsafe { (*p).heap });
    let index = rel_oid(unsafe { (*p).index });
    let workers = rp.workers;
    let bytes = unsafe { sift_rs_derived_sched_window_bytes(workers) };
    let asz = call_c(7, &[], &[CLAIM_BYTES as u64], &[5, 33])?;
    let arena_sz = asz.u[0] as usize;
    let mut ldr: *mut c_void = ptr::null_mut();
    if unsafe { (*s).progress } {
        let pp = call_a(
            6,
            &[unsafe { (*p).index }],
            &[unsafe { (*s).vst.rows }, unsafe { (*s).vst.nparts } as u64],
            &[1, 2],
        )?;
    } else {
        unsafe {
            crate::r3_core_ffi::progress_ops::sift_progress_build_phase(
                c"scan".as_ptr(),
                (*s).vst.rows,
            );
        }
    }
    let body_res = (|| -> Result<(), SiftError> {
        if workers > 0 {
            let snapshot = if !info.is_null() {
                ptr::null_mut()
            } else {
                let sn = call_b(2, &[], &[], &[2, 2])?;
                sn.u[0] as *mut c_void
            };
            unsafe { crate::f2d_storage_ffi::f2_journal_ffi::ops::sift_f2_journal_flush() };
            let pe = call_c(7, &[], &[u64::from(concurrent)], &[5, 5])?;
            ldr = pe.u[0] as *mut c_void;
            let ps = call_c(
                7,
                &[
                    ldr,
                    c"sift_preagg_span_worker".as_ptr().cast_mut().cast(),
                    snapshot,
                ],
                &[bytes as u64, arena_sz as u64],
                &[5, 6, i64::from(workers)],
            )?;
            if ps.u[0] != 0 {
                let mut lf = [0u64; 5];
                qa(2, ldr, lf.as_mut_ptr().cast(), 15);
                let w = lf[0] as *mut CClaimWindow;
                let pcxt = lf[2] as *mut c_void;
                let seg = lf[3] as *mut c_void;
                let launch = ldr;
                unsafe {
                    ptr::write(
                        w.cast::<ParCommonHead>(),
                        ParCommonHead {
                            heapoid: if !info.is_null() { heap } else { 0 },
                            indexoid: index,
                            concurrent,
                            _pad: [0; 3],
                        },
                    );
                    (*w).refresh_heap = if !info.is_null() { 0 } else { heap };
                    (*w).base = rel_oid(walk_rel);
                }
                let fi = call_c(
                    7,
                    &[unsafe { (&raw mut (*w).files).cast() }, seg],
                    &[],
                    &[5, 3],
                )?;
                let bi = call_c(
                    7,
                    &[unsafe { (&raw mut (*w).barrier).cast() }],
                    &[],
                    &[5, 12],
                )?;
                let bj = call_c(
                    7,
                    &[
                        unsafe { (&raw mut (*p).phase).cast() },
                        unsafe { (&raw mut (*w).barrier).cast() },
                        pcxt,
                    ],
                    &[],
                    &[5, 13],
                )?;
                ldr = ptr::null_mut();
                let pl = call_c(
                    7,
                    &[
                        launch,
                        c"sift_preagg".as_ptr().cast_mut().cast(),
                        unsafe { (*p).index },
                        unsafe { (&raw mut (*p).phase).cast() },
                    ],
                    &[],
                    &[5, 7, i64::from(workers)],
                )?;
                if pl.u[0] != 0 {
                    ldr = launch;
                }
            } else {
                ldr = ptr::null_mut();
            }
        }
        let mut lf = [0u64; 5];
        if !ldr.is_null() {
            qa(2, ldr, lf.as_mut_ptr().cast(), 15);
        }
        let participants = if !ldr.is_null() {
            (lf[4] as i32) + 1
        } else {
            1
        };
        unsafe { (*s).participants = participants };
        if !ldr.is_null() {
            let aw = call_c(
                7,
                &[unsafe { (&raw mut (*p).phase).cast() }],
                &[],
                &[5, 14, i64::from(participants)],
            )?;
        }
        let win = if !ldr.is_null() {
            lf[0] as *mut CClaimWindow
        } else {
            let ma = call_c(7, &[unsafe { (*s).scratch }], &[bytes as u64], &[6, 13])?;
            ma.u[0] as *mut CClaimWindow
        };
        unsafe {
            (*p).window = win;
            (*win).n = 0;
            (*win).link_mode = (*(*s).build).ledger.header.link_mode;
            (*win).budget = crate::r3_core_ffi::memtrack::sift_mem_par_budget(
                SIFT_BUDGET_MAINT_MEM as c_int,
                participants,
                1,
            );
        }
        if !ldr.is_null() {
            unsafe { (*p).arena = lf[1] as *mut c_void };
            let ai = call_c(7, &[lf[1] as *mut c_void], &[CLAIM_BYTES as u64], &[5, 19])?;
        }
        participant_begin(p)?;
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
                sift_rs_derived_sched_dispatch(s, walk.cast(), rp.use_sort);
            })
        };
        if st != SiftStatus::Ok {
            return Err(crate::guard::err_from_buf(st, &eb));
        }
        if !ldr.is_null() {
            let pw = call_c(7, &[ldr], &[], &[5, 8])?;
        }
        #[cfg(feature = "testing")]
        unsafe {
            let out = (*(*s).build)
                .ledger
                .output
                .cast::<crate::f2c_preagg_derived_ffi::derived_ledger_api::CDerivedOutput>();
            if !out.is_null() {
                let spill = if !(*out).sort.is_null() {
                    crate::r3_apc_ffi::bsort::sift_bsort_spilled_bytes((*out).sort.cast())
                } else {
                    pdl_spool_temp_bytes((*out).records.cast())
                };
                if spill > 0 {
                    crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_add_derived_temp(spill);
                }
                if pdl_spool_spilled((*out).pending.cast()) {
                    crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_add_derived_temp(
                        pdl_spool_temp_bytes((*out).pending.cast()),
                    );
                }
                crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_set_derived_workers(
                    (*s).participants - 1,
                );
                crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_set_derived_parts(
                    (*s).vst.nparts,
                    (*out).written,
                );
            }
        }
        Ok(())
    })();
    if let Err(e) = body_res {
        let _ = mcxt_switch(guard_cx_of(unsafe { (*s).build }));
        unsafe { (*(*s).build).mem = ptr::null_mut() };
        let _ = call_c(7, &[unsafe { (*p).index }], &[], &[5, 27]);
        let _ = call_c(7, &[unsafe { (&raw mut (*p).phase).cast() }], &[], &[5, 18]);
        if !ldr.is_null() {
            let _ = call_c(7, &[ldr], &[], &[5, 9]);
        }
        if !unsafe { (*p).cx }.is_null() {
            let _ = participant_end(p);
        }
        return Err(e);
    }
    if !ldr.is_null() {
        let end = call_c(7, &[ldr], &[], &[5, 9])?;
    }
    participant_end(p)
}

pub(crate) unsafe fn sift_derived_schedule(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    info: *const c_void,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    pg_call_val(|| {
        f2c_phase_visit(151);
        let ops = derived_ops_rs(index)?;
        let spec = call_ops_prepare(ops, heap, index, base, false)?.cast::<CPreaggIndexSpec>();
        if spec.is_null()
            || !(unsafe { (*spec).lookup.decl }).is_null()
            || !(unsafe { (*spec).dict_leaves }).is_null()
        {
            return Ok(false);
        }
        let old = qa(1, ptr::null(), ptr::null(), 12) as *mut c_void;
        let scratch = mcxt_create(old, c"sift preagg schedule", true)?;
        let _ = mcxt_switch(scratch)?;
        let s = palloc_pg(size_of::<CSchedule>(), true)?.cast::<CSchedule>();
        unsafe {
            (*s).scratch = scratch;
            (*s).leader.heap = heap;
            (*s).leader.index = index;
            (*s).leader.base = base;
            (*s).leader.spec = spec;
            (*s).build = build;
            (*s).progress = !info.is_null();
            (*s).vst.limit = if !info.is_null() {
                u64::MAX
            } else {
                (*build).budget
            };
        }
        let mut read_buf = [0u8; 24]; // sizeof(SiftStructRead) == 24
        let sb = call_c(
            7,
            &[unsafe { (*base).rel }, read_buf.as_mut_ptr().cast()],
            &[],
            &[5, 23],
        )?;
        let mut scheduled = false;
        let body_res = (|| -> Result<(), SiftError> {
            let mut walk_buf = [0u8; 48]; // sizeof(SiftManifestWalk) == 48
            let wo = call_c(
                7,
                &[read_buf.as_mut_ptr().cast(), walk_buf.as_mut_ptr().cast()],
                &[],
                &[5, 25],
            )?;
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let more = match unsafe {
                crate::f2c_preagg_derived_ffi::host_try::host_try(&mut eb, || {
                    crate::f2_fsm_manifest_ffi::mf_rt_read::sift_manifest_walk_partitions(
                        walk_buf.as_ptr().cast(),
                        sift_rs_derived_sched_visit_parts as *const c_void,
                        s.cast(),
                    )
                })
            } {
                Ok(m) => m,
                Err(st) => return Err(crate::guard::err_from_buf(st, &eb)),
            };
            let _ = mcxt_switch(old)?;
            let planned = if !info.is_null() {
                qa(2, info, ptr::null(), 6) as i32
            } else {
                let pw = call_a(
                    6,
                    &[],
                    &[u64::from(rel_oid(heap)), u64::from(rel_oid(index))],
                    &[9, 2],
                )?;
                pw.i[2] as i32
            };
            let walk_rel = unsafe { *(walk_buf.as_ptr().cast::<*mut c_void>()) };
            let walk_ver = unsafe { *(walk_buf.as_ptr().add(32).cast::<u64>()) };
            let meta_ok = call_c(7, &[walk_rel], &[], &[5, 34])?;
            let mut rp = SiftScheduleRunPlanC::default();
            unsafe {
                sift_derived_schedule_plan_run(
                    (*s).vst.nparts,
                    (*s).vst.split,
                    planned,
                    more,
                    meta_ok.u[0] != 0,
                    qa(1, ptr::null(), ptr::null(), 9) != 0,
                    (*s).vst.unordered,
                    !(*s).whole.is_null(),
                    &mut rp,
                );
            }
            scheduled = rp.scheduled;
            if scheduled {
                unsafe {
                    (*build).ledger.header.derived_state = rp.derived_state;
                    (*build).ledger.header.synced_base_manifest_version =
                        if more { 0 } else { walk_ver };
                }
                run_schedule(s, walk_buf.as_ptr().cast(), walk_rel, info, &rp)?;
            } else if !unsafe { (*s).whole }.is_null() {
                unsafe {
                    crate::r3_apc_ffi::bsort::sift_bsort_end((*s).whole.cast());
                    (*s).whole = ptr::null_mut();
                }
            }
            let mut wc = SiftPdlArgs::default();
            wc.i[0] = 5;
            wc.i[1] = 26;
            wc.p[0] = walk_buf.as_mut_ptr().cast();
            leaf_c(7, &mut wc)
        })();
        if !unsafe { (*s).whole }.is_null() {
            unsafe {
                crate::r3_apc_ffi::bsort::sift_bsort_end((*s).whole.cast());
                (*s).whole = ptr::null_mut();
            }
        }
        let _ = call_c(7, &[read_buf.as_mut_ptr().cast()], &[], &[5, 24]);
        let _ = mcxt_switch(old);
        let _ = mcxt_delete(scratch);
        body_res?;
        Ok(scheduled)
    })
}
