//! Split submodule of `pdl_pg::derived_par`.

use super::*;

pub(crate) unsafe fn sift_host_derived_launch_dirty_ranges(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    previous: *const SiftDerivedLedger,
    parts: *const SiftDerivedSourcePart,
    n: c_int,
    split: *const SiftPreaggSplitOut,
    has_patched: bool,
    nworkers: c_int,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    pg_call_val(|| {
        let heapoid = rel_oid(heap);
        let indexoid = rel_oid(index);
        let lookup_view = unsafe { (*build).lookup_view };
        let view_bytes = unsafe { sift_derived_list_view_pack_size(lookup_view.cast()) };
        let mut record_cap = 0u32;
        if !unsafe {
            sift_derived_par_dirty_record_cap(
                (*split).dirty.cast(),
                (*split).ndirty,
                &mut record_cap,
            )
        } {
            return Ok(false);
        }
        let share = {
            crate::r3_core_ffi::memtrack::sift_mem_budget_bytes(
                SIFT_BUDGET_MAINT_MEM as c_int,
                nworkers + 1,
                1,
            )
        };
        let at = unsafe {
            sift_derived_par_dirty_layout(
                n as u32,
                record_cap,
                (*split).ndirty as u32,
                (*split).npriors as u32,
            )
        };
        let snapshot = if !lookup_view.is_null() {
            unsafe {
                (*lookup_view
                    .cast::<crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView>())
                .snapshot
            }
        } else {
            let sn = call_b(2, &[], &[], &[2, 2])?;
            sn.u[0] as *mut c_void
        };
        unsafe { crate::f2d_storage_ffi::f2_journal_ffi::ops::sift_f2_journal_flush() };
        let pe = call_c(7, &[], &[], &[5, 5])?;
        let ldr = pe.u[0] as *mut c_void;
        let mut entered = true;
        let mut live = false;
        let run_res = (|| -> Result<(), SiftError> {
            #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
            let Some(mut lf) = par_setup_build_ctx(ldr, snapshot, view_bytes, at.bytes, nworkers)?
            else {
                entered = false;
                return Ok(());
            };
            {
                let sh = lf[0] as *mut DerivedParallelC;
                let base_p = lf[1] as *mut u8;
                let records = unsafe {
                    base_p
                        .add(at.records_off as usize)
                        .cast::<SiftDerivedRecord>()
                };
                let dirty = unsafe {
                    base_p
                        .add(at.ranges_off as usize)
                        .cast::<crate::f2::preagg::derived_dirty::SiftPreaggDirtyRange>()
                };
                let priors = unsafe {
                    base_p
                        .add(at.priors_off as usize)
                        .cast::<SiftDerivedRecord>()
                };
                unsafe {
                    ptr::write(
                        sh.cast::<ParCommonHead>(),
                        ParCommonHead {
                            heapoid: 0,
                            indexoid,
                            concurrent: false,
                            _pad: [0; 3],
                        },
                    );
                    (*sh).refresh_heap = heapoid;
                    (*sh).has_files = false;
                    sift_rs_derived_par_init_shared(
                        sh,
                        rel_oid((*base).rel),
                        n,
                        0,
                        (*split).ndirty,
                        (*split).npriors,
                        0,
                        share as u64,
                        record_cap,
                        has_patched,
                        false,
                        previous,
                        build,
                        lookup_view.cast(),
                        view_bytes,
                    );
                    ptr::copy_nonoverlapping(parts, base_p.cast(), n as usize);
                    ptr::copy_nonoverlapping(
                        (*split).dirty.cast(),
                        dirty,
                        (*split).ndirty as usize,
                    );
                    if (*split).npriors > 0 {
                        ptr::copy_nonoverlapping(
                            (*split).priors.cast(),
                            priors,
                            (*split).npriors as usize,
                        );
                    }
                }
                entered = false;
                live = par_launch_workers(ldr, index, nworkers)?;
                entered = live;
                if live {
                    let saved_budget = unsafe { (*build).budget };
                    let mut eb = sift_abi::SiftErrBuf::zeroed();
                    let st = unsafe {
                        crate::f2::preagg::host_try::host_try_unit(&mut eb, || {
                            sift_rs_derived_par_build_dirty_ranges(
                                sh,
                                parts,
                                dirty,
                                priors,
                                heap,
                                index,
                                base,
                                spec,
                                build,
                                ptr::null_mut(),
                            );
                        })
                    };
                    unsafe { (*build).budget = saved_budget };
                    if st != SiftStatus::Ok {
                        return Err(crate::guard::err_from_buf(st, &eb));
                    }
                    let _pw = call_c(7, &[ldr], &[], &[5, 8])?;
                    #[cfg(feature = "testing")]
                    {
                        let mut tp = SiftPdlArgs::default();
                        tp.i[0] = 4;
                        tp.i[1] = 3;
                        tp.u[0] = 141; // SIFT_TEST_PHASE_DERIVED_COLLECT
                        leaf_c(7, &mut tp)?;
                    }
                    let pid = derived_part_id_rs(index);
                    let st2 = unsafe {
                        crate::f2::preagg::host_try::host_try_unit(&mut eb, || {
                            sift_rs_derived_par_collect_shared(
                                sh,
                                records,
                                (*split).priors.cast(),
                                (*split).npriors,
                                pid,
                                build,
                                true,
                            );
                        })
                    };
                    if st2 != SiftStatus::Ok {
                        return Err(crate::guard::err_from_buf(st2, &eb));
                    }
                    #[cfg(feature = "testing")]
                    {
                        qa(2, ldr, lf.as_mut_ptr().cast(), 15);
                        unsafe {
                            crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_set_derived_workers(
                                lf[4] as i32,
                            );
                        }
                    }
                }
            }
            Ok(())
        })();
        par_finish_leader(index, ldr, entered, run_res)?;
        Ok(live)
    })
}

/* ---- 2. Parallel preagg span scheduler (formerly f2_derived_pg_sched.c) ---- */

pub(crate) unsafe fn sift_host_sched_phase_visit(which: c_int) {
    if (0..=5).contains(&which) {
        f2c_phase_visit(142 + which);
    }
}

pub(crate) unsafe fn sift_host_sched_barrier_lead(phase: *mut c_void) {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 5;
        a.i[1] = 16;
        a.p[0] = phase;
        leaf_c(7, &mut a)
    });
}

pub(crate) unsafe fn sift_host_sched_barrier_finish(phase: *mut c_void) {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 5;
        a.i[1] = 17;
        a.p[0] = phase;
        leaf_c(7, &mut a)
    });
}

pub(crate) unsafe fn sift_host_sched_build_gate(_completed: u64) {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 5;
        a.i[1] = 28;
        leaf_c(7, &mut a)
    });
}

pub(crate) unsafe fn sift_host_sched_claim_spool_create(
    arena: *mut c_void,
    files: *mut c_void,
    claim_idx: c_int,
) -> *mut c_void {
    pg_call_val(|| {
        let nm = CString::new(format!("claim-{claim_idx}")).unwrap_or_default();
        let a = call_c(
            7,
            &[arena, files, ptr::null_mut(), nm.as_ptr().cast_mut().cast()],
            &[],
            &[5, 20],
        )?;
        Ok(a.u[0] as *mut c_void)
    })
}

fn claim_spool_rf(
    sub: i64,
    arena: *mut c_void,
    files: *mut c_void,
    claim_idx: c_int,
    rf: &[u8; 24],
) -> Result<*mut c_void, SiftError> {
    let nm = CString::new(format!("claim-{claim_idx}")).unwrap_or_default();
    let a = call_c(
        7,
        &[
            arena,
            files,
            ptr::null_mut(),
            nm.as_ptr().cast_mut().cast(),
            rf.as_ptr().cast_mut().cast(),
        ],
        &[],
        &[5, sub],
    )?;
    Ok(a.u[0] as *mut c_void)
}

pub(crate) unsafe fn sift_host_sched_claim_spool_open(
    arena: *mut c_void,
    files: *mut c_void,
    claim_idx: c_int,
    rf: [u8; 24],
) -> *mut c_void {
    pg_call_val(|| claim_spool_rf(21, arena, files, claim_idx, &rf))
}

pub(crate) unsafe fn sift_host_sched_claim_spool_delete(
    arena: *mut c_void,
    files: *mut c_void,
    claim_idx: c_int,
    rf: [u8; 24],
) {
    pg_call(|| claim_spool_rf(22, arena, files, claim_idx, &rf).map(|_| ()));
}

pub(crate) unsafe fn sift_bsort_begin_raw_ord(
    cx: *mut c_void,
    budget: usize,
    limit: i64,
    dedup: bool,
    in_mem: bool,
    cmp: unsafe extern "C" fn(*const u8, u32, u64, *const u8, u32, u64, *mut c_void) -> c_int,
    arg: *mut c_void,
) -> *mut c_void {
    unsafe {
        crate::r3_apc_ffi::bsort_cursor::sift_bsort_begin_raw(
            cx,
            budget as u64,
            limit,
            dedup,
            in_mem,
            Some(cmp),
            arg,
        )
        .cast()
    }
}

pub(super) fn participant_begin(p: *mut CParticipant) -> Result<(), SiftError> {
    let cur = qa(1, ptr::null(), ptr::null(), 12) as *mut c_void;
    let cx = mcxt_create(cur, c"sift derived source part", false)?;
    unsafe { (*p).cx = cx };
    let _a = call_c(
        7,
        &[
            unsafe { (&raw mut (*p).mem).cast() },
            c"preagg_par_build".as_ptr().cast_mut().cast(),
            cx,
        ],
        &[0, unsafe { (*(*p).window).budget } as u64],
        &[5, 29],
    )?;
    #[cfg(feature = "testing")]
    {
        qc(0, ptr::null(), ptr::null(), 9);
    }
    Ok(())
}

pub(super) fn participant_end(p: *mut CParticipant) -> Result<(), SiftError> {
    let _a = call_c(7, &[unsafe { (&raw mut (*p).mem).cast() }], &[], &[5, 30])?;
    mcxt_delete(unsafe { (*p).cx })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_preagg_span_worker(seg: *mut c_void, toc: *mut c_void) {
    pg_call(|| {
        f2c_phase_visit(149);
        let w_sz = qa(2, ptr::null(), ptr::null(), 99) as usize;
        let w_buf = palloc_pg(w_sz.max(128), true)?;
        let p = palloc_pg(size_of::<CParticipant>(), true)?.cast::<CParticipant>();
        let old = qa(1, ptr::null(), ptr::null(), 12) as *mut c_void;
        let _wb = call_c(7, &[w_buf, toc], &[], &[5, 10])?;
        let mut wf = [0u64; 6];
        qa(2, w_buf, wf.as_mut_ptr().cast(), 16);
        let w = wf[0] as *mut CClaimWindow;
        let arena = wf[1] as *mut c_void;
        let index = wf[3] as *mut c_void;
        let snap = wf[4] as *mut c_void;
        let restored = wf[5] != 0;
        let (heap, rel, base) = worker_open_base(
            w_buf,
            wf[2] as *mut c_void,
            index,
            unsafe { (*w).refresh_heap },
            unsafe { (*w).base },
        )?;
        let _sa = call_c(
            7,
            &[unsafe { (&raw mut (*w).files).cast() }, seg],
            &[],
            &[5, 4],
        )?;
        unsafe {
            (*p).heap = heap;
            (*p).index = index;
            (*p).base = &base;
            (*p).window = w;
            (*p).arena = arena;
            (*p).who = (qa(1, ptr::null(), ptr::null(), 11) as i32) + 1;
        }
        if restored {
            let _ps = call_a(6, &[snap], &[], &[15, 0])?;
        }
        let body_res = (|| -> Result<(), SiftError> {
            let _bj = call_c(
                7,
                &[unsafe { (&raw mut (*p).phase).cast() }, unsafe {
                    (&raw mut (*w).barrier).cast()
                }],
                &[],
                &[5, 13],
            )?;
            let ops = derived_ops_rs(index)?;
            let spec = call_ops_prepare(ops, heap, index, &base, false)?;
            if spec.is_null() {
                ereport_err(
                    PDL_ERR_OBJ_NOT_IN_STATE,
                    "open the validated preaggregate specification",
                    None,
                    None,
                )?;
            }
            unsafe { (*p).spec = spec.cast() };
            loop {
                let ba = call_c(7, &[unsafe { (&raw mut (*p).phase).cast() }], &[], &[5, 15])?;
                if ba.u[0] == 0 {
                    break;
                }
                if unsafe { (*w).n } == 0 {
                    let _bf = call_c(7, &[unsafe { (&raw mut (*p).phase).cast() }], &[], &[5, 17])?;
                    break;
                }
                if unsafe { (*p).cx }.is_null() {
                    participant_begin(p)?;
                }
                let mut eb = sift_abi::SiftErrBuf::zeroed();
                let st = unsafe {
                    crate::f2::preagg::host_try::host_try_unit(&mut eb, || {
                        sift_rs_derived_sched_execute_claims(p);
                    })
                };
                if st != SiftStatus::Ok {
                    return Err(crate::guard::err_from_buf(st, &eb));
                }
                let ba2 = call_c(7, &[unsafe { (&raw mut (*p).phase).cast() }], &[], &[5, 15])?;
                if ba2.u[0] == 0 {
                    break;
                }
            }
            Ok(())
        })();
        let _ = mcxt_switch(old);
        let _ = call_c(7, &[unsafe { (&raw mut (*p).phase).cast() }], &[], &[5, 18]);
        if restored {
            let _ = call_a(6, &[], &[], &[15, 1]);
        }
        if !unsafe { (*p).cx }.is_null() {
            let _ = participant_end(p);
        }
        body_res?;
        if rel != heap {
            rel_close_op(3, rel, PDL_ACCESS_SHARE_LOCK)?;
        }
        let mut we = SiftPdlArgs::default();
        we.i[0] = 5;
        we.i[1] = 11;
        we.p[0] = w_buf;
        leaf_c(7, &mut we)
    });
}
