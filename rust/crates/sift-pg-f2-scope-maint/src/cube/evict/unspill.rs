use super::*;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_rs_f2a_sbld_unspill(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    sec: *const SiftScopeSectionC,
    nodes: *const SiftScopeSectionC,
    nnodes: u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (v, sp) = {
            sift_f2a_bld_phase_visit(0);
            let v = bld_view(&mut *b);
            let sp = bld_spec(&v);
            (v, sp)
        };
        loop {
            if (*k).spill_file < 0 {
                break;
            }
            crate::try_status!(sift_host_check_interrupts(err));
            crate::try_status!(crate::status_of(err, unspill_months(&v, &sp, k)));
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_sbld_time_cut(b, k, false)
            ));
        }
        let spill_arr = (*k).spill_arrival;
        for j in 0..nnodes {
            let mut node: NodeRecC = FromZeros::new_zeroed();
            crate::try_status!(crate::status_of(err, sbld_node_at(nodes, j, &mut node)));
            if node.first_arrival >= spill_arr {
                continue;
            }
            crate::try_status!(sift_host_check_interrupts(err));
            let excl_days = if (*k).excl.is_null() {
                ptr::null_mut()
            } else {
                &mut (*(*k).excl).days as *mut SiftScopeDayTableC
            };
            crate::try_status!(crate::status_of(
                err,
                read_spill_node_days(sec, &node, &mut (*k).l2_days, excl_days)
            ));
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_sbld_time_cut(b, k, false)
            ));
        }
        SiftStatus::Ok
    })
}
unsafe fn spill_l2_months(
    v: &SiftBuildViewC,
    k: &mut KeyAccC,
    bytes_out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let kr = &mut *k;
        let nexcl_months = if !kr.excl.is_null() {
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
        unsafe {
            sift_smonth_sort(&kr.l2_months);
            if h.nexcl_months > 0 {
                sift_smonth_sort(&(*kr.excl).months);
            }
        }
        let mut cubes = StringInfoDataC::default();
        strinfo_init(&mut cubes);
        let mut dir = vec![0u32; ntotal * 2];
        let mut write_months = |entries: *const crate::cube::abi::SiftScopeMonthEntryC,
                                count: usize,
                                base: usize|
         -> SiftStatus {
            for i in 0..count {
                let from = cubes.len as u32;
                let entry = unsafe { &*entries.add(i) };
                let st = unsafe {
                    crate::status_of(
                        err,
                        sift_rs_f2a_scube_write(ptr::from_mut(&mut cubes).cast(), &entry.cube),
                    )
                };
                if !st.is_ok() {
                    return st;
                }
                dir[2 * (base + i)] = entry.month_id as u32;
                dir[2 * (base + i) + 1] = (cubes.len as u32) - from;
            }
            SiftStatus::Ok
        };
        let mut status = write_months(kr.l2_months.e, h.nmonths as usize, 0);
        if status.is_ok() && h.nexcl_months > 0 {
            status = write_months(
                unsafe { (*kr.excl).months.e },
                h.nexcl_months as usize,
                h.nmonths as usize,
            );
        }
        if status.is_ok() {
            h.raw_bytes = cubes.len as u32;
            if !unsafe { *v.spills_open } {
                let lim = unsafe { (*v.l1pool).limit }.max(u64::from(SIFT_SCOPE_SPILL_BLK) * 2);
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_rs_f2a_scpool_init_blk(
                            v.spills,
                            v.run_cx,
                            lim,
                            SIFT_SCOPE_SPILL_BLK,
                            SIFT_SCOPE_SPILL_SLOTS,
                        ),
                    )
                };
                if status.is_ok() {
                    unsafe { *v.spills_open = true };
                }
            }
        }
        let mut head_len = 0usize;
        if status.is_ok() {
            kr.spill_file = 0;
            kr.spill_off = unsafe { (*v.spills).len } as i64;
            status =
                unsafe { crate::status_of(err, spill_head_write(v.spills, &h, &mut head_len)) };
        }
        if status.is_ok() && !dir.is_empty() {
            status = unsafe {
                crate::status_of(
                    err,
                    sift_rs_f2a_scpool_append(
                        v.spills,
                        dir.as_ptr().cast(),
                        (ntotal * 2 * 4) as u64,
                    ),
                )
            };
        }
        if status.is_ok() && cubes.len > 0 {
            status = unsafe {
                crate::status_of(
                    err,
                    sift_rs_f2a_scpool_append(v.spills, cubes.data.cast(), cubes.len as u64),
                )
            };
        }
        if status.is_ok() {
            kr.spill_arrival = kr.first_arrival;
            *bytes_out = head_len + ntotal * 2 * 4 + (cubes.len as usize);
        }
        unsafe { pfree(cubes.data) };
        status
    })
}
unsafe fn drop_l2(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let track = sbld_track_pcontrib(v, sp);
        let spill = sbld_l1_meas_only(sp) || track;
        if track && (*k).open_part_id != 0 {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_sbld_pcontrib_flush_key(b, k)
            ));
        }
        let spill_bytes = if spill {
            let mut n = 0usize;
            crate::try_status!(crate::status_of(err, spill_l2_months(v, &mut *k, &mut n)));
            n
        } else {
            (*k).est_l2m
        };
        *v.stats_core.add(ST_L2_SPILLS) += 1;
        *v.stats_core.add(ST_L2_SPILL_BYTES) += spill_bytes as u64;
        (*k).l2_from_l1 = !spill;
        sift_smonth_free(&mut (*k).l2_months);
        sift_sday_free(&mut (*k).l2_days);
        if !(*k).excl.is_null() {
            sift_smonth_free(&mut (*(*k).excl).months);
            sift_sday_free(&mut (*(*k).excl).days);
        }
        crate::status_of(err, sift_rs_f2a_sbld_account(&mut *b, k))
    })
}
pub unsafe fn sift_rs_f2a_sbld_drop_l2_run(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (v, sp) = {
            let v = bld_view(&mut *b);
            let sp = bld_spec(&v);
            (v, sp)
        };
        let spill = sbld_track_pcontrib(&v, &sp)
            || (sbld_l1_meas_only(&sp)
                && (shape_needs_pcontrib(&sp.shape) || (*k).spill_file >= 0));
        if spill {
            let mut _n = 0usize;
            crate::try_status!(crate::status_of(err, spill_l2_months(&v, &mut *k, &mut _n)));
        } else {
            (*k).l2_from_l1 = true;
        }
        sift_smonth_free(&mut (*k).l2_months);
        sift_sday_free(&mut (*k).l2_days);
        if !(*k).excl.is_null() {
            sift_smonth_free(&mut (*(*k).excl).months);
            sift_sday_free(&mut (*(*k).excl).days);
        }
        SiftStatus::Ok
    })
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
    crate::check_status(unsafe { sift_host_check_interrupts(err) })?;
    Ok(Some(unsafe { *(*v.keys_ptr).add(idx as usize) }))
}
unsafe fn drop_largest_l2(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    did_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let idx = sift_mheap_top(v.l2m_heap);
        let Some(k) = (match take_evict_key(v, idx, did_out, err) {
            Ok(v) => v,
            Err(st) => return st,
        }) else {
            return SiftStatus::Ok;
        };
        let st = crate::status_of(err, drop_l2(b, v, sp, k));
        if st.is_ok() {
            *did_out = true;
        }
        st
    })
}
unsafe fn flush_largest_open(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    did_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut idx = sift_mheap_top(v.open);
        if idx == u32::MAX {
            idx = sift_mheap_top(v.open_small);
        }
        let Some(k) = (match take_evict_key(v, idx, did_out, err) {
            Ok(v) => v,
            Err(st) => return st,
        }) else {
            return SiftStatus::Ok;
        };
        crate::try_status!(crate::status_of(err, sift_rs_f2a_sbld_flush_l1(b, k, true)));
        crate::try_status!(crate::status_of(err, sift_rs_f2a_sbld_account(&mut *b, k)));
        {
            *v.stats_core.add(ST_EVICTIONS) += 1;
            *v.evictions += 1;
        }
        *did_out = true;
        SiftStatus::Ok
    })
}
#[inline]
fn evict_room(v: &SiftBuildViewC) -> usize {
    let (acc, live, open_live, l2m_live) =
        unsafe { (*v.acc_room, *v.live, *v.open_live, *v.l2m_live) };
    let base = live.saturating_sub(open_live).saturating_sub(l2m_live);
    ((acc * 3) / 4).min(acc.saturating_sub(base).max(acc / 4))
}
#[inline]
fn l2_can_drop(v: &SiftBuildViewC, sp: &SiftBuildSpecSnapC) -> bool {
    !(unsafe { sift_f2a_temp_file_limit() } == 0
        && (sbld_l1_meas_only(sp) || sbld_track_pcontrib(v, sp)))
}
unsafe fn fit_l2(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    room: usize,
    dropped_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *dropped_out = false;
        let (open_live, l2m_live) = (*v.open_live, *v.l2m_live);
        let left = room.saturating_sub(open_live);
        if !l2_can_drop(v, sp) || l2m_live <= left {
            return SiftStatus::Ok;
        }
        loop {
            if *v.l2m_live <= (left * 3) / 4 {
                break;
            }
            let mut did = false;
            crate::try_status!(crate::status_of(err, drop_largest_l2(b, v, sp, &mut did)));
            if !did {
                break;
            }
            *dropped_out = true;
        }
        SiftStatus::Ok
    })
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
fn acc_limit_floor(v: &SiftBuildViewC) -> usize {
    (unsafe { *v.env_cap } / 2).min(512 * 1024)
}
unsafe fn envelope_room(b: *const crate::cube::abi::RustScopeBuild, used: usize) -> usize {
    let mut env_used = 0usize;
    let mut env_budget = 0usize;
    let mut env_soft = 0usize;
    if !unsafe { sift_f2a_bld_env_info(b, &mut env_used, &mut env_budget, &mut env_soft) } {
        return usize::MAX;
    }
    let limit = if unsafe { sift_f2a_temp_file_limit() } == 0 {
        env_budget
    } else {
        env_soft
    };
    let outside = env_used.saturating_sub(used);
    limit.saturating_sub(outside)
}
pub unsafe fn sift_rs_f2a_sbld_room(
    b: *mut crate::cube::abi::RustScopeBuild,
    used: usize,
) -> usize {
    let v = unsafe { bld_view(&mut *b) };
    unsafe { (*v.budget).min(envelope_room(b, used)) }
}
pub unsafe fn sift_rs_f2a_sbld_measure(b: *mut crate::cube::abi::RustScopeBuild) {
    unsafe {
        let v = bld_view(&mut *b);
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
        crate::host::sift_progress_build_mem(
            used as u64,
            budget as u64,
            *v.stats_core.add(ST_RUNS) + *v.stats_core.add(ST_L2_SPILLS),
        );
    }
}
pub unsafe fn sift_rs_f2a_sbld_over_budget(b: *const crate::cube::abi::RustScopeBuild) -> bool {
    unsafe {
        let v = bld_view(&mut *b.cast_mut());
        let sp = bld_spec(&v);
        let acc = sift_f2a_mcxt_mem_allocated(v.acc_cx, true);
        let total = sift_f2a_mcxt_mem_allocated(v.mcxt, true);
        acc >= *v.acc_limit || (total >= sbld_hard_cap(b, &v, &sp) && acc >= acc_limit_floor(&v))
    }
}
pub unsafe fn sift_rs_f2a_sbld_enforce_budget(
    b: *mut crate::cube::abi::RustScopeBuild,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        sift_rs_f2a_sbld_measure(b);
        if sift_rs_f2a_sbld_runs_allowed(&*b) {
            crate::status_of(err, sift_rs_f2a_sbld_cut_if_full(b))
        } else {
            let mut _over = false;
            crate::status_of(err, sift_rs_f2a_sbld_evict_if_over(b, &mut _over))
        }
    })
}
unsafe fn cut_frees(b: &crate::cube::abi::RustScopeBuild, v: &SiftBuildViewC) -> bool {
    unsafe {
        sift_rs_f2a_sbld_runs_allowed(b)
            && (*v.live)
                .saturating_sub(*v.open_live)
                .saturating_sub(*v.l2m_live)
                >= *v.acc_room
    }
}
fn acc_cx_allocated(v: &SiftBuildViewC) -> usize {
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
        && acc_cx_allocated(v) > cut_cap
        && unsafe { sift_f2a_mcxt_mem_allocated(v.mcxt, true) } > unsafe { sbld_hard_cap(b, v, sp) }
}
pub unsafe fn sift_rs_f2a_sbld_evict_if_over(
    b: *mut crate::cube::abi::RustScopeBuild,
    over_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (v, sp) = {
            let v = bld_view(&mut *b);
            let sp = bld_spec(&v);
            sift_f2a_bld_testing_before_evict(&mut *b, *v.live);
            (v, sp)
        };
        let can_drop_l2 = l2_can_drop(&v, &sp);
        let can_cut = sift_rs_f2a_sbld_runs_allowed(&*b);
        let acc_lim = *v.acc_limit;
        let cut_cap = acc_lim + evict_slack(acc_lim);
        let max_iter = (*v.nactive) * 2 + 1;
        for _ in 0..max_iter {
            let mut room = evict_room(&v);
            let mut evicted = false;
            let mut dropped = false;
            crate::try_status!(crate::status_of(
                err,
                fit_l2(b, &v, &sp, room, &mut dropped)
            ));
            if dropped {
                evicted = true;
                room = evict_room(&v);
            }
            while *v.open_live > room || (!can_drop_l2 && *v.open_live + *v.l2m_live > room) {
                let mut flushed = false;
                crate::try_status!(crate::status_of(
                    err,
                    flush_largest_open(b, &v, &mut flushed)
                ));
                if !flushed {
                    break;
                }
                evicted = true;
                let r2 = evict_room(&v);
                let mut d2 = false;
                crate::try_status!(crate::status_of(err, fit_l2(b, &v, &sp, r2, &mut d2)));
                if sbld_cut_needed(b, &v, &sp, can_cut, cut_cap) {
                    {
                        let peak = v.stats_core.add(ST_PEAK_LIVE);
                        *peak = (*peak).max(*v.live as u64);
                        *over_out = true;
                    }
                    return SiftStatus::Ok;
                }
                room = evict_room(&v);
            }
            let mut d3 = false;
            crate::try_status!(crate::status_of(err, fit_l2(b, &v, &sp, room, &mut d3)));
            if !d3 && !evicted {
                break;
            }
        }
        if (*v.live > *v.acc_room || sift_rs_f2a_sbld_over_budget(b)) && !cut_frees(&*b, &v) {
            loop {
                if *v.live <= (*v.acc_room * 3) / 4 {
                    break;
                }
                let mut did = false;
                crate::try_status!(crate::status_of(err, flush_largest_open(b, &v, &mut did)));
                if !did && can_drop_l2 {
                    crate::try_status!(crate::status_of(
                        err,
                        drop_largest_l2(b, &v, &sp, &mut did)
                    ));
                }
                if !did {
                    break;
                }
                if sbld_cut_needed(b, &v, &sp, can_cut, cut_cap) {
                    break;
                }
            }
        }
        {
            let peak = v.stats_core.add(ST_PEAK_LIVE);
            *peak = (*peak).max(*v.live as u64);
            *over_out = *v.live > *v.acc_room || sbld_cut_needed(b, &v, &sp, can_cut, cut_cap);
        }
        SiftStatus::Ok
    })
}
/* ---- Excl, gran cube folding, member folding, and L1 row materialization ---- */
pub unsafe fn sift_rs_f2a_sbld_ensure_excl(
    b: *const crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !(*k).excl.is_null() {
            return Ok(());
        }
        let (v, sp) = {
            let v = bld_view(&mut *b.cast_mut());
            let sp = bld_spec(&v);
            (v, sp)
        };
        let cur = sift_host_current_mcxt();
        let cx = if cur == v.acc_cx { *v.excl_cx_ptr } else { cur };
        let e = palloc_in(cx, size_of::<KeyExclAccC>(), true).cast::<KeyExclAccC>();
        scube_init_group_inner(&mut (*e).all, sp.shape)?;
        sift_smonth_init(&mut (*e).months);
        sift_sday_init(&mut (*e).days);
        (*k).excl = e;
        Ok(())
    }
}
pub(super) unsafe fn ensure_l1_excl(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        if !unsafe { (*k).l1_excl.is_null() } {
            return SiftStatus::Ok;
        }
        let e = unsafe { palloc_in(*v.excl_cx_ptr, size_of::<KeyExclAccC>(), true) }
            .cast::<KeyExclAccC>();
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                scube_init_group_inner(&mut (*e).all, sbld_l1_shape(sp)),
            )
        });
        unsafe {
            sift_smonth_init(&mut (*e).months);
            sift_sday_init(&mut (*e).days);
            (*k).l1_excl = e;
        }
        SiftStatus::Ok
    })
}
pub(super) unsafe fn fold_months_leaves(
    dst: *mut SiftScopeMonthTableC,
    l1_sh: SiftScopeShapeC,
    src: *const SiftScopeMonthTableC,
    only_oob: bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let min_mo = sift_scope_month_of(i64::MIN);
        let sr = &*src;
        for entry in sift_pg_base::guard::opt_slice(sr.e, sr.n as usize) {
            let mo = entry.month_id;
            let ms = if mo <= min_mo {
                i64::MIN
            } else {
                sift_scope_month_start(mo)
            };
            if !only_oob || !sift_day_time_ok(ms) {
                let mut slot = ptr::null_mut();
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_smonth_get(dst, mo, l1_sh, &mut slot)
                ));
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_scube_merge_leaves(slot, &entry.cube)
                ));
            }
        }
        SiftStatus::Ok
    })
}
