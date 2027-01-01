use crate::common::call_eb;
use crate::consts::SEC_ZONES;
pub(crate) use crate::leaf::ops::sift_f2e_pg_bms_is_member;
use sift_f2_agg::bound_agg::{BoundAgg, DistSource};
use sift_pg_f2_storage::host::GranuleOffer;
pub mod bind;
pub(crate) mod verify;
use crate::consts::{SIFT_PDIM_TS_DAY, SIFT_PDIM_TS_MONTH, SIFT_PREAGG_VQUAL_MAX_SPANS, SIFT_STAR_MAX_DIMS};
use crate::preagg::elem::{CSiftPreaggPredBind, sift_agg_preagg_dist_dict, sift_agg_preagg_find_dist};
use crate::preagg::elem_month::{
    CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PDIM_DATE_DAY, SIFT_PDIM_DATE_MONTH, SIFT_PDIM_DATE_YEAR,
    SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SIFT_PREAGG_MAX_DIMS, pag_floor_div,
};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::source::pred::CSiftPredSet;
pub use bind::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::HostRel;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COL_CMP_NOTNULL, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_DATE,
    SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};
use sift_abi::pg::DATEOID;
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftGranuleDict;
use sift_pg_base::guard::opt_slice;
use sift_pg_col::host::types::CSiftPart;
use sift_pg_f2_scope::scope::unnest::where_eval::sift_f2_unnest_in_dim_keys;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::leaf::{self, pg_chunk_cx, pg_mcxt_alloc};
use sift_pg_f2_storage::storage::part::base::api::{sift_part_section, sift_r3_part_read_section_bytes};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
pub use verify::*;
const SIFT_PDIM_TS_MINUTE: u8 = 7;
const SIFT_PDIM_TS_HOUR: u8 = 8;
const SIFT_PDIM_TS_WEEK: u8 = 9;
const SIFT_PDIM_TS_QUARTER: u8 = 10;
const SIFT_PDIM_TS_YEAR: u8 = 11;
const SIFT_PDIM_DATE_MINUTE: u8 = 14;
const SIFT_PDIM_DATE_HOUR: u8 = 15;
const SIFT_PDIM_DATE_WEEK: u8 = 16;
const SIFT_PDIM_DATE_QUARTER: u8 = 17;
/// C-ABI mirror of `SiftPreaggFilterDim` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggFilterDim {
    pub dim: *const c_void,
    pub raw_leaf: c_int,
}
pub use crate::leaf::ops::preagg_metadata::CSiftPreaggDictPred;
/// C-ABI mirror of `SiftPreaggDictMask` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggDictMask {
    pub dict: *const CSiftGranuleDict,
    pub n: u32,
    pub null_pass: bool,
    pub bits: *mut u64,
}
pub use sift_pg_f2_scope::shared::CSiftPreaggVqual;
/// C-ABI mirror of `SiftPreaggElemBind` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggElemBind {
    pub pred_dim: *mut c_int,
    pub excl_dim: [c_int; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub dpred_dim: [c_int; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub dpred_masks: *mut CSiftPreaggDictMask,
    pub excl_psets: *mut CSiftPredSet,
    pub vq: *mut CSiftPreaggVqual,
    pub vq_implied: bool,
    pub vq_zones: *const SiftZone,
    pub vq_zones_done: bool,
    pub vq_month_dim: c_int,
    pub range_month_dim: c_int,
    pub range_day_only: bool,
    pub month_key_dim: c_int,
    pub cal_stride: i64,
    pub cal_typid: u32,
    pub cal_date_source: bool,
    pub month_zones: *const SiftZone,
    pub month_zones_done: bool,
    pub fdims: *const CSiftPreaggFilterDim,
    pub nfdims: c_int,
    pub fdim_cube: [c_int; SIFT_STAR_MAX_DIMS],
}
sift_pg_base::from_zeros!(CSiftPreaggElemBind);
const _: () = {
    assert!(size_of::<CSiftPreaggFilterDim>() == 16);
    assert!(size_of::<CSiftPreaggDictPred>() == 32);
    assert!(size_of::<CSiftPreaggDictMask>() == 24);
};
use crate::preagg::core::pred::{
    sift_agg_preagg_vqual_compile, sift_agg_preagg_vqual_implied, sift_agg_preagg_vqual_month,
    sift_agg_preagg_vqual_zone,
};
use crate::proj::qual::sift_agg_preagg_dpred_eval_mask;
#[inline]
pub(crate) const fn is_date_day_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_INT64 || kind == SIFT_PDIM_DATE_DAY
}
#[inline]
pub(crate) const fn trunc_is_date(kind: u8) -> bool {
    kind >= SIFT_PDIM_DATE_DAY && kind <= SIFT_PDIM_DATE_YEAR
}
#[inline]
pub(crate) const fn trunc_stride(kind: u8) -> i64 {
    crate::common::preagg_trunc_stride(kind)
}
#[inline]
const fn trunc_refines(source: i64, target: i64) -> bool {
    sift_f2_preagg::spec::trunc_refines(source, target)
}
#[inline]
const fn ts_finite(t: i64) -> bool {
    sift_f2_preagg::spec::ts_finite(t)
}
#[inline]
pub(crate) const fn calendar_date_ts(day: i64) -> Option<i64> {
    sift_f2_preagg::spec::date_to_timestamp(day)
}
#[inline]
pub(crate) const fn calendar_trunc(ts: i64, stride: i64) -> Option<i64> {
    sift_f2_preagg::spec::calendar_trunc(ts, stride)
}
#[inline]
pub(crate) const fn zone_has_int_range(z: &SiftZone) -> bool {
    (z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0
}
#[inline]
const fn cal_dim_rank(kind: u8) -> i32 {
    match kind {
        SIFT_PDIM_INT64 => 0,
        SIFT_PDIM_DATE_MINUTE | SIFT_PDIM_TS_MINUTE => 1,
        SIFT_PDIM_DATE_HOUR | SIFT_PDIM_TS_HOUR => 2,
        SIFT_PDIM_DATE_DAY | SIFT_PDIM_TS_DAY => 3,
        SIFT_PDIM_DATE_WEEK | SIFT_PDIM_TS_WEEK => 4,
        SIFT_PDIM_MONTH | SIFT_PDIM_DATE_MONTH | SIFT_PDIM_TS_MONTH => 5,
        SIFT_PDIM_DATE_QUARTER | SIFT_PDIM_TS_QUARTER => 6,
        SIFT_PDIM_DATE_YEAR | SIFT_PDIM_TS_YEAR => 7,
        _ => 99,
    }
}
#[inline]
const fn cell_day(cd: &CSiftPreaggCubeDesc, grp: &CSiftPreaggGroupHdr, dim: usize) -> i32 {
    let key = grp.keys[dim];
    if cd.dim_kind[dim] == SIFT_PDIM_INT64 {
        key as i32
    } else if !ts_finite(key) {
        if key < 0 { i32::MIN } else { i32::MAX }
    } else {
        pag_floor_div(key, SIFT_DATEBIN_DAY) as i32
    }
}
pub unsafe fn sift_agg_preagg_find_dim_kind(cd: *const CSiftPreaggCubeDesc, leaf: c_int, kind: u32) -> c_int {
    if cd.is_null() {
        return -1;
    }
    let cdr = unsafe { &*cd };
    for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        if c_int::from(cdr.dim_leaf[d]) == leaf && u32::from(cdr.dim_kind[d]) == kind {
            return d as i32;
        }
    }
    -1
}
pub fn sift_agg_preagg_row_dim_leaf(o: &GranuleOffer<'_>, part_leaf: u16) -> bool {
    if o.schema().is_none() {
        return false;
    }
    for (c, d) in o.columns().iter().enumerate() {
        if d.parent < 0 && d.lane == 0 && d.kind == SIFT_COLK_SCALAR && d.lanes <= 1 {
            if o.leaf(c as i32) == c_int::from(part_leaf) {
                return true;
            }
        }
    }
    false
}
pub unsafe fn sift_agg_preagg_zone_const_col_ok(o: &GranuleOffer<'_>, raw_leaf: c_int, phys_leaf: c_int) -> bool {
    unsafe {
        if raw_leaf < 0 || phys_leaf < 0 {
            return false;
        }
        if o.schema().is_none() {
            return false;
        }
        let d = &o.columns()[raw_leaf as usize];
        let has_path = if d.path.is_null() { false } else { *d.path != 0 };
        d.parent < 0
            && d.lane == 0
            && d.lanes <= 1
            && (d.flags & SIFT_COLD_LOSSY) == 0
            && !has_path
            && d.store == SIFT_COLS_INT
    }
}
pub unsafe fn sift_agg_preagg_zone_const_part_ok(o: &GranuleOffer<'_>, raw_leaf: c_int, phys_leaf: c_int) -> bool {
    unsafe {
        if o.gd().is_none() || o.part().is_null() {
            return false;
        }
        let (_ncols, ng) = crate::abi_readers::part_hdr_dims(o.part().cast());
        if ng == 0 || !sift_agg_preagg_zone_const_col_ok(o, raw_leaf, phys_leaf) {
            return false;
        }
        let zones = sift_agg_preagg_read_zones(o, ptr::null_mut(), phys_leaf);
        if zones.is_null() {
            return false;
        }
        let check_ng = if ng > 1 { ng - 1 } else { ng };
        for z in opt_slice(zones, check_ng as usize) {
            if (z.flags & SIFT_ZONE_NONE) != 0 || (z.nnull == 0 && zone_has_int_range(z) && z.min_bits == z.max_bits) {
                return true;
            }
        }
        false
    }
}
/// Where the distinct values of a column come from in the part of `o`, or `None` when its cells do not tell them. The stored
/// sets are an answer only with room in `ddict` for their dictionaries.
pub(crate) unsafe fn bind_dist_source(
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    raw_leaf: c_int,
    phys_leaf: c_int,
    is_text: bool,
    zone_ok: bool,
    ddict: Option<&mut [CSiftKeyDict]>,
) -> Result<Option<DistSource>, SiftError> {
    unsafe {
        let kind = u32::from(if is_text { SIFT_PDIM_DICT32 } else { SIFT_PDIM_INT64 });
        let dim = sift_agg_preagg_find_dim_kind(cd, phys_leaf, kind);
        if dim >= 0 {
            return Ok(Some(DistSource::Dim(dim)));
        }
        if let Some(ddict) = ddict {
            let d = sift_agg_preagg_find_dist(cd, phys_leaf);
            if d >= 0 && sift_agg_preagg_dist_dict(o, phys_leaf, kind, &mut ddict[d as usize])? {
                return Ok(Some(DistSource::List(d)));
            }
        }
        let constant = !is_text && zone_ok && sift_agg_preagg_zone_const_col_ok(o, raw_leaf, phys_leaf);
        Ok(constant.then_some(DistSource::ZoneConst(phys_leaf)))
    }
}
unsafe fn cached_part_zones(
    rel: *mut HostRel,
    part: *const CSiftPart,
    phys: c_int,
) -> Result<*const SiftZone, SiftError> {
    unsafe {
        let _phase = leaf::primitives::LeafAPhaseVisit::new(68).query();
        let Some(section) = sift_part_section(part, SEC_ZONES).as_ref() else {
            return Ok(ptr::null());
        };
        let part_ref = &mut *part.cast_mut();
        let (ncols, ngranules) = (part_ref.hdr().ncols as usize, part_ref.hdr().ngranules as usize);
        let bytes = ngranules * size_of::<SiftZone>();
        let Some(column) = usize::try_from(phys).ok().filter(|&column| column < ncols) else {
            return Ok(ptr::null());
        };
        if section.len != (ncols * bytes) as u64 {
            return Ok(ptr::null());
        }
        let cx = pg_chunk_cx(ptr::from_mut(part_ref).cast()).as_ref();
        if part_ref.zone_cache.is_null() {
            let slots = call_eb(|eb| pg_mcxt_alloc(cx, ncols * size_of::<*mut c_void>(), 0, true, Some(eb)))?;
            part_ref.zone_cache = slots.cast();
        }
        let slot = &mut *part_ref.zone_cache.add(column);
        if slot.is_null() {
            let zones = call_eb(|eb| pg_mcxt_alloc(cx, bytes, 0, false, Some(eb)))?;
            let from = (column * bytes) as u64;
            call_eb(|eb| {
                let _ = sift_r3_part_read_section_bytes(rel, part, section, from, bytes as u64, zones.cast(), eb);
            })?;
            *slot = zones;
        }
        Ok(slot.cast_const().cast())
    }
}
pub unsafe fn sift_agg_preagg_read_zones(o: &GranuleOffer<'_>, _pcx: *mut HostMemCtx, phys: c_int) -> *const SiftZone {
    unsafe { crate::preagg::core::host::run_pg_res(ptr::null(), || cached_part_zones(o.rel(), o.part(), phys)) }
}
/// Whether each column that gives one value to its distinct count has one value in the granule.
pub(crate) unsafe fn dist_zones_ok(
    o: &GranuleOffer<'_>,
    aggs: &[BoundAgg],
    pbind: &CSiftPreaggPredBind,
    zones: &mut [*const SiftZone],
    loaded: &mut [bool],
) -> bool {
    aggs.iter().zip(zones).zip(loaded).all(|((agg, zones), loaded)| {
        let DistSource::ZoneConst(leaf) = agg.dist else {
            return true;
        };
        unsafe {
            if !o.gd().is_some() {
                return false;
            }
            if !*loaded {
                (*zones, *loaded) = (sift_agg_preagg_read_zones(o, ptr::null_mut(), leaf), true);
            }
            if zones.is_null() || sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, o.g(), leaf) {
                return false;
            }
            let z = &*zones.add(o.g() as usize);
            z.nnull == o.granule_rows() || (z.nnull == 0 && zone_has_int_range(z) && z.min_bits == z.max_bits)
        }
    })
}
