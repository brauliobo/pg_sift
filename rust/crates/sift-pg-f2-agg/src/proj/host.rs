use crate::common::{call_eb, closed};
use crate::stats::vis::VisMap;
use sift_host::SiftError;
use sift_pg_base::pg::{error::pg_try, mem::alloc_typed};
use sift_pg_f2_storage::manifest::core_ext_vis::CSiftVisF2Guard;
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
    cbs_ext, expr, f2_cur_mcxt, scan, sift_f2as_interrupts, sift_f2as_key_set, sift_f2as_row, sift_f2as_select_entry,
    sift_f2as_snapshot, sift_f2as_time_window,
};
use crate::preagg::core::abi::CSiftAggProjHost;
pub(crate) use crate::proj::ctx::*;
use crate::proj::ctx_key::CSiftAggBaseParts;
pub use crate::proj::sort::*;
use crate::scan::fill::ColRow;
use crate::scan::layout::scan_state;
use crate::source::pred::CColView;
pub use crate::source::store_plan::*;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_agg_exec::f2_proj::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_pg_agg_exec::f2_proj_pred::ProjectionRow;
use sift_pg_f2_storage::manifest::core_ext_vis::sift_vis_f2_begin;
use sift_pg_f2_storage::manifest::fm_entry::sift_vis_f2_desc;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{CSiftPart, CSiftPartDesc};
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_f2_storage::storage::derived::core::sift_proj_vis_class;
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_ndead;
use sift_pg_f2_storage::storage::part::vis::{sift_vis_part_class, sift_vis_part_inserts_settled, sift_vis_snap_xmin};
fn cell_of_view(v: &CColView, r: c_int) -> CSiftCell {
    let row = ColRow::at(v, r as usize, 0);
    let mut c = CSiftCell {
        isnull: row.isnull,
        tag: row.tag,
        i: 0,
        f: 0.0,
        s: ptr::null(),
        slen: 0,
        xp: row.xpay,
        xplen: row.xplen,
    };
    if !row.isnull {
        match v.kind {
            SIFT_CELL_INT => c.i = row.i,
            SIFT_CELL_F8 => c.f = row.f,
            _ => (c.s, c.slen) = (row.s, row.slen),
        }
    }
    c
}

fn f2as_excl_part_vis(
    h: &CSiftAggProjHost,
    d: &CSiftPartDesc,
    sort_kind: bool,
    heard: bool,
    xmin: u64,
    vis: &mut VisMap,
) -> Result<u32, SiftError> {
    unsafe {
        let c = sift_vis_part_class(&*(&raw const *d).cast(), false, xmin);
        let mut vin = CSiftProjVisIn {
            inserts_settled: sift_vis_part_inserts_settled(&*(&raw const *d).cast(), xmin),
            has_dv: d.dv_blk != INVALID_BLOCK_NUMBER,
            dv_settled: c == SIFT_VIS_PART_SETTLED_DV,
            heap_host: !h.heap.is_null(),
            sort_kind,
            has_envelope: heard || d.tid_max != 0,
            dirty_vm: false,
        };
        if h.live && heard && !vin.inserts_settled && d.level > 0 {
            let mut por_ptr3: *mut u8 = core::ptr::null_mut();
            pg_try(|eb| {
                scan::sift_pg_f2scan_f2_view_part_open(
                    h.rel.cast(),
                    crate::common::host_arg(d),
                    Default::default(),
                    (&raw mut por_ptr3).cast(),
                    false,
                    SIFT_PART_ID_ANY,
                    eb,
                )
            })?;
            pg_try(|eb| {
                scan::sift_pg_f2scan_part_inserts_visible(
                    h.rel.cast(),
                    por_ptr3.cast(),
                    h.snap.cast(),
                    &mut vin.inserts_settled,
                    eb,
                )
            })?;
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
            vin.dirty_vm = !vis.sees_part(h.heap.as_ref(), &*ptr::from_ref(d).cast())?;
            vin.has_envelope = vis.covers(d.tid_max)?;
        }
        Ok(sift_proj_vis_class((&raw const vin).cast()))
    }
}
pub unsafe fn sift_r3_pg_host_base_build(
    h: &CSiftAggProjHost,
    plan_p: *mut *const c_void,
    sort_kind: bool,
) -> Result<CSiftAggBaseParts, SiftError> {
    unsafe {
        let xmin = sift_vis_snap_xmin(h.snap);
        let mut b: CSiftAggBaseParts = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut keys = [0u8; 1816];
        let mut time = [0u8; 40];

        let mut vis = [0u64; 73]; // SiftTblVis 584 bytes
        let mut nstaged = 0;
        let staged = if !h.heap.is_null() {
            let mut dr_ptr1: *mut u8 = core::ptr::null_mut();
            let mut dr_index1: i32 = Default::default();
            pg_try(|eb| {
                scan::sift_pg_f2scan_stage_dead(
                    h.rel.cast(),
                    (&raw mut dr_ptr1).cast(),
                    h.snap.cast(),
                    &raw mut dr_index1,
                    eb,
                )
            })?;
            nstaged = dr_index1;
            dr_ptr1
        } else {
            ptr::null_mut()
        };
        let mut str_r_ptr1: *mut u8 = core::ptr::null_mut();
        pg_try(|eb| scan::sift_pg_f2scan_f2_staged_index(staged.cast(), (&raw mut str_r_ptr1).cast(), nstaged, eb))?;
        let staged_px = str_r_ptr1;
        let heard = if !h.heap.is_null() && !sort_kind {
            let mut hr_flag0: bool = Default::default();
            pg_try(|eb| {
                scan::sift_pg_f2scan_f2_deletes_heard(h.rel.cast(), h.heap.cast(), h.snap.cast(), &raw mut hr_flag0, eb)
            })?;
            hr_flag0
        } else {
            false
        };
        let mut ok = true;
        if !h.filter.is_null() {
            let mut f_buf = [0u8; 312];
            pg_try(|eb| scan::sift_pg_f2scan_f2_store_rel(h.store.cast(), f_buf.as_mut_ptr().cast(), eb))?;
            let filter = &*h.filter.cast::<ProjectionFilter>();
            let mut kr = expr::F2AsKeySet {
                count: filter.npreds,
                relation: h.rel.cast(),
                spec: f_buf.as_mut_ptr().cast(),
                predicates: filter.preds.cast(),
                keys: keys.as_mut_ptr().cast(),
                ..Default::default()
            };
            let mut tr = expr::F2AsTimeWindow {
                count: filter.npreds,
                spec: f_buf.as_mut_ptr().cast(),
                predicates: filter.preds.cast(),
                window: time.as_mut_ptr().cast(),
                ..Default::default()
            };
            pg_try(|eb| sift_f2as_key_set(&mut kr, eb))?;
            pg_try(|eb| sift_f2as_time_window(&mut tr, eb))?;
            ok = kr.valid && tr.valid;
        }
        if ok {
            let cur_cx = f2_cur_mcxt();
            pg_try(|eb| scan::sift_pg_f2scan_plan_ensure_hydrated(h.rel.cast(), plan_p.cast(), cur_cx.cast(), eb))?;
            let Some(plan_view) = crate::views::PlanView::from_optional(
                (*plan_p).cast::<crate::preagg::core::abi::CSiftPlanSnapshot>().as_ref(),
            ) else {
                return Ok(b);
            };
            let nseg: c_int = plan_view.npartitions() as c_int;
            let mver: u64 = plan_view.manifest_version();
            let total: usize = plan_view.total_nparts();
            let cap = total.max(1);
            let nseg_u = plan_view.npartitions();
            {
                let b_ref = &mut b;
                b_ref.nseg = nseg;
                b_ref.part = alloc_typed(cap, false)?;
                b_ref.part_id = alloc_typed(cap, false)?;
                b_ref.part_seg = alloc_typed(cap, false)?;
                b_ref.vis = alloc_typed(cap, false)?;
                b_ref.cd_bloom = alloc_typed(cap, true)?;
                b_ref.seg_start = alloc_typed(nseg_u + 1, false)?;
                b_ref.seg_pdel = alloc_typed(nseg_u.max(1), false)?;
            }
            let (parts, part_ids, part_segs, vis_arr, cd_blooms, seg_starts, seg_pdels) = (
                sift_pg_base::guard::opt_slice_mut(b.part, cap),
                sift_pg_base::guard::opt_slice_mut(b.part_id, cap),
                sift_pg_base::guard::opt_slice_mut(b.part_seg, cap),
                sift_pg_base::guard::opt_slice_mut(b.vis, cap),
                sift_pg_base::guard::opt_slice_mut(b.cd_bloom, cap),
                sift_pg_base::guard::opt_slice_mut(b.seg_start, nseg_u + 1),
                sift_pg_base::guard::opt_slice_mut(b.seg_pdel, nseg_u.max(1)),
            );
            let mut vm = VisMap::new(cur_cx.as_ref());
            if !h.live {
                pg_try(|eb| {
                    scan::sift_pg_f2scan_tbl_f2_vis_begin((vis.as_mut_ptr()).cast(), h.rel.cast(), h.snap.cast(), eb)
                })?;
            }
            if !h.heap.is_null() {
                sift_pg_base::pg::try_call::pg_try_call(|| vm.fence(&*h.rel, h.snap.as_ref(), mver))?;
            }
            let b_ref = &mut b;
            for i in 0..nseg_u {
                let (Some(e_ref), Some(tv_ref)) = (plan_view.partition(i), plan_view.tail(i)) else {
                    continue;
                };
                let (e, tv) = (ptr::from_ref(e_ref), ptr::from_ref(tv_ref));
                let mut win = [0u8; 40];

                seg_starts[i] = b_ref.n;
                seg_pdels[i] = ptr::null();

                if !h.filter.is_null() {
                    let mut sel = expr::F2AsSelectEntry {
                        entry: crate::common::host_arg(e),
                        view: crate::common::host_arg(tv),
                        keys: keys.as_mut_ptr().cast(),
                        time: time.as_mut_ptr().cast(),
                        window: win.as_mut_ptr().cast(),
                        ..Default::default()
                    };
                    pg_try(|eb| sift_f2as_select_entry(&mut sel, eb))?;
                    if !sel.selected || !call_eb(|eb| expr::matches_entry_time(sel.entry, win.as_mut_ptr().cast(), eb))?
                    {
                        continue;
                    }
                }
                let lparts = plan_view.parts_vec(&*h.rel, i)?;
                for lp_ref in &lparts {
                    let lp = ptr::from_ref(lp_ref);
                    if !h.filter.is_null() {
                        if !call_eb(|eb| {
                            expr::part_matches(
                                crate::common::host_arg(lp),
                                keys.as_mut_ptr().cast(),
                                win.as_mut_ptr().cast(),
                                eb,
                            )
                        })? {
                            continue;
                        }
                    }
                    if b_ref.n == seg_starts[i] {
                        let mut phr_ptr3: *mut u8 = core::ptr::null_mut();
                        pg_try(|eb| {
                            scan::sift_pg_f2scan_tbl_f2_pending_index_head(
                                h.rel.cast(),
                                h.snap.cast(),
                                staged_px.cast(),
                                (&raw mut phr_ptr3).cast(),
                                h.heap.is_null(),
                                tv_ref.pd_head,
                                e_ref.part_id,
                                eb,
                            )
                        })?;

                        seg_pdels[i] = phr_ptr3.cast();
                    }
                    let bn = b_ref.n as usize;
                    parts[bn] = *lp_ref;
                    let dst = ptr::from_mut(&mut parts[bn]);
                    pg_try(|eb| scan::sift_pg_f2scan_dv_refresh_desc(h.rel.cast(), dst.cast(), eb))?;
                    let pv = f2as_excl_part_vis(h, &parts[bn], sort_kind, heard, xmin, &mut vm)?;
                    part_ids[bn] = e_ref.part_id as u32;
                    part_segs[bn] = i as c_int;
                    vis_arr[bn] = pv;
                    if !h.live && tv_ref.has_col_delta && (lp_ref.ext_flags & SIFT_PART_EXT_SLAB) == 0 {
                        let mut br_value1: u64 = h.preagg_inputs;
                        pg_try(|eb| {
                            scan::sift_pg_f2scan_col_delta_part_att_bloom(
                                h.rel.cast(),
                                crate::common::host_arg(e),
                                crate::common::host_arg(tv),
                                crate::common::host_arg(lp),
                                vis.as_mut_ptr().cast(),
                                Default::default(),
                                mver,
                                &raw mut br_value1,
                                eb,
                            )
                        })?;
                        let bl = br_value1;
                        cd_blooms[bn] =
                            if !h.heap.is_null() && h.preagg_inputs == 0 && bl != 0 { u64::MAX } else { bl };
                    }
                    b_ref.n += 1;
                }
            }
            seg_starts[nseg_u] = b_ref.n;
            b_ref.dirty = vm.dirty_set();
        }
        Ok(b)
    }
}
pub fn sift_r3_pg_host_dv_dead(
    h: &CSiftAggProjHost,
    b: &CSiftAggBaseParts,
    i: c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let idx = i as usize;
        let (d, pid) = (
            sift_pg_base::guard::opt_slice_mut(b.part, idx + 1)[idx..].as_mut_ptr(),
            sift_pg_base::guard::opt_slice(b.part_id, idx + 1)[idx],
        );
        let rel = if !h.heap.is_null() { h.heap } else { h.rel };
        let mut snr = expr::F2AsSnapshot { snapshot: h.snap.cast(), relation: rel.cast(), ..Default::default() };
        pg_try(|eb| sift_f2as_snapshot(&mut snr, eb))?;
        let ssi = if snr.conflict { rel } else { ptr::null_mut() };
        let mut por_ptr3: *mut u8 = core::ptr::null_mut();
        pg_try(|eb| {
            scan::sift_pg_f2scan_f2_view_part_open(
                h.rel.cast(),
                d.cast(),
                Default::default(),
                (&raw mut por_ptr3).cast(),
                false,
                pid,
                eb,
            )
        })?;
        let part = &*por_ptr3.cast::<CSiftPart>();
        let mut gdr_ptr2: *mut u8 = core::ptr::null_mut();
        pg_try(|eb| {
            scan::sift_pg_f2scan_part_granule_dir(h.rel.cast(), por_ptr3.cast(), (&raw mut gdr_ptr2).cast(), eb)
        })?;
        let dir = gdr_ptr2.cast::<CGranuleDesc>();
        let ngran = part.hdr().ngranules;
        let grows: Vec<u16> = sift_pg_base::guard::opt_slice(dir, ngran as usize).iter().map(|g| g.nrows).collect();
        use sift_pg_f2_storage::storage::l0::{
            del::pend::sift_r3_pdel_idx_build,
            delvec::{sift_r3_dv_read_stream, visit_deleted},
        };
        let dv = sift_r3_dv_read_stream(&*h.rel.cast(), &*d.cast(), &grows, &mut 0)?;
        let dv_ref = &*dv;
        let mut dead = Vec::with_capacity(sift_dv_ndead(dv_ref) as usize);
        let mut rows = Vec::new();
        let grans = sift_pg_base::guard::opt_slice(dv_ref.gran, dv_ref.ndirty.max(0) as usize);
        for dg_ref in grans {
            if !ssi.is_null() {
                pg_try(|eb| {
                    scan::sift_pg_f2scan_dv_conflict_out(
                        ptr::from_ref(dg_ref).cast_mut().cast(),
                        ssi.cast(),
                        h.snap.cast(),
                        eb,
                    )
                })?;
            }
            rows.clear();
            visit_deleted(dg_ref, h.snap.as_ref(), |_, row| rows.push(row));
            pg_try(|eb| sift_f2as_interrupts(eb))?;
            if !rows.is_empty() {
                let mut tr_ptr3: *mut u8 = core::ptr::null_mut();
                pg_try(|eb| {
                    scan::sift_pg_f2scan_part_read_tids(
                        h.rel.cast(),
                        por_ptr3.cast(),
                        dir.cast(),
                        (&raw mut tr_ptr3).cast(),
                        dg_ref.granule_id,
                        eb,
                    )
                })?;
                let tids_ptr = tr_ptr3.cast::<u64>();
                let tids = sift_pg_base::guard::opt_slice(tids_ptr, usize::from(grows[dg_ref.granule_id as usize]));
                for &row in &rows {
                    dead.push(tids[usize::from(row)]);
                }
                pfree(tids_ptr.cast());
            }
        }
        if dead.is_empty() {
            return Ok(ptr::null_mut());
        }
        Ok(core::ptr::from_mut(sift_r3_pdel_idx_build(&dead)?.leak()).cast())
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
pub(crate) unsafe fn f2as_excl_rest_sink_rs(arg: *mut F2AsRestScan, b_p: *const CF2Batch) {
    unsafe {
        let s = &mut *arg;
        let (h, b) = (&*s.h, &*b_p);
        let bv = crate::views::ScanBatchView::from_cf2(b, 0);
        if !h.heap.is_null() {
            let g_pgen: u64 = s.guard.part_gen;
            if bv.part().is_none() || g_pgen != bv.part_gen() {
                sift_vis_f2_desc(&mut s.guard, b.part.cast::<sift_f2_manifest::wire::SiftPartDesc>().as_ref());
                s.vm_blk = INVALID_BLOCK_NUMBER;
            }
        }
        let preds = sift_pg_base::guard::opt_slice(h.preds.cast(), h.npreds.max(0) as usize);
        let ncols = (*h.store).ncols.max(0) as usize;
        let leaves = sift_pg_base::guard::opt_slice(s.leaves, s.nleaves.max(0) as usize);
        let row_sl = sift_pg_base::guard::opt_slice_mut(s.row, ncols);
        let views = sift_pg_base::guard::opt_slice(b.views, ncols);
        for r in 0..bv.n() {
            if !(bv.is_live(r) || bv.is_maybe(r)) {
                continue;
            }
            let tid = bv.tid(r).unwrap_or(0);
            if !h.heap.is_null()
                && !crate::preagg::core::host::run_pg_res(false, || {
                    let page = crate::stats::vis::VetPage { blk: &mut s.vm_blk, visible: &mut s.vm_visible };
                    crate::stats::vis::vet_row(&mut *s.vet.as_mut_ptr().cast(), &mut s.guard, page, tid)
                })
            {
                continue;
            }
            for &lf in leaves {
                let lf = lf as usize;
                row_sl[lf] = cell_of_view(&views[lf], r as c_int);
            }
            if ProjectionRow::new(preds, row_sl.as_ptr()).accepts() {
                let mut cr = expr::F2AsRow {
                    callback: crate::common::host_arg(s.fn_cb),
                    context: s.arg.cast(),
                    tid,
                    row: row_sl.as_mut_ptr().cast(),
                };
                pg_rs_call(ptr::null_mut(), |eb| sift_f2as_row(&mut cr, eb));
            }
        }
    }
}
pub(super) fn f2as_excl_scan_rest(
    h: &CSiftAggProjHost,
    plan: Option<&sift_pg_table::types::CSiftPlanSnapshot>,
    skip: &[u64],
    leaves: &[c_int],
    nleaves: c_int,
    fn_cb: unsafe extern "C" fn(*mut c_void, u64, *const CSiftCell),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let Some(plan_ref) = plan.filter(|p| p.has_tails()) else {
        return Err(SiftError::invariant("projection remainder scan requires a hydrated manifest snapshot"));
    };
    let plan = ptr::from_ref(plan_ref).cast::<sift_pg_sys::pg::Plan>();
    let (skip, nskip) = (skip.as_ptr(), skip.len() as c_int);
    let fn_cb = crate::common::host_arg(fn_cb as *const ());
    unsafe {
        let ncols = (*h.store).ncols;
        let row = alloc_typed::<CSiftCell>(ncols.max(1) as usize, true)?;
        sift_pg_base::guard::opt_slice_mut(row, ncols.max(0) as usize).iter_mut().for_each(|c| c.isnull = true);
        let mut s = F2AsRestScan {
            h,
            leaves: leaves.as_ptr(),
            nleaves,
            _pad0: 0,
            fn_cb,
            arg,
            row,
            vet: [0; 10],
            vm_blk: INVALID_BLOCK_NUMBER,
            vm_visible: false,
            _pad1: [0; 3],
            guard: CSiftVisF2Guard::empty(),
        };
        let rest_cb = cbs_ext().rest_sink; // f2as_rest_sink_cb
        let result = (|| {
            if !h.heap.is_null() {
                pg_try(|eb| {
                    scan::sift_pg_f2scan_agg_vet_begin(
                        s.vet.as_mut_ptr().cast(),
                        h.heap.cast(),
                        h.snap.cast(),
                        Default::default(),
                        eb,
                    )
                })?;
                let result = (|| {
                    let mver = (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).manifest_version;
                    sift_vis_f2_begin(&mut s.guard, h.rel.as_ref(), mver);
                    let mut scan: *mut u8 = ptr::null_mut();
                    pg_try(|eb| {
                        scan::sift_pg_f2scan_index_beginscan(
                            h.heap.cast(),
                            h.rel.cast(),
                            h.snap.cast(),
                            (&raw mut scan).cast(),
                            h.nkeys,
                            eb,
                        )
                    })?;
                    let scanned =
                        pg_try(|eb| scan::sift_pg_f2scan_index_rescan(scan.cast(), h.keys.cast(), h.nkeys, eb))
                            .and_then(|()| {
                                let state = scan_state(&*scan.cast());
                                state.skip_gens.set(skip);
                                state.nskip_gens.set(nskip);
                                state.pinned_plan.set(plan.cast());
                                crate::scan::am_exec::scan_sink_run_impl(
                                    &*scan.cast(),
                                    sift_pg_agg_exec::store_scan::ScanCallback::new(
                                        ptr::NonNull::new(rest_cb.cast()),
                                        (&raw mut s).cast(),
                                    ),
                                    Some(&leaves[..nleaves as usize]),
                                    true,
                                )
                            });
                    closed(scanned, pg_try(|eb| scan::sift_pg_f2scan_index_endscan(scan.cast(), eb)))
                })();
                closed(result, pg_try(|eb| scan::sift_pg_f2scan_agg_vet_end(s.vet.as_mut_ptr().cast(), eb)))?;
            } else {
                let mut q: crate::preagg::core::abi::CSiftStoreQuals = sift_pg_base::zero::FromZeros::new_zeroed();
                sift_r3_pg_store_key_preds(
                    &*h.rel,
                    &*h.store,
                    h.keys.cast(),
                    h.nkeys,
                    (f2_cur_mcxt()).as_ref(),
                    &mut q,
                )?;
                if q.possible {
                    let o = sift_pg_table::types::CSiftStoreScanOpts {
                        rel: h.rel,
                        store: h.store,
                        snap: h.snap,
                        preds: q.preds.cast(),
                        npreds: q.npreds,
                        leaves: leaves.as_ptr(),
                        nleaves,
                        skip_gens: skip,
                        nskip_gens: nskip,
                        plan: plan.cast(),
                        emit_maybe: true,
                        ..sift_pg_base::zero::FromZeros::new_zeroed()
                    };
                    sift_pg_f2_storage::storage::store::scan::scan_table(
                        &o,
                        |batch| {
                            f2as_excl_rest_sink_rs(&mut s, batch);
                            Ok(())
                        },
                        None,
                        || {},
                    )?;
                }
            }
            Ok(())
        })();
        pfree(row.cast());
        result
    }
}
