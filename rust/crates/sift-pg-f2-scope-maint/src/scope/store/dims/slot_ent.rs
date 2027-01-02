use crate::f2::cube::abi::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP, SiftScopeRowsFullC};
use crate::guard::opt_slice_mut;
use crate::scope::store::host_palloc;
use crate::shared::SiftMeasMaskC;
use core::mem::size_of;
use sift_f2_scope_store::dims_slot_ent_exec::{
    DecodeSelInput, DimColMeta, dim_needs_zones, dim_reads_leaf, invert_nulls_to_excluded, plan_decode_sel,
    validate_explicit_dim_list,
};
pub use sift_f2_scope_store::store_dims_slot_ent_abi_types::{DimColMetaFfi, F2bDecodeSelPlanC};
use sift_host::SiftError;
pub(crate) fn to_dim_meta(c: &DimColMetaFfi) -> DimColMeta {
    DimColMeta {
        parent: c.parent,
        parent_kind: c.parent_kind,
        kind: c.kind,
        store: c.store,
        col_type: c.col_type,
        flags: c.flags,
        lanes: c.lanes,
        lane: c.lane,
        is_present: c.is_present,
        is_map_key: c.is_map_key,
        has_path: c.has_path,
        is_jkey: c.is_jkey,
        is_key_order: c.is_key_order,
        kept: c.kept,
        plain_leaf: c.plain_leaf,
        inexact: c.inexact,
        present: c.present,
        absent: c.absent,
    }
}
/// Mirrors `sift_f2s_dim_zones` (`dims.c`).
pub(crate) fn sift_rs_f2b_dim_zones(
    col: &DimColMetaFfi,
    leaf: i32,
    member_leaf: i32,
    time_leaf: i32,
    explicit_dims: bool,
    in_explicit: bool,
) -> bool {
    let m = to_dim_meta(&*col);
    dim_needs_zones(&m, leaf, member_leaf, time_leaf, explicit_dims, in_explicit)
}
/// Mirrors `sift_f2s_dim_reads` (`dims.c`).
pub(crate) fn sift_rs_f2b_dim_reads(col: &DimColMetaFfi, has_key_leaf_array: bool) -> bool {
    let m = to_dim_meta(&*col);
    dim_reads_leaf(&m, has_key_leaf_array)
}
pub(crate) fn sift_rs_f2b_dims_validate_explicit(raw_cols: &[DimColMetaFfi], leaves: &[i32]) -> bool {
    let metas: Vec<DimColMeta> = raw_cols.iter().map(to_dim_meta).collect();
    validate_explicit_dim_list(&metas, leaves)
}
fn gather_col<T: Copy>(src: *const T, ords: &[u16], few: bool, nd: usize) -> Result<*const T, SiftError> {
    let raw = host_palloc(nd.max(1) * size_of::<T>(), false)?.cast::<T>();
    unsafe {
        let dst = opt_slice_mut(raw, nd);
        for (i, d) in dst.iter_mut().enumerate() {
            let idx = if few { i } else { usize::from(ords[i]) };
            *d = *src.add(idx);
        }
    }
    Ok(raw)
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_rs_f2b_gather_dead_rows(
    all: &SiftScopeRowsFullC,
    ords: &[u16],
    nd: u32,
    few: bool,
    ndims: u16,
    nmeas: u16,
    out_ptr: &mut *mut SiftScopeRowsFullC,
) -> Result<(), sift_host::SiftError> => {
        let nd_u = nd as usize;
        let (src, ord_sl) = (&*all, ords);
        let r_ptr = host_palloc(size_of::<SiftScopeRowsFullC>(), true)?.cast::<SiftScopeRowsFullC>();
        let r = &mut *r_ptr;
        r.n = nd;
        r.dset_filter_meas_p1 = src.dset_filter_meas_p1;
        r.member = gather_col(src.member, ord_sl, few, nd_u)?;
        r.member_null = gather_col(src.member_null, ord_sl, few, nd_u)?;
        if !src.excluded.is_null() {
            r.excluded = gather_col(src.excluded, ord_sl, few, nd_u)?;
        }
        if !src.time.is_null() {
            r.time = gather_col(src.time, ord_sl, few, nd_u)?;
            r.time_null = gather_col(src.time_null, ord_sl, few, nd_u)?;
        }
        for d in 0..usize::from(ndims).min(SIFT_SCOPE_DIMS_CAP) {
            if !src.dim[d].is_null() {
                r.dim[d] = gather_col(src.dim[d], ord_sl, few, nd_u)?;
            }
        }
        for m in 0..usize::from(nmeas).min(SIFT_SCOPE_MEAS_CAP as usize) {
            if !src.meas[m].is_null() {
                r.meas[m] = gather_col(src.meas[m], ord_sl, few, nd_u)?;
                r.meas_null[m] = gather_col(src.meas_null[m], ord_sl, few, nd_u)?;
            }
        }
        *out_ptr = r_ptr;
        Ok(())
    };
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bDecodeSelInC {
    pub need: u32,
    pub dflags: u32,
    pub excl_leaf: i32,
    pub g: u32,
    pub phys_first: u32,
    pub base: u32,
    pub mem_gidx: u32,
    pub dset_filter_meas: i16,
    pub ndsets: u8,
    pub has_at: bool,
    pub r_want_filter: bool,
    pub em_needed: bool,
    pub has_mem_gidx: bool,
    pub has_pm: bool,
    pub has_mem_codec: bool,
    pub pad: [u8; 3],
    pub meas_mask: SiftMeasMaskC,
    pub map_mask: SiftMeasMaskC,
}
pub(crate) fn sift_rs_f2b_plan_decode_sel(i: &F2bDecodeSelInC, out: &mut F2bDecodeSelPlanC) {
    let p = plan_decode_sel(&DecodeSelInput {
        need: i.need,
        dflags: i.dflags,
        has_at: i.has_at,
        r_want_filter: i.r_want_filter,
        excl_leaf: i.excl_leaf,
        em_needed: i.em_needed,
        has_mem_gidx: i.has_mem_gidx,
        g: i.g,
        phys_first: i.phys_first,
        base: i.base,
        mem_gidx: i.mem_gidx,
        has_pm: i.has_pm,
        has_mem_codec: i.has_mem_codec,
        ndsets: i.ndsets,
        dset_filter_meas: i.dset_filter_meas,
        meas_mask: i.meas_mask.to_wire(),
        map_mask: i.map_mask.to_wire(),
    });
    *out = F2bDecodeSelPlanC {
        project_need: p.project_need,
        want_filter: p.want_filter,
        batch: p.batch,
        reuse: p.reuse,
        member_first: p.member_first,
        dset_p1: p.dset_p1,
        pad: [0; 3],
    };
}
pub(crate) fn sift_rs_f2b_invert_nulls(enl: &[u8], n: u32, out: &mut [u8]) {
    let _nu = n as usize;
    let (s, d) = (enl, out);
    invert_nulls_to_excluded(s, d);
}
