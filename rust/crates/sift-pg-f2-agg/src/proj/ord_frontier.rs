use crate::leaf::pg_req::{
    expr, f2_palloc_in, scan, sift_f2as_bounds_wanted, sift_f2as_entry_time, sift_f2as_note_parts,
    sift_f2as_part_time, sift_f2as_part_wanted, sift_f2as_scan_bound, sift_f2as_scan_stat,
    sift_f2as_select_entry, sift_f2as_slab_wanted,
};
use crate::scan::frontier::{CFrontierPartInfo, CFrontierWalkView};
use crate::scan::layout::ScanState;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::manifest::core::sift_manifest_overlaps;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftF2Rel, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_table::types::CPlanSnapshot;
/* ---- Frontier walk_begin & partition_step ---- */
pub(crate) unsafe fn sift_f2as_pg_frontier_walk_begin(
    rel: *mut HostRel,
    s: *mut c_void,
    mut plan: *const sift_abi::handles::Plan,
    staged: *const u64,
    nstaged: c_int,
    out: &mut CFrontierWalkView,
    err: &mut SiftErrBuf,
) -> c_int {
    let state = s.cast::<ScanState>();
    let mut fr_ptr1: *mut u8 = core::ptr::null_mut();
    if unsafe { scan::sift_pg_f2scan_f2_rel(rel.cast(), (&raw mut fr_ptr1).cast(), err) }
        != SiftStatus::Ok
    {
        return 0;
    }
    let f = unsafe { &*fr_ptr1.cast::<CSiftF2Rel>() };
    let (bound, bleaf) = unsafe { crate::scan::frontier::frontier_bound(s) };
    let has_lo: bool = unsafe { (*state).keys.hull.has_lo };
    let has_hi: bool = unsafe { (*state).keys.hull.has_hi };
    let lo = if has_lo {
        unsafe { (&raw mut (*state).keys.hull.lo).cast::<u8>() }
    } else {
        ptr::null_mut()
    };
    let hi = if has_hi {
        unsafe { (&raw mut (*state).keys.hull.hi).cast::<u8>() }
    } else {
        ptr::null_mut()
    };
    let mut tails = unsafe { (*plan.cast::<CPlanSnapshot>()).tails.cast::<u8>() };
    if tails.is_null() {
        let mut hr_ptr3: *mut u8 = core::ptr::null_mut();
        if unsafe {
            scan::sift_pg_f2scan_plan_hydrate_tails(
                rel.cast(),
                (&raw mut plan).cast(),
                (*state).cx.cast(),
                (&raw mut hr_ptr3).cast(),
                err,
            )
        } != SiftStatus::Ok
        {
            return 0;
        }
        tails = hr_ptr3.cast();
    }
    let mut r1 = sift_pg_base::req!(expr::F2AsScanBound; first: true, scan: plan.cast_mut().cast(), bound: lo.cast());
    if unsafe { sift_f2as_scan_bound(&mut r1, err) } != SiftStatus::Ok {
        return 0;
    }
    let first = r1.index;
    let snapshot = plan.cast::<CPlanSnapshot>();
    let npart = unsafe { (*snapshot).npartitions };
    let parts: *const CSiftPartitionEntry = unsafe { (*snapshot).partitions };
    let plists = unsafe { (*snapshot).partlists };
    let mut total = 0;
    for i in first.max(0)..npart {
        let pe = unsafe { &*parts.add(i as usize) };
        if !unsafe {
            sift_manifest_overlaps(pe.key_lo.as_ptr(), pe.key_hi.as_ptr(), ptr::null(), hi)
        } {
            break;
        }
        let np: c_int = unsafe { (*plists.add(i as usize)).nparts };
        total += np;
    }
    let mut str_ptr1: *mut u8 = core::ptr::null_mut();
    if unsafe {
        scan::sift_pg_f2scan_f2_staged_index(
            staged.cast_mut().cast(),
            (&raw mut str_ptr1).cast(),
            nstaged,
            err,
        )
    } != SiftStatus::Ok
    {
        return 0;
    }
    let lead_key = f.nkey > 0 && i32::from(f.key_cols[0]) == bleaf;
    let sf0 = f.spec.sort_flags[0];
    let tslot = f
        .spec
        .time_cols
        .iter()
        .position(|&col| col == bleaf + 1)
        .map_or(-1, |i| i as c_int);
    let mver: u64 = unsafe { (*snapshot).manifest_version };
    *out = CFrontierWalkView {
        bound,
        bleaf,
        lead_key,
        sort_flag0: u32::from(sf0),
        time_slot: tslot,
        npartitions: npart,
        first,
        manifest_ver: mver,
        staged_px: str_ptr1.cast(),
        tails: tails.cast(),
        plan_hydrated: plan.cast(),
    };
    total
}
pub(crate) struct SiftF2asPgFrontierPartitionStepArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) s: *mut c_void,
    pub(crate) plan: *const sift_abi::handles::Plan,
    pub(crate) tails: *const CSiftPartTailView,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) staged_px: *const c_void,
    pub(crate) pi: c_int,
    pub(crate) fn_cb: *const c_void,
    pub(crate) arg: *mut c_void,
    pub(crate) nparts_out: &'a0 mut c_int,
    pub(crate) pinfo_out: &'a1 mut *mut CFrontierPartInfo,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2as_pg_frontier_partition_step(
    SiftF2asPgFrontierPartitionStepArgs {
        rel,
        s,
        plan,
        tails,
        snap,
        staged_px,
        pi,
        fn_cb,
        arg,
        nparts_out,
        pinfo_out,
        err,
    }: SiftF2asPgFrontierPartitionStepArgs<'_, '_, '_>,
) -> c_int {
    let state = s.cast::<ScanState>();
    unsafe {
        let mut fr_ptr1: *mut u8 = core::ptr::null_mut();
        if { scan::sift_pg_f2scan_f2_rel(rel.cast(), (&raw mut fr_ptr1).cast(), err) }
            != SiftStatus::Ok
        {
            return 0;
        }
        let f = fr_ptr1;
        let snapshot = plan.cast::<CPlanSnapshot>();
        let parts: *const CSiftPartitionEntry = (*snapshot).partitions;
        let plists = (*snapshot).partlists;
        let e = parts.add(pi as usize);
        let tv = tails.cast::<CSiftPartTailView>().add(pi as usize);
        let list = plists.add(pi as usize);
        let nparts: c_int = (*list).nparts;
        let lparts: *const CSiftPartDesc = (*list).parts;
        let has_hi: bool = (*state).keys.hull.has_hi;
        let hi = if has_hi {
            (&raw mut (*state).keys.hull.hi).cast::<u8>()
        } else {
            ptr::null_mut()
        };
        if !sift_manifest_overlaps((*e).key_lo.as_ptr(), (*e).key_hi.as_ptr(), ptr::null(), hi) {
            return -1;
        }
        let mut win = [0u8; 40];
        let mut sel = expr::F2AsSelectEntry {
            entry: e.cast_mut().cast(),
            view: tv.cast_mut().cast(),
            keys: (&raw mut (*state).keys).cast(),
            time: (&raw mut (*state).time).cast(),
            window: win.as_mut_ptr().cast(),
            ..Default::default()
        };
        if sift_f2as_select_entry(&mut sel, err) != SiftStatus::Ok || !sel.selected {
            return 0;
        }
        let mut etr = sift_pg_base::req!(expr::F2AsEntryTime; entry: e.cast_mut().cast(), window: win.as_mut_ptr().cast());
        let mut lbr = expr::F2AsBoundsWanted {
            bounds: tv.cast_mut().cast(),
            keys: (&raw mut (*state).keys).cast(),
            window: (&raw mut (*state).time).cast(),
            spec: (&raw mut (*f.cast::<CSiftF2Rel>()).spec).cast(),
            ..Default::default()
        };
        let mut mnr = expr::F2AsNoteParts {
            count: 1,
            force: false,
            relation: rel.cast(),
            parts: e.cast_mut().cast(),
        };
        if sift_f2as_entry_time(&mut etr, err) != SiftStatus::Ok
            || sift_f2as_bounds_wanted(&mut lbr, err) != SiftStatus::Ok
            || sift_f2as_note_parts(&mut mnr, err) != SiftStatus::Ok
        {
            return 0;
        }
        let in_window = etr.matches;
        let slab_ok = lbr.wanted;
        if !in_window && !slab_ok {
            let mut st1 = sift_pg_base::req!(expr::F2AsScanStat; statistic: 2);
            let _ = { sift_f2as_scan_stat(&mut st1, err) };
            st1.statistic = 3;
            st1.amount = nparts.max(0) as u64;
            let _ = { sift_f2as_scan_stat(&mut st1, err) };
            return 0;
        }
        if slab_ok {
            let mut swr = sift_pg_base::req!(expr::F2AsSlabWanted; slab: (rel).cast(), keys: (s).cast(), window: (e.cast_mut()).cast(), spec: (tv.cast_mut()).cast());
            if { sift_f2as_slab_wanted(&mut swr, err) } != SiftStatus::Ok {
                return 0;
            }
            if swr.wanted {
                let mut phr_ptr3: *mut u8 = core::ptr::null_mut();
                if {
                    scan::sift_pg_f2scan_tbl_f2_pending_index_head(
                        rel.cast(),
                        snap.cast(),
                        (staged_px.cast_mut()).cast(),
                        (&raw mut phr_ptr3).cast(),
                        false,
                        (*tv).pd_head,
                        (*e).part_id,
                        err,
                    )
                } != SiftStatus::Ok
                {
                    return 0;
                }
                let px = phr_ptr3;
                let st = crate::leaf::scan_planning::sift_f2as_pg_frontier_unit_call(
                    crate::leaf::scan_planning::SiftF2asPgFrontierUnitCallArgs {
                        fn_cb,
                        s,
                        rel,
                        e,
                        d: ptr::null(),
                        px: px.cast(),
                        tv,
                        mver: (*snapshot).manifest_version,
                        arg,
                        err,
                    },
                );
                if !px.is_null() {
                    let _ = {
                        scan::sift_pg_f2scan_pdel_idx_release(
                            px.cast(),
                            (staged_px.cast_mut()).cast(),
                            err,
                        )
                    };
                }
                if st != SiftStatus::Ok {
                    return 0;
                }
            }
        }
        if nparts <= 0 {
            return 0;
        }
        let arr = f2_palloc_in(
            ptr::null_mut(),
            nparts as usize * size_of::<CFrontierPartInfo>(),
            false,
            err,
        )
        .cast::<core::mem::MaybeUninit<CFrontierPartInfo>>();
        if crate::common::err_failed(err) {
            return 0;
        }
        let hcd = (*tv).has_col_delta;
        let cd_flags = (*tv).col_delta.flags;
        let entries = core::slice::from_raw_parts_mut(arr, nparts as usize);
        for (p, entry) in entries.iter_mut().enumerate() {
            let d = lparts.add(p);
            let mut pwr = expr::F2AsPartWanted {
                part: s.cast(),
                keys: tv.cast_mut().cast(),
                window: d.cast_mut().cast(),
                ..Default::default()
            };
            if sift_f2as_part_wanted(&mut pwr, err) != SiftStatus::Ok {
                return 0;
            }
            let wanted = pwr.wanted;
            let mut in_t = false;
            if wanted && in_window {
                let mut ptr_r = sift_pg_base::req!(expr::F2AsPartTime; part: (d.cast_mut()).cast(), window: (win.as_mut_ptr()).cast());
                let _ = { sift_f2as_part_time(&mut ptr_r, err) };
                in_t = ptr_r.matches;
            }
            if wanted && !in_t {
                let mut st1 = expr::F2AsScanStat {
                    statistic: 3,
                    amount: 1,
                };
                let _ = { sift_f2as_scan_stat(&mut st1, err) };
            }
            arr.cast::<CFrontierPartInfo>()
                .add(p)
                .write(CFrontierPartInfo {
                    desc: d,
                    has_col_delta: hcd,
                    cd_flags,
                    wanted,
                    in_time: in_t,
                });
            entry.write(CFrontierPartInfo {
                desc: d,
                has_col_delta: hcd,
                cd_flags,
                wanted,
                in_time: in_t,
            });
        }
        *pinfo_out = arr.cast();
        *nparts_out = nparts;
        1
    }
}
