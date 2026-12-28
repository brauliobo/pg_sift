use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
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
    SiftF2AsPgReq, cbs_ext, f2_cur_mcxt, f2_op_err, f2_palloc_in, sift_f2as_entry_time,
    sift_f2as_interrupts, sift_f2as_invariant, sift_f2as_key_set, sift_f2as_part_overlap,
    sift_f2as_part_time, sift_f2as_row, sift_f2as_select_entry, sift_f2as_snapshot,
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
use core::mem::size_of;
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
        let c = sift_vis_part_class((&raw const *d).cast(), false, xmin);
        let mut vin = CSiftProjVisIn {
            inserts_settled: sift_vis_part_inserts_settled((&raw const *d).cast(), xmin),
            has_dv: d.dv_blk != INVALID_BLOCK_NUMBER,
            dv_settled: c == SIFT_VIS_PART_SETTLED_DV,
            heap_host: !h.heap.is_null(),
            sort_kind,
            has_envelope: heard || d.tid_max != 0,
            dirty_vm: false,
        };
        if h.live && heard && !vin.inserts_settled && d.level > 0 {
            let mut por = SiftF2AsPgReq::sub(8)
                .b(0, false)
                .u(0, SIFT_PART_ID_ANY)
                .ptrs((h.rel, (&raw const *d).cast_mut()));
            if f2_op_err(5, &mut por, err) == SiftStatus::Ok {
                let mut ir = SiftF2AsPgReq::sub(16).ptrs((h.rel, por.p[3], h.snap));
                if f2_op_err(5, &mut ir, err) == SiftStatus::Ok {
                    vin.inserts_settled = ir.b[0];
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
            && TransactionIdDidCommit(d.max_xid as u32)
        {
            vin.inserts_settled = true;
        }
        if vin.inserts_settled && vin.heap_host && !sort_kind && !heard && vin.has_envelope {
            let mut vr = SiftF2AsPgReq::sub(9).ptrs((vis, h.heap, (&raw const *d).cast_mut()));
            if f2_op_err(10, &mut vr, err) == SiftStatus::Ok {
                vin.dirty_vm = !vr.b[0];
            }
            let all_dirty: bool = (*projection_visibility).dirty.all_dirty;
            let nheap_blks: u32 = (*projection_visibility).dirty.nheap_blocks;
            let remapped: bool = (*projection_visibility).guard.remapped;
            vin.has_envelope = !all_dirty
                && ((d.tid_max >> 16) as u32) < nheap_blks
                && !remapped
                && sift_agg_vis_trusted(vis);
        }
        sift_proj_vis_class((&raw const vin).cast())
    }
}
pub unsafe fn sift_r3_pg_host_base_build(
    h_p: *const c_void,
    plan_p: *mut *const c_void,
    sort_kind: bool,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let h = &*h_p.cast::<CSiftAggProjHost>();
        let xmin = sift_vis_snap_xmin(h.snap);
        let mut b: CSiftAggBaseParts = FromZeros::new_zeroed();
        let bp = &raw mut b;
        let mut keys = [0u8; 1816];
        let mut time = [0u8; 40];
        let mut vm = [0u64; 19]; // AggVisMap 152 bytes
        let mut vis = [0u64; 73]; // SiftTblVis 584 bytes
        let mut nstaged = 0;
        let staged = if !h.heap.is_null() {
            let mut dr = SiftF2AsPgReq::sub(1).p(0, h.rel).p(2, h.snap);
            if f2_op_err(4, &mut dr, err) != SiftStatus::Ok {
                return;
            }
            nstaged = dr.i32s[1];
            dr.p[1]
        } else {
            ptr::null_mut()
        };
        let mut str_r = SiftF2AsPgReq::sub(4).i(1, nstaged).p(0, staged);
        if f2_op_err(4, &mut str_r, err) != SiftStatus::Ok {
            return;
        }
        let staged_px = str_r.p[1];
        let heard = if !h.heap.is_null() && !sort_kind {
            let mut hr = SiftF2AsPgReq::sub(12).ptrs((h.rel, h.heap, h.snap));
            if f2_op_err(10, &mut hr, err) != SiftStatus::Ok {
                return;
            }
            hr.b[0]
        } else {
            false
        };
        let mut ok = true;
        if !h.filter.is_null() {
            let mut f_buf = [0u8; 312];
            let mut srr = SiftF2AsPgReq::sub(5).ptrs((h.store, f_buf.as_mut_ptr()));
            if f2_op_err(3, &mut srr, err) != SiftStatus::Ok {
                return;
            }
            let preds: *mut c_void = (*h.filter.cast::<ProjectionFilter>()).preds;
            let npreds: c_int = (*h.filter.cast::<ProjectionFilter>()).npreds;
            let mut kr = SiftF2AsPgReq::default()
                .i(1, npreds)
                .p(0, h.rel)
                .p(1, f_buf.as_mut_ptr())
                .p(2, preds)
                .p(3, keys.as_mut_ptr());
            let mut tr = SiftF2AsPgReq::default()
                .i(1, npreds)
                .p(0, f_buf.as_mut_ptr())
                .p(1, preds)
                .p(2, time.as_mut_ptr());
            if sift_f2as_key_set(&mut kr, err) != SiftStatus::Ok
                || sift_f2as_time_window(&mut tr, err) != SiftStatus::Ok
            {
                return;
            }
            ok = kr.b[0] && tr.b[0];
        }
        if ok {
            let cur_cx = f2_cur_mcxt();
            let mut ehr = SiftF2AsPgReq::sub(6).ptrs((h.rel, plan_p, cur_cx));
            if f2_op_err(4, &mut ehr, err) != SiftStatus::Ok {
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
            sift_agg_vis_init(vm.as_mut_ptr().cast(), cur_cx);
            if !h.live {
                let mut tvr = SiftF2AsPgReq::sub(11).ptrs((vis.as_mut_ptr(), h.rel, h.snap));
                if f2_op_err(10, &mut tvr, err) != SiftStatus::Ok {
                    return;
                }
            }
            if !h.heap.is_null() {
                let mut fr = SiftF2AsPgReq::sub(6)
                    .ptrs((vm.as_mut_ptr(), h.rel, h.snap))
                    .u64v(0, mver);
                if f2_op_err(10, &mut fr, err) != SiftStatus::Ok {
                    return;
                }
            }
            let b_ref = &mut *bp;
            for i in 0..nseg_u {
                let (e, tv, plist) = (parts_arr.add(i), tails.add(i), plists.add(i));
                let nparts: c_int = (*plist).nparts;
                let lparts: *const CSiftPartDesc = (*plist).parts;
                let mut win = [0u8; 40];
                *b_ref.seg_start.add(i) = b_ref.n;
                *b_ref.seg_pdel.add(i) = ptr::null();
                if !h.filter.is_null() {
                    let sel = SiftF2AsPgReq::default().ptrs((
                        e.cast_mut(),
                        tv.cast_mut(),
                        keys.as_mut_ptr(),
                        time.as_mut_ptr(),
                        win.as_mut_ptr(),
                    ));
                    match check_filter_pair(
                        sift_f2as_select_entry,
                        sift_f2as_entry_time,
                        sel,
                        win.as_mut_ptr(),
                        err,
                    ) {
                        Err(()) => return,
                        Ok(false) => continue,
                        Ok(true) => {}
                    }
                }
                for k in 0..nparts.max(0) as usize {
                    let lp = lparts.add(k);
                    if !h.filter.is_null() {
                        let ovr = SiftF2AsPgReq::default().ptrs((lp.cast_mut(), keys.as_mut_ptr()));
                        match check_filter_pair(
                            sift_f2as_part_overlap,
                            sift_f2as_part_time,
                            ovr,
                            win.as_mut_ptr(),
                            err,
                        ) {
                            Err(()) => return,
                            Ok(false) => continue,
                            Ok(true) => {}
                        }
                    }
                    if b_ref.n == *b_ref.seg_start.add(i) {
                        let mut phr = SiftF2AsPgReq::sub(0)
                            .b(0, h.heap.is_null())
                            .u64v(0, (*e).part_id)
                            .u(0, (*tv).pd_head)
                            .ptrs((h.rel, h.snap, staged_px));
                        if f2_op_err(5, &mut phr, err) != SiftStatus::Ok {
                            return;
                        }
                        *b_ref.seg_pdel.add(i) = phr.p[3];
                    }
                    let bn = b_ref.n as usize;
                    let dst = b_ref.part.add(bn);
                    *dst = *lp;
                    let mut rdr = SiftF2AsPgReq::sub(11).ptrs((h.rel, dst));
                    if f2_op_err(6, &mut rdr, err) != SiftStatus::Ok {
                        return;
                    }
                    let pv = f2as_excl_part_vis(
                        h,
                        &*dst,
                        sort_kind,
                        heard,
                        xmin,
                        vm.as_mut_ptr().cast(),
                        err,
                    );
                    if crate::common::err_failed(err) {
                        return;
                    }
                    *b_ref.part_id.add(bn) = (*e).part_id as u32;
                    *b_ref.part_seg.add(bn) = i as i32;
                    *b_ref.vis.add(bn) = pv;
                    if !h.live && (*tv).has_col_delta && ((*lp).ext_flags & SIFT_PART_EXT_SLAB) == 0
                    {
                        let mut br = SiftF2AsPgReq::sub(6)
                            .ptrs((
                                h.rel,
                                e.cast_mut(),
                                tv.cast_mut(),
                                lp.cast_mut(),
                                vis.as_mut_ptr(),
                            ))
                            .u64v(0, mver)
                            .u64v(1, h.preagg_inputs);
                        if f2_op_err(6, &mut br, err) != SiftStatus::Ok {
                            return;
                        }
                        let bl = br.u64s[1];
                        let out_bl = if !h.heap.is_null() && h.preagg_inputs == 0 && bl != 0 {
                            u64::MAX
                        } else {
                            bl
                        };
                        *b_ref.cd_bloom.add(bn) = out_bl;
                    }
                    b_ref.n += 1;
                }
            }
            *b_ref.seg_start.add(nseg_u) = b_ref.n;
            ptr::copy_nonoverlapping(vm.as_ptr(), b_ref.dirty_pad.as_mut_ptr(), 4);
        }
        ptr::copy_nonoverlapping(
            bp.cast::<u8>(),
            out.cast::<u8>(),
            size_of::<CSiftAggBaseParts>(),
        );
    }
}
pub unsafe fn sift_r3_pg_host_dv_dead(
    h_p: *const c_void,
    b_p: *const c_void,
    i: c_int,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let (h, b) = (
            &*h_p.cast::<CSiftAggProjHost>(),
            &*b_p.cast::<CSiftAggBaseParts>(),
        );
        let (d, pid) = (b.part.add(i as usize), *b.part_id.add(i as usize));
        let rel = if !h.heap.is_null() { h.heap } else { h.rel };
        let mut snr = SiftF2AsPgReq::default().p(0, h.snap).p(2, rel);
        if sift_f2as_snapshot(&mut snr, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let ssi = if snr.b[3] { rel } else { ptr::null_mut() };
        let mut por = SiftF2AsPgReq::sub(8).b(0, false).u(0, pid).ptrs((h.rel, d));
        if f2_op_err(5, &mut por, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let part = por.p[3].cast::<CSiftPart>();
        let mut gdr = SiftF2AsPgReq::sub(9).ptrs((h.rel, part));
        if f2_op_err(5, &mut gdr, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let dir = gdr.p[2].cast::<CGranuleDesc>();
        let ngran = (*part).hdr.ngranules;
        let grows =
            f2_palloc_in(ptr::null_mut(), ngran.max(1) as usize * 2, false, err).cast::<u16>();
        if crate::common::err_failed(err) {
            return ptr::null_mut();
        }
        for g in 0..ngran as usize {
            *grows.add(g) = (*dir.add(g)).nrows;
        }
        let mut dvr = SiftF2AsPgReq::sub(8).u(0, pid).ptrs((h.rel, d, grows));
        if f2_op_err(6, &mut dvr, err) != SiftStatus::Ok {
            pfree(grows.cast());
            return ptr::null_mut();
        }
        let dv = dvr.p[3];
        let ndead = sift_dv_ndead(dv.cast()).max(1) as usize;
        let dead = f2_palloc_in(ptr::null_mut(), ndead * 8, false, err).cast::<u64>();
        if crate::common::err_failed(err) {
            pfree(grows.cast());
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
                let mut cr = SiftF2AsPgReq::sub(9).ptrs((dg, ssi, h.snap));
                if f2_op_err(6, &mut cr, err) != SiftStatus::Ok {
                    pfree(grows.cast());
                    return ptr::null_mut();
                }
            }
            let mut vr = SiftF2AsPgReq::sub(10).u(1, SIFT_GRANULE_ROWS as u32).ptrs((
                dg,
                h.snap,
                rows.as_mut_ptr(),
            ));
            if f2_op_err(6, &mut vr, err) != SiftStatus::Ok {
                pfree(grows.cast());
                return ptr::null_mut();
            }
            let nr = vr.u32s[0] as usize;
            let tids = if nr > 0 {
                let mut tr = SiftF2AsPgReq::sub(10)
                    .u(0, (*dg).granule_id)
                    .ptrs((h.rel, part, dir));
                if f2_op_err(5, &mut tr, err) != SiftStatus::Ok {
                    pfree(grows.cast());
                    return ptr::null_mut();
                }
                tr.p[3].cast::<u64>()
            } else {
                ptr::null_mut()
            };
            let mut cf = SiftF2AsPgReq::default();
            if sift_f2as_interrupts(&mut cf, err) != SiftStatus::Ok {
                if !tids.is_null() {
                    pfree(tids.cast());
                }
                pfree(grows.cast());
                return ptr::null_mut();
            }
            for r in 0..nr {
                *dead.add(n) = *tids.add(usize::from(rows[r]));
                n += 1;
            }
            if !tids.is_null() {
                pfree(tids.cast());
            }
        }
        pfree(grows.cast());
        if n == 0 {
            return ptr::null_mut();
        }
        let mut pbr = SiftF2AsPgReq::sub(1).i(1, n as i32).p(0, dead);
        if f2_op_err(5, &mut pbr, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        pbr.p[1]
    }
}
#[repr(C)]
struct F2AsRestScan {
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
pub(crate) unsafe fn f2as_excl_rest_sink_rs(arg: *mut c_void, b_p: *mut c_void) {
    unsafe {
        let s = &mut *arg.cast::<F2AsRestScan>();
        let (h, b) = (&*s.h, &*b_p.cast::<CF2Batch>());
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
            let live = (*b.live.add(w) & bit) != 0;
            let maybe = (*b.maybe.add(w) & bit) != 0;
            if !(live || maybe) {
                continue;
            }
            let tid = *b.tid.add(r);
            if !h.heap.is_null() {
                let mut vr = SiftF2AsPgReq::sub(4)
                    .ptrs((
                        s.vet.as_mut_ptr(),
                        &raw mut s.guard,
                        &raw mut s.vm_blk,
                        &raw mut s.vm_visible,
                    ))
                    .u64v(0, tid);
                pg_global::call(|eb| f2_op_err(10, &mut vr, eb));
                if !vr.b[0] {
                    continue;
                }
            }
            for i in 0..s.nleaves.max(0) as usize {
                let lf = (*s.leaves.add(i)) as usize;
                *s.row.add(lf) = sift_r3_rs_cell_of_view(&*b.views.add(lf), r as i32);
            }
            let pass = sift_proj_preds_pass(h.preds.cast(), h.npreds, s.row)
                || !sift_proj_preds_decidable(h.preds.cast(), h.npreds, s.row);
            if pass {
                let mut cr = SiftF2AsPgReq::default()
                    .p(0, s.fn_cb.cast_mut())
                    .p(1, s.arg)
                    .u64v(0, tid)
                    .p(2, s.row);
                pg_global::call(|eb| sift_f2as_row(&mut cr, eb));
            }
        }
    }
}
pub unsafe fn sift_r3_pg_host_assert_plan_hydrated(plan: *const c_void, err: &mut SiftErrBuf) {
    unsafe {
        if plan.is_null() || { (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).tails }
            .is_null()
        {
            let mut er = SiftF2AsPgReq::default();
            er.p[0] = c"projection remainder scan requires a hydrated manifest snapshot"
                .as_ptr()
                .cast_mut()
                .cast();
            let _ = sift_f2as_invariant(&mut er, err);
        }
    }
}
struct F2asExclScanRestArgs<'a0> {
    h_p: *const c_void,
    plan: *const c_void,
    skip: *const u64,
    nskip: c_int,
    leaves: *const c_int,
    nleaves: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
    is_col: bool,
    err: &'a0 mut SiftErrBuf,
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
    }: F2asExclScanRestArgs<'_>,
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
            (*row.add(c)).isnull = true;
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
            guard: FromZeros::new_zeroed(),
        };
        let rest_cb = cbs_ext().p[1]; // f2as_rest_sink_cb
        if is_col {
            let mut vbr = SiftF2AsPgReq::sub(0).ptrs((s.vet.as_mut_ptr(), h.heap, h.snap));
            if f2_op_err(10, &mut vbr, err) != SiftStatus::Ok {
                pfree(row.cast());
                return false;
            }
            let mver: u64 =
                (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).manifest_version;
            sift_vis_f2_begin((&raw mut s.guard), h.rel, mver);
            let mut bsr = SiftF2AsPgReq::sub(0)
                .i(1, h.nkeys)
                .ptrs((h.heap, h.rel, h.snap));
            if f2_op_err(9, &mut bsr, err) != SiftStatus::Ok {
                pfree(row.cast());
                return false;
            }
            let scan = bsr.p[3];
            let mut rsr = SiftF2AsPgReq::sub(1).i(1, h.nkeys).ptrs((scan, h.keys));
            if f2_op_err(9, &mut rsr, err) != SiftStatus::Ok {
                pfree(row.cast());
                return false;
            }
            {
                sift_f2_scan_skip_parts(scan, skip, nskip);
                sift_f2_scan_set_plan(scan, plan);
                let _ = crate::scan::fetch_part::sift_r3_rs_scan_sink_run(
                    scan.cast(),
                    rest_cb,
                    (&raw mut s).cast(),
                    leaves,
                    nleaves,
                    true,
                    err,
                );
            }
            let mut esr = SiftF2AsPgReq::sub(2).p(0, scan);
            let _ = f2_op_err(9, &mut esr, err);
            let mut ver = SiftF2AsPgReq::sub(1).p(0, s.vet.as_mut_ptr());
            let _ = f2_op_err(10, &mut ver, err);
        } else {
            let mut q: crate::proj::host_store::CSiftStoreQuals = FromZeros::new_zeroed();
            let cur_cx = f2_cur_mcxt();
            sift_r3_pg_store_key_preds(h.rel, h.store, h.keys, h.nkeys, cur_cx, &raw mut q, err);
            if crate::common::err_failed(err) {
                pfree(row.cast());
                return false;
            }
            let possible: bool = q.possible;
            if possible {
                let mut o: sift_pg_table::types::CSiftStoreScanOpts = FromZeros::new_zeroed();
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
                let mut sr = SiftF2AsPgReq::sub(7).ptrs((&raw mut o, rest_cb, &raw mut s));
                let _ = f2_op_err(9, &mut sr, err);
            }
        }
        pfree(row.cast());
        !crate::common::err_failed(err)
    }
}
#[derive(Debug)]
pub struct SiftR3PgHostScanRestColArgs<'a0> {
    pub h: *const c_void,
    pub plan: *const c_void,
    pub skip: *const u64,
    pub nskip: c_int,
    pub leaves: *const c_int,
    pub nleaves: c_int,
    pub fn_cb: *const c_void,
    pub arg: *mut c_void,
    pub err: &'a0 mut SiftErrBuf,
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
    }: SiftR3PgHostScanRestColArgs<'_>,
) -> bool {
    unsafe {
        f2as_excl_scan_rest(F2asExclScanRestArgs {
            h_p: h,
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
pub struct SiftR3PgHostScanRestTableArgs<'a0> {
    pub h: *const c_void,
    pub plan: *const c_void,
    pub skip: *const u64,
    pub nskip: c_int,
    pub leaves: *const c_int,
    pub nleaves: c_int,
    pub fn_cb: *const c_void,
    pub arg: *mut c_void,
    pub err: &'a0 mut SiftErrBuf,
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
    }: SiftR3PgHostScanRestTableArgs<'_>,
) -> bool {
    unsafe {
        f2as_excl_scan_rest(F2asExclScanRestArgs {
            h_p: h,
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
unsafe fn check_filter_pair(
    first_fn: unsafe extern "C" fn(*mut SiftF2AsPgReq, *mut SiftErrBuf) -> SiftStatus,
    second_fn: unsafe extern "C" fn(*mut SiftF2AsPgReq, *mut SiftErrBuf) -> SiftStatus,
    mut first: SiftF2AsPgReq,
    win: *mut u8,
    err: *mut SiftErrBuf,
) -> Result<bool, ()> {
    unsafe {
        let mut second = SiftF2AsPgReq::default().ptrs((first.p[0], win));
        let pass = first_fn(&mut first, err) == SiftStatus::Ok
            && first.b[0]
            && second_fn(&mut second, err) == SiftStatus::Ok
            && second.b[0];
        if !pass && crate::common::err_failed(err) {
            return Err(());
        }
        Ok(pass)
    }
}
