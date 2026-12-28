use crate::leaf::pg_req::{
    SiftF2AsPgReq, f2_op_err, f2_palloc_in, sift_f2as_bounds_wanted, sift_f2as_entry_time,
    sift_f2as_note_parts, sift_f2as_part_time, sift_f2as_part_wanted, sift_f2as_scan_bound,
    sift_f2as_scan_stat, sift_f2as_select_entry, sift_f2as_slab_wanted, sift_f2as_unit,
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
    mut plan: *const c_void,
    staged: *const u64,
    nstaged: c_int,
    out: &mut CFrontierWalkView,
    err: &mut SiftErrBuf,
) -> c_int {
    let state = s.cast::<ScanState>();
    let mut fr = SiftF2AsPgReq::sub(0).p(0, rel);
    if unsafe { f2_op_err(3, &mut fr, err) } != SiftStatus::Ok {
        return 0;
    }
    let f = unsafe { &*fr.p[1].cast::<CSiftF2Rel>() };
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
    let mut tails: *const c_void = unsafe { (*plan.cast::<CPlanSnapshot>()).tails.cast() };
    if tails.is_null() {
        let mut hr = SiftF2AsPgReq::sub(7).ptrs((rel, &raw mut plan, unsafe { (*state).cx }));
        if unsafe { f2_op_err(4, &mut hr, err) } != SiftStatus::Ok {
            return 0;
        }
        tails = hr.p[3];
    }
    let mut r1 = SiftF2AsPgReq::default()
        .b(0, true)
        .p(0, plan.cast_mut())
        .p(1, lo);
    if unsafe { sift_f2as_scan_bound(&mut r1, err) } != SiftStatus::Ok {
        return 0;
    }
    let first = r1.i32s[1];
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
    let mut str = SiftF2AsPgReq::sub(4).i(1, nstaged).p(0, staged.cast_mut());
    if unsafe { f2_op_err(4, &mut str, err) } != SiftStatus::Ok {
        return 0;
    }
    let lead_key = f.nkey > 0 && i32::from(f.key_cols[0]) == bleaf;
    let sf0 = f.spec.sort_flags[0];
    let tslot = f
        .spec
        .time_cols
        .iter()
        .position(|&col| col == bleaf + 1)
        .map_or(-1, |i| i as i32);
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
        staged_px: str.p[1],
        tails,
        plan_hydrated: plan,
    };
    total
}
pub(crate) struct SiftF2asPgFrontierPartitionStepArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) s: *mut c_void,
    pub(crate) plan: *const c_void,
    pub(crate) tails: *const c_void,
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
        let mut fr = SiftF2AsPgReq::sub(0).p(0, rel);
        if f2_op_err(3, &mut fr, err) != SiftStatus::Ok {
            return 0;
        }
        let f = fr.p[1];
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
        let mut sel = SiftF2AsPgReq::default()
            .p(0, e.cast_mut())
            .p(1, tv.cast_mut())
            .p(2, &raw mut (*state).keys)
            .p(3, &raw mut (*state).time)
            .p(4, win.as_mut_ptr());
        if sift_f2as_select_entry(&mut sel, err) != SiftStatus::Ok || !sel.b[0] {
            return 0;
        }
        let mut etr = SiftF2AsPgReq::default()
            .p(0, e.cast_mut())
            .p(1, win.as_mut_ptr());
        let mut lbr = SiftF2AsPgReq::default()
            .p(0, tv.cast_mut())
            .p(1, &raw mut (*state).keys)
            .p(2, &raw mut (*state).time)
            .p(3, &raw mut (*f.cast::<CSiftF2Rel>()).spec);
        let mut mnr = SiftF2AsPgReq::default()
            .i(1, 1)
            .b(0, false)
            .p(0, rel)
            .p(1, e.cast_mut());
        if sift_f2as_entry_time(&mut etr, err) != SiftStatus::Ok
            || sift_f2as_bounds_wanted(&mut lbr, err) != SiftStatus::Ok
            || sift_f2as_note_parts(&mut mnr, err) != SiftStatus::Ok
        {
            return 0;
        }
        let in_window = etr.b[0];
        let slab_ok = lbr.b[0];
        if !in_window && !slab_ok {
            let mut st1 = SiftF2AsPgReq::default().i(1, 2);
            let _ = sift_f2as_scan_stat(&mut st1, err);
            st1.i32s[1] = 3;
            st1.u64s[0] = nparts.max(0) as u64;
            let _ = sift_f2as_scan_stat(&mut st1, err);
            return 0;
        }
        if slab_ok {
            let mut swr = SiftF2AsPgReq::default()
                .p(0, rel)
                .p(1, s)
                .p(2, e.cast_mut())
                .p(3, tv.cast_mut());
            if sift_f2as_slab_wanted(&mut swr, err) != SiftStatus::Ok {
                return 0;
            }
            if swr.b[0] {
                let mut phr = SiftF2AsPgReq::sub(0)
                    .b(0, false)
                    .u64v(0, (*e).part_id)
                    .u(0, (*tv).pd_head)
                    .ptrs((rel, snap, staged_px.cast_mut()));
                if f2_op_err(5, &mut phr, err) != SiftStatus::Ok {
                    return 0;
                }
                let px = phr.p[3];
                let mut ur = SiftF2AsPgReq::default()
                    .p(0, fn_cb.cast_mut())
                    .p(1, s)
                    .p(2, rel)
                    .p(3, e.cast_mut())
                    .p(4, ptr::null_mut::<c_void>())
                    .p(5, px)
                    .p(6, tv.cast_mut())
                    .p(7, arg)
                    .u64v(0, (*snapshot).manifest_version);
                let st = sift_f2as_unit(&mut ur, err);
                if !px.is_null() {
                    let mut relr = SiftF2AsPgReq::sub(2).ptrs((px, staged_px.cast_mut()));
                    let _ = f2_op_err(5, &mut relr, err);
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
            let mut pwr = SiftF2AsPgReq::default()
                .p(0, s)
                .p(1, tv.cast_mut())
                .p(2, d.cast_mut());
            if sift_f2as_part_wanted(&mut pwr, err) != SiftStatus::Ok {
                return 0;
            }
            let wanted = pwr.b[0];
            let mut in_t = false;
            if wanted && in_window {
                let mut ptr_r = SiftF2AsPgReq::default()
                    .p(0, d.cast_mut())
                    .p(1, win.as_mut_ptr());
                let _ = sift_f2as_part_time(&mut ptr_r, err);
                in_t = ptr_r.b[0];
            }
            if wanted && !in_t {
                let mut st1 = SiftF2AsPgReq::default().i(1, 3).u64v(0, 1);
                let _ = sift_f2as_scan_stat(&mut st1, err);
            }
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
