use crate::preagg::pdl::derived_par::*;
use sift_pg_base::guard::opt_slice;
pub(crate) unsafe fn sift_host_derived_launch_dirty_ranges(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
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
    unsafe {
        pg_call_val(|| {
            let heapoid = rel_oid(heap.cast());
            let indexoid = rel_oid(index.cast());
            let lookup_view = (*build).lookup_view;
            let view_bytes = sift_derived_list_view_pack_size(lookup_view);
            let mut record_cap = 0u32;
            if !sift_derived_par_dirty_record_cap(
                opt_slice((*split).dirty, (*split).ndirty.max(0) as usize),
                &mut record_cap,
            ) {
                return Ok(false);
            }
            let share =
                { crate::host::sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nworkers + 1, 1) };
            let at = sift_derived_par_dirty_layout(
                n as u32,
                record_cap,
                (*split).ndirty as u32,
                (*split).npriors as u32,
            );
            let snapshot = if !lookup_view.is_null() {
                (*lookup_view.cast::<crate::shared::CDerivedListBuildView>()).snapshot
            } else {
                let sn = sift_pdl_pg_active_snapshot_set()?;
                sn.cast()
            };
            crate::host::sift_f2_journal_flush();
            let pe = sift_pdl_pg_par_enter(0)?;
            let ldr = pe;
            let mut entered = true;
            let mut live = false;
            let run_res = (|| -> Result<(), SiftError> {
                #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
                let Some(mut lf) =
                    par_setup_build_ctx(ldr, snapshot, view_bytes, at.bytes, nworkers)?
                else {
                    entered = false;
                    return Ok(());
                };
                {
                    let sh = lf[0] as *mut DerivedParallelC;
                    let base_p = lf[1] as *mut u8;
                    let records = base_p
                        .add(at.records_off as usize)
                        .cast::<SiftDerivedRecord>();
                    let dirty = base_p
                        .add(at.ranges_off as usize)
                        .cast::<crate::f2::preagg::derived::dirty::SiftPreaggDirtyRange>();
                    let priors = base_p
                        .add(at.priors_off as usize)
                        .cast::<SiftDerivedRecord>();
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
                    sift_rs_derived_par_init_shared(SiftRsDerivedParInitSharedArgs {
                        sh,
                        base_oid: rel_oid((*base).rel.cast()),
                        n,
                        nranges: 0,
                        ndirty: (*split).ndirty,
                        npriors: (*split).npriors,
                        range_bytes: 0,
                        budget: share as u64,
                        record_cap,
                        has_patched,
                        creating: false,
                        previous,
                        build,
                        lookup_view,
                        view_bytes,
                    });
                    ptr::copy_nonoverlapping(parts, base_p.cast(), n as usize);
                    ptr::copy_nonoverlapping((*split).dirty, dirty, (*split).ndirty as usize);
                    if (*split).npriors > 0 {
                        ptr::copy_nonoverlapping(
                            (*split).priors.cast(),
                            priors,
                            (*split).npriors as usize,
                        );
                    }
                    entered = false;
                    live = par_launch_workers(ldr, index, nworkers)?;
                    entered = live;
                    if live {
                        let saved_budget = (*build).budget;
                        let mut eb = sift_abi::SiftErrBuf::default();
                        let st = sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                            sift_rs_derived_par_build_dirty_ranges(
                                SiftRsDerivedParBuildDirtyRangesArgs {
                                    sh,
                                    parts,
                                    dirty,
                                    priors,
                                    heap,
                                    index,
                                    base,
                                    spec,
                                    build,
                                    records: ptr::null_mut(),
                                },
                            );
                        });
                        (*build).budget = saved_budget;
                        sift_pg_base::pg::error::check_status(st, &eb)?;
                        sift_pdl_pg_par_wait(ldr)?;
                        #[cfg(feature = "testing")]
                        {
                            sift_pdl_pg_test_phase_wait(141)?;
                        }
                        let pid = derived_part_id_rs(index.cast());
                        let st2 = sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                            sift_rs_derived_par_collect_shared(
                                sh,
                                records,
                                (*split).priors.cast(),
                                (*split).npriors,
                                pid,
                                build,
                                true,
                            );
                        });
                        sift_pg_base::pg::error::check_status(st2, &eb)?;
                        #[cfg(feature = "testing")]
                        {
                            sift_pdl_leader(ldr, lf.as_mut_ptr().cast());
                            crate::host::sift_f2_build_set_derived_workers(lf[4] as i32);
                        }
                    }
                }
                Ok(())
            })();
            par_finish_leader(index, ldr, entered, run_res)?;
            Ok(live)
        })
    }
}
/* ---- 2. Parallel preagg span scheduler (formerly f2_derived_pg_sched.c) ---- */
pub(crate) fn sift_host_sched_phase_visit(which: c_int) {
    if (0..=5).contains(&which) {
        f2c_phase_visit(142 + which);
    }
}
pub(crate) fn sift_host_sched_barrier_lead(phase: *mut c_void) {
    pg_call(|| sift_pdl_pg_par_barrier_lead(phase));
}
pub(crate) fn sift_host_sched_barrier_finish(phase: *mut c_void) {
    pg_call(|| sift_pdl_pg_par_barrier_finish(phase));
}
pub(crate) fn sift_host_sched_build_gate(_completed: u64) {
    pg_call(|| sift_pdl_pg_f2_gate());
}
pub(crate) fn sift_host_sched_claim_spool_create(
    arena: *mut c_void,
    files: *mut c_void,
    claim_idx: c_int,
) -> *mut c_void {
    pg_call_val(|| {
        let nm = CString::new(format!("claim-{claim_idx}")).unwrap_or_default();
        let a = sift_pdl_pg_spool_shared(arena, files, nm.as_ptr().cast_mut().cast())?;
        Ok(a)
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
    if sub == 22 {
        let _ = sift_pdl_pg_spool_delete(
            arena,
            files,
            nm.as_ptr().cast_mut().cast(),
            rf.as_ptr().cast_mut().cast(),
        )?;
        return Ok(ptr::null_mut());
    }
    let a = sift_pdl_pg_spool_open(
        arena,
        files,
        nm.as_ptr().cast_mut().cast(),
        rf.as_ptr().cast_mut().cast(),
    )?;
    Ok(a)
}
pub(crate) fn sift_host_sched_claim_spool_open(
    arena: *mut c_void,
    files: *mut c_void,
    claim_idx: c_int,
    rf: [u8; 24],
) -> *mut c_void {
    pg_call_val(|| claim_spool_rf(21, arena, files, claim_idx, &rf))
}
pub(crate) fn sift_host_sched_claim_spool_delete(
    arena: *mut c_void,
    files: *mut c_void,
    claim_idx: c_int,
    rf: [u8; 24],
) {
    pg_call(|| claim_spool_rf(22, arena, files, claim_idx, &rf).map(|_| ()));
}
pub(crate) unsafe fn sift_bsort_begin_raw_ord(
    cx: *mut sift_abi::HostMemCtx,
    budget: usize,
    limit: i64,
    dedup: bool,
    in_mem: bool,
    cmp: unsafe extern "C" fn(*const u8, u32, u64, *const u8, u32, u64, *mut c_void) -> c_int,
    arg: *mut c_void,
) -> *mut c_void {
    unsafe {
        crate::host::sift_bsort_begin_raw(
            cx.cast(),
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
    let cur = sift_pdl_current_context();
    let cx = mcxt_create(cur, c"sift derived source part", false)?;
    unsafe { (*p).cx = cx };
    sift_pdl_pg_mem_init_sub(
        unsafe { (&raw mut (*p).mem).cast() },
        c"preagg_par_build".as_ptr().cast_mut().cast(),
        cx.cast(),
        0,
        unsafe { (*(*p).window).budget } as u64,
    )?;
    #[cfg(feature = "testing")]
    crate::f2::scope::store::pg_leaf::reset_directory_loads();
    Ok(())
}
pub(super) fn participant_end(p: *mut CParticipant) -> Result<(), SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        {
            let mem = &*(&raw const (*p).mem).cast::<sift_pg_base::abi::engine::CMemTracker>();
            crate::f2::scope::store::pg_leaf::report_participant("sift preagg", (*p).granules, mem);
        }
        sift_pdl_pg_mem_end((&raw mut (*p).mem).cast())?;
        mcxt_delete((*p).cx)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_preagg_span_worker(
    seg: *mut sift_abi::handles::DsmSegment,
    toc: *mut c_void,
) {
    pg_call(|| {
        f2c_phase_visit(149);
        let w_sz = sift_pdl_worker_size();
        let w_buf = palloc_pg(w_sz.max(128), true)?;
        let p = palloc_pg(size_of::<CParticipant>(), true)?.cast::<CParticipant>();
        let old = sift_pdl_current_context();
        sift_pdl_pg_par_worker_begin(w_buf, toc)?;
        let mut wf = [0u64; 6];
        sift_pdl_worker(w_buf, wf.as_mut_ptr().cast());
        let w = wf[0] as *mut CClaimWindow;
        let arena = wf[1] as *mut u8;
        let index = wf[3] as *mut u8;
        let snap = wf[4] as *mut u8;
        let restored = wf[5] != 0;
        let (heap, rel, base) = worker_open_base(
            w_buf,
            wf[2] as *mut sift_abi::HostRel,
            index.cast(),
            unsafe { (*w).refresh_heap },
            unsafe { (*w).base },
        )?;
        sift_pdl_pg_shared_file_set_attach(unsafe { (&raw mut (*w).files).cast() }, seg.cast())?;
        unsafe {
            (*p).heap = heap.cast();
            (*p).index = index.cast();
            (*p).base = &base;
            (*p).window = w;
            (*p).arena = arena.cast();
            (*p).who = (sift_pdl_worker_number()) + 1;
        }
        if restored {
            sift_pdl_pg_push_active_snapshot(snap.cast())?;
        }
        let body_res = (|| -> Result<(), SiftError> {
            sift_pdl_pg_par_barrier_join(
                unsafe { (&raw mut (*p).phase).cast() },
                unsafe { (&raw mut (*w).barrier).cast() },
                core::ptr::null_mut(),
            )?;
            let ops = derived_ops_rs(index.cast())?;
            let spec = call_ops_prepare(ops, heap.cast(), index.cast(), &base, false)?;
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
                let ba = sift_pdl_pg_par_barrier_arrive(unsafe { (&raw mut (*p).phase).cast() })?;
                if ba == 0 {
                    break;
                }
                if unsafe { (*w).n } == 0 {
                    sift_pdl_pg_par_barrier_finish(unsafe { (&raw mut (*p).phase).cast() })?;
                    break;
                }
                if unsafe { (*p).cx }.is_null() {
                    participant_begin(p)?;
                }
                let mut eb = sift_abi::SiftErrBuf::default();
                let st = unsafe {
                    sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                        sift_rs_derived_sched_execute_claims(p);
                    })
                };
                if st != SiftStatus::Ok {
                    return Err(crate::guard::err_from_buf(st, &eb));
                }
                let ba2 = sift_pdl_pg_par_barrier_arrive(unsafe { (&raw mut (*p).phase).cast() })?;
                if ba2 == 0 {
                    break;
                }
            }
            Ok(())
        })();
        let _ = mcxt_switch(old);
        let _ = sift_pdl_pg_par_barrier_leave(unsafe { (&raw mut (*p).phase).cast() });
        if restored {
            let _ = sift_pdl_pg_pop_active_snapshot();
        }
        if !unsafe { (*p).cx }.is_null() {
            let _ = participant_end(p);
        }
        body_res?;
        if rel != heap {
            sift_pdl_pg_index_close(rel, PDL_ACCESS_SHARE_LOCK)?;
        }
        sift_pdl_pg_par_worker_end(w_buf)
    });
}
