use crate::leaf::pg_req::{
    expr, f2_palloc_in, scan, sift_f2as_bounds_wanted, sift_f2as_entry_time, sift_f2as_note_parts, sift_f2as_part_time,
    sift_f2as_part_wanted, sift_f2as_scan_bound, sift_f2as_scan_stat, sift_f2as_select_entry, sift_f2as_slab_wanted,
};
use crate::scan::frontier::{CFrontierPartInfo, CFrontierWalkView};
use crate::scan::layout::ScanState;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::manifest::core::sift_manifest_overlaps;
use sift_pg_f2_storage::storage::abi::structs::{CSiftF2Rel, CSiftPartTailView};
use sift_pg_table::types::CPlanSnapshot;
/* ---- Frontier walk_begin & partition_step ---- */
pub(crate) unsafe fn sift_f2as_pg_frontier_walk_begin(
    rel: *mut HostRel,
    state: &ScanState,
    mut plan: *const sift_pg_sys::pg::Plan,
    staged: *const u64,
    nstaged: c_int,
    out: &mut CFrontierWalkView,
    err: &mut SiftErrBuf,
) -> c_int {
    unsafe {
        let mut fr_ptr1: *mut u8 = core::ptr::null_mut();
        if scan::sift_pg_f2scan_f2_rel(rel.cast(), (&raw mut fr_ptr1).cast(), err) != SiftStatus::Ok {
            return 0;
        }
        let f = &*fr_ptr1.cast::<CSiftF2Rel>();
        let (bound, bleaf) = crate::scan::frontier::frontier_bound(state);
        let lo = if (*state.keys.as_ptr()).hull.has_lo {
            (&raw mut (*state.keys.as_ptr()).hull.lo).cast::<u8>()
        } else {
            ptr::null_mut()
        };
        let hi = if (*state.keys.as_ptr()).hull.has_hi {
            (&raw mut (*state.keys.as_ptr()).hull.hi).cast::<u8>()
        } else {
            ptr::null_mut()
        };
        let held = &*plan.cast::<CPlanSnapshot>();
        let mut tails = if held.has_tails() { held.tails().as_ptr().cast::<u8>() } else { core::ptr::null() };
        if tails.is_null() {
            let mut hr_ptr3: *mut u8 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_plan_hydrate_tails(
                rel.cast(),
                (&raw mut plan).cast(),
                state.cx.get().cast(),
                (&raw mut hr_ptr3).cast(),
                err,
            ) != SiftStatus::Ok
            {
                return 0;
            }
            tails = hr_ptr3.cast();
        }
        let mut r1 = expr::F2AsScanBound {
            first: true,
            scan: crate::common::host_arg(plan),
            bound: lo.cast(),
            ..Default::default()
        };
        if sift_f2as_scan_bound(&mut r1, err) != SiftStatus::Ok {
            return 0;
        }
        let first = r1.index;
        let snapshot = &*plan.cast::<CPlanSnapshot>();
        let npart = snapshot.npartitions() as c_int;
        let parts = snapshot.partitions();
        let mut total = 0;
        for i in first.max(0)..npart {
            let pe = &parts[i as usize];
            if !sift_manifest_overlaps(pe.key_lo.as_ptr(), pe.key_hi.as_ptr(), ptr::null(), hi) {
                break;
            }
            total += snapshot.partition_nparts(i as usize) as c_int;
        }
        let mut str_ptr1: *mut u8 = core::ptr::null_mut();
        if scan::sift_pg_f2scan_f2_staged_index(staged.cast_mut(), (&raw mut str_ptr1).cast(), nstaged, err)
            != SiftStatus::Ok
        {
            return 0;
        }
        let lead_key = f.nkey() > 0 && i32::from(f.key_cols()[0]) == bleaf;
        let sf0 = f.spec.sort_flags[0];
        let tslot = f.spec.time_cols.iter().position(|&col| col == bleaf + 1).map_or(-1, |i| i as c_int);
        *out = CFrontierWalkView {
            bound,
            bleaf,
            lead_key,
            sort_flag0: u32::from(sf0),
            time_slot: tslot,
            npartitions: npart,
            first,
            manifest_ver: snapshot.manifest_version,
            staged_px: str_ptr1.cast(),
            tails: tails.cast(),
            plan_hydrated: plan.cast(),
        };
        total
    }
}
pub(crate) unsafe fn sift_f2as_pg_frontier_partition_step(
    rel: *mut HostRel,
    state: &ScanState,
    plan: *const sift_pg_sys::pg::Plan,
    tails: *const CSiftPartTailView,
    snap: *mut sift_abi::HostSnap,
    staged_px: *const c_void,
    pi: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
    nparts_out: &mut c_int,
    pinfo_out: &mut *mut CFrontierPartInfo,
    err: &mut SiftErrBuf,
) -> c_int {
    unsafe {
        let mut fr_ptr1: *mut u8 = core::ptr::null_mut();
        if scan::sift_pg_f2scan_f2_rel(rel.cast(), (&raw mut fr_ptr1).cast(), err) != SiftStatus::Ok {
            return 0;
        }
        let f_rel = &mut *fr_ptr1.cast::<CSiftF2Rel>();
        let snapshot = &*plan.cast::<CPlanSnapshot>();
        let e_ref = &snapshot.partitions()[pi as usize];
        let tv = tails.add(pi as usize);
        let tv_ref = &*tv;
        let nparts: c_int = snapshot.partition_nparts(pi as usize) as c_int;
        let mut keys = state.keys.get();
        let hi = if keys.hull.has_hi { (&raw mut keys.hull.hi).cast::<u8>() } else { ptr::null_mut() };
        if !sift_manifest_overlaps(e_ref.key_lo.as_ptr(), e_ref.key_hi.as_ptr(), ptr::null(), hi) {
            return -1;
        }
        let mut win = [0u8; 40];
        let mut sel = expr::F2AsSelectEntry {
            entry: crate::common::host_arg(core::ptr::from_ref(e_ref)),
            view: crate::common::host_arg(tv),
            keys: state.keys.as_ptr().cast(),
            time: state.time.as_ptr().cast(),
            window: win.as_mut_ptr().cast(),
            ..Default::default()
        };
        if sift_f2as_select_entry(&mut sel, err) != SiftStatus::Ok || !sel.selected {
            return 0;
        }
        let mut etr = expr::F2AsEntryTime { entry: sel.entry, window: win.as_mut_ptr().cast(), ..Default::default() };
        let mut lbr = expr::F2AsBoundsWanted {
            bounds: sel.view,
            keys: state.keys.as_ptr().cast(),
            window: state.time.as_ptr().cast(),
            spec: (&raw mut f_rel.spec).cast(),
            ..Default::default()
        };
        let mut mnr = expr::F2AsNoteParts { count: 1, force: false, relation: rel.cast(), parts: sel.entry.cast() };
        if sift_f2as_entry_time(&mut etr, err) != SiftStatus::Ok
            || sift_f2as_bounds_wanted(&mut lbr, err) != SiftStatus::Ok
            || sift_f2as_note_parts(&mut mnr, err) != SiftStatus::Ok
        {
            return 0;
        }
        let in_window = etr.matches;
        let slab_ok = lbr.wanted;
        if !in_window && !slab_ok {
            let mut st1 = expr::F2AsScanStat { statistic: 2, ..Default::default() };
            let _ = sift_f2as_scan_stat(&mut st1, err);
            st1.statistic = 3;
            st1.amount = nparts.max(0) as u64;
            let _ = sift_f2as_scan_stat(&mut st1, err);
            return 0;
        }
        if slab_ok {
            let mut swr = expr::F2AsSlabWanted {
                slab: rel.cast(),
                keys: state.raw(),
                window: sel.entry,
                spec: sel.view,
                ..Default::default()
            };
            if sift_f2as_slab_wanted(&mut swr, err) != SiftStatus::Ok {
                return 0;
            }
            if swr.wanted {
                let mut phr_ptr3: *mut u8 = core::ptr::null_mut();
                if scan::sift_pg_f2scan_tbl_f2_pending_index_head(
                    rel.cast(),
                    snap.cast(),
                    crate::common::host_arg(staged_px),
                    (&raw mut phr_ptr3).cast(),
                    false,
                    tv_ref.pd_head,
                    e_ref.part_id,
                    err,
                ) != SiftStatus::Ok
                {
                    return 0;
                }
                let px = phr_ptr3;
                let st = crate::leaf::scan_planning::sift_f2as_pg_frontier_unit_call(
                    fn_cb,
                    state.raw(),
                    rel,
                    core::ptr::from_ref(e_ref),
                    ptr::null(),
                    px.cast(),
                    tv,
                    snapshot.manifest_version,
                    arg,
                    err,
                );
                if !px.is_null() {
                    let _ = scan::sift_pg_f2scan_pdel_idx_release(px.cast(), crate::common::host_arg(staged_px), err);
                }
                if st != SiftStatus::Ok {
                    return 0;
                }
            }
        }
        if nparts <= 0 {
            return 0;
        }
        let arr = f2_palloc_in(ptr::null_mut(), nparts as usize * size_of::<CFrontierPartInfo>(), false, err)
            .cast::<core::mem::MaybeUninit<CFrontierPartInfo>>();
        if crate::common::err_failed(err) {
            return 0;
        }
        let hcd = tv_ref.has_col_delta;
        let cd_flags = tv_ref.col_delta.flags;
        let entries = crate::guard::opt_slice_mut(arr, nparts as usize);
        let mut at = 0;
        let result = snapshot.visit_parts(&*rel, pi as usize, |desc| {
            let d = ptr::from_ref(desc);
            let mut pwr = expr::F2AsPartWanted {
                part: state.raw(),
                keys: sel.view,
                window: crate::common::host_arg(d),
                ..Default::default()
            };
            if sift_f2as_part_wanted(&mut pwr, err) != SiftStatus::Ok {
                return core::ops::ControlFlow::Break(());
            }
            let wanted = pwr.wanted;
            let mut in_t = false;
            if wanted && in_window {
                let mut ptr_r =
                    expr::F2AsPartTime { part: pwr.window, window: win.as_mut_ptr().cast(), ..Default::default() };
                let _ = sift_f2as_part_time(&mut ptr_r, err);
                in_t = ptr_r.matches;
            }
            if wanted && !in_t {
                let mut st1 = expr::F2AsScanStat { statistic: 3, amount: 1 };
                let _ = sift_f2as_scan_stat(&mut st1, err);
            }
            entries[at].write(CFrontierPartInfo { desc: *desc, has_col_delta: hcd, cd_flags, wanted, in_time: in_t });
            at += 1;
            core::ops::ControlFlow::Continue(())
        });
        if crate::common::or_err(err, result, core::ops::ControlFlow::Break(())).is_break() {
            return 0;
        }
        *pinfo_out = arr.cast();
        *nparts_out = nparts;
        1
    }
}
