use core::ffi::c_int;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_vec::VEC_WORDS;

use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PAG_MONTH_DAY_MAX,
    SIFT_PAG_MONTH_DAY_MIN, SIFT_PDIM_DATE_MONTH, SIFT_PDIM_INT64, pag_date_month, pag_floor_div,
    pag_month_first_day,
};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;

use super::preds::trunc_boundary_aligned;
use super::*;

/// Checks that all `rows[0..nmatch]` produce pairwise distinct payload tuples on `rpay[0..nkeys]`
/// (`sift_agg_preagg_range_rows_distinct_ok`).
///
/// # Safety
/// `dim`, `rpay` (`nkeys`), and `rows` (`nmatch`) must be valid pointers.
pub unsafe fn sift_agg_preagg_range_rows_distinct_ok(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    rpay: *const c_int,
    nkeys: c_int,
    rows: *const u32,
    nmatch: u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nm = nmatch as usize;
        let nk = nkeys.max(0) as usize;
        for a in 0..nm {
            for b in (a + 1)..nm {
                let mut same = true;
                for i in 0..nk {
                    if !same {
                        break;
                    }
                    let pay = *rpay.add(i);
                    if pay < 0 {
                        continue;
                    }
                    let ra = (*rows.add(a)) + 1;
                    let rb = (*rows.add(b)) + 1;
                    let mut nna = [0u64; VEC_WORDS];
                    let mut nnb = [0u64; VEC_WORDS];
                    let pcls = crate::abi_readers::rdim_pcls(dim, pay);
                    if pcls == SSC_STR {
                        let mut sa = CSiftStrView::empty();
                        let mut sb = CSiftStrView::empty();

                        sift_star_gather_str(dim, pay, &ra, 1, &mut sa, nna.as_mut_ptr());
                        sift_star_gather_str(dim, pay, &rb, 1, &mut sb, nnb.as_mut_ptr());

                        let va_ok = (nna[0] & 1) != 0;
                        let vb_ok = (nnb[0] & 1) != 0;
                        same = if va_ok != vb_ok {
                            false
                        } else if !va_ok {
                            true
                        } else {
                            sa.as_bytes() == sb.as_bytes()
                        };
                    } else {
                        let mut va = 0u64;
                        let mut vb = 0u64;

                        sift_star_gather_bits(dim, pay, &ra, 1, &mut va, nna.as_mut_ptr());
                        sift_star_gather_bits(dim, pay, &rb, 1, &mut vb, nnb.as_mut_ptr());

                        let va_ok = (nna[0] & 1) != 0;
                        let vb_ok = (nnb[0] & 1) != 0;
                        if va_ok != vb_ok {
                            same = false;
                        } else if va_ok && pcls == SSC_F64 {
                            same = sift_distinct_f64_bits(f64::from_bits(va))
                                == sift_distinct_f64_bits(f64::from_bits(vb));
                        } else if va_ok {
                            same = va == vb;
                        }
                    }
                }
                if same {
                    return false;
                }
            }
        }
        true
    }
}

unsafe fn match_range_span(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    span_lo: i64,
    span_hi: i64,
    no_nulls: bool,
    match_rows: *mut u32,
    nmatch: &mut u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut straddle = false;
        *nmatch = 0;
        let nrng = crate::abi_readers::rdim_nrng(dim);
        for r in 0..nrng {
            let mut lo = 0i64;
            let mut hi = 0i64;
            if !sift_star_dim_range(dim, r, &mut lo, &mut hi) || span_hi < lo || span_lo > hi {
                continue;
            }
            if lo <= span_lo && span_hi <= hi && no_nulls {
                {
                    *match_rows.add(*nmatch as usize) = crate::abi_readers::rdim_ord(dim, r);
                }
                *nmatch += 1;
            } else {
                straddle = true;
            }
        }
        straddle
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn span_cell_matches(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    m_lo: i64,
    m_hi: i64,
    distinct_pay: bool,
    rpay: *const c_int,
    nkeys: c_int,
    match_rows: *mut u32,
    nmatch: &mut u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut nm = 0u32;
        let straddle = match_range_span(dim, m_lo, m_hi, true, match_rows, &mut nm);
        *nmatch = nm;
        if straddle {
            return false;
        }
        if nm > 1 && distinct_pay {
            if !sift_agg_preagg_range_rows_distinct_ok(dim, rpay, nkeys, match_rows, nm) {
                return false;
            }
        }
        true
    }
}

/// Checks whether a whole calendar month `month_id` matches period rows cleanly
/// (`sift_agg_preagg_month_cell_matches`).
///
/// # Safety
/// `dim`, `rpay`, `match_rows`, and `nmatch` must be valid.
pub unsafe fn sift_agg_preagg_month_cell_matches(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    month_id: i32,
    distinct_pay: bool,
    rpay: *const c_int,
    nkeys: c_int,
    match_rows: *mut u32,
    nmatch: *mut u32,
) -> bool {
    let m_lo = i64::from(pag_month_first_day(month_id));
    let m_hi = i64::from(pag_month_first_day(month_id + 1)) - 1;
    // SAFETY: delegates to `span_cell_matches`.
    unsafe {
        span_cell_matches(
            dim,
            m_lo,
            m_hi,
            distinct_pay,
            rpay,
            nkeys,
            match_rows,
            &mut *(nmatch),
        )
    }
}

/// Matches a cell's day or month range dimension key against `dim` (`sift_agg_preagg_cell_range_matches`).
///
/// # Safety
/// `dim`, `cd`, `grp`, `rpay`, `match_rows`, and `nmatch` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_cell_range_matches(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    range_dim: c_int,
    distinct_pay: bool,
    rpay: *const c_int,
    nkeys: c_int,
    match_rows: *mut u32,
    nmatch: *mut u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if cd.is_null() || grp.is_null() || range_dim < 0 {
            return false;
        }
        let rd = range_dim as usize;
        let (cdr, gr) = (&*cd, &*grp);
        if is_date_day_dim(cdr.dim_kind[rd]) {
            let key = gr.keys[rd];
            let day = if cdr.dim_kind[rd] == SIFT_PDIM_INT64 {
                i64::from(key as i32)
            } else if !ts_finite(key) {
                if key < 0 {
                    i64::from(i32::MIN)
                } else {
                    i64::from(i32::MAX)
                }
            } else {
                i64::from(pag_floor_div(key, SIFT_DATEBIN_DAY) as i32)
            };
            return span_cell_matches(
                dim,
                day,
                day,
                distinct_pay,
                rpay,
                nkeys,
                match_rows,
                &mut *(nmatch),
            );
        }
        let mid = sift_agg_preagg_cell_month(cd, grp, range_dim);

        sift_agg_preagg_month_cell_matches(dim, mid, distinct_pay, rpay, nkeys, match_rows, nmatch)
    }
}

/// Checks whether every period of `dim` aligns to full calendar month boundaries
/// (`sift_agg_preagg_range_month_aligned`).
///
/// # Safety
/// `dim` may be null or a valid `SiftStarDim`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_range_month_aligned(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
) -> bool {
    if dim.is_null() {
        return true;
    }
    // SAFETY: non-throwing C accessor.
    let nrng = unsafe { crate::abi_readers::rdim_nrng(dim) };
    for r in 0..nrng {
        let mut lo = 0i64;
        let mut hi = 0i64;
        // SAFETY: `r < nrng`.
        if !unsafe { sift_star_dim_range(dim, r, &mut lo, &mut hi) } {
            return false;
        }
        if !trunc_boundary_aligned(SIFT_PDIM_DATE_MONTH, SIFT_COL_CMP_GE, lo)
            || !trunc_boundary_aligned(SIFT_PDIM_DATE_MONTH, SIFT_COL_CMP_LE, hi)
        {
            return false;
        }
    }
    true
}

/// Loads the range zone for an offered granule (or aggregated across a whole part)
/// (`sift_agg_preagg_load_range_zone`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_agg_preagg_load_range_zone(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    phys: c_int,
    pb: *mut CSiftPreaggPredBind,
    part_z: *mut SiftZone,
    z_out: *mut *const SiftZone,
    empty_out: *mut bool,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *empty_out = false;
        if o.is_null() || pb.is_null() || part_z.is_null() || z_out.is_null() {
            return false;
        }
        let (or, pbr) = (&*o, &mut *pb);
        if !pbr.range_zones_done {
            pbr.range_zones = crate::preagg::dist::sift_agg_preagg_read_zones(o, pcx, phys);
            pbr.range_zones_done = true;
        }
        if pbr.range_zones.is_null() {
            return false;
        }
        if or.gd.is_null() {
            let ng = crate::abi_readers::desc_ngranules(or.desc.cast());
            let mut any = false;
            let mut acc = SiftZone::default();
            for g in 0..ng {
                if sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, g, phys) {
                    return false;
                }
                let gz = &*pbr.range_zones.add(g as usize);
                if (gz.flags & SIFT_ZONE_NONE) != 0 {
                    continue;
                }
                if !zone_has_int_range(gz) {
                    return false;
                }
                if !any {
                    acc = *gz;
                    any = true;
                } else {
                    if (gz.min_bits as i64) < (acc.min_bits as i64) {
                        acc.min_bits = gz.min_bits;
                    }
                    if (gz.max_bits as i64) > (acc.max_bits as i64) {
                        acc.max_bits = gz.max_bits;
                    }
                    acc.nnull |= gz.nnull;
                }
            }
            if !any {
                *empty_out = true;
                return true;
            }

            *part_z = acc;
            *z_out = part_z;

            return true;
        }
        if sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, or.g, phys) {
            return false;
        }
        let zg = pbr.range_zones.add(or.g as usize);
        *z_out = zg;
        if ((*zg).flags & SIFT_ZONE_NONE) != 0 {
            *empty_out = true;
        }
        true
    }
}

unsafe fn range_day_pairs_distinct_ok(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    zmin: i64,
    zmax: i64,
    rpay: *const c_int,
    nkeys: c_int,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nrng = crate::abi_readers::rdim_nrng(dim);
        for a in 0..nrng {
            let mut lo_a = 0i64;
            let mut hi_a = 0i64;
            if !sift_star_dim_range(dim, a, &mut lo_a, &mut hi_a) || zmax < lo_a || zmin > hi_a {
                continue;
            }
            for b in (a + 1)..nrng {
                let mut lo_b = 0i64;
                let mut hi_b = 0i64;
                if !sift_star_dim_range(dim, b, &mut lo_b, &mut hi_b) || zmax < lo_b || zmin > hi_b
                {
                    continue;
                }
                if lo_a.max(lo_b).max(zmin) > hi_a.min(hi_b).min(zmax) {
                    continue;
                }
                let pair = [
                    crate::abi_readers::rdim_ord(dim, a),
                    crate::abi_readers::rdim_ord(dim, b),
                ];
                if !sift_agg_preagg_range_rows_distinct_ok(dim, rpay, nkeys, pair.as_ptr(), 2) {
                    return false;
                }
            }
        }
        true
    }
}

/// Matches a granule/part date zone against `dim` periods, enabling per-cell month/day matching
/// when periods straddle the granule (`sift_agg_preagg_range_match_month`).
///
/// # Safety
/// All pointers must match `sift_agg_preagg_range_match_month`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_range_match_month(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    range_leaf: c_int,
    cd: *const CSiftPreaggCubeDesc,
    month_dim: c_int,
    pb: *mut CSiftPreaggPredBind,
    distinct_pay: bool,
    rpay: *const c_int,
    nkeys: c_int,
    use_month_cells: *mut bool,
    match_rows: *mut *mut u32,
    match_cap: *mut u32,
    nmatch: *mut u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *nmatch = 0;
        sift_pg_base::guard::write_opt(use_month_cells, false);
        if o.is_null() || dim.is_null() || range_leaf < 0 {
            return false;
        }
        let or = &*o;
        let phys = or.offer_leaf(range_leaf);
        let def = &*(*or.schema).cols.add(range_leaf as usize);
        if phys < 0
            || def.lanes > 1
            || def.parent >= 0
            || def.lane != 0
            || def.store != SIFT_COLS_INT
        {
            return false;
        }
        if def_has_kinds(def) {
            return false;
        }
        let nrng = crate::abi_readers::rdim_nrng(dim);
        if nrng == 0 {
            return true;
        }

        let mut part_z = SiftZone::default();
        let mut z = ptr::null();
        let mut empty = false;
        if !sift_agg_preagg_load_range_zone(o, pcx, phys, pb, &mut part_z, &mut z, &mut empty) {
            return false;
        }
        if empty {
            return true;
        }
        if z.is_null() {
            return false;
        }
        if !crate::common::ensure_u32_buf(pcx, match_rows, match_cap, nrng) {
            return false;
        }
        let zr = &*z;
        let zmin = zr.min_bits as i64;
        let zmax = zr.max_bits as i64;
        let mut nm = 0u32;
        let mrows = *match_rows;
        let straddle = match_range_span(dim, zmin, zmax, zr.nnull == 0, mrows, &mut nm);
        *nmatch = nm;
        if !straddle {
            if nm > 1 && distinct_pay {
                if !sift_agg_preagg_range_rows_distinct_ok(dim, rpay, nkeys, mrows, nm) {
                    return false;
                }
            }
            return true;
        }

        if cd.is_null() || month_dim < 0 {
            return false;
        }
        let md = month_dim as usize;
        let cdr = &*cd;
        let kind = cdr.dim_kind[md];
        if (!is_month_dim(kind) && !is_date_day_dim(kind))
            || c_int::from(cdr.dim_leaf[md]) != phys
            || def.col_type != SIFT_COLT_DATE
            || zmin < SIFT_PAG_MONTH_DAY_MIN
            || zmax > SIFT_PAG_MONTH_DAY_MAX
        {
            return false;
        }
        if is_date_day_dim(kind) {
            if distinct_pay {
                if !range_day_pairs_distinct_ok(dim, zmin, zmax, rpay, nkeys) {
                    return false;
                }
            }
        } else {
            let z_mlo = pag_date_month(zmin as i32);
            let z_mhi = pag_date_month(zmax as i32);
            let min_day = i64::from(pag_month_first_day(z_mlo));
            let max_day = i64::from(pag_month_first_day(z_mhi + 1)) - 1;
            for r in 0..nrng {
                let mut lo = 0i64;
                let mut hi = 0i64;
                if !sift_star_dim_range(dim, r, &mut lo, &mut hi) || max_day < lo || min_day > hi {
                    continue;
                }
                if lo > min_day
                    && !trunc_boundary_aligned(SIFT_PDIM_DATE_MONTH, SIFT_COL_CMP_GE, lo)
                {
                    return false;
                }
                if hi < max_day
                    && !trunc_boundary_aligned(SIFT_PDIM_DATE_MONTH, SIFT_COL_CMP_LE, hi)
                {
                    return false;
                }
            }
            if distinct_pay {
                if i64::from(z_mhi) - i64::from(z_mlo) > 4096 {
                    return false;
                }
                for m in z_mlo..=z_mhi {
                    if !sift_agg_preagg_month_cell_matches(dim, m, true, rpay, nkeys, mrows, nmatch)
                    {
                        return false;
                    }
                }
            }
        }
        *nmatch = 0;
        sift_pg_base::guard::write_opt(use_month_cells, true);
        true
    }
}

/// Checks mapped NOT NULL / IS NULL element masks against `grp->dim_null_mask`
/// (`sift_agg_preagg_mapped_masks_pass`).
///
/// # Safety
/// `cdim` and `grp` must be valid pointers.
pub unsafe extern "C" fn sift_agg_preagg_mapped_masks_pass(
    cdim: *const c_int,
    notnull_mask: u64,
    null_mask: u64,
    grp: *const CSiftPreaggGroupHdr,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if cdim.is_null() || grp.is_null() {
            return false;
        }
        let dmask = (*grp).dim_null_mask;
        let mut m = notnull_mask;
        while m != 0 {
            let c = m.trailing_zeros() as usize;
            m &= m - 1;
            let d = *cdim.add(c);
            if d < 0 || ((dmask >> d) & 1) != 0 {
                return false;
            }
        }
        let mut m = null_mask;
        while m != 0 {
            let c = m.trailing_zeros() as usize;
            m &= m - 1;
            let d = *cdim.add(c);
            if d < 0 || ((dmask >> d) & 1) == 0 {
                return false;
            }
        }
        true
    }
}
