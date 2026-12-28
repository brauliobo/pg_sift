use sift_pg_f2_storage::manifest::core_ext_vis::CSiftVisF2Guard;
#[repr(C)]
struct ProjectionVisibility {
    dirty: sift_pg_f2_storage::storage::compact::vacuum_vm::CVmDirtySet,
    _state: [u64; 2],
    guard: CSiftVisF2Guard,
}
#[repr(C)]
struct ProjectionFilter {
    _state: [u64; 8],
    preds: *mut c_void,
    sets: *mut c_void,
    npreds: i32,
}
use crate::common::{CSiftProjVisIn, TransactionIdDidCommit, pfree};
use crate::consts::{SIFT_PART_ID_ANY, SIFT_VIS_PART_SETTLED_DV};
use crate::leaf::pg::CF2Batch;
use crate::leaf::pg_req::{
    cbs_ext, expr, f2_cur_mcxt, f2_palloc_in, scan, sift_f2as_interrupts, sift_f2as_invariant,
    sift_f2as_key_set, sift_f2as_row, sift_f2as_select_entry, sift_f2as_snapshot,
    sift_f2as_time_window,
};
use crate::preagg::core::abi::CSiftAggProjHost;
pub use crate::proj::ctx::*;
use crate::proj::ctx_key::CSiftAggBaseParts;
use crate::proj::host_store::sift_r3_rs_cell_of_view;
pub use crate::proj::sort::*;
use crate::scan::fetch_part::{sift_f2_scan_set_plan, sift_f2_scan_skip_parts};
pub use crate::source::store_plan::*;
use crate::stats::colstat::{sift_agg_vis_init, sift_agg_vis_trusted};
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_EXT_SLAB};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_agg_exec::f2_proj_pred::{sift_proj_preds_decidable, sift_proj_preds_pass};
use sift_pg_f2_storage::manifest::core_ext_vis::sift_vis_f2_begin;
use sift_pg_f2_storage::manifest::fm_entry::sift_vis_f2_desc;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_f2_storage::storage::derived::core::sift_proj_vis_class;
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_ndead;
use sift_pg_f2_storage::storage::part::vis::{
    sift_vis_part_class, sift_vis_part_inserts_settled, sift_vis_snap_xmin,
};
unsafe fn f2as_excl_part_vis(
    h: &CSiftAggProjHost,
    d: &CSiftPartDesc,
    sort_kind: bool,
    heard: bool,
    xmin: u64,
    vis: *mut c_void,
    err: *mut SiftErrBuf,
) -> u32 {
    let projection_visibility = vis.cast::<ProjectionVisibility>();
    unsafe {
        let c = { sift_vis_part_class((&raw const *d).cast(), false, xmin) };
        let mut vin = CSiftProjVisIn {
            inserts_settled: { sift_vis_part_inserts_settled((&raw const *d).cast(), xmin) },
            has_dv: d.dv_blk != INVALID_BLOCK_NUMBER,
            dv_settled: c == SIFT_VIS_PART_SETTLED_DV,
            heap_host: !h.heap.is_null(),
            sort_kind,
            has_envelope: heard || d.tid_max != 0,
            dirty_vm: false,
        };
        if h.live && heard && !vin.inserts_settled && d.level > 0 {
            let mut por_ptr3: *mut u8 = core::ptr::null_mut();
            if {
                scan::sift_pg_f2scan_f2_view_part_open(
                    h.rel.cast(),
                    ((&raw const *d).cast_mut()).cast(),
                    Default::default(),
                    (&raw mut por_ptr3).cast(),
                    false,
                    SIFT_PART_ID_ANY,
                    err,
                )
            } == SiftStatus::Ok
            {
                let mut ir_flag0: bool = Default::default();
                if {
                    scan::sift_pg_f2scan_part_inserts_visible(
                        h.rel.cast(),
                        por_ptr3.cast(),
                        h.snap.cast(),
                        &raw mut ir_flag0,
                        err,
                    )
                } == SiftStatus::Ok
                {
                    vin.inserts_settled = ir_flag0;
                }
            }
        }
        if !vin.inserts_settled
            && !vin.heap_host
            && !sort_kind
            && !vin.has_dv
            && xmin != 0
            && d.max_xid != 0
            && d.min_xid == d.max_xid
            && d.max_xid < xmin
            && { TransactionIdDidCommit(d.max_xid as u32) }
        {
            vin.inserts_settled = true;
        }
        if vin.inserts_settled && vin.heap_host && !sort_kind && !heard && vin.has_envelope {
            let mut vr_flag0: bool = Default::default();
            if {
                scan::sift_pg_f2scan_agg_vis_part_all_visible(
                    vis.cast(),
                    h.heap.cast(),
                    ((&raw const *d).cast_mut()).cast(),
                    &raw mut vr_flag0,
                    err,
                )
            } == SiftStatus::Ok
            {
                vin.dirty_vm = !vr_flag0;
            }
            let all_dirty: bool = (*projection_visibility).dirty.all_dirty;
            let nheap_blks: u32 = (*projection_visibility).dirty.nheap_blocks;
            let remapped: bool = (*projection_visibility).guard.remapped;
            vin.has_envelope = !all_dirty
                && ((d.tid_max >> 16) as u32) < nheap_blks
                && !remapped
                && { sift_agg_vis_trusted(vis) };
        }
        sift_proj_vis_class((&raw const vin).cast())
    }
}
pub unsafe fn sift_r3_pg_host_base_build(
    h_p: *const CSiftAggProjHost,
    plan_p: *mut *const c_void,
    sort_kind: bool,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let h = { &*h_p };
        let xmin = { sift_vis_snap_xmin(h.snap) };
        let mut b = MaybeUninit::<CSiftAggBaseParts>::zeroed();
        let bp = b.as_mut_ptr();
        let mut keys = [0u8; 1816];
        let mut time = [0u8; 40];
        let mut vm = [0u64; 19]; // AggVisMap 152 bytes
        let mut vis = [0u64; 73]; // SiftTblVis 584 bytes
        let mut nstaged = 0;
        let staged = if !h.heap.is_null() {
            let mut dr_ptr1: *mut u8 = core::ptr::null_mut();
            let mut dr_index1: i32 = Default::default();
            if {
                scan::sift_pg_f2scan_stage_dead(
                    h.rel.cast(),
                    (&raw mut dr_ptr1).cast(),
                    h.snap.cast(),
                    &raw mut dr_index1,
                    err,
                )
            } != SiftStatus::Ok
            {
                return;
            }
            nstaged = dr_index1;
            dr_ptr1
        } else {
            ptr::null_mut()
        };
        let mut str_r_ptr1: *mut u8 = core::ptr::null_mut();
        if {
            scan::sift_pg_f2scan_f2_staged_index(
                staged.cast(),
                (&raw mut str_r_ptr1).cast(),
                nstaged,
                err,
            )
        } != SiftStatus::Ok
        {
            return;
        }
        let staged_px = str_r_ptr1;
        let heard = if !h.heap.is_null() && !sort_kind {
            let mut hr_flag0: bool = Default::default();
            if {
                scan::sift_pg_f2scan_f2_deletes_heard(
                    h.rel.cast(),
                    h.heap.cast(),
                    h.snap.cast(),
                    &raw mut hr_flag0,
                    err,
                )
            } != SiftStatus::Ok
            {
                return;
            }
            hr_flag0
        } else {
            false
        };
        let mut ok = true;
        if !h.filter.is_null() {
            let mut f_buf = [0u8; 312];
            if scan::sift_pg_f2scan_f2_store_rel(h.store.cast(), f_buf.as_mut_ptr().cast(), err)
                != SiftStatus::Ok
            {
                return;
            }
            let preds = (*h.filter.cast::<ProjectionFilter>()).preds;
            let npreds: c_int = (*h.filter.cast::<ProjectionFilter>()).npreds;
            let mut kr = sift_pg_base::req!(expr::F2AsKeySet; count: npreds, relation: (h.rel).cast(), spec: (f_buf.as_mut_ptr()).cast(), predicates: (preds).cast(), keys: (keys.as_mut_ptr()).cast());
            let mut tr = sift_pg_base::req!(expr::F2AsTimeWindow; count: npreds, spec: (f_buf.as_mut_ptr()).cast(), predicates: (preds).cast(), window: (time.as_mut_ptr()).cast());
            if sift_f2as_key_set(&mut kr, err) != SiftStatus::Ok
                || sift_f2as_time_window(&mut tr, err) != SiftStatus::Ok
            {
                return;
            }
            ok = kr.valid && tr.valid;
        }
        if ok {
            let cur_cx = f2_cur_mcxt();
            if scan::sift_pg_f2scan_plan_ensure_hydrated(
                h.rel.cast(),
                plan_p.cast(),
                cur_cx.cast(),
                err,
            ) != SiftStatus::Ok
            {
                return;
            }
            let plan = *plan_p;
            let nseg: c_int = (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).npartitions;
            let parts_arr: *const CSiftPartitionEntry =
                (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>())
                    .partitions
                    .cast();
            let plists = (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).partlists;
            let tails: *const CSiftPartTailView = (*plan
                .cast::<sift_pg_table::types::CSiftPlanSnapshot>())
            .tails
            .cast();
            let mver: u64 =
                (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).manifest_version;
            let mut total = 0usize;
            for i in 0..nseg.max(0) as usize {
                total += (*plists.add(i)).nparts.max(0) as usize;
            }
            let cap = total.max(1);
            let nseg_u = nseg.max(0) as usize;
            {
                let b_ref = &mut *bp;
                b_ref.nseg = nseg;
                b_ref.part = f2_palloc_in(
                    ptr::null_mut(),
                    cap * size_of::<CSiftPartDesc>(),
                    false,
                    err,
                )
                .cast();
                b_ref.part_id = f2_palloc_in(ptr::null_mut(), cap * 4, false, err).cast();
                b_ref.part_seg = f2_palloc_in(ptr::null_mut(), cap * 4, false, err).cast();
                b_ref.vis = f2_palloc_in(ptr::null_mut(), cap * 4, false, err).cast();
                b_ref.cd_bloom = f2_palloc_in(ptr::null_mut(), cap * 8, true, err).cast();
                b_ref.seg_start =
                    f2_palloc_in(ptr::null_mut(), (nseg_u + 1) * 4, false, err).cast();
                b_ref.seg_pdel =
                    f2_palloc_in(ptr::null_mut(), nseg_u.max(1) * 8, false, err).cast();
            }
            if crate::common::err_failed(err) {
                return;
            }
            {
                sift_agg_vis_init(vm.as_mut_ptr().cast(), f2_cur_mcxt())
            };
            if !h.live {
                if {
                    scan::sift_pg_f2scan_tbl_f2_vis_begin(
                        (vis.as_mut_ptr()).cast(),
                        h.rel.cast(),
                        h.snap.cast(),
                        err,
                    )
                } != SiftStatus::Ok
                {
                    return;
                }
            }
            if !h.heap.is_null() {
                if {
                    scan::sift_pg_f2scan_agg_vis_fence(
                        (vm.as_mut_ptr()).cast(),
                        h.rel.cast(),
                        h.snap.cast(),
                        mver,
                        err,
                    )
                } != SiftStatus::Ok
                {
                    return;
                }
            }
            let b_ref = { &mut *bp };
            for i in 0..nseg_u {
                let (e, tv, plist) = (parts_arr.add(i), tails.add(i), plists.add(i));
                let nparts: c_int = (*plist).nparts;
                let lparts: *const CSiftPartDesc = (*plist).parts;
                let mut win = [0u8; 40];
                {
                    *b_ref.seg_start.add(i) = b_ref.n;
                    *b_ref.seg_pdel.add(i) = ptr::null();
                }
                if !h.filter.is_null() {
                    let mut sel = sift_pg_base::req!(expr::F2AsSelectEntry; entry: (e.cast_mut()).cast(), view: (tv.cast_mut()).cast(), keys: (keys.as_mut_ptr()).cast(), time: (time.as_mut_ptr()).cast(), window: (win.as_mut_ptr()).cast());
                    let matches = {
                        sift_f2as_select_entry(&mut sel, err) == SiftStatus::Ok
                            && sel.selected
                            && expr::matches_entry_time(sel.entry, win.as_mut_ptr().cast(), err)
                    };
                    match check_filter_pair(matches, err) {
                        Err(()) => return,
                        Ok(false) => continue,
                        Ok(true) => {}
                    }
                }
                for k in 0..nparts.max(0) as usize {
                    let lp = { lparts.add(k) };
                    if !h.filter.is_null() {
                        let matches = {
                            expr::part_matches(
                                lp.cast_mut().cast(),
                                keys.as_mut_ptr().cast(),
                                win.as_mut_ptr().cast(),
                                err,
                            )
                        };
                        match check_filter_pair(matches, err) {
                            Err(()) => return,
                            Ok(false) => continue,
                            Ok(true) => {}
                        }
                    }
                    if b_ref.n == { *b_ref.seg_start.add(i) } {
                        let mut phr_ptr3: *mut u8 = core::ptr::null_mut();
                        if {
                            scan::sift_pg_f2scan_tbl_f2_pending_index_head(
                                h.rel.cast(),
                                h.snap.cast(),
                                staged_px.cast(),
                                (&raw mut phr_ptr3).cast(),
                                h.heap.is_null(),
                                (*tv).pd_head,
                                (*e).part_id,
                                err,
                            )
                        } != SiftStatus::Ok
                        {
                            return;
                        }
                        {
                            *b_ref.seg_pdel.add(i) = phr_ptr3.cast()
                        };
                    }
                    let bn = b_ref.n as usize;
                    let dst = { b_ref.part.add(bn) };
                    {
                        *dst = *lp
                    };
                    if { scan::sift_pg_f2scan_dv_refresh_desc(h.rel.cast(), dst.cast(), err) }
                        != SiftStatus::Ok
                    {
                        return;
                    }
                    let pv = {
                        f2as_excl_part_vis(
                            h,
                            &*dst,
                            sort_kind,
                            heard,
                            xmin,
                            vm.as_mut_ptr().cast(),
                            err,
                        )
                    };
                    if crate::common::err_failed(err) {
                        return;
                    }
                    {
                        *b_ref.part_id.add(bn) = (*e).part_id as u32;
                        *b_ref.part_seg.add(bn) = i as c_int;
                        *b_ref.vis.add(bn) = pv;
                    }
                    if !h.live
                        && { (*tv).has_col_delta }
                        && ({ (*lp).ext_flags } & SIFT_PART_EXT_SLAB) == 0
                    {
                        let mut br_value1: u64 = h.preagg_inputs;
                        if {
                            scan::sift_pg_f2scan_col_delta_part_att_bloom(
                                h.rel.cast(),
                                (e.cast_mut()).cast(),
                                (tv.cast_mut()).cast(),
                                (lp.cast_mut()).cast(),
                                (vis.as_mut_ptr()).cast(),
                                Default::default(),
                                mver,
                                &raw mut br_value1,
                                err,
                            )
                        } != SiftStatus::Ok
                        {
                            return;
                        }
                        let bl = br_value1;
                        let out_bl = if !h.heap.is_null() && h.preagg_inputs == 0 && bl != 0 {
                            u64::MAX
                        } else {
                            bl
                        };
                        {
                            *b_ref.cd_bloom.add(bn) = out_bl
                        };
                    }
                    b_ref.n += 1;
                }
            }
            {
                *b_ref.seg_start.add(nseg_u) = b_ref.n;
                ptr::copy_nonoverlapping(vm.as_ptr(), b_ref.dirty_pad.as_mut_ptr(), 4);
            }
        }
        {
            ptr::copy_nonoverlapping(
                bp.cast::<u8>(),
                out.cast::<u8>(),
                size_of::<CSiftAggBaseParts>(),
            )
        };
    }
}
pub unsafe fn sift_r3_pg_host_dv_dead(
    h_p: *const CSiftAggProjHost,
    b_p: *const CSiftAggBaseParts,
    i: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let (h, b) = { (&*h_p, &*b_p) };
        let (d, pid) = { (b.part.add(i as usize), *b.part_id.add(i as usize)) };
        let rel = if !h.heap.is_null() { h.heap } else { h.rel };
        let mut snr = sift_pg_base::req!(expr::F2AsSnapshot; snapshot: (h.snap).cast(), relation: (rel).cast());
        if { sift_f2as_snapshot(&mut snr, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let ssi = if snr.conflict { rel } else { ptr::null_mut() };
        let mut por_ptr3: *mut u8 = core::ptr::null_mut();
        if {
            scan::sift_pg_f2scan_f2_view_part_open(
                h.rel.cast(),
                d.cast(),
                Default::default(),
                (&raw mut por_ptr3).cast(),
                false,
                pid,
                err,
            )
        } != SiftStatus::Ok
        {
            return ptr::null_mut();
        }
        let part = por_ptr3.cast::<CSiftPart>();
        let mut gdr_ptr2: *mut u8 = core::ptr::null_mut();
        if {
            scan::sift_pg_f2scan_part_granule_dir(
                h.rel.cast(),
                part.cast(),
                (&raw mut gdr_ptr2).cast(),
                err,
            )
        } != SiftStatus::Ok
        {
            return ptr::null_mut();
        }
        let dir = gdr_ptr2.cast::<CGranuleDesc>();
        let ngran = { (*part).hdr.ngranules };
        let grows =
            { f2_palloc_in(ptr::null_mut(), ngran.max(1) as usize * 2, false, err) }.cast::<u16>();
        if crate::common::err_failed(err) {
            return ptr::null_mut();
        }
        for g in 0..ngran as usize {
            {
                *grows.add(g) = (*dir.add(g)).nrows
            };
        }
        let mut dvr_ptr3: *mut u8 = core::ptr::null_mut();
        if {
            scan::sift_pg_f2scan_dv_read(
                h.rel.cast(),
                d.cast(),
                grows.cast(),
                (&raw mut dvr_ptr3).cast(),
                pid,
                err,
            )
        } != SiftStatus::Ok
        {
            {
                pfree(grows.cast())
            };
            return ptr::null_mut();
        }
        let dv = dvr_ptr3;
        let ndead = { sift_dv_ndead(dv.cast()) }.max(1) as usize;
        let dead = { f2_palloc_in(ptr::null_mut(), ndead * 8, false, err) }.cast::<u64>();
        if crate::common::err_failed(err) {
            {
                pfree(grows.cast())
            };
            return ptr::null_mut();
        }
        let mut rows = [0u16; SIFT_GRANULE_ROWS];
        let mut n = 0usize;
        let ndirty: c_int =
            (*dv.cast::<sift_pg_f2_storage::storage::compact::exec::CSiftDv>()).ndirty;
        let gran_arr = (*dv.cast::<sift_pg_f2_storage::storage::compact::exec::CSiftDv>()).gran;
        for k in 0..ndirty.max(0) as usize {
            let dg = gran_arr.add(k);
            if !ssi.is_null() {
                if {
                    scan::sift_pg_f2scan_dv_conflict_out(dg.cast(), ssi.cast(), h.snap.cast(), err)
                } != SiftStatus::Ok
                {
                    {
                        pfree(grows.cast())
                    };
                    return ptr::null_mut();
                }
            }
            let mut vr_oid0: u32 = Default::default();
            if {
                scan::sift_pg_f2scan_dv_visible_rows(
                    dg.cast(),
                    h.snap.cast(),
                    (rows.as_mut_ptr()).cast(),
                    &raw mut vr_oid0,
                    SIFT_GRANULE_ROWS as u32,
                    err,
                )
            } != SiftStatus::Ok
            {
                {
                    pfree(grows.cast())
                };
                return ptr::null_mut();
            }
            let nr = vr_oid0 as usize;
            let tids = if nr > 0 {
                let mut tr_ptr3: *mut u8 = core::ptr::null_mut();
                if scan::sift_pg_f2scan_part_read_tids(
                    h.rel.cast(),
                    part.cast(),
                    dir.cast(),
                    (&raw mut tr_ptr3).cast(),
                    (*dg).granule_id,
                    err,
                ) != SiftStatus::Ok
                {
                    pfree(grows.cast());
                    return ptr::null_mut();
                }
                tr_ptr3.cast::<u64>()
            } else {
                ptr::null_mut()
            };
            if { sift_f2as_interrupts(err) } != SiftStatus::Ok {
                if !tids.is_null() {
                    {
                        pfree(tids.cast())
                    };
                }
                {
                    pfree(grows.cast())
                };
                return ptr::null_mut();
            }
            for r in 0..nr {
                {
                    *dead.add(n) = *tids.add(usize::from(rows[r]));
                    n += 1;
                }
            }
            if !tids.is_null() {
                {
                    pfree(tids.cast())
                };
            }
        }
        {
            pfree(grows.cast())
        };
        if n == 0 {
            return ptr::null_mut();
        }
        let mut pbr_ptr1: *mut u8 = core::ptr::null_mut();
        if {
            scan::sift_pg_f2scan_pdel_idx_build(
                dead.cast(),
                (&raw mut pbr_ptr1).cast(),
                n as c_int,
                err,
            )
        } != SiftStatus::Ok
        {
            return ptr::null_mut();
        }
        pbr_ptr1.cast()
    }
}
#[repr(C)]
pub(crate) struct F2AsRestScan {
    h: *const CSiftAggProjHost,
    leaves: *const c_int,
    nleaves: c_int,
    _pad0: u32,
    fn_cb: *const c_void,
    arg: *mut c_void,
    row: *mut CSiftCell,
    vet: [u64; 10], // SiftAggVet 80 bytes
    vm_blk: u32,
    vm_visible: bool,
    _pad1: [u8; 3],
    guard: CSiftVisF2Guard,
}
pub(crate) unsafe fn f2as_excl_rest_sink_rs(arg: *mut F2AsRestScan, b_p: *mut CF2Batch) {
    unsafe {
        let s = { &mut *arg };
        let (h, b) = { (&*s.h, &*b_p) };
        if !h.heap.is_null() {
            let g_pgen: u64 = s.guard.part_gen;
            if b.part.is_null() || g_pgen != (*b.part).part_gen {
                sift_vis_f2_desc((&raw mut s.guard), b.part.cast());
                s.vm_blk = INVALID_BLOCK_NUMBER;
            }
        }
        for r in 0..b.n.max(0) as usize {
            let w = r >> 6;
            let bit = 1u64 << (r & 63);
            let live = { (*b.live.add(w) & bit) != 0 };
            let maybe = { (*b.maybe.add(w) & bit) != 0 };
            if !(live || maybe) {
                continue;
            }
            let tid = { *b.tid.add(r) };
            if !h.heap.is_null() {
                let mut vr_flag0: bool = Default::default();
                {
                    pg_rs_call(ptr::null_mut(), |eb| {
                        scan::sift_pg_f2scan_agg_vet_f2_row(
                            (s.vet.as_mut_ptr()).cast(),
                            (&raw mut s.guard).cast(),
                            (&raw mut s.vm_blk).cast(),
                            (&raw mut s.vm_visible).cast(),
                            &raw mut vr_flag0,
                            tid,
                            eb,
                        )
                    })
                };
                if !vr_flag0 {
                    continue;
                }
            }
            for i in 0..s.nleaves.max(0) as usize {
                let lf = { *s.leaves.add(i) } as usize;
                {
                    *s.row.add(lf) = sift_r3_rs_cell_of_view(&*b.views.add(lf), r as c_int)
                };
            }
            let pass = {
                sift_proj_preds_pass(h.preds.cast(), h.npreds, s.row)
                    || !sift_proj_preds_decidable(h.preds.cast(), h.npreds, s.row)
            };
            if pass {
                let mut cr = expr::F2AsRow {
                    callback: (s.fn_cb.cast_mut()).cast(),
                    context: (s.arg).cast(),
                    tid: tid,
                    row: (s.row).cast(),
                };
                {
                    pg_rs_call(ptr::null_mut(), |eb| sift_f2as_row(&mut cr, eb))
                };
            }
        }
    }
}
pub unsafe fn sift_r3_pg_host_assert_plan_hydrated(
    plan: *const sift_abi::handles::Plan,
    err: *mut SiftErrBuf,
) {
    unsafe {
        if plan.is_null()
            || (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>())
                .tails
                .is_null()
        {
            let mut er = expr::F2AsInvariant {
                message: c"projection remainder scan requires a hydrated manifest snapshot"
                    .as_ptr()
                    .cast_mut(),
                ..Default::default()
            };
            let _ = sift_f2as_invariant(&mut er, err);
        }
    }
}
struct F2asExclScanRestArgs {
    h_p: *const CSiftAggProjHost,
    plan: *const sift_abi::handles::Plan,
    skip: *const u64,
    nskip: c_int,
    leaves: *const c_int,
    nleaves: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
    is_col: bool,
    err: *mut SiftErrBuf,
}
unsafe fn f2as_excl_scan_rest(
    F2asExclScanRestArgs {
        h_p,
        plan,
        skip,
        nskip,
        leaves,
        nleaves,
        fn_cb,
        arg,
        is_col,
        err,
    }: F2asExclScanRestArgs,
) -> bool {
    unsafe {
        let h = &*h_p.cast::<CSiftAggProjHost>();
        let ncols: c_int = (*h.store).ncols;
        let row = (f2_palloc_in(
            ptr::null_mut(),
            ncols.max(1) as usize * size_of::<CSiftCell>(),
            true,
            err,
        ))
        .cast::<CSiftCell>();
        if crate::common::err_failed(err) {
            return false;
        }
        for c in 0..ncols.max(0) as usize {
            {
                (*row.add(c)).isnull = true
            };
        }
        let mut s = F2AsRestScan {
            h,
            leaves,
            nleaves,
            _pad0: 0,
            fn_cb,
            arg,
            row,
            vet: [0; 10],
            vm_blk: INVALID_BLOCK_NUMBER,
            vm_visible: false,
            _pad1: [0; 3],
            guard: core::mem::zeroed(),
        };
        let rest_cb = { cbs_ext().rest_sink }; // f2as_rest_sink_cb
        if is_col {
            if {
                scan::sift_pg_f2scan_agg_vet_begin(
                    (s.vet.as_mut_ptr()).cast(),
                    h.heap.cast(),
                    h.snap.cast(),
                    Default::default(),
                    err,
                )
            } != SiftStatus::Ok
            {
                {
                    pfree(row.cast())
                };
                return false;
            }
            let mver: u64 =
                (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).manifest_version;
            sift_vis_f2_begin((&raw mut s.guard), h.rel, mver);
            let mut bsr_ptr3: *mut u8 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_index_beginscan(
                h.heap.cast(),
                h.rel.cast(),
                h.snap.cast(),
                (&raw mut bsr_ptr3).cast(),
                h.nkeys,
                err,
            ) != SiftStatus::Ok
            {
                pfree(row.cast());
                return false;
            }
            let scan = bsr_ptr3;
            if { scan::sift_pg_f2scan_index_rescan(scan.cast(), h.keys.cast(), h.nkeys, err) }
                != SiftStatus::Ok
            {
                {
                    pfree(row.cast())
                };
                return false;
            }
            {
                sift_f2_scan_skip_parts(scan.cast(), skip, nskip);
                sift_f2_scan_set_plan(scan.cast(), plan.cast());
                let _ = crate::scan::fetch_part::sift_r3_rs_scan_sink_run(
                    scan.cast(),
                    rest_cb.cast(),
                    (&raw mut s).cast(),
                    leaves,
                    nleaves,
                    true,
                    &mut *err,
                );
            }
            let _ = { scan::sift_pg_f2scan_index_endscan(scan.cast(), err) };
            let _ = { scan::sift_pg_f2scan_agg_vet_end((s.vet.as_mut_ptr()).cast(), err) };
        } else {
            let mut q: crate::proj::host_store::CSiftStoreQuals = core::mem::zeroed();
            let cur_cx = f2_cur_mcxt();
            sift_r3_pg_store_key_preds(
                h.rel,
                h.store,
                h.keys.cast(),
                h.nkeys,
                cur_cx,
                &raw mut q,
                err,
            );
            if crate::common::err_failed(err) {
                {
                    pfree(row.cast())
                };
                return false;
            }
            let possible: bool = q.possible;
            if possible {
                let mut o: sift_pg_table::types::CSiftStoreScanOpts = core::mem::zeroed();
                o.rel = h.rel;
                o.store = h.store;
                o.snap = h.snap;
                o.preds = q.preds.cast();
                o.npreds = q.npreds;
                o.leaves = leaves;
                o.nleaves = nleaves;
                o.skip_gens = skip;
                o.nskip_gens = nskip;
                o.plan = plan.cast();
                o.emit_maybe = true;
                let _ = scan::sift_pg_f2scan_f2_store_scan_sink(
                    (&raw mut o).cast(),
                    rest_cb.cast(),
                    (&raw mut s).cast(),
                    err,
                );
            }
        }
        {
            pfree(row.cast())
        };
        !crate::common::err_failed(err)
    }
}
#[derive(Debug)]
pub struct SiftR3PgHostScanRestColArgs {
    pub h: *const c_void,
    pub plan: *const sift_abi::handles::Plan,
    pub skip: *const u64,
    pub nskip: c_int,
    pub leaves: *const c_int,
    pub nleaves: c_int,
    pub fn_cb: *const c_void,
    pub arg: *mut c_void,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_pg_host_scan_rest_col(
    SiftR3PgHostScanRestColArgs {
        h,
        plan,
        skip,
        nskip,
        leaves,
        nleaves,
        fn_cb,
        arg,
        err,
    }: SiftR3PgHostScanRestColArgs,
) -> bool {
    unsafe {
        f2as_excl_scan_rest(F2asExclScanRestArgs {
            h_p: h.cast(),
            plan,
            skip,
            nskip,
            leaves,
            nleaves,
            fn_cb,
            arg,
            is_col: true,
            err,
        })
    }
}
#[derive(Debug)]
pub struct SiftR3PgHostScanRestTableArgs {
    pub h: *const c_void,
    pub plan: *const sift_abi::handles::Plan,
    pub skip: *const u64,
    pub nskip: c_int,
    pub leaves: *const c_int,
    pub nleaves: c_int,
    pub fn_cb: *const c_void,
    pub arg: *mut c_void,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_pg_host_scan_rest_table(
    SiftR3PgHostScanRestTableArgs {
        h,
        plan,
        skip,
        nskip,
        leaves,
        nleaves,
        fn_cb,
        arg,
        err,
    }: SiftR3PgHostScanRestTableArgs,
) -> bool {
    unsafe {
        f2as_excl_scan_rest(F2asExclScanRestArgs {
            h_p: h.cast(),
            plan,
            skip,
            nskip,
            leaves,
            nleaves,
            fn_cb,
            arg,
            is_col: false,
            err,
        })
    }
}
fn check_filter_pair(pass: bool, err: *mut SiftErrBuf) -> Result<bool, ()> {
    if !pass && crate::common::err_failed(err) {
        return Err(());
    }
    Ok(pass)
}
