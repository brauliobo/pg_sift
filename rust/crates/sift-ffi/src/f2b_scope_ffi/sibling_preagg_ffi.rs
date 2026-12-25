//! Thin C-ABI FFI adapter for sibling preagg granule decoding, measure
//! conversion, and scope open eligibility (`src/col/f2/scope/sibling_preagg.c`).

use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::SiftMeasMask;
use sift_f2_scope_store::sibling_preagg_exec::{
    DecodedLeafAgg, PreaggGranWireCfg, SCOPE_DIMS_CAP, SCOPE_MEAS_CAP, decode_preagg_gran_cells,
    decode_preagg_group_measures, sibling_scope_eligible,
};

use super::host_palloc;
use crate::f2_storage::cube::{SiftCI128A8, SiftMeasMaskC, SiftScopeLeafAggC};
use crate::f2a_cube_ffi::abi::SiftScopePreaggCellC;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// C ABI wire descriptor for `sift_rs_f2b_preagg_decode_gran`.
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

/// Replaces `sift_f2s_preagg_measures_to_leaves` in `sibling_preagg.c`.
///
/// # Safety
/// `grp_bytes` must cover `grp_len` bytes, `meas_map` and `leaves_out` cover `nmeas` entries.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_preagg_measures_to_leaves(
    grp_bytes: *const u8,
    grp_len: u32,
    meas_map: *const i32,
    nmeas: u16,
    float_meas: SiftMeasMaskC,
    extra_zflags: u8,
    leaves_out: *mut SiftScopeLeafAggC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid slices for `grp_len` and `nmeas`.
        let (raw, mmap, out) = unsafe {
            (
                opt_slice(grp_bytes, grp_len as usize),
                opt_slice(meas_map, usize::from(nmeas)),
                opt_slice_mut(leaves_out, usize::from(nmeas)),
            )
        };
        let fm = SiftMeasMask::new(float_meas.w[0], float_meas.w[1]);
        if let Some(decoded) = decode_preagg_group_measures(raw, mmap, fm, u16::from(extra_zflags))
        {
            for (dst, src) in out.iter_mut().zip(decoded.iter()) {
                *dst = to_c_leaf(src);
            }
        }
        Ok(())
    })
}

/// Validates and decodes an entire preagg granule (`gran->cells`) into an
/// array of `SiftScopePreaggCell` allocated in the current PG memory context.
///
/// # Safety
/// All non-null pointers must be valid for their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_preagg_decode_gran(
    raw_cells: *const u8,
    ncells: u32,
    wire: *const PreaggGranWireFfi,
    dim_codes: *const *const i64,
    dim_lens: *const u32,
    key_to_slot: *const i16,
    key_n: u32,
    ok_out: *mut bool,
    cells_out: *mut *mut SiftScopePreaggCellC,
    ncells_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `wire`, `ok_out`, `cells_out`, `ncells_out` are valid pointers.
        let w = unsafe { &*wire };
        let total_bytes = (ncells as usize).saturating_mul(w.cell_size as usize);
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let raw = unsafe { opt_slice(raw_cells, total_bytes) };
        let nd = (w.scope_ndims as usize).min(SCOPE_DIMS_CAP);
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let dc_ptrs = unsafe { opt_slice(dim_codes, nd) };
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let dc_lens = unsafe { opt_slice(dim_lens, nd) };
        let mut dc_slices: Vec<&[i64]> = Vec::with_capacity(nd);
        for d in 0..nd {
            // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
            dc_slices.push(unsafe { opt_slice(dc_ptrs[d], dc_lens[d] as usize) });
        }
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let kts = unsafe { opt_slice(key_to_slot, key_n as usize) };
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
            // SAFETY: writes failure outputs.
            unsafe {
                *ok_out = false;
                *cells_out = ptr::null_mut();
                *ncells_out = 0;
            }
            return Ok(());
        };
        if decoded.is_empty() {
            // SAFETY: writes empty success outputs.
            unsafe {
                *ok_out = true;
                *cells_out = ptr::null_mut();
                *ncells_out = 0;
            }
            return Ok(());
        }
        let buf = host_palloc(decoded.len() * size_of::<SiftScopePreaggCellC>(), true)?
            .cast::<SiftScopePreaggCellC>();
        // SAFETY: `buf` holds `decoded.len()` zeroed `SiftScopePreaggCellC` entries.
        let dst_slice = unsafe { opt_slice_mut(buf, decoded.len()) };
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
        // SAFETY: writes success outputs.
        unsafe {
            *ok_out = true;
            *cells_out = buf;
            *ncells_out = decoded.len() as u32;
        }
        Ok(())
    })
}

/// Validates sibling-preagg scope eligibility (`sift_f2s_sibling_preagg_open`).
///
/// # Safety
/// All non-null pointers must be valid for their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_sibling_scope_eligible(
    excl_leaf: i32,
    has_mem: bool,
    ndsets: u8,
    nlist_meas: u16,
    path_meas: SiftMeasMaskC,
    bin_meas: SiftMeasMaskC,
    scope_nmeas: u16,
    dim_kinds: *const u8,
    ndims: u16,
    ncols: i32,
    col_parents: *const i32,
    map_val_leaves: *const u16,
    map_key_leaves: *const u16,
    map_slots: *const u16,
    nmaps: u16,
    has_maps_out: *mut bool,
    map_group_out: *mut i32,
    map_key_out: *mut i32,
    map_val_out: *mut i32,
    map_mask_out: *mut SiftMeasMaskC,
) -> bool {
    // SAFETY: slices bounded by caller-supplied lengths.
    let (dk, cp, mvl, mkl, ms) = unsafe {
        (
            opt_slice(dim_kinds, usize::from(ndims)),
            opt_slice(col_parents, ncols.max(0) as usize),
            opt_slice(map_val_leaves, usize::from(nmaps)),
            opt_slice(map_key_leaves, usize::from(nmaps)),
            opt_slice(map_slots, usize::from(nmaps)),
        )
    };
    let Some((has_maps, mg, mk, mv, mask)) = sibling_scope_eligible(
        excl_leaf,
        has_mem,
        ndsets,
        nlist_meas,
        SiftMeasMask::new(path_meas.w[0], path_meas.w[1]),
        SiftMeasMask::new(bin_meas.w[0], bin_meas.w[1]),
        scope_nmeas,
        dk,
        ncols,
        cp,
        mvl,
        mkl,
        ms,
    ) else {
        return false;
    };
    // SAFETY: out pointers are writable.
    unsafe {
        *has_maps_out = has_maps;
        *map_group_out = mg;
        *map_key_out = mk;
        *map_val_out = mv;
        *map_mask_out = SiftMeasMaskC::from_wire(mask);
    }
    true
}
