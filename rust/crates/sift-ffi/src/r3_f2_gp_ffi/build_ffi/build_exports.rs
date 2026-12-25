//! C-ABI exports for `build.rs`.

use super::*;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_part_gen(
    bs: *mut c_void,
    range: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        if (*b.stage()).is_null() || (*b_gens(b)).is_null() {
            *out = next_gen(b)?;
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        if (*b_range_gen_taken(b)).is_null() {
            let p = crate::r3_f2_gp_ffi::mcxt_alloc(b.cx(), *b.ranges() as usize, true)?;
            *b_range_gen_taken(b) = p.cast();
        }
        let slot = (*b_range_gen_taken(b)).add(range as usize);
        if *slot {
            let mut g = 0u64;
            check_host(
                sift_r3_bld_manifest_new_gen_try(b.index(), 1, &mut g, &mut eb),
                &eb,
            )?;
            *out = g;
            return Ok(());
        }
        *slot = true;
        *out = (**b_gens(b)).first + (range as u64);
        Ok(())
    })
}

pub extern "C" fn sift_r3_f2_build_budget(nparticipants: c_int, noperators: c_int) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        crate::c_host::sift_host_mem_budget_bytes(
            SIFT_BUDGET_MAINT_MEM as u8,
            nparticipants,
            noperators,
        ) as u64
            * 3
            / 4
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_begin(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: c_int,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            |out, eb| sift_r3_f2_build_begin(p_0, p_1, p_2, out, eb),
        )
    }
}

pub unsafe extern "C" fn sift_r3_f2_build_begin(
    heap: *mut c_void,
    index: *mut c_void,
    nparticipants: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let bs_raw = scope_alloc(8432, true)?.cast::<u8>();
        let b = CBuildPtr(bs_raw);
        let initial = scope_alloc(core::mem::size_of::<CBuildRange>(), true)?.cast::<CBuildRange>();
        (*initial).id = 1;
        *b.ranges() = 1;
        *b.splits() = initial;
        *b.field::<*mut c_void>(0) = heap;
        *b.field::<*mut c_void>(8) = index;
        *b.field::<*mut c_void>(328) = sift_r3_mcxt_current();
        let mut eb = SiftErrBuf::zeroed();
        let mut f: *const CF2Rel = ptr::null();
        check_host(sift_r3_bld_f2_rel_try(index, &mut f, &mut eb), &eb)?;
        *b.field::<*const CF2Rel>(16) = f;
        let spec = &*f2rel_spec(f);
        *b_keys_cover_order(b) =
            spec.nsort <= (SIFT_BOUND_COMPS as c_int) && spec_int_keys(spec) == spec.nsort;
        let mut rcx = ptr::null_mut();
        check_host(
            sift_r3_bld_small_allocset_try(
                b.cx(),
                c"sift f2 build row".as_ptr(),
                &mut rcx,
                &mut eb,
            ),
            &eb,
        )?;
        *b_rowcxt(b) = rcx;
        *b_cells(b) =
            scope_alloc(((*f).ncols as usize) * core::mem::size_of::<CCell>(), true)?.cast();
        *b_elem(b) = scope_alloc(((*f).ncols as usize) * 8, true)?.cast();
        let mut rb = ptr::null_mut();
        check_host(sift_r3_bs_rowbuf_new_try(spec, &mut rb, &mut eb), &eb)?;
        *b_rb(b) = rb;
        let mut runcx = ptr::null_mut();
        check_host(
            sift_r3_bs_allocset_create_try(
                b.cx(),
                c"sift f2 build run".as_ptr(),
                &mut runcx,
                &mut eb,
            ),
            &eb,
        )?;
        *b_runcx(b) = runcx;
        check_host(
            sift_r3_f2_build_refresh_budget(bs_raw.cast(), nparticipants, &mut eb),
            &eb,
        )?;
        *out = bs_raw.cast();
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_scan(
    bs: *mut c_void,
    info: *mut c_void,
    mut scan: *mut c_void,
    progress: bool,
    sort: *mut c_void,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let mut eb = SiftErrBuf::zeroed();
        let mut is_uniq = false;
        let mut is_conc = false;
        let mut workers = 0;
        sift_r3_bld_info_flags(info, &mut is_uniq, &mut is_conc, &mut workers);
        if progress && is_conc {
            check_host(
                sift_r3_bld_concurrent_scan_try(b.heap(), b.index(), scan, &mut scan, &mut eb),
                &eb,
            )?;
        }
        let mut needs_usort = false;
        check_host(
            crate::r3_f2_gp_ffi::build_ffi::sift_r3_bs_needs_unique_sort_try(
                bs,
                &mut needs_usort,
                &mut eb,
            ),
            &eb,
        )?;
        if !sort.is_null() || needs_usort {
            let mut u = ptr::null_mut();
            check_host(
                sift_r3_bld_unique_begin_try(
                    b.heap(),
                    b.index(),
                    *b.nparticipants(),
                    sort,
                    &mut u,
                    &mut eb,
                ),
                &eb,
            )?;
            *b_unique(b) = u;
        }
        let mut reltuples = 0.0f64;
        check_host(
            sift_r3_bld_table_index_scan_try(
                b.heap(),
                b.index(),
                info,
                progress,
                bs,
                scan,
                &mut reltuples,
                &mut eb,
            ),
            &eb,
        )?;
        if !(*b_unique(b)).is_null() {
            check_host(
                sift_r3_bld_unique_end_try(*b_unique(b), !sort.is_null(), &mut eb),
                &eb,
            )?;
        }
        *b_unique(b) = ptr::null_mut();
        sift_r3_bld_f2_progress_rows_flush(b_tick(b));
        if !(*b.stage()).is_null() {
            flush_stage_work(b)?;
            let rb_freed = sift_r3_p1_ctx_mem_allocated((**b_rb(b)).cx);
            sift_r3_bs_rowbuf_free(*b_rb(b));
            *b_rb(b) = ptr::null_mut();
            check_host(sift_r3_bs_shred_reset_keys_try(b.index(), &mut eb), &eb)?;
            sift_r3_p1_mem_release_os(rb_freed);
            check_host(
                sift_r3_f2_stage_scan_done((*b.stage()).cast(), &mut eb),
                &eb,
            )?;
            *out = reltuples;
            return Ok(());
        }
        if (*b_hand(b)).is_null() {
            sift_r3_bld_progress_build_phase(c"write".as_ptr(), 1);
        }
        write_run(b)?;
        if !(*b_hand(b)).is_null() {
            hand_over(b);
        } else {
            commit_written(b, false)?;
            crate::r3_f2_gp_ffi::build_ffi::stage_abi::sift_r3_st_progress_build_unit();
        }
        *out = reltuples;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_share(
    bs: *mut c_void,
    hand: *mut CBuildHand,
    gens: *mut CBuildGens,
    commit_lock: *mut c_void,
) {
    // SAFETY: `bs` is a valid `SiftF2Build`.
    unsafe {
        let b = CBuildPtr(bs.cast());
        *b_hand(b) = hand;
        *b_gens(b) = gens;
        *b_commit_lock(b) = commit_lock;
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_commit_hands(
    leader: *mut c_void,
    hands: *const CBuildHand,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(leader.cast());
        let all = scope_alloc(
            (n as usize) * SIFT_PARTLIST_CAP * core::mem::size_of::<CPartDesc>(),
            false,
        )?
        .cast::<CPartDesc>();
        let res = (|| -> Result<(), SiftError> {
            let mut nall = 0usize;
            for i in 0..n as usize {
                let h = &*hands.add(i);
                if (h.n as usize) > SIFT_PARTLIST_CAP {
                    return Err(corrupt_err(format!(
                        "parallel build participant {} left {} parts, more than a list holds",
                        i, h.n
                    )));
                }
                if h.n > 0 {
                    ptr::copy_nonoverlapping(h.parts.as_ptr(), all.add(nall), h.n as usize);
                    nall += h.n as usize;
                }
                *b_tiny(b) |= h.tiny;
            }
            commit_parts(b, all, nall as c_int)
        })();
        scope_free(all.cast());
        res
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_tiny(bs: *const c_void) -> bool {
    // SAFETY: `bs` is valid.
    unsafe { *b_tiny(CBuildPtr(bs.cast_mut().cast())) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_note_tiny(bs: *mut c_void, tiny: bool) {
    // SAFETY: `bs` is valid.
    unsafe {
        *b_tiny(CBuildPtr(bs.cast())) |= tiny;
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_rows(bs: *const c_void) -> u64 {
    // SAFETY: `bs` is valid.
    unsafe { *b_rows(CBuildPtr(bs.cast_mut().cast())) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_parts_written(bs: *const c_void) -> c_int {
    // SAFETY: `bs` is valid.
    unsafe { *CBuildPtr(bs.cast_mut().cast()).parts_written() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_end(bs: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let mut freed = *b.budget() as usize;
        sift_r3_bld_derived_view_end(b.derived_ptr().cast_mut());
        let mut eb = SiftErrBuf::zeroed();
        check_host(sift_r3_f2_build_stage_end(bs, &mut eb), &eb)?;
        if !(*b_rb(b)).is_null() {
            freed += sift_r3_p1_ctx_mem_allocated((**b_rb(b)).cx);
            sift_r3_bs_rowbuf_free(*b_rb(b));
        }
        if !(*b_runcx(b)).is_null() {
            freed += sift_r3_p1_ctx_mem_allocated(*b_runcx(b));
            sift_r3_rb_ctx_delete(*b_runcx(b));
        }
        if !(*b_rowcxt(b)).is_null() {
            sift_r3_rb_ctx_delete(*b_rowcxt(b));
        }
        sift_r3_p1_mem_release_os(freed);
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_forget_file`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_forget_file(p_0: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| sift_r3_f2_forget_file(p_0, eb))
    };
}

pub unsafe extern "C" fn sift_r3_f2_forget_file(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let mut eb = SiftErrBuf::zeroed();
        check_host(sift_r3_bld_forget_file_try(rel, &mut eb), &eb)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_ambuild(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    out_res: *mut *mut CIndexBuildResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let res_ptr = scope_alloc(core::mem::size_of::<CIndexBuildResult>(), true)?
            .cast::<CIndexBuildResult>();
        let cx = sift_r3_mcxt_current();
        let mut outer = 0u32;
        let mut start = 0i64;
        let mut choices = [0u8; 3];
        let mut eb = SiftErrBuf::zeroed();
        check_host(
            sift_r3_bld_ambuild_prelude_try(
                heap,
                index,
                info,
                &mut outer,
                &mut start,
                &mut choices,
                &mut eb,
            ),
            &eb,
        )?;

        let mut bs_raw: *mut c_void = ptr::null_mut();
        let body_res = (|| -> Result<(), SiftError> {
            let mut is_uniq = false;
            let mut is_conc = false;
            let mut workers = 0;
            sift_r3_bld_info_flags(info, &mut is_uniq, &mut is_conc, &mut workers);
            let budget = sift_r3_f2_build_budget(workers + 1, if is_uniq { 2 } else { 1 }) as usize;
            let mut plan: CColSample = core::mem::zeroed();
            let mut sample_cx = ptr::null_mut();
            check_host(
                sift_r3_bld_ambuild_setup_try(
                    heap,
                    index,
                    info,
                    &choices,
                    cx,
                    budget,
                    &mut plan,
                    &mut bs_raw,
                    &mut sample_cx,
                    &mut eb,
                ),
                &eb,
            )?;
            let b = CBuildPtr(bs_raw.cast());
            if plan.rows.is_null() && spec_int_keys(&*f2rel_spec(b.f())) > 0 {
                plan = build_sample_plan(heap, *b.budget() as usize, is_conc)?;
            }
            build_ranges(b, info, &plan)?;
            check_host(
                sift_r3_bld_ambuild_after_ranges_try(index, sample_cx, heap, &mut eb),
                &eb,
            )?;

            let mut ran_par = false;
            check_host(
                sift_r3_bld_par_run_try(heap, index, info, bs_raw, res_ptr, &mut ran_par, &mut eb),
                &eb,
            )?;
            if !ran_par {
                check_host(sift_r3_f2_build_refresh_budget(bs_raw, 1, &mut eb), &eb)?;
                if *b.ranges() > 1 || is_uniq {
                    let direct_spill = stage_direct_spill_impl(
                        *b_est_comp_bytes(b),
                        stage_pool_cap_impl(*b.budget() as usize),
                    );
                    check_host(
                        sift_r3_f2_build_stage_begin(
                            bs_raw,
                            false,
                            direct_spill,
                            *b_est_comp_bytes(b) as usize,
                            0,
                            1,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            b_stage_stats(b),
                            &mut eb,
                        ),
                        &eb,
                    )?;
                }
                check_host(sift_r3_bld_gate_scan_try(&mut eb), &eb)?;
                let mut htups = 0.0f64;
                check_host(
                    sift_r3_f2_build_scan(
                        bs_raw,
                        info,
                        ptr::null_mut(),
                        true,
                        ptr::null_mut(),
                        &mut htups,
                        &mut eb,
                    ),
                    &eb,
                )?;
                (*res_ptr).heap_tuples = htups;
                if !(*b.stage()).is_null() {
                    let p1 = sift_r3_f2_build_stage_p1_summary(bs_raw);
                    let mut uok = false;
                    check_host(
                        sift_r3_bld_stage_check_unique_try(
                            *b.stage(),
                            bs_raw,
                            ptr::null_mut(),
                            &mut uok,
                            &mut eb,
                        ),
                        &eb,
                    )?;
                    sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_WRITE);
                    let mut sc = ptr::null_mut();
                    let p1_arr = [p1
                        .cast::<crate::r3_f2_gp_ffi::p1_codecs_ffi::CP1WorkerSummary>()
                        .cast_const()];
                    check_host(
                        sift_r3_p1_build_shared_codecs(
                            b.f(),
                            SIFT_TIER_COLD_L2,
                            p1_arr.as_ptr(),
                            ptr::null(),
                            ptr::null(),
                            1,
                            &mut sc,
                            &mut eb,
                        ),
                        &eb,
                    )?;
                    sift_r3_f2_build_stage_set_shared_codecs(bs_raw, sc.cast());
                    check_host(sift_r3_f2_build_fuse_begin(bs_raw, &mut eb), &eb)?;
                    let mut fz_out = ptr::null_mut();
                    check_host(
                        sift_r3_f2_build_fuse_decide(bs_raw, sc.cast(), 1, &mut fz_out, &mut eb),
                        &eb,
                    )?;
                    sift_r3_bld_progress_build_phase(c"spill_merge".as_ptr(), *b.ranges());
                    check_host(
                        sift_r3_f2_build_stage_merge(bs_raw, ptr::null_mut(), &mut eb),
                        &eb,
                    )?;
                    sift_r3_bld_progress_build_phase(c"write".as_ptr(), 1);
                    let mut any = false;
                    check_host(
                        sift_r3_f2_build_commit_ranged(bs_raw, &mut any, &mut eb),
                        &eb,
                    )?;
                    crate::r3_f2_gp_ffi::build_ffi::stage_abi::sift_r3_st_progress_build_unit();
                    check_host(
                        sift_r3_f2_build_fuse_end(bs_raw, true, is_conc, &mut eb),
                        &eb,
                    )?;
                }
                sift_r3_bld_stats_set(b_stage_stats(b), *b.ranges(), *b.parts_written(), 0);
            }
            sift_r3_bld_progress_build_phase(c"publish".as_ptr(), 0);
            Ok(())
        })();

        if let Err(e) = body_res {
            sift_r3_bld_stats_on_error();
            serial_end(bs_raw.cast(), outer, true);
            return Err(e);
        }
        serial_end(bs_raw.cast(), outer, false);
        let b = CBuildPtr(bs_raw.cast());
        (*res_ptr).index_tuples += *b_rows(b) as f64;
        let tiny = *b_tiny(b);
        let fused = *b.scopes_fused();
        check_host(sift_r3_f2_build_end(bs_raw, &mut eb), &eb)?;
        check_host(
            sift_r3_bld_ambuild_epilogue_try(
                heap, index, info, res_ptr, start, &choices, tiny, fused, &mut eb,
            ),
            &eb,
        )?;
        *out_res = res_ptr;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe fn sift_r3_f2_ambuildempty(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let mut eb = SiftErrBuf::zeroed();
        check_host(sift_r3_bld_ambuildempty_try(index, &mut eb), &eb)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_build_budget(nparticipants: c_int, noperators: c_int) -> u64 {
    sift_r3_f2_build_budget(nparticipants, noperators)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_note_tiny(bs: *mut c_void, tiny: bool) {
    unsafe { sift_r3_f2_build_note_tiny(bs, tiny) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ambuild(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
) -> *mut CIndexBuildResult {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |res, eb| {
            sift_r3_f2_ambuild(heap, index, info, res, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ambuildempty(index: *mut c_void) {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| sift_r3_f2_ambuildempty(index, eb));
    }
}
