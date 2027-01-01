use crate::abi_readers::part_hdr_dims;
use crate::consts::{ASRC_MEAS, ASRC_RESIDUAL, SIFT_PMEAS_INT64};
use crate::leaf::ops::sift_f2e_pg_repatch_apply;
use crate::preagg::core::abi::CSiftAggPreagg;
use crate::preagg::core::pred::sift_agg_preagg_quals_patched;
use crate::preagg::filter::sift_cd_att_bit;
use sift_abi::agg::SIFT_CELL_INT;
use sift_host::SiftError;
use sift_pg_base::abi::{SAGG_SRC_ATTR, SIFT_CDCOL_IS_NULL};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::manifest::col_delta_idx::patch_next;
use sift_pg_f2_storage::manifest::col_delta_overlay::{CSiftColDeltaPatchIter, sift_col_delta_patches_of};
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;

pub(crate) unsafe fn sift_agg_preagg_patch_answerable(
    pa: &CSiftAggPreagg,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    if !o.has_patch() {
        return Ok(true);
    }
    if !o.knows_attnos() {
        return Ok(false);
    }
    let bloom = o.patch_attnum_bloom();
    let patched = |leaf| leaf >= 0 && o.attno(leaf).is_none_or(|att| bloom & sift_cd_att_bit(att) != 0);
    unsafe {
        let sp = &*pa.spec;
        let pb = &pa.pb;
        if pa.key_leaf[..sp.keys.len()].iter().copied().any(patched)
            || o.preds().iter().any(|p| patched(p.col))
            || !sift_agg_preagg_quals_patched(pb, o)?
        {
            return Ok(false);
        }
        if let Some(ext) = sp.ext.as_ref() {
            for dim in &ext.dim[..ext.ndims as usize] {
                if dim.fatt[..dim.nkeys as usize].iter().any(|&att| patched(*pa.first.add(att as usize))) {
                    return Ok(false);
                }
            }
        }
        let cd = &(*pb.pp).cube[pb.cube as usize];
        for j in 0..sp.calls.len() {
            let a = &*pb.agg.add(j);
            if a.src == ASRC_RESIDUAL || !patched(*pa.agg_leaf.add(j)) {
                continue;
            }
            if a.src != ASRC_MEAS
                || sp.calls[j].arg.jleaf > 0
                || a.idx < 0
                || a.idx >= i32::from(cd.nmeasures)
                || cd.meas_kind[a.idx as usize] != SIFT_PMEAS_INT64
                || pb.reads.minmax & (1 << a.idx) != 0
            {
                return Ok(false);
            }
        }
        for (i, fc) in sp.fcol[..sp.nfcols as usize].iter().enumerate() {
            if fc.src == SAGG_SRC_ATTR
                && (pb.has_cond_stream
                    || pb.residual_fclause_mask != 0
                    || (!pb.fcol_dim.is_null() && *pb.fcol_dim.add(i) >= 0))
            {
                let leaf = if fc.jleaf > 0 { fc.jleaf - 1 } else { *pa.first.add(fc.attno as usize) };
                if patched(leaf) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_agg_preagg_repatch_cells(
    pa: &CSiftAggPreagg,
    o: &GranuleOffer<'_>,
    gran: &mut CPreaggGran,
    dead: &[u16],
) -> Result<bool, SiftError> {
    let Some(patch) = o.patch() else { return Ok(true) };
    unsafe {
        let pb = &pa.pb;
        let cd = &(*pb.pp).cube[pb.cube as usize];
        let nrows = o.granule_rows() as usize;
        let mut rows = Vec::with_capacity(nrows);
        let mut values = Vec::with_capacity(nrows);
        let mut isnull = Vec::with_capacity(nrows);
        let (ncols, _) = part_hdr_dims(&*o.record().part.cast());
        let mut want = vec![false; ncols as usize];
        let mut done = 0u32;
        for j in 0..(&*pa.spec).calls.len() {
            let a = &*pb.agg.add(j);
            if a.src != ASRC_MEAS {
                continue;
            }
            let Some(attno) = o.attno(*pa.agg_leaf.add(j)) else { continue };
            if patch.attnum_bloom & sift_cd_att_bit(attno) == 0 {
                continue;
            }
            let m = a.idx;
            if done & (1 << m) != 0 {
                continue;
            }
            done |= 1 << m;
            rows.clear();
            values.clear();
            isnull.clear();
            let mut it = CSiftColDeltaPatchIter::new_zeroed();
            sift_col_delta_patches_of(&mut it, Some(patch), attno);
            let mut d = 0;
            while let Some(p) = patch_next(&mut it) {
                d += dead[d..].partition_point(|&row| row < p.row_ordinal);
                if dead.get(d) == Some(&p.row_ordinal) {
                    continue;
                }
                let null = p.flags & SIFT_CDCOL_IS_NULL != 0;
                if !null && u32::from((p.flags >> 1) & 7) != SIFT_CELL_INT {
                    return Ok(false);
                }
                rows.push(p.row_ordinal);
                values.push(p.val_bits as i64);
                isnull.push(null);
            }
            if rows.is_empty() {
                continue;
            }
            want.fill(false);
            for &leaf in cd.dim_leaf[..cd.ndims as usize].iter().chain([&cd.meas_leaf[m as usize]]) {
                if let Some(slot) = want.get_mut(leaf as usize) {
                    *slot = true
                }
            }
            if !sift_f2e_pg_repatch_apply(
                cd,
                o,
                core::ptr::from_mut(gran).cast(),
                want.as_ptr(),
                m,
                rows.as_ptr(),
                values.as_ptr(),
                isnull.as_ptr(),
                rows.len() as u16,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
