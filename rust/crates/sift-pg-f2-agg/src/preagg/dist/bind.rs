use super::*;
use crate::common::host_alloc_in;
use crate::preagg::elem::{
    CSiftPreaggPredBind, sift_agg_preagg_pred_on_dim, sift_agg_preagg_pred_partial_month_dim,
};
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH,
    SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN, SIFT_PDIM_DATE_DAY, SIFT_PDIM_DATE_MONTH,
    SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SIFT_PREAGG_MAX_DIMS, cal_start_date_inner,
    pag_date_month, pag_floor_div, pag_month_first_day,
};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, ZoneVerdict};
pub unsafe fn sift_agg_preagg_elem_bind_init(
    eb: *mut CSiftPreaggElemBind,
    spec: *const c_void,
    o: *const CSiftF2GranOffer,
    rdim: *const c_void,
    range_leaf: c_int,
    npred: c_int,
) -> bool {
    unsafe {
        if eb.is_null() || o.is_null() {
            return false;
        }
        ptr::write_bytes(eb, 0, 1);
        (*eb).vq_month_dim = -1;
        (*eb).range_month_dim = -1;
        (*eb).month_key_dim = -1;
        let ebr = &mut *eb;
        ebr.pred_dim = host_alloc_in(
            ptr::null_mut(),
            (npred.max(1) as usize) * size_of::<c_int>(),
            4,
            false,
        )
        .cast::<c_int>();
        ebr.vq = sift_agg_preagg_vqual_compile(spec.cast(), o);
        if ebr.vq.is_null() {
            return false;
        }
        let vqr = &*ebr.vq;
        if vqr.nexcl > 0 {
            ebr.excl_psets = crate::source::pred::sift_f2_pred_sets_new(ptr::null_mut(), vqr.nexcl);
        }
        if !rdim.is_null() && !vqr.always_true {
            let rphys = (*o).offer_leaf(range_leaf);
            ebr.vq_implied = if rphys >= 0 {
                sift_agg_preagg_vqual_implied(ebr.vq, rdim, rphys)
            } else {
                false
            };
        }
        true
    }
}
pub fn sift_agg_preagg_cell_month(
    cd: &CSiftPreaggCubeDesc,
    grp: &CSiftPreaggGroupHdr,
    dim: c_int,
) -> i32 {
    let d = dim as usize;
    let (key, kind) = (grp.keys[d], cd.dim_kind[d]);
    if kind == SIFT_PDIM_MONTH {
        key as i32
    } else if kind == SIFT_PDIM_INT64 {
        pag_date_month(key as i32)
    } else {
        pag_date_month(pag_floor_div(key, SIFT_DATEBIN_DAY) as i32)
    }
}
const CAL_VAL_CACHE_LEN: usize = 32;
#[derive(Copy, Clone)]
struct CalValCacheEntry {
    key: i64,
    stride: i64,
    trunc_ts: i64,
    d0: i32,
    kind_ds: u8,
    state: u8, // 0 = empty, 1 = None, 2 = non-finite, 3 = finite (`d0` valid)
}
impl CalValCacheEntry {
    const fn empty() -> Self {
        Self {
            key: 0,
            stride: 0,
            trunc_ts: 0,
            d0: 0,
            kind_ds: 0,
            state: 0,
        }
    }
}
sift_pg_base::pg_backend_local! {
    static CAL_VAL_CACHE: RefCell<[CalValCacheEntry; CAL_VAL_CACHE_LEN]> =
        const { RefCell::new([CalValCacheEntry::empty(); CAL_VAL_CACHE_LEN]) };
}
#[inline(never)]
fn cal_value_compute_and_cache(
    slot: usize,
    kind: u8,
    kind_ds: u8,
    key: i64,
    stride: i64,
    date_source: bool,
) -> (u8, i64, i32) {
    let ts_opt = if kind == SIFT_PDIM_MONTH {
        calendar_date_ts(i64::from(pag_month_first_day(key as i32)))
    } else if kind == SIFT_PDIM_INT64 && date_source {
        calendar_date_ts(key)
    } else {
        Some(key)
    };
    let (state, trunc_ts, d0) =
        match ts_opt.and_then(|ts| sift_f2_preagg::spec::calendar_trunc_cached(ts, stride)) {
            None => (1u8, 0i64, 0i32),
            Some(t) if ts_finite(t) => (3u8, t, pag_floor_div(t, SIFT_DATEBIN_DAY) as i32),
            Some(t) => (2u8, t, 0i32),
        };
    CAL_VAL_CACHE.with(|c| {
        c.borrow_mut()[slot] = CalValCacheEntry {
            key,
            stride,
            trunc_ts,
            d0,
            kind_ds,
            state,
        };
    });
    (state, trunc_ts, d0)
}
#[derive(Debug)]
pub struct CalValueInnerArgs<'a0> {
    pub cd: *const CSiftPreaggCubeDesc,
    pub grp: *const CSiftPreaggGroupHdr,
    pub dim: c_int,
    pub stride: i64,
    pub typid: u32,
    pub date_source: bool,
    pub check_tz: bool,
    pub out: &'a0 mut i64,
}
pub unsafe fn cal_value_inner(
    CalValueInnerArgs {
        cd,
        grp,
        dim,
        mut stride,
        mut typid,
        date_source,
        check_tz,
        out,
    }: CalValueInnerArgs<'_>,
) -> bool {
    unsafe {
        if cd.is_null() || grp.is_null() || dim < 0 {
            return false;
        }
        let d = dim as usize;
        let (kind, key) = ((*cd).dim_kind[d], (*grp).keys[d]);
        if stride == 0 {
            stride = SIFT_DATEBIN_MONTH;
        }
        if typid == 0 {
            typid = DATEOID;
        }
        let kind_ds = kind | (u8::from(date_source) << 7);
        let slot = (((key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (stride as u64)
            ^ u64::from(kind_ds))
            >> 59) as usize;
        let cached = CAL_VAL_CACHE.with(|c| {
            let e = c.borrow()[slot];
            (e.state != 0 && e.key == key && e.stride == stride && e.kind_ds == kind_ds)
                .then_some((e.state, e.trunc_ts, e.d0))
        });
        let (state, trunc_ts, mut d0) = match cached {
            Some(hit) => hit,
            None => cal_value_compute_and_cache(slot, kind, kind_ds, key, stride, date_source),
        };
        if state == 1 {
            return false;
        }
        if typid == DATEOID {
            if state != 3 {
                return false;
            }
            if check_tz {
                let Some(checked) = cal_start_date_inner(d0, stride) else {
                    return false;
                };
                d0 = checked;
            }
            *out = i64::from(d0);
            return true;
        }
        *out = trunc_ts;
        true
    }
}
pub use self::cal_value_inner as sift_agg_preagg_cal_value;
pub(crate) unsafe fn sift_agg_preagg_month_pred_verdict(
    p: *const SiftColPred,
    month_id: i32,
) -> ZoneVerdict {
    if p.is_null() {
        return ZoneVerdict::ZMaybe;
    }
    let lo = i64::from(pag_month_first_day(month_id));
    let hi = i64::from(pag_month_first_day(month_id + 1)) - 1;
    let pr = unsafe { &*p };
    let c = if pr.nvals > 0 && !pr.vals.is_null() {
        unsafe { (*pr.vals).v.i }
    } else {
        0
    };
    match pr.op {
        SIFT_COL_CMP_LT => {
            if hi < c {
                ZoneVerdict::ZAll
            } else if lo >= c {
                ZoneVerdict::ZNone
            } else {
                ZoneVerdict::ZMaybe
            }
        }
        SIFT_COL_CMP_LE => {
            if hi <= c {
                ZoneVerdict::ZAll
            } else if lo > c {
                ZoneVerdict::ZNone
            } else {
                ZoneVerdict::ZMaybe
            }
        }
        SIFT_COL_CMP_GT => {
            if lo > c {
                ZoneVerdict::ZAll
            } else if hi <= c {
                ZoneVerdict::ZNone
            } else {
                ZoneVerdict::ZMaybe
            }
        }
        SIFT_COL_CMP_GE => {
            if lo >= c {
                ZoneVerdict::ZAll
            } else if hi < c {
                ZoneVerdict::ZNone
            } else {
                ZoneVerdict::ZMaybe
            }
        }
        _ => ZoneVerdict::ZMaybe,
    }
}
pub unsafe fn sift_agg_preagg_find_cal_dim(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    raw_leaf: c_int,
    phys_leaf: c_int,
    target_stride: i64,
    origin: i64,
    date_source: bool,
) -> c_int {
    unsafe {
        if cd.is_null() || phys_leaf < 0 {
            return -1;
        }
        let cdr = &*cd;
        let (mut best, mut best_rank) = (-1i32, 99i32);
        for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
            let kind = cdr.dim_kind[d];
            let rank = cal_dim_rank(kind);
            if c_int::from(cdr.dim_leaf[d]) != phys_leaf || rank >= best_rank {
                continue;
            }
            let ok = if kind == SIFT_PDIM_INT64 {
                if raw_leaf >= 0 && !o.is_null() {
                    let t = (*(*(*o).schema).cols.add(raw_leaf as usize)).col_type;
                    if date_source {
                        t == SIFT_COLT_DATE
                    } else {
                        t == SIFT_COLT_TIMESTAMP || t == SIFT_COLT_TIMESTAMPTZ
                    }
                } else {
                    date_source
                }
            } else if kind == SIFT_PDIM_MONTH {
                date_source && origin == 0 && trunc_refines(SIFT_DATEBIN_MONTH, target_stride)
            } else {
                let stride = trunc_stride(kind);
                stride != 0
                    && trunc_is_date(kind) == date_source
                    && trunc_refines(stride, target_stride)
                    && (origin == 0 || (stride > 0 && target_stride > 0 && origin % stride == 0))
            };
            if ok {
                best = d as i32;
                best_rank = rank;
            }
        }
        best
    }
}
pub(super) fn vqual_cell_verdict(
    vq: &CSiftPreaggVqual,
    cd: &CSiftPreaggCubeDesc,
    grp: &CSiftPreaggGroupHdr,
    dim: c_int,
) -> ZoneVerdict {
    unsafe {
        let d = dim as usize;
        let kind = cd.dim_kind[d];
        if is_date_day_dim(kind) {
            if kind == SIFT_PDIM_DATE_DAY && !ts_finite(grp.keys[d]) {
                return ZoneVerdict::ZMaybe;
            }
            let day = cell_day(cd, grp, d);
            if day == i32::MIN || day == i32::MAX {
                return ZoneVerdict::ZMaybe;
            }
            let day64 = i64::from(day);
            for s in 0..vq.nspans.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as i32) as usize {
                if day64 >= vq.lo[s] && day64 <= vq.hi[s] {
                    return ZoneVerdict::ZAll;
                }
            }
            return ZoneVerdict::ZNone;
        }
        if kind == SIFT_PDIM_DATE_MONTH && !ts_finite(grp.keys[d]) {
            return ZoneVerdict::ZMaybe;
        }
        let mid = sift_agg_preagg_cell_month(cd, grp, dim);
        sift_agg_preagg_vqual_month(ptr::from_ref(vq).cast::<c_void>(), mid)
    }
}
#[derive(Debug)]
pub struct SiftAggPreaggElemBindCubeArgs<'a0> {
    pub o: *const CSiftF2GranOffer,
    pub cd: *const CSiftPreaggCubeDesc,
    pub preds: *const SiftColPred,
    pub npred: c_int,
    pub pbind: *const CSiftPreaggPredBind,
    pub range_leaf: c_int,
    pub month_leaf: c_int,
    pub eb: *mut CSiftPreaggElemBind,
    pub score_io: &'a0 mut c_int,
}
pub unsafe fn sift_agg_preagg_elem_bind_cube(
    SiftAggPreaggElemBindCubeArgs {
        o,
        cd,
        preds,
        npred,
        pbind,
        range_leaf,
        month_leaf,
        eb,
        score_io,
    }: SiftAggPreaggElemBindCubeArgs<'_>,
) {
    unsafe {
        if o.is_null() || cd.is_null() || pbind.is_null() || eb.is_null() {
            return;
        }
        let (or, cdr, pbr, ebr) = (&*o, &*cd, &*pbind, &mut *eb);
        let score = &mut *score_io;
        let target_stride = if ebr.cal_stride != 0 {
            ebr.cal_stride
        } else {
            SIFT_DATEBIN_MONTH
        };
        let date_source = if ebr.cal_stride != 0 {
            ebr.cal_date_source
        } else {
            true
        };
        let ndims = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let cols = (*or.schema).cols;
        for k in 0..npred.max(0) as usize {
            *ebr.pred_dim.add(k) = -1;
            let nf_set = *pbr.pred_nf_dim.add(k) >= 0;
            let implied = sift_f2e_pg_bms_is_member(k as i32, pbr.implied);
            if nf_set || implied {
                continue;
            }
            let pk = preds.add(k);
            let pcol = (*pk).col;
            let leaf = or.offer_leaf(pcol);
            let mut best_rank = 99i32;
            if leaf >= 0 {
                let def = cols.add(pcol as usize);
                for d in 0..ndims {
                    if c_int::from(cdr.dim_leaf[d]) == leaf {
                        if sift_agg_preagg_pred_on_dim(def, pk, u32::from(cdr.dim_kind[d])) {
                            let rank = cal_dim_rank(cdr.dim_kind[d]);
                            let cur = *ebr.pred_dim.add(k);
                            if cur < 0 || rank < best_rank {
                                *ebr.pred_dim.add(k) = d as i32;
                                best_rank = rank;
                            }
                        }
                    }
                }
            }
            if *ebr.pred_dim.add(k) < 0 {
                let mut partial_month = false;
                if leaf >= 0 {
                    let def = cols.add(pcol as usize);
                    for d in 0..ndims {
                        if c_int::from(cdr.dim_leaf[d]) == leaf {
                            if sift_agg_preagg_pred_partial_month_dim(
                                def,
                                pk,
                                u32::from(cdr.dim_kind[d]),
                            ) {
                                partial_month = true;
                                break;
                            }
                        }
                    }
                }
                let op = (*pk).op;
                *score += if partial_month {
                    50
                } else if op == SIFT_COL_CMP_ISNULL || op == SIFT_COL_CMP_NOTNULL {
                    200
                } else {
                    1000
                };
            }
        }
        ebr.range_month_dim = if range_leaf >= 0 {
            let rphys = or.offer_leaf(range_leaf);
            sift_agg_preagg_find_cal_dim(o, cd, range_leaf, rphys, SIFT_DATEBIN_MONTH, 0, true)
        } else {
            -1
        };
        if range_leaf >= 0
            && (ebr.range_month_dim < 0
                || (ebr.range_day_only
                    && !is_date_day_dim(cdr.dim_kind[ebr.range_month_dim as usize])))
        {
            *score += 50;
        }
        ebr.month_key_dim = if month_leaf >= 0 {
            let mphys = or.offer_leaf(month_leaf);
            sift_agg_preagg_find_cal_dim(o, cd, month_leaf, mphys, target_stride, 0, date_source)
        } else {
            -1
        };
        if month_leaf >= 0 && ebr.month_key_dim < 0 {
            *score += 50;
        }
        if !ebr.vq.is_null() {
            let vqr = &*ebr.vq;
            ebr.vq_month_dim = if !vqr.always_true && !ebr.vq_implied && vqr.vartype == DATEOID {
                sift_agg_preagg_find_cal_dim(o, cd, -1, vqr.leaf, SIFT_DATEBIN_MONTH, 0, true)
            } else {
                -1
            };
            if !vqr.always_true && !ebr.vq_implied && ebr.vq_month_dim < 0 {
                *score += 50;
            }
            for k in 0..vqr.nexcl.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as i32) as usize {
                let ep = &vqr.excl[k];
                let leaf = or.offer_leaf(ep.col);
                let mut best_rank = 99i32;
                ebr.excl_dim[k] = -1;
                if leaf >= 0 {
                    let def = cols.add(ep.col as usize);
                    for d in 0..ndims {
                        if c_int::from(cdr.dim_leaf[d]) == leaf {
                            if sift_agg_preagg_pred_on_dim(def, ep, u32::from(cdr.dim_kind[d])) {
                                let rank = cal_dim_rank(cdr.dim_kind[d]);
                                if ebr.excl_dim[k] < 0 || rank < best_rank {
                                    ebr.excl_dim[k] = d as i32;
                                    best_rank = rank;
                                }
                            }
                        }
                    }
                }
                if ebr.excl_dim[k] < 0 {
                    *score += 1000;
                }
            }
            for k in 0..vqr.ndpred.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as i32) as usize {
                let dp = &vqr.dpred[k];
                let leaf = or.offer_leaf(dp.leaf);
                ebr.dpred_dim[k] = if leaf >= 0 {
                    sift_agg_preagg_find_dim_kind(cd, leaf, u32::from(SIFT_PDIM_DICT32))
                } else {
                    -1
                };
                if ebr.dpred_dim[k] < 0 {
                    *score += 1000;
                }
            }
        } else {
            ebr.vq_month_dim = -1;
        }
    }
}
pub unsafe fn sift_agg_preagg_elem_cal_ok(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    month_leaf: c_int,
    pbind: *const CSiftPreaggPredBind,
    eb: *mut CSiftPreaggElemBind,
    has_const_month: *mut bool,
    const_month: *mut i64,
) -> bool {
    unsafe {
        if o.is_null() || pbind.is_null() || eb.is_null() {
            return false;
        }
        let (or, pbr, ebr) = (&*o, &*pbind, &mut *eb);
        if month_leaf < 0 || ebr.month_key_dim >= 0 {
            return true;
        }
        if or.gd.is_null() {
            return false;
        }
        let phys = or.offer_leaf(month_leaf);
        if !ebr.month_zones_done {
            ebr.month_zones = sift_agg_preagg_read_zones(o, pcx, phys);
            ebr.month_zones_done = true;
        }
        if phys < 0 || ebr.month_zones.is_null() {
            return false;
        }
        if sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, or.g, phys) {
            return false;
        }
        let z = &*ebr.month_zones.add(or.g as usize);
        if z.nnull != 0 || !zone_has_int_range(z) {
            return false;
        }
        let stride = if ebr.cal_stride != 0 {
            ebr.cal_stride
        } else {
            SIFT_DATEBIN_MONTH
        };
        let typid = if ebr.cal_typid != 0 {
            ebr.cal_typid
        } else {
            DATEOID
        };
        let date_source = if ebr.cal_stride != 0 {
            ebr.cal_date_source
        } else {
            true
        };
        let (zmin, zmax) = (z.min_bits as i64, z.max_bits as i64);
        let (ts0, ts1) = if date_source {
            if zmin < SIFT_PAG_MONTH_DAY_MIN || zmax > SIFT_PAG_MONTH_DAY_MAX {
                return false;
            }
            let (Some(a), Some(b)) = (calendar_date_ts(zmin), calendar_date_ts(zmax)) else {
                return false;
            };
            (a, b)
        } else {
            (zmin, zmax)
        };
        let (Some(t0), Some(t1)) = (calendar_trunc(ts0, stride), calendar_trunc(ts1, stride))
        else {
            return false;
        };
        if t0 != t1 {
            return false;
        }
        let val = if typid == DATEOID {
            if !ts_finite(t0) {
                return false;
            }
            let Some(d0) = cal_start_date_inner(pag_floor_div(t0, SIFT_DATEBIN_DAY) as i32, stride)
            else {
                return false;
            };
            i64::from(d0)
        } else {
            t0
        };
        sift_pg_base::guard::write_opt(const_month, val);
        sift_pg_base::guard::write_opt(has_const_month, true);
        true
    }
}
