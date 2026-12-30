use crate::consts::{
    ASRC_DIM, ASRC_DIM_DIST, ASRC_DIST, ASRC_HLL, ASRC_MEAS, SIFT_CARD_MAX_PREDS,
    SIFT_CSTAT_HAS_NDV,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::scope::CSiftKeyDict;
use crate::preagg::soa::CSoaFoldView;
use crate::preagg::time::CSiftPreaggQual;
use crate::source::pred::CColView;
use crate::source::totals::CAggAcc;
use crate::stats::card_mstats::{CSiftCardJoint, F2ColCardStats};
use crate::two::star_read::CSiftPreaggReadSpec;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::HostRel;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::consts::SIFT_AGG_MAX_KEYS;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftZone};
use sift_pg_f2_storage::storage::leaf;
pub(super) fn all_rows_sel(n: u16) -> CSiftBatchSel {
    let mut bs: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
    bs.n_raw = n;
    bs.n_active = n;
    bs.all_active = true;
    for r in 0..usize::from(n) {
        bs.mask[r >> 6] |= 1u64 << (r & 63);
    }
    bs
}
pub(crate) unsafe fn sift_f2e_pg_part_dict_load(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    leaf: c_int,
    kind: u32,
) -> *const crate::preagg::elem::CSiftPartDict {
    let part_m = part.cast_mut();
    let mut a = leaf::preaggregate::PartDictLoad::new(kind, leaf, rel.cast(), part_m.cast());
    if pg_try(|eb| unsafe { a.call(eb) }).is_err() {
        return ptr::null();
    }
    a.arg0.cast::<crate::preagg::elem::CSiftPartDict>()
}
pub(crate) unsafe fn sift_f2e_pg_gran_hdr_chunk_no_overflow(
    o: *const CSiftF2GranOffer,
    phys: c_int,
    hdr_io: &mut *const c_void,
    rec_io: &mut *mut c_void,
) -> bool {
    let mut hdr = *hdr_io;
    if hdr.is_null() {
        let o_m = o.cast_mut();
        let mut oa = leaf::preaggregate::Rel1064::new(4, o_m.cast());
        let _ = pg_try(|eb| unsafe { oa.call(eb) });
        let mut op = leaf::preaggregate::LazyGranuleOpenDesc::new(
            oa.oid0,
            oa.arg0.cast(),
            oa.arg1.cast(),
            oa.arg2,
        );
        if pg_try(|eb| unsafe { op.call(eb) }).is_err() {
            return false;
        }
        *rec_io = op.arg0.cast();
        *hdr_io = op.arg1;
        hdr = op.arg1;
    }
    let hdr_m = hdr.cast_mut();
    let mut ov = leaf::preaggregate::Chunks::new(phys, hdr_m.cast());
    pg_try(|eb| unsafe { ov.call(eb) }).is_ok() && !ov.flag0
}
pub(crate) unsafe fn sift_f2e_pg_part_gran_nrows(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    dir_io: &mut *const c_void,
    g: u32,
) -> u32 {
    let mut dir = *dir_io;
    if dir.is_null() {
        let part_m = part.cast_mut();
        let mut a = leaf::preaggregate::PartGranuleDir::new(rel.cast(), part_m.cast());
        if pg_try(|eb| unsafe { a.call(eb) }).is_err() || a.arg0.is_null() {
            return 0;
        }
        dir = a.arg0.cast();
        *dir_io = dir;
    }
    let gu = g as usize;
    let dir_p: *const CSiftGranuleDesc = dir.cast();
    u32::from(unsafe { opt_slice(dir_p, gu + 1)[gu].nrows })
}
pub(crate) unsafe fn sift_f2e_pg_elem_eval_one(
    eev: *mut sift_abi::handles::SiftAggElemEval,
    ev1: *const CSiftVec,
    keep: *mut u64,
) {
    let ev1_m = ev1.cast_mut();
    let mut a = leaf::preaggregate::AggElemEval::new(1, eev.cast(), ev1_m.cast(), keep.cast());
    if pg_try(|eb| unsafe { a.call(eb) }).is_err() {
        unsafe { *keep = 0 };
    }
}
pub(crate) unsafe fn sift_f2e_pg_group_merge_count(group: *mut c_void, count: u32) {
    let mut acc: CAggAcc = CAggAcc::default();
    acc.n = i64::from(count);
    let mut a = leaf::preaggregate::AggGroupMergeCells::new(group.cast(), (&raw mut acc).cast());
    let _ = pg_try(|eb| unsafe { a.call(eb) });
}
pub(crate) unsafe fn sift_f2e_pg_decode_keyp(v: *const c_void, col: c_int, n: c_int) -> *const bool {
    let mut a = leaf::preaggregate::F2DecodeKeyp::new(col, n, v.cast_mut());
    if pg_try(|eb| unsafe { a.call(eb) }).is_err() {
        return ptr::null();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2e_pg_decode_view(
    def: *const SiftColDef,
    v: *const c_void,
    col: c_int,
    n: c_int,
    as_dict: bool,
    rows: *const u16,
    nrows: c_int,
    out: *mut CColView,
) {
    let (def_m, v_m, rows_m) = (def.cast_mut(), v.cast_mut(), rows.cast_mut());
    let mut a = leaf::preaggregate::F2DecodeView {
        index1: col,
        index2: n,
        index3: nrows,
        flag0: as_dict,
        arg0: def_m.cast(),
        arg1: v_m.cast(),
        arg2: rows_m.cast(),
        arg3: out.cast(),
    };
    let _ = pg_try(|eb| unsafe { a.call(eb) });
}
pub(crate) unsafe fn sift_f2e_pg_decode_payloads(v: *const c_void, leaf: c_int, cv: *mut CColView) {
    let v_m = v.cast_mut();
    let mut a = leaf::preaggregate::F2DecodePayloads::new(leaf, v_m.cast(), cv.cast());
    let _ = pg_try(|eb| unsafe { a.call(eb) });
}
pub(crate) unsafe fn sift_f2e_pg_pin_range_zone(
    rel: *mut HostRel,
    pin: *mut c_void,
    g: u32,
    leaf: c_int,
    range_type: u32,
    nvalues_out: &mut u32,
    min_out: *mut i64,
    max_out: *mut i64,
) -> bool {
    let mut a =
        leaf::preaggregate::F2PinRangeZone::new(7, g, range_type, leaf, rel.cast(), pin.cast());
    if pg_try(|eb| unsafe { a.call(eb) }).is_err() || !a.flag0 {
        return false;
    }
    *nvalues_out = a.oid0;
    unsafe {
        let min_sl = opt_slice_mut(min_out, 2);
        min_sl[0] = a.number0;
        min_sl[1] = a.number1;
        let max_sl = opt_slice_mut(max_out, 2);
        max_sl[0] = a.number2;
        max_sl[1] = a.number3;
    }
    true
}
pub(crate) unsafe fn sift_f2e_pg_pin_zones(
    rel: *mut HostRel,
    pin: *mut c_void,
    leaf: c_int,
) -> *const SiftZone {
    let mut a = leaf::preaggregate::F2PinZones::new(leaf, rel.cast(), pin.cast());
    if pg_try(|eb| unsafe { a.call(eb) }).is_err() {
        return ptr::null();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2e_pg_topk_mem_new() -> *mut c_void {
    let mut a = leaf::primitives::MemInit38::default();
    if pg_try(|eb| unsafe { a.call(eb) }).is_err() {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2e_pg_topk_mem_end(mem: *mut u8) {
    let _a = unsafe { leaf::primitives::MemEnd39::new(mem.cast()).query() };
}
pub(crate) unsafe fn sift_f2e_pg_topk_mem_would_exceed(mem: *mut u8, extra: usize) -> bool {
    let a = unsafe { leaf::primitives::MemWouldExceed::new(mem.cast(), extra as u64).query() };
    a.flag0
}
pub(crate) unsafe fn sift_f2e_pg_topk_mem_alloc(mem: *mut u8, bytes: usize) -> *mut c_void {
    let mut a = leaf::primitives::MemAlloc::new(mem.cast(), bytes as u64);
    if pg_try(|eb| unsafe { a.call(eb) }).is_err() {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2e_pg_topk_mem_pressure(mem: *mut u8, exact: bool) -> u32 {
    let a = unsafe { leaf::primitives::MemPressure::new(4, mem.cast(), exact).query() };
    a.oid0
}
#[repr(C)]
pub(crate) struct CSiftCardStatsViewPrefix {
    total_live_rows: u64,
    total_granules: u64,
    total_bytes: u64,
    ncols: u32,
    nparts: u32,
    nfiles: u32,
    n_sample: u32,
    has_l0: bool,
    rows_from_pg: bool,
    cols: *const F2ColCardStats,
    parts: *const c_void,
    sample: *const c_void,
    sample_zones: *const c_void,
    col_zones: *const c_void,
    ensure_col: *const c_void,
    scope: *const c_void,
    n_scope: u32,
    scope_total_rows: u64,
    joints: *const CSiftCardJoint,
    n_joints: u32,
}
pub(crate) unsafe fn sift_f2e_pg_granule_cell_inputs(
    view_p: *const CSiftCardStatsViewPrefix,
    ix_p: *const c_void,
    spec_p: *const CSiftAggSpec,
    total_live_out: &mut u64,
    nkeys_out: &mut c_int,
    leaves_out: *mut u16,
    ndvs_out: *mut f64,
    n_out: &mut c_int,
    joints_out: &mut *const CSiftCardJoint,
    njoints_out: &mut u32,
) {
    let view = if view_p.is_null() {
        None
    } else {
        Some(unsafe { &*view_p.cast::<CSiftCardStatsViewPrefix>() })
    };
    let spec = if spec_p.is_null() {
        None
    } else {
        Some(unsafe { &*spec_p.cast::<CSiftAggSpec>() })
    };
    *total_live_out = view.map_or(0, |v| v.total_live_rows);
    *nkeys_out = spec.map_or(0, |s| s.nkeys);
    *n_out = 0;
    *joints_out = view.map_or(ptr::null(), |v| v.joints);
    *njoints_out = view.map_or(0, |v| v.n_joints);
    let (Some(v), Some(sp)) = (view, spec) else {
        return;
    };
    if sp.nkeys == 0 || ix_p.is_null() || v.total_live_rows == 0 {
        return;
    }
    let ix_m = ix_p.cast_mut();
    let view_m = view_p.cast_mut();
    let leaves_sl = unsafe { opt_slice_mut(leaves_out, SIFT_CARD_MAX_PREDS) };
    let ndvs_sl = unsafe { opt_slice_mut(ndvs_out, SIFT_CARD_MAX_PREDS) };
    let keys_sp = unsafe { opt_slice(sp.key, sp.nkeys.max(0) as usize) };
    let mut nk = 0usize;
    for key in keys_sp {
        if nk >= SIFT_CARD_MAX_PREDS {
            break;
        }
        let mut leaf = -1i32;
        if key.jleaf > 0 {
            leaf = key.jleaf - 1;
        } else if key.attno > 0 {
            let mut ix_a =
                leaf::preaggregate::AggCardLeaf::new(15, true, ptr::null_mut(), ix_m.cast());
            let _ = pg_try(|eb| unsafe { ix_a.call(eb) });
            let keys: *const i16 = ix_a.arg0.cast();
            let ncols_ix = ix_a.index2.max(0) as usize;
            for (c, &katt) in unsafe { opt_slice(keys, ncols_ix) }.iter().enumerate() {
                if i32::from(katt) == i32::from(key.attno) {
                    let mut cl = leaf::preaggregate::AggCardLeaf {
                        oid0: 15,
                        index0: c as c_int,
                        arg0: ptr::null_mut(),
                        arg1: ix_m.cast(),
                        ..Default::default()
                    };
                    if pg_try(|eb| unsafe { cl.call(eb) }).is_err() {
                        *n_out = 0;
                        return;
                    }
                    leaf = cl.index0;
                    break;
                }
            }
        }
        if leaf >= 0 && (leaf as u32) < v.ncols {
            let mut ca = leaf::preaggregate::AggCardLeaf {
                oid0: 15,
                oid1: leaf as u32,
                arg0: ptr::null_mut(),
                arg1: ix_m.cast(),
                arg2: view_m.cast(),
                ..Default::default()
            };
            if pg_try(|eb| unsafe { ca.call(eb) }).is_err() {
                nk = 0;
                break;
            }
            if !ca.arg0.is_null() {
                let cs = unsafe { &*ca.arg0.cast::<F2ColCardStats>() };
                if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 {
                    leaves_sl[nk] = leaf as u16;
                    ndvs_sl[nk] = cs.ndv_est;
                    nk += 1;
                }
            }
        }
    }
    *n_out = nk as c_int;
}
static SOA_HAS_BIN: [AtomicBool; SIFT_AGG_MAX_KEYS] =
    [const { AtomicBool::new(false) }; SIFT_AGG_MAX_KEYS];
pub(crate) unsafe fn sift_f2e_pg_soa_build_read_spec_masks(
    pa: *const c_void,
    pb: *const c_void,
    _o: &CSiftF2GranOffer,
    allow_soa_only: bool,
    spec: *mut CSiftPreaggReadSpec,
    cd_out: &mut *const CSiftPreaggCubeDesc,
    dict_out: &mut *const CSiftKeyDict,
    pred_dim_out: &mut *const c_int,
    quals_out: &mut *const CSiftPreaggQual,
    nquals_out: &mut c_int,
    qual_dim_out: &mut *const c_int,
) {
    unsafe {
        let a0 = leaf::preaggregate::Spec::new(pa.cast_mut(), pb.cast_mut()).query();
        let a1 = leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), pb.cast_mut()).query();
        let a9 = leaf::preaggregate::AggSpecNvec {
            index0: 9,
            arg0: pa.cast_mut(),
            ..Default::default()
        }
        .query();
        let naggs = a0.index0;
        let nkeys = a0.index1;
        let ext_ndims = a0.index2;
        let has_ext = a0.flag0;
        let has_dist = a0.flag1;
        let has_fc = !a0.arg2.is_null();
        let nfcols = a9.index0;
        let has_scope_w = a9.flag0;
        let key_dim: *const c_int = a1.arg0.cast();
        let qual_dim: *const c_int = a1.arg5.cast();
        let fcol_dim: *const c_int = a1.arg7.cast();
        let nqual_leaves = a1.index2;
        let map_dim = a1.index3;
        let is_wire_soa = a1.flag1;
        *cd_out = a0.arg4.cast();
        *dict_out = a1.arg2.cast();
        *pred_dim_out = a1.arg4.cast();
        *quals_out = a1.arg6.cast();
        *nquals_out = a1.index0;
        *qual_dim_out = qual_dim;
        let sp = &mut *spec;
        for &d in sift_pg_base::guard::opt_slice(key_dim, nkeys as usize) {
            if d >= 0 {
                sp.dim_mask |= 1u16 << d;
            }
        }
        for &d in sift_pg_base::guard::opt_slice(qual_dim, nqual_leaves as usize) {
            if d >= 0 {
                sp.dim_mask |= 1u16 << d;
            }
        }
        if has_fc && !fcol_dim.is_null() {
            for &d in sift_pg_base::guard::opt_slice(fcol_dim, nfcols as usize) {
                if d >= 0 {
                    sp.dim_mask |= 1u16 << d;
                }
            }
        }
        let scope_dim = a1.oid2 as c_int;
        if scope_dim >= 0 {
            sp.dim_mask |= 1u16 << scope_dim;
        }
        if map_dim >= 0 {
            sp.dim_mask |= 1u16 << map_dim;
            sp.need_bins = true;
        }
        if has_ext {
            for d in 0..ext_ndims {
                let sd =
                    leaf::preaggregate::StarKeyDim::new(8, d, pa.cast_mut(), pb.cast_mut()).query();
                let skd: *const c_int = sd.arg0.cast();
                for &kd in sift_pg_base::guard::opt_slice(skd, sd.index0 as usize) {
                    if kd >= 0 {
                        sp.dim_mask |= 1u16 << kd;
                    }
                }
            }
        }
        let mut has_hll = false;
        for j in 0..naggs {
            let aj = leaf::preaggregate::AggClass::new(3, j, pa.cast_mut(), pb.cast_mut()).query();
            let src = aj.oid1;
            let idx = aj.index3;
            match src {
                ASRC_MEAS => sp.meas_mask |= 1u16 << idx,
                ASRC_DIM | ASRC_DIM_DIST => sp.dim_mask |= 1u16 << idx,
                ASRC_DIST => sp.dist_mask |= 1u64 << idx,
                ASRC_HLL => {
                    sp.sketch_mask |= 1u16 << idx;
                    has_hll = true;
                }
                _ => {}
            }
        }
        sp.soa_only = allow_soa_only
            && is_wire_soa
            && map_dim < 0
            && !has_ext
            && !has_dist
            && !has_scope_w
            && !has_fc
            && !has_hll;
    }
}
pub(crate) unsafe fn sift_f2e_pg_soa_fold_prepare(
    pa: *mut c_void,
    pb: *const sift_abi::HostPreaggBlock,
    out: &mut CSoaFoldView,
) -> bool {
    let pb_m = pb.cast_mut();
    let mut a0 = leaf::preaggregate::Spec::new(pa, pb_m.cast());
    let _ = pg_try(|eb| unsafe { a0.call(eb) });
    let naggs = a0.index0;
    let nkeys = a0.index1;
    let mut cells_p = ptr::null_mut();
    let mut acc_p = ptr::null_mut();
    if !unsafe {
        super::cells_map::sift_f2e_pg_cells_ensure_fold_bufs(
            pa,
            SIFT_VEC_LEN as u32,
            naggs,
            &mut cells_p,
            &mut acc_p,
        )
    } {
        return false;
    }
    let mut a1 = leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), pb_m.cast());
    let _ = pg_try(|eb| unsafe { a1.call(eb) });
    let mut a2 = leaf::preaggregate::Vec::new(pa);
    let _ = pg_try(|eb| unsafe { a2.call(eb) });
    let bin_out: *const *mut i64 = a2.arg8.cast();
    let nk = (nkeys.max(0) as usize).min(SIFT_AGG_MAX_KEYS);
    for (i, &bp) in unsafe { opt_slice(bin_out, nk) }.iter().enumerate() {
        SOA_HAS_BIN[i].store(!bp.is_null(), Ordering::Relaxed);
    }
    *out = CSoaFoldView {
        cd: a0.arg4.cast(),
        naggs,
        nkeys,
        nquals: a1.index0,
        quals: a1.arg6.cast(),
        pred_dim: a1.arg4.cast(),
        qual_dim: a1.arg5.cast(),
        key_dim: a1.arg0.cast(),
        key_scale: a1.arg1.cast(),
        key_type: a0.arg9.cast(),
        dict: a1.arg2.cast(),
        fold_acc: acc_p,
        kb_data: a2.arg3.cast(),
        kb_vec: a2.arg1.cast(),
        kb_vp: a2.arg2.cast(),
        kb_valid: a2.arg4.cast(),
        kb_any_null: a2.arg5.cast(),
        has_bin_out: SOA_HAS_BIN.as_ptr().cast::<bool>(),
    };
    true
}
pub(crate) unsafe fn sift_f2e_pg_soa_finish_batch(
    pa: *mut c_void,
    pb: *const sift_abi::HostPreaggBlock,
    _cd: *const CSiftPreaggCubeDesc,
    acc: *const CAggAcc,
    nout: u16,
    used_dict32: bool,
) {
    let pb_m = pb.cast_mut();
    let mut a0 = leaf::preaggregate::Spec::new(pa, pb_m.cast());
    let _ = pg_try(|eb| unsafe { a0.call(eb) });
    let mut a1 = leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), pb_m.cast());
    let _ = pg_try(|eb| unsafe { a1.call(eb) });
    let mut a2 = leaf::preaggregate::Vec::new(pa);
    let _ = pg_try(|eb| unsafe { a2.call(eb) });
    let nk = a0.index1.max(0) as usize;
    let key_dim_p: *const c_int = a1.arg0.cast();
    let bin_out_p: *const *mut i64 = a2.arg8.cast();
    let key_dim = unsafe { opt_slice(key_dim_p, nk) };
    let bin_out = unsafe { opt_slice(bin_out_p, nk) };
    let kb_vec: *mut CSiftVec = a2.arg1.cast();
    for i in 0..nk {
        if key_dim[i] >= 0 && !bin_out[i].is_null() {
            let mut ba = leaf::preaggregate::AggKeyBin::new(
                i as c_int,
                pa.cast(),
                pb_m.cast(),
                (unsafe { kb_vec.add(i) }).cast(),
            );
            if pg_try(|eb| unsafe { ba.call(eb) }).is_err() {
                return;
            }
        }
    }
    if used_dict32 {
        let _st = unsafe { leaf::primitives::SiftPreaggStatAdd::new(1).query() };
    }
    let acc_m = acc.cast_mut();
    let mut ct = leaf::preaggregate::AggPreaggCellsTo::new(
        u32::from(nout),
        a0.arg1.cast(),
        pb_m.cast(),
        a2.arg2,
        acc_m.cast(),
    );
    let _ = pg_try(|eb| unsafe { ct.call(eb) });
}
