use super::*;
use crate::f2::storage::abi::granule_gp::{CCfiltPred, FILTER_RANGE};
use sift_simd::bits::mask_and;
fn prune_rows_zone(
    pr: &CSiftF2PullPrune,
    z: &CSiftColPrune,
    lg: &mut CSiftLazyGranule,
    v: &CGranuleView,
    g: u32,
    rows: &mut [u64],
    nrows: u32,
    chunk_refs: &[CChunkRef],
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let Some(index) = pr.index() else {
            return Ok(true);
        };
        let schema = schema_of(index)?;
        let sc_ncols = schema.ncols_raw();
        let sc_cols = schema.cols();
        let z_preds = z.preds();
        if let [p0] = z_preds
            && p0.op == (SIFT_COL_CMP_IN as i32)
            && p0.nvals == 0
        {
            rows.fill(0);
            return Ok(false);
        }
        let z_kids = z.kids();
        if !z.any || z_kids.is_empty() || !z_preds.is_empty() || z.has_sip() || z.has_set() || z.has_range_head() {
            return Ok(true);
        }
        let mut compiled_kids: Vec<Vec<CCfiltPred>> = Vec::with_capacity(z_kids.len());
        for kid in z_kids {
            let kid_preds = kid.preds();
            if !kid.kids().is_empty() || kid_preds.is_empty() || kid.has_sip() || kid.has_set() || kid.has_range_head()
            {
                return Ok(true);
            }
            let mut fused: Vec<CCfiltPred> = Vec::with_capacity(kid_preds.len());
            let mut sat = true;
            for p in kid_preds {
                if p.col < 0 || p.col >= sc_ncols || !lg.has_chunk(p.col + 1) || pr.has_exc(g, p.col, false) {
                    return Ok(true);
                }
                let mut cp_buf: CCfiltPred = sift_pg_base::zero::FromZeros::new_zeroed();
                let cdef = &*ptr::from_ref(&sc_cols[p.col as usize]).cast();
                if !sift_f2d_cfilt_compile(&mut cp_buf, cdef, p)? {
                    return Ok(true);
                }
                if sat && !subgran::push_fused_cfilt(&mut fused, cp_buf) {
                    fused.clear();
                    sat = false;
                }
            }
            if sat {
                compiled_kids.push(fused);
            }
        }
        if compiled_kids.is_empty() {
            rows.fill(0);
            return Ok(false);
        }
        let nw = (nrows as usize).div_ceil(64);
        let mut zmask = [0u64; SIFT_CFILT_WORDS + 2];
        if compiled_kids.len() == 2 && compiled_kids[0].len() == 1 && compiled_kids[1].len() == 1 {
            let (c0, c1) = (&compiled_kids[0][0], &compiled_kids[1][0]);
            if c0.numeric
                && c1.numeric
                && c0.ct.kind == FILTER_RANGE
                && c1.ct.kind == FILTER_RANGE
                && (&*c0.pred).col == (&*c1.pred).col
            {
                let col = (&*c0.pred).col;
                let ch = col + 1;
                if subgran::load_chunk_for_cfilt(index, lg, ch, rows, nrows, chunk_refs)? {
                    let store = i32::from((&*c0.def).store);
                    if let Some(has_any) = subgran::eval_two_range_cfilt(
                        v, col, store, c0.ct.lo, c0.ct.hi, c1.ct.lo, c1.ct.hi, rows, nrows, &mut zmask,
                    )? {
                        if !has_any {
                            rows.fill(0);
                            return Ok(false);
                        }
                        return Ok(mask_and(&mut rows[..nw], &zmask, nrows as usize) > 0);
                    }
                }
            }
        }
        for kid_preds in &compiled_kids {
            for cp in kid_preds {
                let ch = (&*cp.pred).col + 1;
                let _ = subgran::load_chunk_for_cfilt(index, lg, ch, rows, nrows, chunk_refs)?;
            }
        }
        let mut kmask = [0u64; SIFT_CFILT_WORDS + 2];
        let mut tmp = [0u64; SIFT_CFILT_WORDS + 2];
        for kid_preds in &compiled_kids {
            kmask[..nw].copy_from_slice(&rows[..nw]);
            for cp in kid_preds {
                let res = sift_r3_granule_filter_compressed_live(v, cp, Some(&kmask), &mut tmp)?;
                if res == SIFT_CFILT_ALL_FALSE {
                    kmask[..nw].fill(0);
                    break;
                }
                if res == SIFT_CFILT_BITS && mask_and(&mut kmask, &tmp, nrows as usize) == 0 {
                    break;
                }
            }
            for w in 0..nw {
                zmask[w] |= kmask[w];
            }
        }
        Ok(mask_and(&mut rows[..nw], &zmask, nrows as usize) > 0)
    }
}
pub fn sift_rs_f2_pull_prune_rows(
    prr: &CSiftF2PullPrune,
    lgr: &mut CSiftLazyGranule,
    v: &CGranuleView,
    g: u32,
    rows_s: &mut [u64],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gv = crate::f2::storage::abi::GranuleViewRef::from_ref(v);
        let nrows = u32::from(gv.nrows());
        let nw = (nrows as usize).div_ceil(64);
        if rows_s[..nw].iter().all(|&w| w == 0) {
            return Ok(());
        }
        if !subgran::subgran_prune_rows(prr, g, rows_s, nrows)? {
            return Ok(());
        }
        let Some(index) = prr.index() else {
            return Ok(());
        };
        let active_cf = prr.active_cf();
        let preds = prr.preds();
        let cf_ok = prr.cf_ok();
        let chunk_refs = gv.chunk_refs();
        let mut fused_preds: Vec<CCfiltPred> = Vec::with_capacity(preds.len());
        for (k, pk) in preds.iter().enumerate() {
            let ch = pk.col + 1;
            let exc = prr.has_exc(g, pk.col, pk.op == (SIFT_COL_CMP_KEY_EXISTS as i32));
            let pred_all = sift_rs_f2_pull_prune_pred_all(prr, g, k as i32)?;
            if !cf_ok.get(k).copied().unwrap_or(false) || exc || !lgr.has_chunk(ch) || pred_all {
                continue;
            }
            let Some(cf_entry) = active_cf.get(k) else {
                continue;
            };
            let cp = *cf_entry.kernel();
            if !subgran::push_fused_cfilt(&mut fused_preds, cp) {
                rows_s.fill(0);
                return Ok(());
            }
        }
        let mut ord: Vec<(usize, u32)> = Vec::with_capacity(fused_preds.len());
        for (idx, cp) in fused_preds.iter().enumerate() {
            let ch = (&*cp.pred).col + 1;
            let len = if lgr.is_chunk_loaded(ch as usize) { 0 } else { gv.chunk_ref(ch as usize).map_or(0, |r| r.len) };
            ord.push((idx, len));
        }
        sift_host::sort::sort_by_key(&mut ord[..], |&(_, len)| len);
        let mut mask = [0u64; SIFT_CFILT_WORDS + 2];
        let mut alive = true;
        for (idx, _) in ord {
            let cp = &fused_preds[idx];
            let ch = (&*cp.pred).col + 1;
            if !subgran::load_chunk_for_cfilt(index, lgr, ch, rows_s, nrows, chunk_refs)? {
                continue;
            }
            let res = sift_r3_granule_filter_compressed_live(v, cp, Some(&rows_s), &mut mask)?;
            if res == SIFT_CFILT_ALL_FALSE {
                rows_s.fill(0);
                alive = false;
                break;
            }
            if res == SIFT_CFILT_BITS && mask_and(&mut rows_s[..nw], &mask, nrows as usize) == 0 {
                alive = false;
                break;
            }
        }
        if alive {
            for z in prr.zone_tests() {
                if !prune_rows_zone(prr, z, lgr, v, g, rows_s, nrows, chunk_refs)? {
                    break;
                }
            }
        }
        Ok(())
    }
}
pub fn sift_rs_f2_pull_prune_pred_all(prr: &CSiftF2PullPrune, g: u32, k: c_int) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (Some(zone), Some(pr_ref), Some(index), Some(gd)) =
            (prr.zone_for_granule(k as usize, g), prr.preds().get(k as usize), prr.index(), prr.granule_desc(g))
        else {
            return Ok(false);
        };
        let cols = schema_of(index)?.cols();
        let nrows = u32::from(gd.nrows);
        let psets =
            crate::f2::storage::common::raw_slice_mut(prr.psets.cast::<u8>(), (k as usize + 1) * SIFT_PRED_SET_SIZE);
        let pset = psets
            .get_mut((k as usize) * SIFT_PRED_SET_SIZE..)
            .map_or(ptr::null_mut(), <[u8]>::as_mut_ptr)
            .cast::<sift_abi::handles::SiftPredSet>()
            .as_mut();
        let exc = prr.has_exc(g, pr_ref.col, pr_ref.op == (SIFT_COL_CMP_KEY_EXISTS as i32));
        let mut verdict: c_int = 0;
        sift_f2d_zone_verdict_try(&cols[pr_ref.col as usize], pr_ref, zone, nrows, exc, pset, &mut verdict)?;
        Ok(verdict == Z_ALL)
    }
}
pub fn sift_rs_f2_pull_prune_all(prr: &CSiftF2PullPrune, g: u32) -> Result<bool, sift_host::SiftError> {
    {
        if prr.nzone_tests > 0 {
            return Ok(false);
        }
        for k in 0..prr.npred {
            if !sift_rs_f2_pull_prune_pred_all(prr, g, k)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub fn sift_rs_f2_pull_prune_elems(
    prr: &CSiftF2PullPrune,
    v: &CGranuleView,
    g: u32,
    n_elems: u32,
) -> Result<c_int, sift_host::SiftError> {
    if super::open::zones_rule_out(prr, prr.npred, prr.nelem, g, n_elems)? {
        return Ok(SIFT_F2_ELEMS_NONE_ZONE);
    }
    let gv = crate::f2::storage::abi::GranuleViewRef::from_ref(v);
    for (el, &is_none) in prr.elems().iter().zip(prr.elem_dict_none().iter()) {
        let leaf = el.col;
        let Some(cref) = gv.chunk_ref((leaf + 1) as usize) else {
            continue;
        };
        if is_none
            && (cref.enc & SIFT_ENC_PART_DICT) != 0
            && (cref.flags & SIFT_CHUNK_HAS_OVERFLOW) == 0
            && !prr.has_exc(g, leaf, true)
        {
            return Ok(SIFT_F2_ELEMS_NONE_DICT as i32);
        }
    }
    Ok(SIFT_F2_ELEMS_MAYBE as i32)
}
