//! Split submodule of `par`.

use super::*;

pub(super) unsafe fn check_unique(
    leader: *mut c_void,
    sort: &mut CSortCoordinateData,
    nparticipants: c_int,
) -> Result<(), SiftError> {
    // SAFETY: `leader` is valid.
    unsafe {
        if sort.sharedsort.is_null() {
            return Ok(());
        }
        let b = CBuildPtr(leader.cast());
        sort.is_worker = false;
        sort.n_participants = nparticipants;
        let mut eb = SiftErrBuf::zeroed();
        let mut u = ptr::null_mut();
        crate::guard::host_try(|eb| {
            sift_r3_bld_unique_begin_try(
                b.heap(),
                b.index(),
                1,
                (sort as *mut CSortCoordinateData).cast(),
                &mut u,
                eb,
            )
        })?;
        check_host(sift_r3_bld_unique_end_try(u, false, &mut eb), &eb)
    }
}

pub(super) unsafe fn leader_end(
    ldr: *mut CParLeader,
    phase: &mut CParMember,
    leader: *mut c_void,
    live: bool,
    entered: bool,
    ranged: bool,
    dsa: *mut c_void,
    unwind: bool,
) {
    // SAFETY: called during normal completion or error unwind of `sift_r3_f2_build_par`.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        if live {
            sift_r3_par_barrier_leave(phase);
            sift_r3_par_stop(ldr);
            if unwind {
                sift_r3_bld_stats_on_error();
            }
            let _ = sift_r3_f2_build_abort_ranged(leader, &mut eb);
            if ranged {
                sift_r3_f2_build_use_range_out(leader, ptr::null_mut());
            }
        }
        let _ = sift_r3_f2_build_drop(leader, unwind, &mut eb);
        if live {
            sift_r3_par_cv_cancel_sleep();
            if !dsa.is_null() {
                sift_r3_par_dsa_detach(dsa);
            }
        }
        if entered {
            sift_r3_par_end(ldr);
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_workers`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_workers(p_0: *mut c_void, p_1: *mut c_void) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), 0, |out, eb| {
            sift_r3_f2_build_workers(p_0, p_1, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_f2_build_workers(
    heap: *mut c_void,
    info: *mut c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let mut req = 0;
        let mut blocks = 0u32;
        let mut tuples = 0.0f64;
        crate::guard::host_try(|eb| {
            sift_r3_par_workers_info_try(heap, info, &mut req, &mut blocks, &mut tuples, eb)
        })?;
        if req < 1 || blocks == 0 {
            *out = 0;
            return Ok(());
        }
        let grows = sift_r3_bs_granule_rows() as f64;
        *out = req.min(((tuples / grows) as c_int) - 1).max(0);
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_par`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_par(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: *mut c_void,
    p_3: *mut c_void,
    p_4: *mut CIndexBuildResult,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), false, |out, eb| {
            sift_r3_f2_build_par(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_f2_build_par(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    leader: *mut c_void,
    res: *mut CIndexBuildResult,
    out_ran: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let mut is_uniq = false;
        let mut is_conc = false;
        let mut nworkers = 0;
        sift_r3_bld_info_flags(info, &mut is_uniq, &mut is_conc, &mut nworkers);
        if nworkers < 1 {
            *out_ran = false;
            return Ok(());
        }
        let b = CBuildPtr(leader.cast());
        let staged = *b.ranges() > 1 || is_uniq;
        if staged {
            crate::guard::host_try(|eb| sift_r3_f2_build_fuse_begin(leader, eb))?;
        }
        let mut ldr: *mut CParLeader = ptr::null_mut();
        crate::guard::host_try(|eb| sift_r3_par_enter_try(is_conc, &mut ldr, eb))?;
        let mut sort = CSortCoordinateData {
            is_worker: true,
            _pad: [0; 3],
            n_participants: -1,
            sharedsort: ptr::null_mut(),
        };
        let mut phase = CParMember::default();
        let mut dsa: *mut c_void = ptr::null_mut();
        let mut live = false;
        let mut entered = true;

        let body = (|| -> Result<(), SiftError> {
            let lay = compute_layout(staged, leader, (*ldr).snapshot, nworkers)?;
            let drv = b.derived_ptr().cast::<u8>();
            let drv_snap = *drv.add(8).cast::<*mut c_void>();
            let probe_bytes = *drv.add(72).cast::<usize>();
            let mut setup_ok = false;
            crate::guard::host_try(|eb| {
                sift_r3_par_setup_try(
                    ldr,
                    nworkers,
                    lay.shared_size + probe_bytes,
                    lay.parts_size,
                    drv_snap,
                    &mut setup_ok,
                    eb,
                )
            })?;
            live = setup_ok;
            entered = setup_ok;
            let mut sh_ptr: *mut CF2BuildShared = ptr::null_mut();
            if live {
                sh_ptr = init_shared(
                    &*ldr, &lay, heap, index, is_conc, leader, nworkers, &mut sort,
                )?;
                sift_r3_par_barrier_join(&mut phase, (*sh_ptr).phase.as_mut_ptr(), (*ldr).pcxt);
                live = false;
                entered = false;
                let mut launched = false;
                crate::guard::host_try(|eb| {
                    sift_r3_par_launch_try(ldr, index, nworkers, &mut phase, &mut launched, eb)
                })?;
                live = launched;
                entered = launched;
            }
            if live {
                if lay.staged {
                    let seg = sift_r3_par_pcxt_seg((*ldr).pcxt);
                    crate::guard::host_try(|eb| {
                        sift_r3_par_dsa_attach_in_place_try(
                            sh_ptr.cast::<u8>().add(lay.dsa_offset).cast(),
                            seg,
                            &mut dsa,
                            eb,
                        )
                    })?;
                }
                let sh = &mut *sh_ptr;
                let ranged = sh.staged;
                let nlaunched = sift_r3_par_pcxt_nworkers((*ldr).pcxt);
                let np = nlaunched + 1;
                if ranged {
                    sift_r3_f2_build_share(leader, ptr::null_mut(), &mut sh.gens, ptr::null_mut());
                    sift_r3_f2_build_use_range_out(leader, range_out_of(sh_ptr));
                    crate::guard::host_try(|eb| {
                        sift_r3_f2_build_stage_begin(
                            leader,
                            true,
                            sh.direct_spill,
                            sh.est_stage_bytes,
                            0,
                            sh.nparticipants,
                            dsa,
                            sh.fileset.as_mut_ptr().cast(),
                            (*ldr).parts,
                            (&mut sh.pool_used as *mut AtomicU64).cast(),
                            sh.stage_stats.as_mut_ptr().cast(),
                            eb,
                        )
                    })?;
                } else {
                    let hand = (*ldr)
                        .parts
                        .cast::<CBuildHand>()
                        .add((sift_r3_par_worker_number() + 1) as usize);
                    sift_r3_f2_build_share(
                        leader,
                        hand,
                        &mut sh.gens,
                        sh.commit_lock.as_mut_ptr().cast(),
                    );
                }
                crate::guard::host_try(|eb| sift_r3_par_barrier_await_try(&mut phase, np, eb))?;
                if !ranged {
                    sift_r3_par_barrier_finish(&mut phase);
                }
                sift_r3_par_set_col_workers(nlaunched);
                let mut pscan = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    sift_r3_par_beginscan_parallel_try(heap, scan_of(sh_ptr), &mut pscan, eb)
                })?;
                let mut reltuples = 0.0f64;
                let sort_arg = if !sort.sharedsort.is_null() {
                    (&mut sort as *mut CSortCoordinateData).cast()
                } else {
                    ptr::null_mut()
                };
                crate::guard::host_try(|eb| {
                    sift_r3_f2_build_scan(leader, info, pscan, true, sort_arg, &mut reltuples, eb)
                })?;

                if ranged {
                    crate::guard::host_try(|eb| sift_r3_par_barrier_lead_try(&mut phase, eb))?;
                    if stage_check_unique_step(sh, leader)? {
                        crate::guard::host_try(|eb| sift_r3_par_barrier_lead_try(&mut phase, eb))?;
                    }
                    check_unique(leader, &mut sort, np)?;
                    sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_WRITE);
                    sift_r3_bld_progress_build_phase(c"spill_merge".as_ptr(), sh.range_count);
                    let fz =
                        leader_publish_codecs(sh, leader, (*ldr).parts.cast(), dsa, (*ldr).pcxt)?;
                    crate::guard::host_try(|eb| sift_r3_par_barrier_lead_try(&mut phase, eb))?;
                    sift_r3_par_barrier_finish(&mut phase);
                    stage_merge_and_note_tiny(sh, leader)?;
                    if !fz.is_null() {
                        let splits = sh_ptr
                            .cast::<u8>()
                            .add(sh.range_offset)
                            .cast::<CBuildRange>();
                        crate::guard::host_try(|eb| {
                            sift_r3_par_fuse_par_leader_try(
                                fz,
                                sh.fileset.as_mut_ptr(),
                                dsa,
                                splits,
                                range_out_of(sh_ptr),
                                sh.range_count,
                                is_conc,
                                eb,
                            )
                        })?;
                    }
                }
                crate::guard::host_try(|eb| sift_r3_par_wait_try(ldr, eb))?;
                if !ranged {
                    check_unique(leader, &mut sort, np)?;
                }
                sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_WRITE);
                sift_r3_bld_progress_build_phase(c"write".as_ptr(), 1);
                if ranged {
                    let mut any = false;
                    crate::guard::host_try(|eb| {
                        sift_r3_f2_build_commit_ranged(leader, &mut any, eb)
                    })?;
                    crate::guard::host_try(|eb| {
                        sift_r3_f2_build_fuse_end(leader, true, is_conc, eb)
                    })?;
                    if sh.fuse_dp != INVALID_DSA_POINTER {
                        crate::guard::host_try(|eb| {
                            sift_r3_par_fuse_par_cleanup_try(
                                sift_r3_bs_dsa_get_address(dsa, sh.fuse_dp),
                                dsa,
                                eb,
                            )
                        })?;
                        crate::guard::host_try(|eb| sift_r3_bs_dsa_free_try(dsa, sh.fuse_dp, eb))?;
                        sh.fuse_dp = INVALID_DSA_POINTER;
                    }
                    if sh.shared_codecs_dp != INVALID_DSA_POINTER {
                        crate::guard::host_try(|eb| {
                            sift_r3_bs_dsa_free_try(dsa, sh.shared_codecs_dp, eb)
                        })?;
                        sh.shared_codecs_dp = INVALID_DSA_POINTER;
                    }
                    sift_r3_f2_build_note_tiny(leader, sh.tiny);
                } else {
                    crate::guard::host_try(|eb| {
                        sift_r3_f2_build_commit_hands(leader, (*ldr).parts.cast(), np, eb)
                    })?;
                }
                sift_r3_st_progress_build_unit();
                (*res).heap_tuples = reltuples + sh.reltuples;
                (*res).index_tuples = sh.indexed as f64;
                sift_r3_par_merge_worker_batches(sh.worker_entity_batches);
                let total_pw = (sh.parts_written.load(Ordering::Relaxed) as i32)
                    + sift_r3_f2_build_parts_written(leader);
                sift_r3_bld_stats_set(
                    sh.stage_stats.as_ptr().cast(),
                    sh.range_count,
                    total_pw,
                    np - 1,
                );
            }
            Ok(())
        })();

        if let Err(e) = body {
            leader_end(ldr, &mut phase, leader, live, entered, staged, dsa, true);
            return Err(e);
        }
        leader_end(ldr, &mut phase, leader, live, entered, staged, dsa, false);
        *out_ran = live;
        Ok(())
    })
}

unsafe fn stage_check_unique_step(
    sh: &mut CF2BuildShared,
    bs: *mut c_void,
) -> Result<bool, SiftError> {
    // SAFETY: `bs` and `sh` are valid per caller contract.
    unsafe {
        let b = CBuildPtr(bs.cast());
        let mut uchecked = false;
        crate::guard::host_try(|eb| {
            sift_r3_bld_stage_check_unique_try(
                *b.stage(),
                bs,
                (&mut sh.unique_next as *mut AtomicU32).cast(),
                &mut uchecked,
                eb,
            )
        })?;
        Ok(uchecked)
    }
}

unsafe fn stage_merge_and_note_tiny(
    sh: &mut CF2BuildShared,
    bs: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `bs` and `sh` are valid per caller contract.
    unsafe {
        crate::guard::host_try(|eb| {
            sift_r3_f2_build_stage_merge(bs, (&mut sh.claims as *mut CStageClaims).cast(), eb)
        })?;
        if sift_r3_f2_build_tiny(bs) {
            sift_r3_par_spin_acquire(&mut sh.mutex);
            sh.tiny = true;
            sift_r3_par_spin_release(&mut sh.mutex);
        }
        Ok(())
    }
}

pub(super) unsafe fn worker_stage_ready(
    sh: &mut CF2BuildShared,
    bs: *mut c_void,
    phase: &mut CParMember,
) -> Result<bool, SiftError> {
    // SAFETY: `sh`, `bs`, `phase` are valid.
    unsafe {
        let mut ok = false;
        crate::guard::host_try(|eb| sift_r3_par_barrier_arrive_try(phase, &mut ok, eb))?;
        if !ok {
            return Ok(false);
        }
        if stage_check_unique_step(sh, bs)? {
            crate::guard::host_try(|eb| sift_r3_par_barrier_arrive_try(phase, &mut ok, eb))?;
            if !ok {
                return Ok(false);
            }
        }
        crate::guard::host_try(|eb| sift_r3_par_barrier_arrive_try(phase, &mut ok, eb))?;
        Ok(ok)
    }
}

pub(super) unsafe fn worker_end(
    w: &mut CParWorker,
    phase: &mut CParMember,
    bs: *mut c_void,
    dsa: *mut c_void,
    outer_b: u32,
    outer_bulk: u32,
    unwind: bool,
) {
    // SAFETY: called during normal completion or error unwind of `sift_r3_f2_build_worker`.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        sift_r3_par_cv_cancel_sleep();
        sift_r3_par_barrier_leave(phase);
        sift_r3_par_worker_clear_abort();
        let _ = sift_r3_f2_build_drop(bs, unwind, &mut eb);
        if !dsa.is_null() {
            sift_r3_par_dsa_detach(dsa);
        }
        let _ = sift_r3_f2_build_end(bs, &mut eb);
        sift_r3_par_worker_leave_globals(outer_b, outer_bulk);
        sift_r3_par_worker_end(w);
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rs_f2_build_worker`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_build_worker(p_0: *mut c_void, p_1: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_f2_build_worker(p_0, p_1, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_f2_build_worker(
    seg: *mut c_void,
    toc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let cx = sift_r3_mcxt_current();
        let mut w: CParWorker = core::mem::zeroed();
        crate::guard::host_try(|eb| sift_r3_par_worker_begin_try(&mut w, toc, eb))?;
        let sh_ptr = w.shared.cast::<CF2BuildShared>();
        let sh = &mut *sh_ptr;
        let ranged = sh.staged;
        let mut outer_b = 0u32;
        let mut outer_bulk = 0u32;
        sift_r3_par_worker_enter_globals(w.index, sh.file_private, &mut outer_b, &mut outer_bulk);
        let mut bs = ptr::null_mut();
        crate::guard::host_try(|eb| {
            sift_r3_f2_build_begin(w.heap, w.index, sh.nparticipants, &mut bs, eb)
        })?;
        sift_r3_par_worker_register_abort(bs);
        if w.restored {
            let drv = CBuildPtr(bs.cast()).derived_ptr().cast_mut().cast::<u8>();
            *drv.add(8).cast::<*mut c_void>() = w.snapshot;
            ptr::copy_nonoverlapping(sh.derived_stamps.as_ptr(), drv.add(16), 48);
            if sh.derived_probe_offset > 0 {
                *drv.add(64).cast::<*const u8>() = sh_ptr.cast::<u8>().add(sh.derived_probe_offset);
            }
            *drv.add(256).cast::<*mut c_void>() = cx;
        }

        let mut sort = CSortCoordinateData {
            is_worker: true,
            _pad: [0; 3],
            n_participants: -1,
            sharedsort: ptr::null_mut(),
        };
        let mut dsa: *mut c_void = ptr::null_mut();
        let mut phase = CParMember::default();

        let body = (|| -> Result<(), SiftError> {
            if ranged {
                let splits = sh_ptr
                    .cast::<u8>()
                    .add(sh.range_offset)
                    .cast::<CBuildRange>();
                sift_r3_f2_build_use_ranges(bs, splits, sh.range_count);
                sift_r3_f2_build_use_range_out(bs, range_out_of(sh_ptr));
                sift_r3_f2_build_share(bs, ptr::null_mut(), &mut sh.gens, ptr::null_mut());
                crate::guard::host_try(|eb| {
                    sift_r3_par_fileset_attach_try(sh.fileset.as_mut_ptr(), seg, eb)
                })?;
                sift_r3_par_tranche_register(sh.dsa_tranche, true);
                crate::guard::host_try(|eb| {
                    sift_r3_par_dsa_attach_in_place_try(
                        sh_ptr.cast::<u8>().add(sh.dsa_offset).cast(),
                        seg,
                        &mut dsa,
                        eb,
                    )
                })?;
                crate::guard::host_try(|eb| {
                    sift_r3_f2_build_stage_begin(
                        bs,
                        true,
                        sh.direct_spill,
                        sh.est_stage_bytes,
                        sift_r3_par_worker_number() + 1,
                        sh.nparticipants,
                        dsa,
                        sh.fileset.as_mut_ptr().cast(),
                        w.parts,
                        (&mut sh.pool_used as *mut AtomicU64).cast(),
                        sh.stage_stats.as_mut_ptr().cast(),
                        eb,
                    )
                })?;
            } else {
                sift_r3_par_tranche_register(sh.commit_tranche, false);
                let hand = w
                    .parts
                    .cast::<CBuildHand>()
                    .add((sift_r3_par_worker_number() + 1) as usize);
                sift_r3_f2_build_share(bs, hand, &mut sh.gens, sh.commit_lock.as_mut_ptr().cast());
            }
            if sh.sort_offset != 0 {
                sort.sharedsort = sh_ptr.cast::<u8>().add(sh.sort_offset).cast();
                crate::guard::host_try(|eb| {
                    sift_r3_par_tuplesort_attach_try(sort.sharedsort, seg, eb)
                })?;
            }
            sift_r3_par_barrier_join(&mut phase, sh.phase.as_mut_ptr(), ptr::null_mut());
            if !ranged {
                sift_r3_par_barrier_finish(&mut phase);
            }
            crate::guard::host_try(|eb| sift_r3_bld_gate_scan_try(eb))?;
            let mut pscan = ptr::null_mut();
            crate::guard::host_try(|eb| {
                sift_r3_par_beginscan_parallel_try(w.heap, scan_of(sh_ptr), &mut pscan, eb)
            })?;
            let sort_arg = if !sort.sharedsort.is_null() {
                (&mut sort as *mut CSortCoordinateData).cast()
            } else {
                ptr::null_mut()
            };
            let mut reltuples = 0.0f64;
            crate::guard::host_try(|eb| {
                sift_r3_f2_build_scan(bs, w.info, pscan, false, sort_arg, &mut reltuples, eb)
            })?;
            if ranged && worker_stage_ready(sh, bs, &mut phase)? {
                sift_r3_par_barrier_finish(&mut phase);
                worker_take_codecs(sh, bs, dsa)?;
                stage_merge_and_note_tiny(sh, bs)?;
                if sh.fuse_dp != INVALID_DSA_POINTER {
                    crate::guard::host_try(|eb| {
                        sift_r3_par_fuse_par_worker_try(
                            sift_r3_bs_dsa_get_address(dsa, sh.fuse_dp),
                            sh.fileset.as_mut_ptr(),
                            dsa,
                            eb,
                        )
                    })?;
                }
            }
            add_counts(
                sh,
                reltuples,
                sift_r3_f2_build_rows(bs),
                sift_r3_f2_build_parts_written(bs),
            );
            Ok(())
        })();

        if let Err(e) = body {
            worker_end(&mut w, &mut phase, bs, dsa, outer_b, outer_bulk, true);
            return Err(e);
        }
        worker_end(&mut w, &mut phase, bs, dsa, outer_b, outer_bulk, false);
        Ok(())
    })
}
