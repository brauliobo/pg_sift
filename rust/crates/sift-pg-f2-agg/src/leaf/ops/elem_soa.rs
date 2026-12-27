//! Rust leaf wrappers & migrated orchestration for `preagg_filter`, `preagg_cells`,
//! `preagg_soa`, `preagg_map`, `preagg_cost_hdr`, `unit_zones`, `card_mstats`, `proj_merge`,
//! `scan_zones`, `scan_chunk_filter`, `preagg_elem*`, and `preagg_count`.

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_pg_f2_storage::storage::leaf_bridge as leaf;

use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::scope::CSiftKeyDict;
use crate::preagg::soa::CSoaFoldView;
use crate::preagg::time::CSiftPreaggQual;
use crate::source::pred::CColView;
use crate::source::totals::CAggAcc;
use crate::stats::card_mstats::{CSiftCardJoint, F2ColCardStats};
use crate::two::star_read::CSiftPreaggReadSpec;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftZone};

use crate::consts::{
    ASRC_DIM, ASRC_DIM_DIST, ASRC_DIST, ASRC_HLL, ASRC_MEAS, SIFT_CARD_MAX_PREDS,
    SIFT_CSTAT_HAS_NDV,
};
use sift_pg_f2_storage::consts::SIFT_AGG_MAX_KEYS;

pub(super) fn all_rows_sel(n: u16) -> CSiftBatchSel {
    let mut bs: CSiftBatchSel = unsafe { zeroed() };
    bs.n_raw = n;
    bs.n_active = n;
    bs.all_active = true;
    for r in 0..usize::from(n) {
        bs.mask[r >> 6] |= 1u64 << (r & 63);
    }
    bs
}

// ---- preagg_elem, preagg_elem_where, preagg_count, scan_chunk_filter, scan_zones ----

pub(crate) unsafe fn sift_f2e_pg_part_dict_load(
    rel: *mut HostRel,
    part: *const c_void,
    leaf: c_int,
    kind: u32,
    err: *mut SiftErrBuf,
) -> *const crate::preagg::elem::CSiftPartDict {
    let mut a =
        leaf::preaggregate_pg::PartDictLoad::new(kind, leaf, rel.cast(), part.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.arg0.cast::<crate::preagg::elem::CSiftPartDict>()
}

pub(crate) unsafe fn sift_f2e_pg_gran_hdr_chunk_no_overflow(
    o: *const CSiftF2GranOffer,
    phys: c_int,
    hdr_io: *mut *const c_void,
    rec_io: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut hdr = unsafe { *hdr_io };
    if hdr.is_null() {
        let mut oa = leaf::preaggregate_pg::Rel1064::new(4, o.cast_mut().cast());
        unsafe { oa.call(err) };
        let mut op = leaf::preaggregate_pg::LazyGranuleOpenDesc::new(
            oa.oid0,
            (oa.arg0).cast(),
            (oa.arg1).cast(),
            (oa.arg2).cast(),
        );
        if unsafe { op.call(err) } != SiftStatus::Ok {
            return false;
        }
        unsafe {
            *rec_io = op.arg0;
            *hdr_io = op.arg1;
        }
        hdr = op.arg1;
    }
    let mut ov = leaf::preaggregate_pg::Chunks::new(phys, hdr.cast_mut().cast());
    unsafe { ov.call(err) == SiftStatus::Ok && !ov.flag0 }
}

pub(crate) unsafe fn sift_f2e_pg_part_gran_nrows(
    rel: *mut HostRel,
    part: *const c_void,
    dir_io: *mut *const c_void,
    g: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut dir = unsafe { *dir_io };
    if dir.is_null() {
        let mut a = leaf::preaggregate_pg::PartGranuleDir::new(rel.cast(), part.cast_mut().cast());
        if unsafe { a.call(err) } != SiftStatus::Ok || a.arg0.is_null() {
            return 0;
        }
        dir = a.arg0;
        unsafe { *dir_io = dir };
    }
    u32::from(unsafe { (*dir.cast::<CSiftGranuleDesc>().add(g as usize)).nrows })
}

pub(crate) unsafe fn sift_f2e_pg_elem_eval_one(
    eev: *mut c_void,
    ev1: *const CSiftVec,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) {
    let mut a =
        leaf::preaggregate_pg::AggElemEval::new(1, eev.cast(), ev1.cast_mut().cast(), keep.cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        unsafe { *keep = 0 };
    }
}

pub(crate) unsafe fn sift_f2e_pg_group_merge_count(
    group: *mut c_void,
    count: u32,
    err: *mut SiftErrBuf,
) {
    let mut acc: CAggAcc = unsafe { zeroed() };
    acc.n = i64::from(count);
    let mut a = leaf::preaggregate_pg::AggGroupMergeCells::new(group.cast(), (&raw mut acc).cast());
    unsafe { a.call(err) };
}

pub(crate) unsafe fn sift_f2e_pg_decode_keyp(
    v: *const c_void,
    col: c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) -> *const bool {
    let mut a = leaf::preaggregate_pg::F2DecodeKeyp::new(col, n, v.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.arg0.cast()
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_decode_view(
    def: *const SiftColDef,
    v: *const c_void,
    col: c_int,
    n: c_int,
    as_dict: bool,
    rows: *const u16,
    nrows: c_int,
    out: *mut CColView,
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::preaggregate_pg::F2DecodeView {
        index1: col,
        index2: n,
        index3: nrows,
        flag0: as_dict,
        arg0: def.cast_mut().cast(),
        arg1: v.cast_mut().cast(),
        arg2: rows.cast_mut().cast(),
        arg3: out.cast(),
    };
    unsafe { a.call(err) };
}

pub(crate) unsafe fn sift_f2e_pg_decode_payloads(
    v: *const c_void,
    leaf: c_int,
    cv: *mut CColView,
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::preaggregate_pg::F2DecodePayloads::new(leaf, v.cast_mut().cast(), cv.cast());
    unsafe { a.call(err) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_pin_range_zone(
    rel: *mut HostRel,
    pin: *mut c_void,
    g: u32,
    leaf: c_int,
    range_type: u32,
    nvalues_out: &mut u32,
    min_out: *mut i64,
    max_out: *mut i64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a =
        leaf::preaggregate_pg::F2PinRangeZone::new(7, g, range_type, leaf, rel.cast(), pin.cast());
    if unsafe { a.call(err) } != SiftStatus::Ok || !a.flag0 {
        return false;
    }
    unsafe {
        *nvalues_out = a.oid0;
        *min_out = a.number0;
        *min_out.add(1) = a.number1;
        *max_out = a.number2;
        *max_out.add(1) = a.number3;
    }
    true
}

pub(crate) unsafe fn sift_f2e_pg_pin_zones(
    rel: *mut HostRel,
    pin: *mut c_void,
    leaf: c_int,
    err: *mut SiftErrBuf,
) -> *const SiftZone {
    let mut a = leaf::preaggregate_pg::F2PinZones::new(leaf, rel.cast(), pin.cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.arg0.cast()
}

// ---- TopK mem tracker (proj_merge.rs) ----

pub(crate) unsafe fn sift_f2e_pg_topk_mem_new(err: *mut SiftErrBuf) -> *mut c_void {
    let mut a = leaf::primitives_pg::MemInit38::default();
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0
}

pub(crate) unsafe fn sift_f2e_pg_topk_mem_end(mem: *mut c_void) {
    let _a = unsafe { leaf::primitives_pg::MemEnd39::new(mem.cast()).query() };
}

pub(crate) unsafe fn sift_f2e_pg_topk_mem_would_exceed(mem: *mut c_void, extra: usize) -> bool {
    let a = unsafe { leaf::primitives_pg::MemWouldExceed::new(mem.cast(), extra as u64).query() };
    a.flag0
}

pub(crate) unsafe fn sift_f2e_pg_topk_mem_alloc(
    mem: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = leaf::primitives_pg::MemAlloc::new(mem.cast(), bytes as u64);
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0
}

pub(crate) unsafe fn sift_f2e_pg_topk_mem_pressure(mem: *mut c_void, exact: bool) -> u32 {
    let a = unsafe { leaf::primitives_pg::MemPressure::new(4, mem.cast(), exact).query() };
    a.oid0
}

// ---- card_mstats::sift_f2e_pg_granule_cell_inputs (migrated loops) ----

#[repr(C)]
struct CSiftCardStatsViewPrefix {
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_granule_cell_inputs(
    view_p: *const c_void,
    ix_p: *const c_void,
    spec_p: *const c_void,
    total_live_out: &mut u64,
    nkeys_out: &mut c_int,
    leaves_out: *mut u16,
    ndvs_out: *mut f64,
    n_out: &mut c_int,
    joints_out: *mut *const CSiftCardJoint,
    njoints_out: &mut u32,
    err: *mut SiftErrBuf,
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
    unsafe {
        *total_live_out = view.map_or(0, |v| v.total_live_rows);
        *nkeys_out = spec.map_or(0, |s| s.nkeys);
        *n_out = 0;
        *joints_out = view.map_or(ptr::null(), |v| v.joints);
        *njoints_out = view.map_or(0, |v| v.n_joints);
    }
    let (Some(v), Some(sp)) = (view, spec) else {
        return;
    };
    if sp.nkeys == 0 || ix_p.is_null() || v.total_live_rows == 0 {
        return;
    }
    // Read `IndexOptInfo.indexkeys` and `ncolumns` via `leaf_b`? No, call `sift_pg_pp_plan_op` or read via `leaf_b` op 101 w=15.
    // Actually `IndexOptInfo` layout varies across PG versions — get `indexkeys` + `ncolumns` safely from C or call leaf_b!
    let mut nk = 0i32;
    for i in 0..(sp.nkeys as usize) {
        if (nk as usize) >= SIFT_CARD_MAX_PREDS {
            break;
        }
        let key = unsafe { &*sp.key.add(i) };
        let mut leaf = -1i32;
        if key.jleaf > 0 {
            leaf = key.jleaf - 1;
        } else if key.attno > 0 {
            let mut ix_a = leaf::preaggregate_pg::AggCardLeaf::new(
                15,
                true,
                (ptr::null_mut::<core::ffi::c_void>()).cast(),
                ix_p.cast_mut().cast(),
            );
            unsafe { ix_a.call(err) };
            let keys: *const i16 = ix_a.arg0.cast();
            let ncols_ix = ix_a.index2;
            for c in 0..ncols_ix {
                if i32::from(unsafe { *keys.add(c as usize) }) == i32::from(key.attno) {
                    let mut cl = leaf::preaggregate_pg::AggCardLeaf {
                        oid0: 15,
                        index0: c,
                        arg0: (ptr::null_mut::<core::ffi::c_void>()).cast(),
                        arg1: ix_p.cast_mut().cast(),
                        ..Default::default()
                    };
                    if unsafe { cl.call(err) } != SiftStatus::Ok {
                        *n_out = 0;
                        return;
                    }
                    leaf = cl.index0;
                    break;
                }
            }
        }
        if leaf >= 0 && (leaf as u32) < v.ncols {
            let mut ca = leaf::preaggregate_pg::AggCardLeaf {
                oid0: 15,
                oid1: leaf as u32,
                arg0: (ptr::null_mut::<core::ffi::c_void>()).cast(),
                arg1: ix_p.cast_mut().cast(),
                arg2: view_p.cast_mut().cast(),
                ..Default::default()
            };
            if unsafe { ca.call(err) } != SiftStatus::Ok {
                nk = 0;
                break;
            }
            if !ca.arg0.is_null() {
                let cs = unsafe { &*ca.arg0.cast::<F2ColCardStats>() };
                if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 {
                    unsafe {
                        *leaves_out.add(nk as usize) = leaf as u16;
                        *ndvs_out.add(nk as usize) = cs.ndv_est;
                    }
                    nk += 1;
                }
            }
        }
    }
    *n_out = nk;
}

// ---- preagg_soa (migrated 6 loops from f2_agg_pg_f2e.c) ----

static SOA_HAS_BIN: [AtomicBool; SIFT_AGG_MAX_KEYS] =
    [const { AtomicBool::new(false) }; SIFT_AGG_MAX_KEYS];

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_soa_build_read_spec_masks(
    pa: *const c_void,
    pb: *const c_void,
    _o: *const CSiftF2GranOffer,
    allow_soa_only: bool,
    spec: *mut CSiftPreaggReadSpec,
    cd_out: *mut *const CSiftPreaggCubeDesc,
    dict_out: *mut *const CSiftKeyDict,
    pred_dim_out: *mut *const c_int,
    quals_out: *mut *const CSiftPreaggQual,
    nquals_out: &mut c_int,
    qual_dim_out: *mut *const c_int,
) {
    let a0 = unsafe { leaf::preaggregate_pg::Spec::new(pa.cast_mut(), pb.cast_mut()).query() };
    let a1 =
        unsafe { leaf::preaggregate_pg::KeyDim::new(1, ptr::null_mut(), pb.cast_mut()).query() };
    let a9 = unsafe {
        leaf::preaggregate_pg::AggSpecNvec {
            index0: 9,
            arg0: pa.cast_mut(),
            ..Default::default()
        }
        .query()
    };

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

    unsafe {
        *cd_out = a0.arg4.cast();
        *dict_out = a1.arg2.cast();
        *pred_dim_out = a1.arg4.cast();
        *quals_out = a1.arg6.cast();
        *nquals_out = a1.index0;
        *qual_dim_out = qual_dim;
    }
    let sp = unsafe { &mut *spec };
    for &d in unsafe { sift_pg_base::guard::opt_slice(key_dim, nkeys as usize) } {
        if d >= 0 {
            sp.dim_mask |= 1u16 << d;
        }
    }
    for &d in unsafe { sift_pg_base::guard::opt_slice(qual_dim, nqual_leaves as usize) } {
        if d >= 0 {
            sp.dim_mask |= 1u16 << d;
        }
    }
    if has_fc && !fcol_dim.is_null() {
        for &d in unsafe { sift_pg_base::guard::opt_slice(fcol_dim, nfcols as usize) } {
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
            let sd = unsafe {
                leaf::preaggregate_pg::StarKeyDim::new(
                    8,
                    d,
                    pa.cast_mut().cast(),
                    pb.cast_mut().cast(),
                )
                .query()
            };
            let skd: *const c_int = sd.arg0.cast();
            for k in 0..sd.index0 as usize {
                let kd = unsafe { *skd.add(k) };
                if kd >= 0 {
                    sp.dim_mask |= 1u16 << kd;
                }
            }
        }
    }
    let mut has_hll = false;
    for j in 0..naggs {
        let aj = unsafe {
            leaf::preaggregate_pg::AggClass::new(3, j, pa.cast_mut().cast(), pb.cast_mut().cast())
                .query()
        };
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

pub(crate) unsafe fn sift_f2e_pg_soa_fold_prepare(
    pa: *mut c_void,
    pb: *const c_void,
    out: &mut CSoaFoldView,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a0 = leaf::preaggregate_pg::Spec::new(pa.cast(), pb.cast_mut().cast());
    unsafe { a0.call(err) };
    let naggs = a0.index0;
    let nkeys = a0.index1;
    let mut cells_p: *mut c_int = ptr::null_mut();
    let mut acc_p: *mut CAggAcc = ptr::null_mut();
    if !unsafe {
        super::cells_map::sift_f2e_pg_cells_ensure_fold_bufs(
            pa,
            SIFT_VEC_LEN as u32,
            naggs,
            &mut cells_p,
            &mut acc_p,
            err,
        )
    } {
        return false;
    }
    let mut a1 = leaf::preaggregate_pg::KeyDim::new(
        1,
        (ptr::null_mut::<core::ffi::c_void>()).cast(),
        pb.cast_mut().cast(),
    );
    unsafe { a1.call(err) };
    let mut a2 = leaf::preaggregate_pg::Vec::new(pa.cast());
    unsafe { a2.call(err) };
    let bin_out: *const *mut i64 = a2.arg8.cast();
    for i in 0..(nkeys as usize).min(SIFT_AGG_MAX_KEYS) {
        SOA_HAS_BIN[i].store(unsafe { !(*bin_out.add(i)).is_null() }, Ordering::Relaxed);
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
    pb: *const c_void,
    _cd: *const CSiftPreaggCubeDesc,
    acc: *const CAggAcc,
    nout: u16,
    used_dict32: bool,
    err: *mut SiftErrBuf,
) {
    let mut a0 = leaf::preaggregate_pg::Spec::new(pa.cast(), pb.cast_mut().cast());
    unsafe { a0.call(err) };
    let mut a1 = leaf::preaggregate_pg::KeyDim::new(
        1,
        (ptr::null_mut::<core::ffi::c_void>()).cast(),
        pb.cast_mut().cast(),
    );
    unsafe { a1.call(err) };
    let mut a2 = leaf::preaggregate_pg::Vec::new(pa.cast());
    unsafe { a2.call(err) };
    let nkeys = a0.index1;
    let key_dim: *const c_int = a1.arg0.cast();
    let bin_out: *const *mut i64 = a2.arg8.cast();
    let kb_vec: *mut CSiftVec = a2.arg1.cast();
    for i in 0..nkeys as usize {
        if unsafe { *key_dim.add(i) >= 0 && !(*bin_out.add(i)).is_null() } {
            let mut ba = leaf::preaggregate_pg::AggKeyBin::new(
                i as c_int,
                pa.cast(),
                pb.cast_mut().cast(),
                (unsafe { kb_vec.add(i) }).cast(),
            );
            if unsafe { ba.call(err) } != SiftStatus::Ok {
                return;
            }
        }
    }
    if used_dict32 {
        let _st = unsafe { leaf::primitives_pg::SiftPreaggStatAdd::new(1).query() };
    }
    let mut ct = leaf::preaggregate_pg::AggPreaggCellsTo::new(
        u32::from(nout),
        (a0.arg1).cast(),
        pb.cast_mut().cast(),
        (a2.arg2).cast(),
        acc.cast_mut().cast(),
    );
    unsafe { ct.call(err) };
}
