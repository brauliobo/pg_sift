//! Split submodule of `pdl_pg::derived_par`.

use crate::preagg::pdl::derived_par::*;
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        f2c_phase_visit(150);
        let p = &raw mut (*s).leader;
        let concurrent = !info.is_null() && sift_pdl_concurrent(info) != 0;
        let heap = rel_oid((*p).heap.cast());
        let index = rel_oid((*p).index.cast());
        let workers = rp.workers;
        let bytes = { sift_rs_derived_sched_window_bytes(workers) };
        let asz = sift_pdl_pg_spool_arena_size(CLAIM_BYTES as u64)?;
        let arena_sz = asz as usize;
        let mut ldr: *mut c_void = ptr::null_mut();
        if (*s).progress {
            sift_pdl_pg_f2_progress_parts(
                (*p).index.cast(),
                (*s).vst.rows,
                (*s).vst.nparts as u64,
            )?;
        } else {
            crate::host::sift_progress_build_phase(c"scan".as_ptr(), (*s).vst.rows);
        }
        let body_res = (|| -> Result<(), SiftError> {
            if workers > 0 {
                let snapshot = if !info.is_null() {
                    ptr::null_mut()
                } else {
                    let sn = sift_pdl_pg_active_snapshot_set()?;
                    sn
                };
                crate::host::sift_f2_journal_flush();
                let pe = sift_pdl_pg_par_enter(u64::from(concurrent))?;
                ldr = pe;
                let ps = sift_pdl_pg_par_setup(
                    i64::from(workers),
                    ldr,
                    c"sift_preagg_span_worker".as_ptr().cast_mut().cast(),
                    snapshot,
                    bytes as u64,
                    arena_sz as u64,
                )?;
                if ps != 0 {
                    let mut lf = [0u64; 5];
                    sift_pdl_leader(ldr, lf.as_mut_ptr().cast());
                    let w = lf[0] as *mut CClaimWindow;
                    let pcxt = lf[2] as *mut c_void;
                    let seg = lf[3] as *mut c_void;
                    let launch = ldr;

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

                    sift_pdl_pg_shared_file_set_init((&raw mut (*w).files).cast(), seg)?;
                    sift_pdl_pg_par_barrier_init((&raw mut (*w).barrier).cast())?;
                    sift_pdl_pg_par_barrier_join(
                        (&raw mut (*p).phase).cast(),
                        (&raw mut (*w).barrier).cast(),
                        pcxt,
                    )?;
                    ldr = ptr::null_mut();
                    let pl = sift_pdl_pg_par_launch(
                        i64::from(workers),
                        launch,
                        c"sift_preagg".as_ptr().cast_mut().cast(),
                        (*p).index.cast(),
                        (&raw mut (*p).phase).cast(),
                    )?;
                    if pl != 0 {
                        ldr = launch;
                    }
                } else {
                    ldr = ptr::null_mut();
                }
            }
            let mut lf = [0u64; 5];
            if !ldr.is_null() {
                sift_pdl_leader(ldr, lf.as_mut_ptr().cast());
            }
            let participants = if !ldr.is_null() {
                (lf[4] as i32) + 1
            } else {
                1
            };
            (*s).participants = participants;
            if !ldr.is_null() {
                sift_pdl_pg_par_barrier_await(
                    i64::from(participants),
                    (&raw mut (*p).phase).cast(),
                )?;
            }
            let win = if !ldr.is_null() {
                lf[0] as *mut CClaimWindow
            } else {
                let ma = sift_pdl_pg_memory_context_alloc_zero((*s).scratch, bytes as u64)?;
                ma as *mut CClaimWindow
            };

            (*p).window = win;
            (*win).n = 0;
            (*win).link_mode = (*(*s).build).ledger.header.link_mode;
            (*win).budget =
                crate::host::sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, participants, 1);

            if !ldr.is_null() {
                (*p).arena = lf[1] as *mut c_void;
                sift_pdl_pg_spool_arena_init(lf[1] as *mut c_void, CLAIM_BYTES as u64)?;
            }
            participant_begin(p)?;
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let st = sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                sift_rs_derived_sched_dispatch(s, walk.cast(), rp.use_sort);
            });
            if st != SiftStatus::Ok {
                return Err(crate::guard::err_from_buf(st, &eb));
            }
            if !ldr.is_null() {
                sift_pdl_pg_par_wait(ldr)?;
            }
            #[cfg(feature = "testing")]
            {
                let out = (*(*s).build)
                    .ledger
                    .output
                    .cast::<crate::f2::preagg::derived_ledger_api::CDerivedOutput>();
                if !out.is_null() {
                    let spill = if !(*out).sort.is_null() {
                        crate::host::sift_bsort_spilled_bytes((*out).sort.cast())
                    } else {
                        pdl_spool_temp_bytes((*out).records)
                    };
                    if spill > 0 {
                        crate::host::sift_f2_build_add_derived_temp(spill);
                    }
                    if pdl_spool_spilled((*out).pending) {
                        crate::host::sift_f2_build_add_derived_temp(pdl_spool_temp_bytes(
                            (*out).pending,
                        ));
                    }
                    use crate::f2::scope::store::pg_leaf::debug1_str;
                    let schedule = &*s;
                    let build = &*schedule.build;
                    let dsm = if ldr.is_null() { 0 } else { bytes + arena_sz };
                    debug1_str(&format!(
                        "sift preagg source: windows={} lists={} descriptors={} scratch={}",
                        schedule.pages, schedule.reads, schedule.window, schedule.peak
                    ));
                    debug1_str(&format!(
                        "sift preagg schedule: planned={workers} launched={} parts={} visits={} claims={} reads={} records={} dsm={dsm} sorted={}",
                        participants - 1,
                        schedule.vst.nparts,
                        schedule.vst.visits,
                        schedule.claimed,
                        build.granules_read,
                        build.ledger.n,
                        i32::from(!(*out).sort.is_null())
                    ));
                    crate::host::sift_f2_build_set_derived_workers((*s).participants - 1);
                    crate::host::sift_f2_build_set_derived_parts((*s).vst.nparts, (*out).written);
                }
            }
            Ok(())
        })();
        if let Err(e) = body_res {
            let _ = mcxt_switch(guard_cx_of((*s).build));
            (*(*s).build).mem = ptr::null_mut();
            let _ = sift_pdl_pg_fsm_note_orphans((*p).index.cast());
            let _ = sift_pdl_pg_par_barrier_leave((&raw mut (*p).phase).cast());
            if !ldr.is_null() {
                let _ = sift_pdl_pg_par_end(ldr);
            }
            if !(*p).cx.is_null() {
                let _ = participant_end(p);
            }
            return Err(e);
        }
        if !ldr.is_null() {
            sift_pdl_pg_par_end(ldr)?;
        }
        participant_end(p)
    }
}

pub(crate) unsafe fn sift_derived_schedule(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    info: *const c_void,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pg_call_val(|| {
            f2c_phase_visit(151);
            let ops = derived_ops_rs(index.cast())?;
            let spec = call_ops_prepare(ops, heap, index, base, false)?.cast::<CPreaggIndexSpec>();
            if spec.is_null()
                || !((*spec).lookup.decl).is_null()
                || !((*spec).dict_leaves).is_null()
            {
                return Ok(false);
            }
            let old = sift_pdl_current_context();
            let scratch = mcxt_create(old, c"sift preagg schedule", true)?;
            let _ = mcxt_switch(scratch)?;
            let s = palloc_pg(size_of::<CSchedule>(), true)?.cast::<CSchedule>();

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

            let mut read_buf = [0u8; 24]; // sizeof(SiftStructRead) == 24
            sift_pdl_pg_struct_read_begin((*base).rel.cast(), read_buf.as_mut_ptr().cast())?;
            let mut scheduled = false;
            let body_res = (|| -> Result<(), SiftError> {
                let mut walk_buf = [0u8; 48]; // sizeof(SiftManifestWalk) == 48
                sift_pdl_pg_manifest_walk_open(
                    read_buf.as_mut_ptr().cast(),
                    walk_buf.as_mut_ptr().cast(),
                )?;
                let mut eb = sift_abi::SiftErrBuf::zeroed();
                let more = match sift_pg_f2_storage::host::try_thunk(&mut eb, || {
                    crate::host::sift_manifest_walk_partitions(
                        walk_buf.as_ptr().cast(),
                        sift_rs_derived_sched_visit_parts as *const c_void,
                        s.cast(),
                    )
                }) {
                    Ok(m) => m,
                    Err(st) => return Err(crate::guard::err_from_buf(st, &eb)),
                };
                let _ = mcxt_switch(old)?;
                let planned = if !info.is_null() {
                    sift_pdl_workers(info)
                } else {
                    let pw = sift_pdl_pg_plan_create_index_workers(
                        u64::from(rel_oid(heap.cast())),
                        u64::from(rel_oid(index.cast())),
                    )?;
                    pw as i32
                };
                let walk_rel = *(walk_buf.as_ptr().cast::<*mut c_void>());
                let walk_ver = *(walk_buf.as_ptr().add(32).cast::<u64>());
                let meta_ok = sift_pdl_pg_buffer_is_valid(walk_rel)?;
                let mut rp = SiftScheduleRunPlanC::default();

                sift_derived_schedule_plan_run(
                    (*s).vst.nparts,
                    (*s).vst.split,
                    planned,
                    more,
                    meta_ok != 0,
                    sift_pdl_parallel_mode() != 0,
                    (*s).vst.unordered,
                    !(*s).whole.is_null(),
                    &mut rp,
                );

                scheduled = rp.scheduled;
                if scheduled {
                    (*build).ledger.header.derived_state = rp.derived_state;
                    (*build).ledger.header.synced_base_manifest_version =
                        if more { 0 } else { walk_ver };

                    run_schedule(s, walk_buf.as_ptr().cast(), walk_rel, info, &rp)?;
                } else if !(*s).whole.is_null() {
                    crate::host::sift_bsort_end((*s).whole.cast());
                    (*s).whole = ptr::null_mut();
                }

                sift_pdl_pg_manifest_walk_close(walk_buf.as_mut_ptr().cast())
            })();
            if !(*s).whole.is_null() {
                crate::host::sift_bsort_end((*s).whole.cast());
                (*s).whole = ptr::null_mut();
            }
            let _ = sift_pdl_pg_struct_read_end(read_buf.as_mut_ptr().cast());
            let _ = mcxt_switch(old);
            let _ = mcxt_delete(scratch);
            body_res?;
            Ok(scheduled)
        })
    }
}
