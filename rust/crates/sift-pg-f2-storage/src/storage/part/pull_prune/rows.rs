use super::*;
use crate::f2::storage::abi::granule_gp::{CCfiltPred, FILTER_RANGE};
use sift_simd::bits::mask_and;
unsafe fn prune_rows_zone(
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
        let index = pr.index;
        let schema = schema_of(&*index)?;
        let sc_ncols = schema.ncols_raw();
        let sc_cols = schema.cols_ptr();
        let z_preds = z.preds;
        let z_npreds = z.npreds;
        if z_npreds == 1 && !z_preds.is_null() {
            let p0 = &*z_preds;
            if p0.op == (SIFT_COL_CMP_IN as i32) && p0.nvals == 0 {
                rows.fill(0);
                return Ok(false);
            }
        }
        if !z.any || z.nkids == 0 || z_npreds > 0 || !z.sip.is_null() || !z.set.is_null() || z.range_head > 0 {
            return Ok(true);
        }
        let z_nkids = z.nkids;
        let z_kids = z.kids;
        let lg_nchunks = lg.nchunks;
        let mut compiled_kids: Vec<Vec<CCfiltPred>> = Vec::with_capacity(z_nkids as usize);
        for kid in sift_pg_base::guard::opt_slice(z_kids, z_nkids.max(0) as usize) {
            if kid.nkids > 0 || kid.npreds == 0 || !kid.sip.is_null() || !kid.set.is_null() || kid.range_head > 0 {
                return Ok(true);
            }
            let mut fused: Vec<CCfiltPred> = Vec::with_capacity(kid.npreds as usize);
            let mut sat = true;
            for p in sift_pg_base::guard::opt_slice(kid.preds, kid.npreds.max(0) as usize) {
                if p.col < 0
                    || p.col >= sc_ncols
                    || ((p.col + 1) as u32) >= lg_nchunks
                    || pr_has_exc(pr, g, p.col, false)
                {
                    return Ok(true);
                }
                let mut cp_buf: CCfiltPred = sift_pg_base::zero::FromZeros::new_zeroed();
                if !sift_f2d_cfilt_compile((&raw mut cp_buf).cast(), sc_cols.add(p.col as usize).cast(), p) {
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
                if subgran::load_chunk_for_cfilt(&*index, lg, ch, rows, nrows, chunk_refs)? {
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
                let _ = subgran::load_chunk_for_cfilt(&*index, lg, ch, rows, nrows, chunk_refs)?;
            }
        }
        let mut kmask = [0u64; SIFT_CFILT_WORDS + 2];
        let mut tmp = [0u64; SIFT_CFILT_WORDS + 2];
        for kid_preds in &compiled_kids {
            kmask[..nw].copy_from_slice(&rows[..nw]);
            for cp in kid_preds {
                let res: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
                    sift_r3_granule_filter_compressed_live(
                        ptr::from_ref(v).cast(),
                        ptr::from_ref(cp).cast(),
                        kmask.as_ptr(),
                        tmp.as_mut_ptr(),
                        output,
                        eb,
                    )
                })?;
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
pub unsafe fn sift_rs_f2_pull_prune_rows(
    prr: &CSiftF2PullPrune,
    lgr: &mut CSiftLazyGranule,
    v: &CGranuleView,
    g: u32,
    rows_s: &mut [u64],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(gv) = crate::f2::storage::abi::GranuleViewRef::from_ptr(ptr::from_ref(v)) else {
            return Ok(());
        };
        let nrows = u32::from(gv.nrows());
        let nw = (nrows as usize).div_ceil(64);
        if rows_s[..nw].iter().all(|&w| w == 0) {
            return Ok(());
        }
        if !subgran::subgran_prune_rows(prr, g, rows_s, nrows)? {
            return Ok(());
        }
        let cf = if !prr.part_cf.is_null() { prr.part_cf.cast_const() } else { prr.cf.cast_const() };
        let npred = prr.npred;
        let pred = prr.pred;
        let cf_ok = prr.cf_ok;
        let index = prr.index;
        let lg_nchunks = lgr.nchunks;
        let lg_loaded = lgr.loaded;
        let chunk_refs = gv.chunk_refs();
        let mut fused_preds: Vec<CCfiltPred> = Vec::with_capacity(npred.max(0) as usize);
        for (k, pk) in sift_pg_base::guard::opt_slice(pred, npred.max(0) as usize).iter().enumerate() {
            let ch = pk.col + 1;
            let exc = pr_has_exc(prr, g, pk.col, pk.op == (SIFT_COL_CMP_KEY_EXISTS as i32));
            let pred_all = sift_rs_f2_pull_prune_pred_all(prr, g, k as i32)?;
            if !*cf_ok.add(k) || exc || (ch as u32) >= lg_nchunks || pred_all {
                continue;
            }
            let cp = *cf.add(k).cast::<CCfiltPred>();
            if !subgran::push_fused_cfilt(&mut fused_preds, cp) {
                rows_s.fill(0);
                return Ok(());
            }
        }
        let mut ord: Vec<(usize, u32)> = Vec::with_capacity(fused_preds.len());
        for (idx, cp) in fused_preds.iter().enumerate() {
            let ch = (&*cp.pred).col + 1;
            let len = if *lg_loaded.add(ch as usize) { 0 } else { gv.chunk_ref(ch as usize).map_or(0, |r| r.len) };
            ord.push((idx, len));
        }
        sift_host::sort::sort_by_key(&mut ord[..], |&(_, len)| len);
        let mut mask = [0u64; SIFT_CFILT_WORDS + 2];
        let mut alive = true;
        for (idx, _) in ord {
            let cp = &fused_preds[idx];
            let ch = (&*cp.pred).col + 1;
            if !subgran::load_chunk_for_cfilt(&*index, lgr, ch, rows_s, nrows, chunk_refs)? {
                continue;
            }
            let res: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
                sift_r3_granule_filter_compressed_live(
                    ptr::from_ref(v).cast(),
                    ptr::from_ref(cp).cast(),
                    rows_s.as_ptr(),
                    mask.as_mut_ptr(),
                    output,
                    eb,
                )
            })?;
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
            let nzt = prr.nzone_tests;
            let zt = prr.zone_tests;
            for z in 0..(nzt.max(0) as usize) {
                if !prune_rows_zone(prr, &*zt.add(z), lgr, v, g, rows_s, nrows, chunk_refs)? {
                    break;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2_pull_prune_pred_all(
    prr: &CSiftF2PullPrune,
    g: u32,
    k: c_int,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let zk = *prr.zones.add(k as usize);
        if zk.is_null() {
            return Ok(false);
        }
        let p = prr.pred.add(k as usize);
        let (pr_ref, cols) = (&*p, schema_of(&*prr.index)?.cols_ptr());
        let nrows = u32::from((*prr.dir.add(g as usize)).nrows);
        let pset = (prr.psets.cast::<u8>().add((k as usize) * SIFT_PRED_SET_SIZE)).cast();
        let exc = pr_has_exc(prr, g, pr_ref.col, pr_ref.op == (SIFT_COL_CMP_KEY_EXISTS as i32));
        let mut verdict: c_int = 0;
        sift_f2d_zone_verdict_try(
            cols.add(pr_ref.col as usize).cast(),
            p,
            zk.add(g as usize),
            nrows,
            exc,
            pset,
            &mut verdict,
        )?;
        Ok(verdict == Z_ALL)
    }
}
pub unsafe fn sift_rs_f2_pull_prune_all(prr: &CSiftF2PullPrune, g: u32) -> Result<bool, sift_host::SiftError> {
    unsafe {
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
pub unsafe fn sift_rs_f2_pull_prune_elems(
    prr: &CSiftF2PullPrune,
    v: &CGranuleView,
    g: u32,
    n_elems: u32,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        if super::open::zones_rule_out(prr, prr.npred, prr.nelem, g, n_elems)? {
            return Ok(SIFT_F2_ELEMS_NONE_ZONE);
        }
        let pv = prr.view();
        let Some(gv) = crate::f2::storage::abi::GranuleViewRef::from_ptr(ptr::from_ref(v)) else {
            return Ok(SIFT_F2_ELEMS_MAYBE as i32);
        };
        for (el, &is_none) in pv.elems.iter().zip(pv.elem_dict_none.iter()) {
            let leaf = el.col;
            let Some(cref) = gv.chunk_ref((leaf + 1) as usize) else {
                continue;
            };
            if is_none
                && (cref.enc & SIFT_ENC_PART_DICT) != 0
                && (cref.flags & SIFT_CHUNK_HAS_OVERFLOW) == 0
                && !pr_has_exc(prr, g, leaf, true)
            {
                return Ok(SIFT_F2_ELEMS_NONE_DICT as i32);
            }
        }
        Ok(SIFT_F2_ELEMS_MAYBE as i32)
    }
}
