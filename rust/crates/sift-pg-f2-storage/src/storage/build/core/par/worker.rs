use super::*;
const EMPTY_MEMBER: CParMember = CParMember {
    b: ptr::null_mut(),
    pcxt: ptr::null_mut(),
    joined: false,
    next: ptr::null_mut(),
};
pub(super) unsafe fn check_unique(
    leader: *mut sift_abi::HostF2Build,
    sort: &mut CSortCoordinateData,
    nparticipants: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if sort.sharedsort.is_null() {
            return Ok(());
        }
        let b = CBuildPtr(leader.cast());
        sort.is_worker = false;
        sort.n_participants = nparticipants;
        let mut u = ptr::null_mut();
        sift_r3_bld_unique_begin_try(
            b.heap().cast(),
            b.index().cast(),
            1,
            core::ptr::from_mut(sort).cast(),
            &mut u,
        )?;
        sift_r3_bld_unique_end_try(u, false)
    }
}
pub(super) struct LeaderEndArgs<'a0> {
    pub(super) ldr: *mut CParLeader,
    pub(super) phase: &'a0 mut CParMember,
    pub(super) leader: *mut sift_abi::HostF2Build,
    pub(super) live: bool,
    pub(super) entered: bool,
    pub(super) ranged: bool,
    pub(super) dsa: *mut sift_abi::PgDsaArea,
    pub(super) unwind: bool,
}
pub(super) unsafe fn leader_end(
    LeaderEndArgs {
        ldr,
        phase,
        leader,
        live,
        entered,
        ranged,
        dsa,
        unwind,
    }: LeaderEndArgs<'_>,
) {
    unsafe {
        let mut eb = SiftErrBuf::default();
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
pub unsafe fn sift_r3_f2_build_workers(
    heap: *mut sift_abi::HostRel,
    info: *mut sift_abi::PgIndexInfo,
    out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_status(err, || unsafe {
        let (mut req, mut blocks, mut tuples) = (0, 0u32, 0.0f64);
        sift_r3_par_workers_info_try(heap, info, &mut req, &mut blocks, &mut tuples)?;
        if req < 1 || blocks == 0 {
            *out = 0;
            return Ok(());
        }
        let grows = sift_r3_bs_granule_rows() as f64;
        *out = req.min(((tuples / grows) as c_int) - 1).max(0);
        Ok(())
    })
}
pub unsafe fn sift_r3_f2_build_par(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    info: *mut sift_abi::PgIndexInfo,
    leader: *mut sift_abi::HostF2Build,
    res: *mut CIndexBuildResult,
    out_ran: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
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
            crate::guard::call_host(|eb| sift_r3_f2_build_fuse_begin(leader, eb))?;
        }
        let ldr = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_par_enter_try(is_conc, output, eb)
        })?;
        let mut sort = CSortCoordinateData {
            is_worker: true,
            _pad: [0; 3],
            n_participants: -1,
            sharedsort: ptr::null_mut(),
        };
        let mut phase = EMPTY_MEMBER;
        let mut dsa: *mut sift_abi::PgDsaArea = ptr::null_mut();
        let mut live = false;
        let mut entered = true;
        let body = (|| -> Result<(), SiftError> {
            let lay = compute_layout(staged, leader, (*ldr).snapshot, nworkers)?;
            let drv = b.derived_ptr().cast::<u8>();
            let drv_snap = *drv.add(8).cast::<*mut c_void>();
            let probe_bytes = *drv.add(72).cast::<usize>();
            let mut setup_ok = false;
            sift_r3_par_setup_try(
                ldr,
                nworkers,
                lay.shared_size + probe_bytes,
                lay.parts_size,
                drv_snap.cast(),
                &mut setup_ok,
            )?;
            live = setup_ok;
            entered = setup_ok;
            let mut sh_ptr: *mut CF2BuildShared = ptr::null_mut();
            if live {
                sh_ptr = init_shared(InitSharedArgs {
                    ldr: &*ldr,
                    lay: &lay,
                    heap,
                    index,
                    concurrent: is_conc,
                    leader,
                    nworkers,
                    sort: &mut sort,
                })?;
                sift_r3_par_barrier_join(
                    &mut phase,
                    (*sh_ptr).phase.as_mut_ptr(),
                    (*ldr).pcxt.cast(),
                );
                live = false;
                entered = false;
                let mut launched = false;
                sift_r3_par_launch_try(ldr, index, nworkers, &mut phase, &mut launched)?;
                live = launched;
                entered = launched;
            }
            if live {
                if lay.staged {
                    let seg = sift_r3_par_pcxt_seg((*ldr).pcxt);
                    sift_r3_par_dsa_attach_in_place_try(
                        sh_ptr.byte_add(lay.dsa_offset).cast(),
                        seg,
                        &mut dsa,
                    )?;
                }
                let sh = &mut *sh_ptr;
                let ranged = sh.staged;
                let nlaunched = sift_r3_par_pcxt_nworkers((*ldr).pcxt);
                let np = nlaunched + 1;
                if ranged {
                    sift_r3_f2_build_share(leader, ptr::null_mut(), &mut sh.gens, ptr::null_mut());
                    sift_r3_f2_build_use_range_out(leader, range_out_of(sh_ptr));
                    crate::guard::call_host(|eb| {
                        sift_r3_f2_build_stage_begin(SiftR3F2BuildStageBeginArgs {
                            bs: leader,
                            parallel: true,
                            direct_spill: sh.direct_spill,
                            est_stage_bytes: sh.est_stage_bytes,
                            worker_id: 0,
                            nparticipants: sh.nparticipants,
                            dsa,
                            fileset: sh.fileset.as_mut_ptr().cast(),
                            slots: (*ldr).parts,
                            shared_pool_used: (&raw mut sh.pool_used).cast(),
                            stats: sh.stage_stats.as_mut_ptr().cast(),
                            err: eb,
                        })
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
                sift_r3_par_barrier_await_try(&mut phase, np)?;
                if !ranged {
                    sift_r3_par_barrier_finish(&mut phase);
                }
                sift_r3_par_set_col_workers(nlaunched);
                let mut pscan = ptr::null_mut();
                sift_r3_par_beginscan_parallel_try(heap, scan_of(sh_ptr), &mut pscan)?;
                let mut reltuples = 0.0f64;
                let sort_arg = if !sort.sharedsort.is_null() {
                    (&raw mut sort).cast()
                } else {
                    ptr::null_mut()
                };
                sift_pg_base::host_result!(sift_r3_f2_build_scan(
                    leader,
                    info,
                    pscan.cast(),
                    true,
                    sort_arg,
                    &mut reltuples
                ))?;
                if ranged {
                    sift_r3_par_barrier_lead_try(&mut phase)?;
                    if stage_check_unique_step(sh, leader)? {
                        sift_r3_par_barrier_lead_try(&mut phase)?;
                    }
                    check_unique(leader, &mut sort, np)?;
                    sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_WRITE);
                    sift_r3_bld_progress_build_phase(c"spill_merge".as_ptr(), sh.range_count);
                    let fz =
                        leader_publish_codecs(sh, leader, (*ldr).parts.cast(), dsa, (*ldr).pcxt)?;
                    sift_r3_par_barrier_lead_try(&mut phase)?;
                    sift_r3_par_barrier_finish(&mut phase);
                    stage_merge_and_note_tiny(sh, leader)?;
                    if !fz.is_null() {
                        let splits = sh_ptr.byte_add(sh.range_offset).cast::<CBuildRange>();
                        sift_r3_par_fuse_par_leader_try(
                            fz,
                            sh.fileset.as_mut_ptr(),
                            dsa,
                            splits,
                            range_out_of(sh_ptr),
                            sh.range_count,
                            is_conc,
                        )?;
                    }
                }
                crate::guard::call_host(|eb| sift_r3_par_wait_try(ldr, eb))?;
                if !ranged {
                    check_unique(leader, &mut sort, np)?;
                }
                sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_WRITE);
                sift_r3_bld_progress_build_phase(c"write".as_ptr(), 1);
                if ranged {
                    let _any = sift_pg_base::guard::host_out(false, |output, eb| {
                        sift_r3_f2_build_commit_ranged(leader, output, eb)
                    })?;
                    crate::guard::call_host(|eb| {
                        sift_r3_f2_build_fuse_end(leader, true, is_conc, eb)
                    })?;
                    if sh.fuse_dp != INVALID_DSA_POINTER {
                        sift_r3_par_fuse_par_cleanup_try(
                            sift_r3_bs_dsa_get_address(dsa, sh.fuse_dp),
                            dsa,
                        )?;
                        crate::guard::call_host(|eb| sift_r3_bs_dsa_free_try(dsa, sh.fuse_dp, eb))?;
                        sh.fuse_dp = INVALID_DSA_POINTER;
                    }
                    if sh.shared_codecs_dp != INVALID_DSA_POINTER {
                        crate::guard::call_host(|eb| {
                            sift_r3_bs_dsa_free_try(dsa, sh.shared_codecs_dp, eb)
                        })?;
                        sh.shared_codecs_dp = INVALID_DSA_POINTER;
                    }
                    sift_r3_f2_build_note_tiny(leader, sh.tiny);
                } else {
                    sift_pg_base::host_result!(sift_r3_f2_build_commit_hands(
                        leader,
                        (*ldr).parts.cast(),
                        np
                    ))?;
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
            leader_end(LeaderEndArgs {
                ldr,
                phase: &mut phase,
                leader,
                live,
                entered,
                ranged: staged,
                dsa,
                unwind: true,
            });
            return Err(e);
        }
        leader_end(LeaderEndArgs {
            ldr,
            phase: &mut phase,
            leader,
            live,
            entered,
            ranged: staged,
            dsa,
            unwind: false,
        });
        *out_ran = live;
        Ok(())
    })
}
unsafe fn stage_check_unique_step(
    sh: &mut CF2BuildShared,
    bs: *mut sift_abi::HostF2Build,
) -> Result<bool, SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        let mut uchecked = false;
        sift_r3_bld_stage_check_unique_try(
            *b.stage(),
            bs,
            (&raw mut sh.unique_next).cast(),
            &mut uchecked,
        )?;
        Ok(uchecked)
    }
}
unsafe fn stage_merge_and_note_tiny(
    sh: &mut CF2BuildShared,
    bs: *mut sift_abi::HostF2Build,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_r3_f2_build_stage_merge(
            bs,
            (&raw mut sh.claims).cast()
        ))?;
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
    bs: *mut sift_abi::HostF2Build,
    phase: &mut CParMember,
) -> Result<bool, SiftError> {
    unsafe {
        let mut ok = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_par_barrier_arrive_try(phase, output, eb)
        })?;
        if !ok {
            return Ok(false);
        }
        if stage_check_unique_step(sh, bs)? {
            crate::guard::call_host(|eb| sift_r3_par_barrier_arrive_try(phase, &mut ok, eb))?;
            if !ok {
                return Ok(false);
            }
        }
        crate::guard::call_host(|eb| sift_r3_par_barrier_arrive_try(phase, &mut ok, eb))?;
        Ok(ok)
    }
}
pub(super) unsafe fn worker_end(
    w: &mut CParWorker,
    phase: &mut CParMember,
    bs: *mut sift_abi::HostF2Build,
    dsa: *mut sift_abi::PgDsaArea,
    outer_b: u32,
    outer_bulk: u32,
    unwind: bool,
) {
    unsafe {
        let mut eb = SiftErrBuf::default();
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_build_worker(
    p_0: *mut sift_abi::handles::DsmSegment,
    p_1: *mut c_void,
) {
    unsafe {
        crate::f2::storage::common::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_f2_build_worker(p_0.cast(), p_1, eb)
        })
    };
}
pub unsafe fn sift_r3_f2_build_worker(
    seg: *mut c_void,
    toc: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_status(err, || unsafe {
        let cx = sift_r3_mcxt_current();
        let mut w: CParWorker =
            sift_pg_base::guard::host_out(core::mem::zeroed(), |output, eb| {
                sift_r3_par_worker_begin_try(output, toc, eb)
            })?;
        let sh_ptr = w.shared.cast::<CF2BuildShared>();
        let sh = &mut *sh_ptr;
        let ranged = sh.staged;
        let (mut outer_b, mut outer_bulk) = (0u32, 0u32);
        sift_r3_par_worker_enter_globals(w.index, sh.file_private, &mut outer_b, &mut outer_bulk);
        let bs = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_f2_build_begin(w.heap, w.index, sh.nparticipants, output, eb)
        })?;
        sift_r3_par_worker_register_abort(bs);
        if w.restored {
            let drv = CBuildPtr(bs.cast()).derived_ptr().cast_mut().cast::<u8>();
            *drv.add(8).cast::<*mut c_void>() = w.snapshot.cast();
            ptr::copy_nonoverlapping(sh.derived_stamps.as_ptr(), drv.add(16), 48);
            if sh.derived_probe_offset > 0 {
                *drv.add(64).cast::<*const u8>() = sh_ptr.cast::<u8>().add(sh.derived_probe_offset);
            }
            *drv.add(256).cast::<*mut c_void>() = cx.cast();
        }
        let mut sort = CSortCoordinateData {
            is_worker: true,
            _pad: [0; 3],
            n_participants: -1,
            sharedsort: ptr::null_mut(),
        };
        let (mut dsa, mut phase) = (ptr::null_mut(), EMPTY_MEMBER);
        let body = (|| -> Result<(), SiftError> {
            if ranged {
                let splits = sh_ptr.byte_add(sh.range_offset).cast::<CBuildRange>();
                sift_r3_f2_build_use_ranges(bs, splits, sh.range_count);
                sift_r3_f2_build_use_range_out(bs, range_out_of(sh_ptr));
                sift_r3_f2_build_share(bs, ptr::null_mut(), &mut sh.gens, ptr::null_mut());
                sift_r3_par_fileset_attach_try(sh.fileset.as_mut_ptr(), seg)?;
                sift_r3_par_tranche_register(sh.dsa_tranche, true);
                sift_r3_par_dsa_attach_in_place_try(
                    sh_ptr.byte_add(sh.dsa_offset).cast(),
                    seg,
                    &mut dsa,
                )?;
                crate::guard::call_host(|eb| {
                    sift_r3_f2_build_stage_begin(SiftR3F2BuildStageBeginArgs {
                        bs,
                        parallel: true,
                        direct_spill: sh.direct_spill,
                        est_stage_bytes: sh.est_stage_bytes,
                        worker_id: sift_r3_par_worker_number() + 1,
                        nparticipants: sh.nparticipants,
                        dsa,
                        fileset: sh.fileset.as_mut_ptr().cast(),
                        slots: w.parts,
                        shared_pool_used: (&raw mut sh.pool_used).cast(),
                        stats: sh.stage_stats.as_mut_ptr().cast(),
                        err: eb,
                    })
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
                sort.sharedsort = sh_ptr.byte_add(sh.sort_offset).cast();
                sift_r3_par_tuplesort_attach_try(sort.sharedsort, seg)?;
            }
            sift_r3_par_barrier_join(&mut phase, sh.phase.as_mut_ptr(), ptr::null_mut());
            if !ranged {
                sift_r3_par_barrier_finish(&mut phase);
            }
            crate::guard::call_host(|eb| sift_r3_bld_gate_scan_try(eb))?;
            let mut pscan = ptr::null_mut();
            sift_r3_par_beginscan_parallel_try(w.heap, scan_of(sh_ptr), &mut pscan)?;
            let sort_arg = if !sort.sharedsort.is_null() {
                (&raw mut sort).cast()
            } else {
                ptr::null_mut()
            };
            let reltuples = sift_pg_base::guard::host_out(0.0f64, |output, eb| {
                sift_r3_f2_build_scan(bs, w.info, pscan.cast(), false, sort_arg, output, eb)
            })?;
            if ranged && worker_stage_ready(sh, bs, &mut phase)? {
                sift_r3_par_barrier_finish(&mut phase);
                worker_take_codecs(sh, bs, dsa)?;
                stage_merge_and_note_tiny(sh, bs)?;
                if sh.fuse_dp != INVALID_DSA_POINTER {
                    sift_r3_par_fuse_par_worker_try(
                        sift_r3_bs_dsa_get_address(dsa, sh.fuse_dp),
                        sh.fileset.as_mut_ptr(),
                        dsa,
                    )?;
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
