//! Rust leaf wrappers & migrated orchestration for `preagg_filter`, `preagg_cells`,
//! `preagg_soa`, `preagg_map`, `preagg_cost_hdr`, `unit_zones`, `card_mstats`, `proj_merge`,
//! `scan_zones`, `scan_chunk_filter`, `preagg_elem*`, and `preagg_count`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_f2_storage::storage::leaf;

use sift_abi::agg::SAGG_COUNT_STAR;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::preagg::cells::{
    CCellsAggInfo, CPreaggCellsView, CSiftPreaggDistRef, CSiftPreaggMeasure,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::scope::CSiftKeyDict;
use crate::source::totals::CAggAcc;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_pg_f2_storage::storage::leaf::A_STAT_PHASE;
use sift_pg_f2_storage::storage::leaf::F2AggLeafArgs;
use sift_pg_f2_storage::storage::leaf::call_a;
use sift_pg_f2_storage::storage::leaf::call_b;
use sift_pg_f2_storage::storage::leaf::pg_chunk_cx;
use sift_pg_f2_storage::storage::leaf::pg_list_free;
use sift_pg_f2_storage::storage::leaf::pg_list_len;
use sift_pg_f2_storage::storage::leaf::pg_list_nth;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_alloc;
use sift_pg_f2_storage::storage::leaf::pg_pfree;
use sift_pg_table::col::api::SiftColSchema;

use crate::consts::ASRC_MEAS;

// ---- preagg_cells ----

pub(crate) unsafe fn sift_f2e_pg_cells_f64_sum_acc(hi: f64, lo: f64, n: i64, out: *mut CAggAcc) {
    let _a = unsafe { leaf::preaggregate::GroupAccOfF64Sum::new(hi, lo, n, out.cast()).query() };
}

pub(crate) unsafe fn sift_f2e_pg_cells_view(
    pa: *mut c_void,
    pb: *const sift_abi::HostPreaggBlock,
    gran: *const c_void,
    out: &mut CPreaggCellsView,
) {
    let (a0, a1, a2, ag) = unsafe {
        (
            sift_pg_f2_storage::storage::leaf::qb(106, 0, 0, &[pa, pb.cast_mut().cast()]),
            sift_pg_f2_storage::storage::leaf::qb(
                106,
                0,
                1,
                &[ptr::null_mut(), pb.cast_mut().cast()],
            ),
            sift_pg_f2_storage::storage::leaf::qb(106, 0, 2, &[pa]),
            sift_pg_f2_storage::storage::leaf::qb(106, 4, 0, &[gran.cast_mut()]),
        )
    };
    let o = &mut *out;
    o.spec = a0.p[0];
    o.group = a0.p[1];
    o.fc = a0.p[2].cast();
    o.star = a0.p[3];
    o.cd = a0.p[4].cast();
    o.naggs = a0.s[0];
    o.nkeys = a0.s[1];
    o.has_ext = a0.b[0];
    o.ext_ndims = a0.s[2];
    o.has_dist = a0.b[1];
    o.eval_fclause_mask = a1.u[0];
    o.scope_mode = a1.w[0];
    o.key_dim = a1.p[0].cast();
    o.key_scale = a1.p[1].cast();
    o.key_type = a0.p[9].cast();
    o.dict = a1.p[2].cast();
    o.dist_dict = a1.p[3].cast();
    o.kb_n = a2.p[0].cast();
    o.kb_vec = a2.p[1].cast();
    o.kb_vp = a2.p[2].cast();
    o.kb_data = a2.p[3].cast();
    o.kb_valid = a2.p[4].cast();
    o.kb_any_null = a2.p[5].cast();
    o.dvec = a0.p[6].cast();
    o.ddata = a0.p[7];
    o.scratch = a0.p[8].cast();
    o.gran_ncells = ag.w[0];
    o.gran_granule = ag.w[1];
    o.gran_cells = ag.p[0];
    o.gran_pruned_all = ag.b[0];
    o.gran_soa = ag.p[1];
}

pub(crate) unsafe fn sift_f2e_pg_cells_agg_info(
    pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    j: c_int,
    out: *mut CCellsAggInfo,
) {
    let a = unsafe {
        leaf::preaggregate::AggClass::new(3, j, pa.cast_mut(), pb.cast_mut().cast()).query()
    };
    unsafe {
        *out = CCellsAggInfo {
            src: a.oid1,
            idx: a.index3,
            dist_kind: a.oid4 as u8,
            linear: a.flag0,
            agg_kind: a.oid0,
            arg_typid: a.oid2,
            arg_scale: a.value1 as c_int,
            arg_class: a.oid3,
            agg_call: a.arg0,
        };
    }
}

pub(crate) unsafe fn sift_f2e_pg_cells_line_acc(
    pb: *const sift_abi::HostPreaggBlock,
    j: c_int,
    pm: *const CSiftPreaggMeasure,
    out: *mut CAggAcc,
) -> bool {
    let a = unsafe {
        leaf::preaggregate::AggLinearFits::new(
            j,
            pb.cast_mut().cast(),
            pm.cast_mut().cast(),
            out.cast(),
        )
        .query()
    };
    a.flag0
}

pub(crate) unsafe fn sift_f2e_pg_cells_hll_acc<R>(
    pb: *const sift_abi::HostPreaggBlock,
    gran: *const c_void,
    sk_idx: c_int,
    r: *const R,
    out: *mut CAggAcc,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::PreaggSketchMerge::new(
        sk_idx,
        pb.cast_mut().cast(),
        gran.cast_mut(),
        r.cast_mut().cast(),
        out.cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}

pub(crate) unsafe fn sift_f2e_pg_cells_cond_lookup(
    pb: *const sift_abi::HostPreaggBlock,
    granule: u32,
    cell_idx: u32,
    sidx: u16,
    rc: &mut u64,
    meas: *mut CSiftPreaggMeasure,
) -> bool {
    let a = unsafe {
        leaf::preaggregate::PreaggCondLookup::new(
            granule,
            cell_idx,
            u32::from(sidx),
            pb.cast_mut().cast(),
            meas.cast(),
        )
        .query()
    };
    if a.flag0 {
        *rc = a.value0;
    }
    a.flag0
}

pub(crate) unsafe fn sift_f2e_pg_cells_has_bin_out(pa: *const c_void, i: c_int) -> bool {
    let a2 = unsafe { leaf::preaggregate::Vec::new(pa.cast_mut()).query() };
    let bin_out: *const *mut i64 = a2.arg8.cast();
    unsafe { !(*bin_out.add(i as usize)).is_null() }
}

pub(crate) unsafe fn sift_f2e_pg_cells_kb_bin_key(
    pa: *mut c_void,
    pb: *const sift_abi::HostPreaggBlock,
    i: c_int,
    vec: *mut CSiftVec,
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::preaggregate::AggKeyBin::new(i, pa, pb.cast_mut().cast(), vec.cast());
    unsafe { a.call(err) };
}

pub(crate) unsafe fn sift_f2e_pg_cells_dist_batch_read(
    gran: *const c_void,
    refs: *const *const CSiftPreaggDistRef,
    ncells: c_int,
    payloads: *mut *const u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::PreaggGranDistBatchRead::new(
        ncells,
        gran.cast_mut(),
        refs.cast_mut().cast(),
        payloads.cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok }
}

pub(crate) unsafe fn sift_f2e_pg_cells_ensure_fold_bufs(
    pa: *mut c_void,
    need: u32,
    naggs: c_int,
    cells_out: &mut *mut c_int,
    acc_out: &mut *mut CAggAcc,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut a0 = leaf::preaggregate::Spec {
            arg0: pa,
            ..Default::default()
        };
        a0.call(err);
        let mut a2 = leaf::preaggregate::Vec::new(pa);
        a2.call(err);
        let fold_cap = a0.index3 as u32;
        let mut fold_cells: *mut c_int = a2.arg6.cast();
        let mut fold_acc: *mut CAggAcc = a2.arg7.cast();
        if need > fold_cap {
            let owner = pg_chunk_cx(pa);
            let ncap = need.max(fold_cap.saturating_mul(2));
            let nc = pg_mcxt_alloc(owner, (ncap as usize) * size_of::<c_int>(), 0, false, err);
            let na = pg_mcxt_alloc(
                owner,
                (ncap as usize) * (naggs.max(1) as usize) * size_of::<CAggAcc>(),
                0,
                false,
                err,
            );
            if nc.is_null() || na.is_null() {
                return false;
            }

            pg_pfree(fold_cells.cast());
            pg_pfree(fold_acc.cast());

            fold_cells = nc.cast();
            fold_acc = na.cast();
            let mut st = F2AggLeafArgs::ws(0, 4).ws_arr([0, ncap]).ptrs((
                pa,
                ptr::null_mut::<core::ffi::c_void>(),
                nc,
                na,
            ));
            call_b(106, &mut st, err);
            let mut rs = F2AggLeafArgs::ws(4, 0);
            rs.s[0] = 6; // fold_scratch_allocs
            rs.u[0] = 1;
            call_a(A_STAT_PHASE, &mut rs, ptr::null_mut());
        }
        *cells_out = fold_cells;
        *acc_out = fold_acc;
        true
    }
}

pub(crate) unsafe fn sift_f2e_pg_cells_scope_mult_scale<G>(
    _pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const G,
    mult_out: &mut u32,
) -> bool {
    let a = unsafe {
        leaf::preaggregate::AggPreaggScopeCellMult::new(
            pb.cast_mut().cast(),
            cd.cast_mut().cast(),
            grp.cast_mut().cast(),
        )
        .query()
    };
    *mult_out = a.value0 as u32;
    true
}

pub(crate) unsafe fn sift_f2e_pg_cells_scope_scale(
    pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    acc: *mut CAggAcc,
    mult: u32,
) -> bool {
    let a = unsafe {
        leaf::preaggregate::AggPreaggScopeScaleCell::new(
            mult,
            pb.cast_mut().cast(),
            pa.cast_mut(),
            acc.cast(),
        )
        .query()
    };
    a.flag0
}

pub(crate) unsafe fn sift_f2e_pg_cells_star_open(
    pa: *const c_void,
    dims_out: *mut *const c_void,
    ndims_out: &mut c_int,
) -> bool {
    let a0 = unsafe {
        leaf::preaggregate::Spec {
            arg0: pa.cast_mut(),
            ..Default::default()
        }
        .query()
    };
    let nd = a0.index2;
    *ndims_out = nd;
    let star = a0.arg3;
    if star.is_null() {
        return false;
    }
    let op = unsafe { leaf::preaggregate::AggStarOnePass::new(star).query() };
    if !op.flag0 {
        return false;
    }
    for d in 0..nd {
        let dt = unsafe { leaf::preaggregate::AggStarDimTry::new(d, star).query() };
        if dt.arg0.is_null() {
            return false;
        }
        unsafe { *dims_out.add(d as usize) = dt.arg0 };
    }
    true
}

pub(crate) unsafe fn sift_f2e_pg_cells_star_dim_info(
    pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    d: c_int,
    mode: &mut u32,
    nk: &mut c_int,
    kd: *mut c_int,
) {
    let a = unsafe {
        leaf::preaggregate::StarKeyDim::new(8, d, pa.cast_mut(), pb.cast_mut().cast()).query()
    };
    unsafe {
        *mode = a.oid0;
        *nk = a.index0;
        let src: *const c_int = a.arg0.cast();
        for k in 0..a.index0 as usize {
            *kd.add(k) = *src.add(k);
        }
    }
}

pub(crate) unsafe fn sift_f2e_pg_cells_star_expand_all(
    dim: *const c_void,
    n: u16,
    active: *const u64,
    nkeys: c_int,
    kvecs: *const CSiftVec,
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u16, *const u32),
    cb_arg: *mut c_void,
) {
    let _a = unsafe {
        leaf::preaggregate::StarCursorInit::new(
            u32::from(n),
            nkeys,
            dim.cast_mut(),
            active.cast_mut().cast(),
            kvecs.cast_mut().cast(),
            cb as usize as *mut c_void,
            cb_arg,
        )
        .query()
    };
}

// ---- preagg_map (migrated loops from f2_agg_pg_f2e_tot.c) ----

pub(crate) unsafe fn sift_f2e_pg_bind_map_aggs(
    spec_p: *const c_void,
    agg_leaf: *const c_int,
    o: *const CSiftF2GranOffer,
    pb_p: *mut c_void,
    parent_out: &mut c_int,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sp = &*spec_p.cast::<CSiftAggSpec>();
        let oa = leaf::preaggregate::Rel1064::new(4, o.cast_mut().cast()).query();
        let sc = &*oa.arg5.cast::<SiftColSchema>();
        let cols: *const SiftColDef = sc.cols;
        let mut parent = -1i32;
        for (j, ac) in sift_pg_base::guard::opt_slice(sp.agg, sp.naggs as usize)
            .iter()
            .enumerate()
        {
            if ac.kind == SAGG_COUNT_STAR {
                continue;
            }
            let al = *agg_leaf.add(j);
            let p = if al < 0 {
                -1
            } else {
                i32::from((*cols.add(al as usize)).parent)
            };
            let aj = leaf::preaggregate::AggClass {
                index0: 3,
                index1: j as c_int,
                arg0: (ptr::null_mut::<core::ffi::c_void>()),
                arg1: pb_p,
                arg2: spec_p.cast_mut(),
                ..Default::default()
            }
            .query();
            if ac.arg.jmember == 0 || p < 0 || (parent >= 0 && p != parent) || aj.oid1 != ASRC_MEAS
            {
                return false;
            }
            parent = p;
            let mp = leaf::preaggregate::AggMemberPath::new(
                i32::from(ac.arg.jmember),
                spec_p.cast_mut(),
            )
            .query();
            let path = mp.arg0;
            let plen = pg_list_len(path.cast());
            let last = pg_list_nth(path.cast(), plen - 1);
            let sv = leaf::primitives::StrVal::new(last).query();
            let _sm = F2AggLeafArgs::default()
                .ss_arr([7, j as c_int])
                .ptrs((ptr::null_mut::<core::ffi::c_void>(), pb_p, sv.arg0))
                .qb(106);
            pg_list_free(path.cast());
        }
        *parent_out = parent;
        true
    }
}

pub(crate) unsafe fn sift_f2e_pg_pb_set_map_dim(pb: *mut c_void, dim: c_int) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .ss_arr([6, dim])
            .ptrs((ptr::null_mut::<core::ffi::c_void>(), pb))
            .qb(106)
    };
}

pub(crate) unsafe fn sift_f2e_pg_pb_map_fold_view(
    pb_p: *const sift_abi::HostPreaggBlock,
    spec_p: *const c_void,
    cd_out: &mut *const CSiftPreaggCubeDesc,
    dict_out: &mut *const CSiftKeyDict,
    map_dim_out: &mut c_int,
    naggs_out: &mut c_int,
) {
    let a1 = unsafe {
        leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), pb_p.cast_mut().cast()).query()
    };
    let map_dim = a1.index3;
    let dict_base: *const CSiftKeyDict = a1.arg2.cast();
    unsafe {
        *cd_out = a1.value2 as usize as *const CSiftPreaggCubeDesc;
        *map_dim_out = map_dim;
        *dict_out = if map_dim >= 0 {
            dict_base.add(map_dim as usize)
        } else {
            ptr::null()
        };
        *naggs_out = (*spec_p.cast::<CSiftAggSpec>()).naggs;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_map_match_cell<G>(
    spec_p: *const c_void,
    pb_p: *const sift_abi::HostPreaggBlock,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const G,
    key_bytes: *const c_char,
    key_len: u32,
    out: *mut CAggAcc,
    err: *mut SiftErrBuf,
) -> bool {
    let naggs = unsafe { (*spec_p.cast::<CSiftAggSpec>()).naggs };
    let kbytes = if key_len == 0 || key_bytes.is_null() {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(key_bytes.cast::<u8>(), key_len as usize) }
    };
    let mut matched = false;
    for j in 0..naggs {
        let mut aj = leaf::preaggregate::AggClass {
            index0: 3,
            index1: j,
            arg0: (ptr::null_mut::<core::ffi::c_void>()),
            arg1: pb_p.cast_mut().cast(),
            arg2: spec_p.cast_mut(),
            ..Default::default()
        };
        unsafe { aj.call(err) };
        if aj.arg1.is_null() {
            continue;
        }
        let mbytes = unsafe { core::ffi::CStr::from_ptr(aj.arg1.cast::<c_char>()).to_bytes() };
        if mbytes == kbytes {
            let mut ma = leaf::preaggregate::AggPreaggMeasAcc::new(
                j,
                aj.index3,
                spec_p.cast_mut(),
                cd.cast_mut().cast(),
                grp.cast_mut().cast(),
                (unsafe { out.add(j as usize) }).cast(),
            );
            if unsafe { ma.call(err) } != SiftStatus::Ok {
                return false;
            }
            matched = true;
        }
    }
    matched
}

pub(crate) unsafe fn sift_f2e_pg_preagg_merge_cells<G>(
    pa: *mut c_void,
    pb: *const sift_abi::HostPreaggBlock,
    gran: *const G,
    cells: *const c_int,
    ncells: c_int,
    acc: *const CAggAcc,
    err: *mut SiftErrBuf,
) {
    unsafe {
        leaf::preaggregate::AggPreaggMergeCells::new(
            ncells,
            pa,
            pb.cast_mut().cast(),
            gran.cast_mut().cast(),
            cells.cast_mut().cast(),
            acc.cast_mut().cast(),
        )
        .call(err)
    };
}
