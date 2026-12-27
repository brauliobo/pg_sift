use super::*;

/// FFI entrypoint for `sift_sbld_unspill`.
///
/// # Safety
/// `b`, `k`, `sec`, and `nodes` must be valid.
pub unsafe fn sift_rs_f2a_sbld_unspill(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    sec: *const SiftScopeSectionC,
    nodes: *const SiftScopeSectionC,
    nnodes: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and reads build view + spec.
    let (v, sp) = unsafe {
        sift_f2a_bld_phase_visit(0);
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp)
    };
    loop {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { (*k).spill_file } < 0 {
            break;
        }
        // SAFETY: checks interrupts.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        // SAFETY: unspills one month frame.
        crate::try_status!(unsafe { unspill_months(&v, &sp, k, err) });
        // SAFETY: cuts time runs if needed.
        crate::try_status!(unsafe { sift_rs_f2a_sbld_time_cut(b, k, false, err) });
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let spill_arr = unsafe { (*k).spill_arrival };
    for j in 0..nnodes {
        let mut node = MaybeUninit::<NodeRecC>::zeroed();
        // SAFETY: reads `NodeRec` `j`.
        crate::try_status!(unsafe { sbld_node_at(nodes, j, node.assume_init_mut(), err) });
        // SAFETY: initialized by `sbld_node_at`.
        let node = unsafe { node.assume_init() };
        if node.first_arrival >= spill_arr {
            continue;
        }
        // SAFETY: checks interrupts.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        // SAFETY: reads spilled node days into `k`.
        let excl_days = unsafe {
            if (*k).excl.is_null() {
                ptr::null_mut()
            } else {
                &mut (*(*k).excl).days as *mut SiftScopeDayTableC
            }
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            read_spill_node_days(sec, &node, &mut (*k).l2_days, excl_days, err)
        });
        // SAFETY: cuts time runs if needed.
        crate::try_status!(unsafe { sift_rs_f2a_sbld_time_cut(b, k, false, err) });
    }
    SiftStatus::Ok
}

unsafe fn spill_l2_months(
    v: &SiftBuildViewC,
    k: *mut KeyAccC,
    bytes_out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `k` is valid.
    let kr = unsafe { &mut *k };
    let nexcl_months = if !kr.excl.is_null() {
        // SAFETY: `kr.excl` is non-null.
        unsafe { (*kr.excl).months.n }
    } else {
        0
    };
    let mut h = SpillHead {
        prev_file: kr.spill_file,
        prev_off: kr.spill_off,
        nmonths: kr.l2_months.n,
        nexcl_months,
        raw_bytes: 0,
        comp_bytes: 0,
    };
    let ntotal = (h.nmonths as usize) + (h.nexcl_months as usize);
    // SAFETY: sorts month tables before serialization.
    unsafe {
        sift_smonth_sort(&kr.l2_months);
        if h.nexcl_months > 0 {
            sift_smonth_sort(&(*kr.excl).months);
        }
    }
    let mut cubes = StringInfoDataC::default();
    // SAFETY: initializes StringInfo.
    unsafe { strinfo_init(&mut cubes) };
    let mut dir = vec![0u32; ntotal * 2];
    let mut status = SiftStatus::Ok;
    for i in 0..(h.nmonths as usize) {
        let from = cubes.len as u32;
        // SAFETY: `i < kr.l2_months.n`.
        let entry = unsafe { &*kr.l2_months.e.add(i) };
        // SAFETY: writes month cube `i`.
        status = unsafe {
            sift_rs_f2a_scube_write(ptr::from_mut(&mut cubes).cast::<c_void>(), &entry.cube, err)
        };
        if !status.is_ok() {
            break;
        }
        dir[2 * i] = entry.month_id as u32;
        dir[2 * i + 1] = (cubes.len as u32) - from;
    }
    if status.is_ok() {
        for i in 0..(h.nexcl_months as usize) {
            let from = cubes.len as u32;
            let idx = (h.nmonths as usize) + i;
            // SAFETY: `kr.excl` is non-null and `i < nexcl_months`.
            let entry = unsafe { &*(*kr.excl).months.e.add(i) };
            // SAFETY: writes excluded month cube `i`.
            status = unsafe {
                sift_rs_f2a_scube_write(
                    ptr::from_mut(&mut cubes).cast::<c_void>(),
                    &entry.cube,
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
            dir[2 * idx] = entry.month_id as u32;
            dir[2 * idx + 1] = (cubes.len as u32) - from;
        }
    }
    if status.is_ok() {
        h.raw_bytes = cubes.len as u32;
        // SAFETY: opens `v.spills` pool on first spill.
        if !unsafe { *v.spills_open } {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let lim = unsafe { (*v.l1pool).limit }.max(u64::from(SIFT_SCOPE_SPILL_BLK) * 2);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe {
                sift_rs_f2a_scpool_init_blk(
                    v.spills,
                    v.run_cx,
                    lim,
                    SIFT_SCOPE_SPILL_BLK,
                    SIFT_SCOPE_SPILL_SLOTS,
                    err,
                )
            };
            if status.is_ok() {
                // SAFETY: marks `spills_open`.
                unsafe { *v.spills_open = true };
            }
        }
    }
    let mut head_len = 0usize;
    if status.is_ok() {
        kr.spill_file = 0;
        // SAFETY: reads `v.spills.len`.
        kr.spill_off = unsafe { (*v.spills).len } as i64;
        // SAFETY: writes spill header, dir, and body.
        status = unsafe { spill_head_write(v.spills, &h, &mut head_len, err) };
    }
    if status.is_ok() && !dir.is_empty() {
        // SAFETY: appends directory.
        status = unsafe {
            sift_rs_f2a_scpool_append(
                v.spills,
                dir.as_ptr().cast::<c_void>(),
                (ntotal * 2 * 4) as u64,
                err,
            )
        };
    }
    if status.is_ok() && cubes.len > 0 {
        // SAFETY: appends cube bytes.
        status = unsafe {
            sift_rs_f2a_scpool_append(v.spills, cubes.data.cast::<c_void>(), cubes.len as u64, err)
        };
    }
    if status.is_ok() {
        kr.spill_arrival = kr.first_arrival;
        *bytes_out = head_len + ntotal * 2 * 4 + (cubes.len as usize);
    }
    // SAFETY: frees StringInfo buffer.
    unsafe { pfree(cubes.data) };
    status
}

unsafe fn drop_l2(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks whether L2 months must be spilled.
    let track = unsafe { sbld_track_pcontrib(v, sp) };
    let spill = sbld_l1_meas_only(sp) || track;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if track && unsafe { (*k).open_part_id != 0 } {
        // SAFETY: flushes open partition contribution.
        crate::try_status!(unsafe { sift_rs_f2a_sbld_pcontrib_flush_key(b, k, err) });
    }
    let spill_bytes = if spill {
        let mut n = 0usize;
        // SAFETY: spills L2 months.
        crate::try_status!(unsafe { spill_l2_months(v, k, &mut n, err) });
        n
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*k).est_l2m }
    };
    // SAFETY: updates stats and frees L2 month/day tables.
    unsafe {
        *v.stats_core.add(ST_L2_SPILLS) += 1;
        *v.stats_core.add(ST_L2_SPILL_BYTES) += spill_bytes as u64;
        (*k).l2_from_l1 = !spill;
        sift_smonth_free(&mut (*k).l2_months);
        sift_sday_free(&mut (*k).l2_days);
        if !(*k).excl.is_null() {
            sift_smonth_free(&mut (*(*k).excl).months);
            sift_sday_free(&mut (*(*k).excl).days);
        }
        sift_rs_f2a_sbld_account(b, k, err)
    }
}

/// FFI entrypoint for `sift_sbld_drop_l2_run`.
///
/// # Safety
/// `b` and `k` must be valid.
pub unsafe fn sift_rs_f2a_sbld_drop_l2_run(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view and spec.
    let (v, sp) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp)
    };
    // SAFETY: checks whether L2 months must be spilled vs rebuilt from L1.
    let spill = unsafe { sbld_track_pcontrib(&v, &sp) }
        || (sbld_l1_meas_only(&sp)
            && (shape_needs_pcontrib(&sp.shape) || unsafe { (*k).spill_file >= 0 }));
    if spill {
        let mut _n = 0usize;
        // SAFETY: spills L2 months.
        crate::try_status!(unsafe { spill_l2_months(&v, k, &mut _n, err) });
    } else {
        // SAFETY: marks rebuild from L1.
        unsafe { (*k).l2_from_l1 = true };
    }
    // SAFETY: frees L2 month/day tables.
    unsafe {
        sift_smonth_free(&mut (*k).l2_months);
        sift_sday_free(&mut (*k).l2_days);
        if !(*k).excl.is_null() {
            sift_smonth_free(&mut (*(*k).excl).months);
            sift_sday_free(&mut (*(*k).excl).days);
        }
    }
    SiftStatus::Ok
}

unsafe fn take_evict_key(
    v: &SiftBuildViewC,
    idx: u32,
    did_out: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<Option<*mut KeyAccC>, SiftStatus> {
    if idx == u32::MAX {
        *did_out = false;
        return Ok(None);
    }
    // SAFETY: checks interrupts before evicting key `idx`.
    crate::check_status(unsafe { sift_host_check_interrupts(err) })?;
    // SAFETY: `idx` is a valid key index in `*v.keys_ptr`.
    Ok(Some(unsafe { *(*v.keys_ptr).add(idx as usize) }))
}

unsafe fn drop_largest_l2(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    did_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries top of `l2m_heap`.
    let idx = unsafe { sift_mheap_top(v.l2m_heap) };
    // SAFETY: resolves key `idx` after checking interrupts.
    let Some(k) = (match unsafe { take_evict_key(v, idx, did_out, err) } {
        Ok(v) => v,
        Err(st) => return st,
    }) else {
        return SiftStatus::Ok;
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let st = unsafe { drop_l2(b, v, sp, k, err) };
    if st.is_ok() {
        *did_out = true;
    }
    st
}

unsafe fn flush_largest_open(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    did_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries `open`, falling back to `open_small`.
    let mut idx = unsafe { sift_mheap_top(v.open) };
    if idx == u32::MAX {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        idx = unsafe { sift_mheap_top(v.open_small) };
    }
    // SAFETY: resolves key `idx` after checking interrupts.
    let Some(k) = (match unsafe { take_evict_key(v, idx, did_out, err) } {
        Ok(v) => v,
        Err(st) => return st,
    }) else {
        return SiftStatus::Ok;
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    crate::try_status!(unsafe { sift_rs_f2a_sbld_flush_l1(b, k, true, err) });
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    crate::try_status!(unsafe { sift_rs_f2a_sbld_account(b, k, err) });
    // SAFETY: bumps eviction counters.
    unsafe {
        *v.stats_core.add(ST_EVICTIONS) += 1;
        *v.evictions += 1;
    }
    *did_out = true;
    SiftStatus::Ok
}

#[inline]
unsafe fn evict_room(v: &SiftBuildViewC) -> usize {
    // SAFETY: reads `acc_room`, `live`, `open_live`, `l2m_live`.
    let (acc, live, open_live, l2m_live) =
        unsafe { (*v.acc_room, *v.live, *v.open_live, *v.l2m_live) };
    let base = live.saturating_sub(open_live).saturating_sub(l2m_live);
    ((acc * 3) / 4).min(acc.saturating_sub(base).max(acc / 4))
}

#[inline]
unsafe fn l2_can_drop(v: &SiftBuildViewC, sp: &SiftBuildSpecSnapC) -> bool {
    // SAFETY: checks `temp_file_limit` and spill requirements.
    !(unsafe { sift_f2a_temp_file_limit() } == 0
        && (sbld_l1_meas_only(sp) || unsafe { sbld_track_pcontrib(v, sp) }))
}

unsafe fn fit_l2(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    room: usize,
    dropped_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *dropped_out = false;
    // SAFETY: reads `open_live` and `l2m_live`.
    let (open_live, l2m_live) = unsafe { (*v.open_live, *v.l2m_live) };
    let left = room.saturating_sub(open_live);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { l2_can_drop(v, sp) } || l2m_live <= left {
        return SiftStatus::Ok;
    }
    loop {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *v.l2m_live } <= (left * 3) / 4 {
            break;
        }
        let mut did = false;
        // SAFETY: drops largest L2 key.
        crate::try_status!(unsafe { drop_largest_l2(b, v, sp, &mut did, err) });
        if !did {
            break;
        }
        *dropped_out = true;
    }
    SiftStatus::Ok
}

#[inline]
const fn evict_slack(limit: usize) -> usize {
    limit / 4
}

#[inline]
const fn evict_admit(room: usize) -> usize {
    (room / 5) * 4
}

#[inline]
unsafe fn acc_limit_floor(v: &SiftBuildViewC) -> usize {
    // SAFETY: `v.env_cap` is valid.
    (unsafe { *v.env_cap } / 2).min(512 * 1024)
}

unsafe fn envelope_room(b: *const crate::cube::abi::RustScopeBuild, used: usize) -> usize {
    let mut env_used = 0usize;
    let mut env_budget = 0usize;
    let mut env_soft = 0usize;
    // SAFETY: reads envelope memory stats.
    if !unsafe { sift_f2a_bld_env_info(b, &mut env_used, &mut env_budget, &mut env_soft) } {
        return usize::MAX;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let limit = if unsafe { sift_f2a_temp_file_limit() } == 0 {
        env_budget
    } else {
        env_soft
    };
    let outside = env_used.saturating_sub(used);
    limit.saturating_sub(outside)
}

/// FFI entrypoint for `sift_sbld_room`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_rs_f2a_sbld_room(
    b: *mut crate::cube::abi::RustScopeBuild,
    used: usize,
) -> usize {
    // SAFETY: reads `budget` and envelope room.
    let v = unsafe { bld_view(b) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { (*v.budget).min(envelope_room(b, used)) }
}

/// FFI entrypoint for `sift_sbld_measure`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_rs_f2a_sbld_measure(b: *mut crate::cube::abi::RustScopeBuild) {
    // SAFETY: reads build memory contexts and envelope stats.
    unsafe {
        let v = bld_view(b);
        let used = sift_f2a_bld_mem_used(b);
        let acc = sift_f2a_mcxt_mem_allocated(v.acc_cx, true);
        let gran = sift_f2a_mcxt_mem_allocated(v.gran_cx, true);
        *v.gran_peak = (*v.gran_peak).max(gran);
        let held = used.saturating_sub(acc).saturating_sub(gran) + *v.gran_peak;
        let room = envelope_room(b, used);
        let budget = *v.budget;
        let share = budget
            .saturating_sub(held)
            .min(evict_admit(room.saturating_sub(held)));
        let eff = if sift_f2a_bld_mem_pressure_ok(b) {
            share
        } else {
            share / 2
        };
        *v.env_cap = budget.min(room);
        let floor = acc_limit_floor(&v);
        *v.acc_limit = eff.max(floor);
        let live = *v.live;
        *v.acc_room = if live > 0 && acc > live && acc >= floor {
            (((*v.acc_limit as f64) * (live as f64) / (acc as f64)) as usize).max(floor)
        } else {
            *v.acc_limit
        };
        sift_f2a_bld_progress_mem(
            used as u64,
            budget as u64,
            *v.stats_core.add(ST_RUNS) + *v.stats_core.add(ST_L2_SPILLS),
        );
    }
}

/// FFI entrypoint for `sift_sbld_over_budget`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_rs_f2a_sbld_over_budget(b: *const crate::cube::abi::RustScopeBuild) -> bool {
    // SAFETY: reads `acc_cx` and `mcxt` allocation totals.
    unsafe {
        let v = bld_view(b.cast_mut());
        let sp = bld_spec(&v);
        let acc = sift_f2a_mcxt_mem_allocated(v.acc_cx, true);
        let total = sift_f2a_mcxt_mem_allocated(v.mcxt, true);
        acc >= *v.acc_limit || (total >= sbld_hard_cap(b, &v, &sp) && acc >= acc_limit_floor(&v))
    }
}

/// FFI entrypoint for `sift_sbld_enforce_budget`.
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_rs_f2a_sbld_enforce_budget(
    b: *mut crate::cube::abi::RustScopeBuild,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: measures memory and cuts/evicts if needed.
    unsafe {
        sift_rs_f2a_sbld_measure(b);
        if sift_rs_f2a_sbld_runs_allowed(b) {
            sift_rs_f2a_sbld_cut_if_full(b, err)
        } else {
            let mut _over = false;
            sift_rs_f2a_sbld_evict_if_over(b, &mut _over, err)
        }
    }
}

unsafe fn cut_frees(b: *const crate::cube::abi::RustScopeBuild, v: &SiftBuildViewC) -> bool {
    // SAFETY: checks if base state alone fills `acc_room`.
    unsafe {
        sift_rs_f2a_sbld_runs_allowed(b)
            && (*v.live)
                .saturating_sub(*v.open_live)
                .saturating_sub(*v.l2m_live)
                >= *v.acc_room
    }
}

unsafe fn acc_cx_allocated(v: &SiftBuildViewC) -> usize {
    // SAFETY: reads `acc_cx` and optional `excl_cx` allocations.
    unsafe {
        let excl_cx = *v.excl_cx_ptr;
        sift_f2a_mcxt_mem_allocated(v.acc_cx, false)
            + if !excl_cx.is_null() {
                sift_f2a_mcxt_mem_allocated(excl_cx, false)
            } else {
                0
            }
    }
}

unsafe fn sbld_cut_needed(
    b: *const crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    can_cut: bool,
    cut_cap: usize,
) -> bool {
    can_cut
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        && unsafe { acc_cx_allocated(v) } > cut_cap
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        && unsafe { sift_f2a_mcxt_mem_allocated(v.mcxt, true) } > unsafe { sbld_hard_cap(b, v, sp) }
}

/// FFI entrypoint for `sift_sbld_evict_if_over`.
///
/// # Safety
/// `b` and `over_out` must be valid.
pub unsafe fn sift_rs_f2a_sbld_evict_if_over(
    b: *mut crate::cube::abi::RustScopeBuild,
    over_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view, spec, and optional testing hook.
    let (v, sp) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        sift_f2a_bld_testing_before_evict(b, *v.live);
        (v, sp)
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let can_drop_l2 = unsafe { l2_can_drop(&v, &sp) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let can_cut = unsafe { sift_rs_f2a_sbld_runs_allowed(b) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let acc_lim = unsafe { *v.acc_limit };
    let cut_cap = acc_lim + evict_slack(acc_lim);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let max_iter = unsafe { *v.nactive } * 2 + 1;

    for _ in 0..max_iter {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut room = unsafe { evict_room(&v) };
        let mut evicted = false;
        let mut dropped = false;
        // SAFETY: fits L2 month/day tables.
        crate::try_status!(unsafe { fit_l2(b, &v, &sp, room, &mut dropped, err) });
        if dropped {
            evicted = true;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            room = unsafe { evict_room(&v) };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        while unsafe { *v.open_live > room || (!can_drop_l2 && *v.open_live + *v.l2m_live > room) }
        {
            let mut flushed = false;
            // SAFETY: flushes largest open L1 node.
            crate::try_status!(unsafe { flush_largest_open(b, &v, &mut flushed, err) });
            if !flushed {
                break;
            }
            evicted = true;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let r2 = unsafe { evict_room(&v) };
            let mut d2 = false;
            // SAFETY: re-fits L2 after flushing open node.
            crate::try_status!(unsafe { fit_l2(b, &v, &sp, r2, &mut d2, err) });
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if unsafe { sbld_cut_needed(b, &v, &sp, can_cut, cut_cap) } {
                // SAFETY: records peak live and returns `true`.
                unsafe {
                    let peak = v.stats_core.add(ST_PEAK_LIVE);
                    *peak = (*peak).max(*v.live as u64);
                    *over_out = true;
                }
                return SiftStatus::Ok;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            room = unsafe { evict_room(&v) };
        }
        let mut d3 = false;
        // SAFETY: final L2 check for this pass.
        crate::try_status!(unsafe { fit_l2(b, &v, &sp, room, &mut d3, err) });
        if !d3 && !evicted {
            break;
        }
    }

    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if (unsafe { *v.live > *v.acc_room } || unsafe { sift_rs_f2a_sbld_over_budget(b) })
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        && !unsafe { cut_frees(b, &v) }
    {
        loop {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if unsafe { *v.live <= (*v.acc_room * 3) / 4 } {
                break;
            }
            let mut did = false;
            // SAFETY: tries flushing an open node first.
            crate::try_status!(unsafe { flush_largest_open(b, &v, &mut did, err) });
            if !did && can_drop_l2 {
                // SAFETY: otherwise drops largest L2 table.
                crate::try_status!(unsafe { drop_largest_l2(b, &v, &sp, &mut did, err) });
            }
            if !did {
                break;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if unsafe { sbld_cut_needed(b, &v, &sp, can_cut, cut_cap) } {
                break;
            }
        }
    }

    // SAFETY: updates `peak_live` and sets `*over_out`.
    unsafe {
        let peak = v.stats_core.add(ST_PEAK_LIVE);
        *peak = (*peak).max(*v.live as u64);
        *over_out = *v.live > *v.acc_room || sbld_cut_needed(b, &v, &sp, can_cut, cut_cap);
    }
    SiftStatus::Ok
}

/* ---- Excl, gran cube folding, member folding, and L1 row materialization ---- */

/// FFI entrypoint for `sift_sbld_ensure_excl`.
///
/// # Safety
/// `b` and `k` must be valid.
pub unsafe fn sift_rs_f2a_sbld_ensure_excl(
    b: *const crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks `k.excl`.
    if !unsafe { (*k).excl.is_null() } {
        return SiftStatus::Ok;
    }
    // SAFETY: reads view and spec, allocates `KeyExclAcc` in `excl_cx` or current context.
    let (v, sp) = unsafe {
        let v = bld_view(b.cast_mut());
        let sp = bld_spec(&v);
        (v, sp)
    };
    let cur = sift_host_current_mcxt();
    let cx = if cur == v.acc_cx {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *v.excl_cx_ptr }
    } else {
        cur
    };
    // SAFETY: allocates zeroed `KeyExclAcc`.
    let e = unsafe { palloc_in(cx, size_of::<KeyExclAccC>(), true) }.cast::<KeyExclAccC>();
    // SAFETY: initializes excluded cube/month/day accumulators.
    crate::try_status!(unsafe { scube_init_group_inner(&mut (*e).all, sp.shape, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_smonth_init(&mut (*e).months);
        sift_sday_init(&mut (*e).days);
        (*k).excl = e;
    }
    SiftStatus::Ok
}

pub(super) unsafe fn ensure_l1_excl(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { (*k).l1_excl.is_null() } {
        return SiftStatus::Ok;
    }
    // SAFETY: allocates `KeyExclAcc` in `b.excl_cx`.
    let e =
        unsafe { palloc_in(*v.excl_cx_ptr, size_of::<KeyExclAccC>(), true) }.cast::<KeyExclAccC>();
    // SAFETY: initializes open L1 excluded accumulators.
    crate::try_status!(unsafe { scube_init_group_inner(&mut (*e).all, sbld_l1_shape(sp), err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_smonth_init(&mut (*e).months);
        sift_sday_init(&mut (*e).days);
        (*k).l1_excl = e;
    }
    SiftStatus::Ok
}

pub(super) unsafe fn fold_months_leaves(
    dst: *mut SiftScopeMonthTableC,
    l1_sh: SiftScopeShapeC,
    src: *const SiftScopeMonthTableC,
    only_oob: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let min_mo = sift_scope_month_of(i64::MIN);
    // SAFETY: `src` is valid.
    let sr = unsafe { &*src };
    for entry in unsafe { sift_pg_base::guard::opt_slice(sr.e, sr.n as usize) } {
        let mo = entry.month_id;
        let ms = if mo <= min_mo {
            i64::MIN
        } else {
            sift_scope_month_start(mo)
        };
        if !only_oob || !sift_day_time_ok(ms) {
            let mut slot = ptr::null_mut();
            // SAFETY: fetches/creates month slot and merges leaves.
            crate::try_status!(unsafe { sift_rs_f2a_smonth_get(dst, mo, l1_sh, &mut slot, err) });
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            crate::try_status!(unsafe { sift_rs_f2a_scube_merge_leaves(slot, &entry.cube, err) });
        }
    }
    SiftStatus::Ok
}
