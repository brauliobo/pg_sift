use super::host_palloc;
use crate::f2::cube::abi::SiftScopePreaggCellC;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::shared::{SiftCI128A8, SiftMeasMaskC, SiftScopeLeafAggC};
use core::mem::size_of;
use core::ptr;
use sift_f2_cube::SiftMeasMask;
use sift_f2_scope_store::sibling_preagg_exec::{
    DecodedLeafAgg, PreaggGranWireCfg, SCOPE_DIMS_CAP, SCOPE_MEAS_CAP, SiblingScopeEligibleArgs,
    decode_preagg_gran_cells, decode_preagg_group_measures, sibling_scope_eligible,
};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PreaggGranWireFfi {
    pub cell_size: u32,
    pub cd_ndims: u32,
    pub cd_nmeasures: u32,
    pub member_dim: u32,
    pub time_dim: u32,
    pub key_dim: u32,
    pub map_meas_idx: i32,
    pub scope_ndims: u32,
    pub scope_nmeas: u32,
    pub has_maps: bool,
    pub has_time: bool,
    pub pad0: [u8; 2],
    pub time_unit: i64,
    pub float_meas: SiftMeasMaskC,
    pub bin_meas: SiftMeasMaskC,
    pub map_slot_mask: SiftMeasMaskC,
    pub dim_map: [i32; SCOPE_DIMS_CAP],
    pub dim_kinds: [u8; SCOPE_DIMS_CAP],
    pub meas_map: [i32; SCOPE_MEAS_CAP],
    pub meas_from_dim: [i32; SCOPE_MEAS_CAP],
}
#[inline]
fn to_c_leaf(l: &DecodedLeafAgg) -> SiftScopeLeafAggC {
    SiftScopeLeafAggC {
        sum: SiftCI128A8 {
            lo: l.sum_lo,
            hi: l.sum_hi,
        },
        sumsq: SiftCI128A8::default(),
        nnull: l.nnull,
        min: l.min,
        max: l.max,
        sum_f: l.sum_f,
        bin_n: l.bin_n,
        min_cnt: 0,
        max_cnt: 0,
        min2_pack: 0,
        max2_pack: 0,
        zflags: l.zflags,
    }
}
pub(crate) unsafe fn sift_rs_f2b_preagg_measures_to_leaves(
    grp_bytes: &[u8],

    meas_map: *const i32,
    nmeas: u16,
    float_meas: SiftMeasMaskC,
    extra_zflags: u8,
    leaves_out: *mut SiftScopeLeafAggC,
) -> Result<(), sift_host::SiftError> {
    let (raw, mmap, out) = unsafe {
        (
            grp_bytes,
            opt_slice(meas_map, usize::from(nmeas)),
            opt_slice_mut(leaves_out, usize::from(nmeas)),
        )
    };
    let fm = SiftMeasMask::new(float_meas.w[0], float_meas.w[1]);
    if let Some(decoded) = decode_preagg_group_measures(raw, mmap, fm, u16::from(extra_zflags)) {
        for (dst, src) in out.iter_mut().zip(decoded.iter()) {
            *dst = to_c_leaf(src);
        }
    }
    Ok(())
}
pub(crate) struct SiftRsF2bPreaggDecodeGranArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) raw_cells: *const u8,
    pub(crate) ncells: u32,
    pub(crate) w: &'a0 PreaggGranWireFfi,
    pub(crate) dim_codes: *const *const i64,
    pub(crate) dim_lens: *const u32,
    pub(crate) key_to_slot: *const i16,
    pub(crate) key_n: u32,
    pub(crate) ok_out: &'a1 mut bool,
    pub(crate) cells_out: &'a2 mut *mut SiftScopePreaggCellC,
    pub(crate) ncells_out: &'a3 mut u32,
}
pub(crate) unsafe fn sift_rs_f2b_preagg_decode_gran(
    SiftRsF2bPreaggDecodeGranArgs {
        raw_cells,
        ncells,
        w,
        dim_codes,
        dim_lens,
        key_to_slot,
        key_n,
        ok_out,
        cells_out,
        ncells_out,
    }: SiftRsF2bPreaggDecodeGranArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let total_bytes = (ncells as usize).saturating_mul(w.cell_size as usize);
        let raw = opt_slice(raw_cells, total_bytes);
        let nd = (w.scope_ndims as usize).min(SCOPE_DIMS_CAP);
        let (dc_ptrs, dc_lens) = (opt_slice(dim_codes, nd), opt_slice(dim_lens, nd));
        let mut dc_slices: Vec<&[i64]> = Vec::with_capacity(nd);
        for d in 0..nd {
            dc_slices.push(opt_slice(dc_ptrs[d], dc_lens[d] as usize));
        }
        let kts = opt_slice(key_to_slot, key_n as usize);
        let cfg = PreaggGranWireCfg {
            cell_size: w.cell_size as usize,
            cd_ndims: w.cd_ndims as usize,
            cd_nmeasures: w.cd_nmeasures as usize,
            has_maps: w.has_maps,
            member_dim: w.member_dim as usize,
            has_time: w.has_time,
            time_dim: w.time_dim as usize,
            time_unit: w.time_unit,
            key_dim: w.key_dim as usize,
            map_meas_idx: w.map_meas_idx,
            scope_ndims: nd,
            scope_nmeas: (w.scope_nmeas as usize).min(SCOPE_MEAS_CAP),
            float_meas: SiftMeasMask::new(w.float_meas.w[0], w.float_meas.w[1]),
            bin_meas: SiftMeasMask::new(w.bin_meas.w[0], w.bin_meas.w[1]),
            map_slot_mask: SiftMeasMask::new(w.map_slot_mask.w[0], w.map_slot_mask.w[1]),
            dim_map: w.dim_map,
            dim_kinds: w.dim_kinds,
            meas_map: w.meas_map,
            meas_from_dim: w.meas_from_dim,
        };
        let Some(decoded) = decode_preagg_gran_cells(raw, ncells as usize, &cfg, &dc_slices, kts)
        else {
            *ok_out = false;
            *cells_out = ptr::null_mut();
            *ncells_out = 0;
            return Ok(());
        };
        if decoded.is_empty() {
            *ok_out = true;
            *cells_out = ptr::null_mut();
            *ncells_out = 0;
            return Ok(());
        }
        let buf = host_palloc(decoded.len() * size_of::<SiftScopePreaggCellC>(), true)?
            .cast::<SiftScopePreaggCellC>();
        let dst_slice = opt_slice_mut(buf, decoded.len());
        for (dst, src) in dst_slice.iter_mut().zip(decoded.iter()) {
            dst.member = src.member;
            dst.time = src.time;
            dst.has_time = src.has_time;
            dst.row_count = src.row_count;
            dst.dim = src.dim;
            for (m, la) in src.leaves.iter().enumerate() {
                dst.leaf[m] = to_c_leaf(la);
            }
        }
        *ok_out = true;
        *cells_out = buf;
        *ncells_out = decoded.len() as u32;
        Ok(())
    }
}
pub(crate) struct SiftRsF2bSiblingScopeEligibleArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) excl_leaf: i32,
    pub(crate) has_mem: bool,
    pub(crate) ndsets: u8,
    pub(crate) nlist_meas: u16,
    pub(crate) path_meas: SiftMeasMaskC,
    pub(crate) bin_meas: SiftMeasMaskC,
    pub(crate) scope_nmeas: u16,
    pub(crate) dim_kinds: *const u8,
    pub(crate) ndims: u16,
    pub(crate) ncols: i32,
    pub(crate) col_parents: &'a0 [i32],
    pub(crate) map_val_leaves: *const u16,
    pub(crate) map_key_leaves: *const u16,
    pub(crate) map_slots: *const u16,
    pub(crate) nmaps: u16,
    pub(crate) has_maps_out: &'a1 mut bool,
    pub(crate) map_group_out: &'a2 mut i32,
    pub(crate) map_key_out: &'a3 mut i32,
    pub(crate) map_val_out: &'a4 mut i32,
    pub(crate) map_mask_out: &'a5 mut SiftMeasMaskC,
}
pub(crate) unsafe fn sift_rs_f2b_sibling_scope_eligible(
    SiftRsF2bSiblingScopeEligibleArgs {
        excl_leaf,
        has_mem,
        ndsets,
        nlist_meas,
        path_meas,
        bin_meas,
        scope_nmeas,
        dim_kinds,
        ndims,
        ncols,
        col_parents,
        map_val_leaves,
        map_key_leaves,
        map_slots,
        nmaps,
        has_maps_out,
        map_group_out,
        map_key_out,
        map_val_out,
        map_mask_out,
    }: SiftRsF2bSiblingScopeEligibleArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    let (dk, cp, mvl, mkl, ms) = unsafe {
        (
            opt_slice(dim_kinds, usize::from(ndims)),
            col_parents,
            opt_slice(map_val_leaves, usize::from(nmaps)),
            opt_slice(map_key_leaves, usize::from(nmaps)),
            opt_slice(map_slots, usize::from(nmaps)),
        )
    };
    let Some((has_maps, mg, mk, mv, mask)) = sibling_scope_eligible(SiblingScopeEligibleArgs {
        excl_leaf,
        has_mem,
        ndsets,
        nlist_meas,
        path_meas: SiftMeasMask::new(path_meas.w[0], path_meas.w[1]),
        bin_meas: SiftMeasMask::new(bin_meas.w[0], bin_meas.w[1]),
        scope_nmeas,
        dim_kinds: dk,
        ncols,
        col_parents: cp,
        map_val_leaves: mvl,
        map_key_leaves: mkl,
        map_slots: ms,
    }) else {
        return false;
    };
    *has_maps_out = has_maps;
    *map_group_out = mg;
    *map_key_out = mk;
    *map_val_out = mv;
    *map_mask_out = SiftMeasMaskC::from_wire(mask);
    true
}
