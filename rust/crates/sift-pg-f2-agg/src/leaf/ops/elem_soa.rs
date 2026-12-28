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
use core::mem::zeroed;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec};
use sift_pg_f2_storage::consts::SIFT_AGG_MAX_KEYS;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftZone};
use sift_pg_f2_storage::storage::leaf;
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
pub(crate) unsafe fn sift_f2e_pg_part_dict_load(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    leaf: c_int,
    kind: u32,
    err: *mut SiftErrBuf,
) -> *const crate::preagg::elem::CSiftPartDict {
    let mut a =
        leaf::preaggregate::PartDictLoad::new(kind, leaf, rel.cast(), part.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.arg0.cast::<crate::preagg::elem::CSiftPartDict>()
}
pub(crate) unsafe fn sift_f2e_pg_gran_hdr_chunk_no_overflow(
    o: *const CSiftF2GranOffer,
    phys: c_int,
    hdr_io: &mut *const c_void,
    rec_io: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut hdr = *hdr_io;
    if hdr.is_null() {
        let mut oa = leaf::preaggregate::Rel1064::new(4, o.cast_mut().cast());
        unsafe { oa.call(err) };
        let mut op = leaf::preaggregate::LazyGranuleOpenDesc::new(
            oa.oid0,
            oa.arg0.cast(),
            oa.arg1.cast(),
            oa.arg2,
        );
        if unsafe { op.call(err) } != SiftStatus::Ok {
            return false;
        }

        *rec_io = op.arg0.cast();
        *hdr_io = op.arg1;

        hdr = op.arg1;
    }
    let mut ov = leaf::preaggregate::Chunks::new(phys, hdr.cast_mut().cast());
    unsafe { ov.call(err) == SiftStatus::Ok && !ov.flag0 }
}
pub(crate) unsafe fn sift_f2e_pg_part_gran_nrows(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    dir_io: &mut *const c_void,
    g: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut dir = *dir_io;
    if dir.is_null() {
        let mut a = leaf::preaggregate::PartGranuleDir::new(rel.cast(), part.cast_mut().cast());
        if unsafe { a.call(err) } != SiftStatus::Ok || a.arg0.is_null() {
            return 0;
        }
        dir = a.arg0.cast();
        *dir_io = dir;
    }
    u32::from(unsafe { (*dir.cast::<CSiftGranuleDesc>().add(g as usize)).nrows })
}
pub(crate) unsafe fn sift_f2e_pg_elem_eval_one(
    eev: *mut sift_abi::handles::SiftAggElemEval,
    ev1: *const CSiftVec,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) {
    let mut a =
        leaf::preaggregate::AggElemEval::new(1, eev.cast(), ev1.cast_mut().cast(), keep.cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        unsafe { *keep = 0 };
    }
}
pub(crate) unsafe fn sift_f2e_pg_group_merge_count(
    group: *mut c_void,
    count: u32,
    err: *mut SiftErrBuf,
) {
    let mut acc: CAggAcc = CAggAcc::default();
    acc.n = i64::from(count);
    let mut a = leaf::preaggregate::AggGroupMergeCells::new(group.cast(), (&raw mut acc).cast());
    unsafe { a.call(err) };
}
pub(crate) unsafe fn sift_f2e_pg_decode_keyp(
    v: *const c_void,
    col: c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) -> *const bool {
    let mut a = leaf::preaggregate::F2DecodeKeyp::new(col, n, v.cast_mut());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.arg0.cast()
}
pub(crate) struct SiftF2ePgDecodeViewArgs {
    pub(crate) def: *const SiftColDef,
    pub(crate) v: *const c_void,
    pub(crate) col: c_int,
    pub(crate) n: c_int,
    pub(crate) as_dict: bool,
    pub(crate) rows: *const u16,
    pub(crate) nrows: c_int,
    pub(crate) out: *mut CColView,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2e_pg_decode_view(
    SiftF2ePgDecodeViewArgs {
        def,
        v,
        col,
        n,
        as_dict,
        rows,
        nrows,
        out,
        err,
    }: SiftF2ePgDecodeViewArgs,
) {
    let mut a = leaf::preaggregate::F2DecodeView {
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
    let mut a = leaf::preaggregate::F2DecodePayloads::new(leaf, v.cast_mut().cast(), cv.cast());
    unsafe { a.call(err) };
}
pub(crate) struct SiftF2ePgPinRangeZoneArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) pin: *mut c_void,
    pub(crate) g: u32,
    pub(crate) leaf: c_int,
    pub(crate) range_type: u32,
    pub(crate) nvalues_out: &'a0 mut u32,
    pub(crate) min_out: *mut i64,
    pub(crate) max_out: *mut i64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2e_pg_pin_range_zone(
    SiftF2ePgPinRangeZoneArgs {
        rel,
        pin,
        g,
        leaf,
        range_type,
        nvalues_out,
        min_out,
        max_out,
        err,
    }: SiftF2ePgPinRangeZoneArgs<'_>,
) -> bool {
    let mut a =
        leaf::preaggregate::F2PinRangeZone::new(7, g, range_type, leaf, rel.cast(), pin.cast());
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
    let mut a = leaf::preaggregate::F2PinZones::new(leaf, rel.cast(), pin.cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2e_pg_topk_mem_new(err: *mut SiftErrBuf) -> *mut c_void {
    let mut a = leaf::primitives::MemInit38::default();
    if unsafe { a.call(err) } != SiftStatus::Ok {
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
pub(crate) unsafe fn sift_f2e_pg_topk_mem_alloc(
    mem: *mut u8,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = leaf::primitives::MemAlloc::new(mem.cast(), bytes as u64);
    if unsafe { a.call(err) } != SiftStatus::Ok {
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
pub(crate) struct SiftF2ePgGranuleCellInputsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) view_p: *const CSiftCardStatsViewPrefix,
    pub(crate) ix_p: *const c_void,
    pub(crate) spec_p: *const CSiftAggSpec,
    pub(crate) total_live_out: &'a0 mut u64,
    pub(crate) nkeys_out: &'a1 mut c_int,
    pub(crate) leaves_out: *mut u16,
    pub(crate) ndvs_out: *mut f64,
    pub(crate) n_out: &'a2 mut c_int,
    pub(crate) joints_out: &'a3 mut *const CSiftCardJoint,
    pub(crate) njoints_out: &'a4 mut u32,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2e_pg_granule_cell_inputs(
    SiftF2ePgGranuleCellInputsArgs {
        view_p,
        ix_p,
        spec_p,
        total_live_out,
        nkeys_out,
        leaves_out,
        ndvs_out,
        n_out,
        joints_out,
        njoints_out,
        err,
    }: SiftF2ePgGranuleCellInputsArgs<'_, '_, '_, '_, '_>,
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
            let mut ix_a = leaf::preaggregate::AggCardLeaf::new(
                15,
                true,
                ptr::null_mut(),
                ix_p.cast_mut().cast(),
            );
            unsafe { ix_a.call(err) };
            let keys: *const i16 = ix_a.arg0.cast();
            let ncols_ix = ix_a.index2;
            for c in 0..ncols_ix {
                if i32::from(unsafe { *keys.add(c as usize) }) == i32::from(key.attno) {
                    let mut cl = leaf::preaggregate::AggCardLeaf {
                        oid0: 15,
                        index0: c,
                        arg0: (ptr::null_mut()),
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
            let mut ca = leaf::preaggregate::AggCardLeaf {
                oid0: 15,
                oid1: leaf as u32,
                arg0: (ptr::null_mut()),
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
static SOA_HAS_BIN: [AtomicBool; SIFT_AGG_MAX_KEYS] =
    [const { AtomicBool::new(false) }; SIFT_AGG_MAX_KEYS];
pub(crate) struct SiftF2ePgSoaBuildReadSpecMasksArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) pa: *const c_void,
    pub(crate) pb: *const c_void,
    pub(crate) _o: &'a0 CSiftF2GranOffer,
    pub(crate) allow_soa_only: bool,
    pub(crate) spec: *mut CSiftPreaggReadSpec,
    pub(crate) cd_out: &'a1 mut *const CSiftPreaggCubeDesc,
    pub(crate) dict_out: &'a2 mut *const CSiftKeyDict,
    pub(crate) pred_dim_out: &'a3 mut *const c_int,
    pub(crate) quals_out: &'a4 mut *const CSiftPreaggQual,
    pub(crate) nquals_out: &'a5 mut c_int,
    pub(crate) qual_dim_out: &'a6 mut *const c_int,
}
pub(crate) unsafe fn sift_f2e_pg_soa_build_read_spec_masks(
    SiftF2ePgSoaBuildReadSpecMasksArgs {
        pa,
        pb,
        _o,
        allow_soa_only,
        spec,
        cd_out,
        dict_out,
        pred_dim_out,
        quals_out,
        nquals_out,
        qual_dim_out,
    }: SiftF2ePgSoaBuildReadSpecMasksArgs<'_, '_, '_, '_, '_, '_, '_>,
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
    err: *mut SiftErrBuf,
) -> bool {
    let mut a0 = leaf::preaggregate::Spec::new(pa, pb.cast_mut().cast());
    unsafe { a0.call(err) };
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
            err,
        )
    } {
        return false;
    }
    let mut a1 = leaf::preaggregate::KeyDim::new(
        1,
        ptr::null_mut::<u8>().cast::<u8>().cast(),
        pb.cast_mut().cast(),
    );
    unsafe { a1.call(err) };
    let mut a2 = leaf::preaggregate::Vec::new(pa);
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
    pb: *const sift_abi::HostPreaggBlock,
    _cd: *const CSiftPreaggCubeDesc,
    acc: *const CAggAcc,
    nout: u16,
    used_dict32: bool,
    err: *mut SiftErrBuf,
) {
    let mut a0 = leaf::preaggregate::Spec::new(pa, pb.cast_mut().cast());
    unsafe { a0.call(err) };
    let mut a1 = leaf::preaggregate::KeyDim::new(
        1,
        ptr::null_mut::<u8>().cast::<u8>().cast(),
        pb.cast_mut().cast(),
    );
    unsafe { a1.call(err) };
    let mut a2 = leaf::preaggregate::Vec::new(pa);
    unsafe { a2.call(err) };
    let nkeys = a0.index1;
    let key_dim: *const c_int = a1.arg0.cast();
    let bin_out: *const *mut i64 = a2.arg8.cast();
    let kb_vec: *mut CSiftVec = a2.arg1.cast();
    for i in 0..nkeys as usize {
        if unsafe { *key_dim.add(i) >= 0 && !(*bin_out.add(i)).is_null() } {
            let mut ba = leaf::preaggregate::AggKeyBin::new(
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
        let _st = unsafe { leaf::primitives::SiftPreaggStatAdd::new(1).query() };
    }
    let mut ct = leaf::preaggregate::AggPreaggCellsTo::new(
        u32::from(nout),
        a0.arg1.cast(),
        pb.cast_mut().cast(),
        a2.arg2,
        acc.cast_mut().cast(),
    );
    unsafe { ct.call(err) };
}
