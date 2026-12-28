use super::corr::SiftTransformCorrectionC;
use super::distinct::SiftDictEnc;
use super::ops::SiftCompactLineageGranC;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::host_alloc_bytes;
use crate::shared::SiftPreaggCubeDesc;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::spec_parse::{
    SynopsisMayCarryForwardArgs, build_concat_lineage_gmap, build_dict_remap,
    build_grouping_set_cubes, build_per_fact_rollups, compute_rem_want,
    find_missing_corr_dict_strings, parse_grouping_sets, synopsis_may_carry_forward,
};
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS};
fn alloc_c_str(s: &str) -> *const c_char {
    unsafe {
        let p = host_alloc_bytes(s.len() + 1, false);
        sift_pg_base::guard::write_cstr(p, s.as_ref());
        p.cast::<c_char>()
    }
}
pub unsafe fn sift_rs_preagg_parse_grouping_sets(
    value: *const c_char,
    out_dims: *mut *const c_char,
    out_ndims: *mut c_int,
    out_nsets: *mut c_int,
    why_out: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = CStr::from_ptr(value).to_str().unwrap_or("");
        match parse_grouping_sets(s) {
            Ok(sets) => {
                if !out_dims.is_null() && !out_ndims.is_null() {
                    let nd_sl = opt_slice_mut(out_ndims, SIFT_PREAGG_MAX_CUBES);
                    let d_sl =
                        opt_slice_mut(out_dims, SIFT_PREAGG_MAX_CUBES * SIFT_PREAGG_MAX_DIMS);
                    for (k, dims) in sets.iter().enumerate() {
                        nd_sl[k] = dims.len() as i32;
                        for (j, name) in dims.iter().enumerate() {
                            d_sl[k * SIFT_PREAGG_MAX_DIMS + j] = alloc_c_str(name);
                        }
                    }
                }
                if !out_nsets.is_null() {
                    *out_nsets = sets.len() as i32;
                }
                *why_out = ptr::null();
            }
            Err(why) => {
                sift_pg_base::guard::write_opt(out_nsets, 0);
                *why_out = alloc_c_str(&why);
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_preagg_per_fact_rollups(
    cubes: *mut SiftPreaggCubeDesc,
    ncubes: &mut c_int,
    elem_dims: &[c_int],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cur_n = (*ncubes).max(1) as usize;
        let full = *cubes;
        let edims: Vec<u16> = elem_dims.iter().map(|&x| x as u16).collect();
        let added = build_per_fact_rollups(&full, &edims, cur_n);
        let dst = opt_slice_mut(cubes, SIFT_PREAGG_MAX_CUBES);
        dst[cur_n..cur_n + added.len()].copy_from_slice(&added);
        *ncubes = (cur_n + added.len()) as i32;
    }
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsPreaggBuildGroupingSetCubesArgs<'a0, 'a1, 'a2> {
    pub tmpl: &'a0 SiftPreaggCubeDesc,
    pub nbase_dims: c_int,
    pub set_ndims: &'a1 [c_int],
    pub set_base_idx: *const c_int,
    pub nsets: c_int,
    pub dist_leaves: *const u16,
    pub dist_kinds: *const u8,
    pub ndist: c_int,
    pub out_cubes: *mut SiftPreaggCubeDesc,
    pub why_out: &'a2 mut *const c_char,
}
pub unsafe fn sift_rs_preagg_build_grouping_set_cubes(
    SiftRsPreaggBuildGroupingSetCubesArgs {
        tmpl,
        nbase_dims,
        set_ndims,
        set_base_idx,
        nsets,
        dist_leaves,
        dist_kinds,
        ndist,
        out_cubes,
        why_out,
    }: SiftRsPreaggBuildGroupingSetCubesArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (tmpl_r, sets_v, dist_v) = {
            let ns = nsets.max(0) as usize;
            let nd_arr = set_ndims;
            let idx_arr = opt_slice(set_base_idx, ns * SIFT_PREAGG_MAX_DIMS);
            let mut sv = Vec::with_capacity(ns);
            for k in 0..ns {
                let len = nd_arr[k].max(0) as usize;
                let mut v = Vec::with_capacity(len);
                for j in 0..len {
                    v.push(idx_arr[k * SIFT_PREAGG_MAX_DIMS + j] as usize);
                }
                sv.push(v);
            }
            let nd = ndist.max(0) as usize;
            let dv: Vec<(u16, u8)> = if nd > 0 {
                opt_slice(dist_leaves, nd)
                    .iter()
                    .copied()
                    .zip(opt_slice(dist_kinds, nd).iter().copied())
                    .collect()
            } else {
                Vec::new()
            };
            (*tmpl, sv, dv)
        };
        match build_grouping_set_cubes(&tmpl_r, nbase_dims.max(0) as usize, &sets_v, &dist_v) {
            Ok(cubes) => {
                let dst = opt_slice_mut(out_cubes, cubes.len());
                dst.copy_from_slice(&cubes);
                *why_out = ptr::null();
            }
            Err(why) => {
                *why_out = alloc_c_str(why);
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsPreaggSynopsisMayCarryArgs<'a0> {
    pub ledger_n: c_int,
    pub has_cur: bool,
    pub cur_base_relnum: u32,
    pub led_base_relnum: u32,
    pub cur_spec_hash: u32,
    pub led_spec_hash: u32,
    pub prev_bytes: u64,
    pub cur_bytes: u64,
    pub out_ok: &'a0 mut bool,
}
pub fn sift_rs_preagg_synopsis_may_carry(
    SiftRsPreaggSynopsisMayCarryArgs {
        ledger_n,
        has_cur,
        cur_base_relnum,
        led_base_relnum,
        cur_spec_hash,
        led_spec_hash,
        prev_bytes,
        cur_bytes,
        out_ok,
    }: SiftRsPreaggSynopsisMayCarryArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    *out_ok = synopsis_may_carry_forward(SynopsisMayCarryForwardArgs {
        ledger_n,
        has_cur,
        cur_base_relnum,
        led_base_relnum,
        cur_spec_hash,
        led_spec_hash,
        prev_bytes,
        cur_bytes,
    });
    Ok(())
}
pub unsafe fn sift_rs_preagg_build_concat_gmap(
    src_ngranules: &[u32],

    ng: u32,
    out_gmap: *mut SiftCompactLineageGranC,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sng = src_ngranules;
        let res = build_concat_lineage_gmap(sng, ng);
        {
            if let Some(entries) = res {
                let dst = opt_slice_mut(out_gmap, entries.len());
                for (d, &(si, sg, fl)) in dst.iter_mut().zip(entries.iter()) {
                    *d = SiftCompactLineageGranC {
                        src_idx: si,
                        src_granule: sg,
                        flags: fl,
                        reserved: 0,
                    };
                }
                *out_ok = true;
            } else {
                *out_ok = false;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_preagg_compute_rem_want(
    want: &[bool],
    pred_want: &[bool],
    pass: *const bool,
    parent: *const i16,
    ncols: c_int,
    rem_out: &mut [bool],
    any_rem_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let nc = ncols.max(0) as usize;
    unsafe {
        let w = want;
        let pw = pred_want;
        let p_opt = (!pass.is_null()).then(|| opt_slice(pass, nc));
        let par_opt = (!parent.is_null()).then(|| opt_slice(parent, nc));
        let (rem, any) = compute_rem_want(w, pw, p_opt, par_opt);
        rem_out.copy_from_slice(&rem);
        *any_rem_out = any;
    }
    Ok(())
}
pub type SiftCorrInternFn = unsafe fn(
    *mut core::ffi::c_void,
    c_int,
    *const c_char,
    u32,
    *mut bool,
    *mut SiftErrBuf,
) -> SiftStatus;
fn borrow_one_dict<'a>(d: &SiftDictEnc) -> Vec<&'a [u8]> {
    unsafe {
        let n = d.n as usize;
        if n == 0 || d.p.is_null() || d.len.is_null() {
            return Vec::new();
        }
        let (ps, ls) = (
            opt_slice(d.p.cast_const(), n),
            opt_slice(d.len.cast_const(), n),
        );
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let l = ls[i] as usize;
            let b = if l == 0 || ps[i].is_null() {
                &[][..]
            } else {
                opt_slice(ps[i].cast::<u8>(), l)
            };
            out.push(b);
        }
        out
    }
}
pub(crate) struct SiftRsPreaggScanCorrMissingDictsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) corrs: &'a0 [SiftTransformCorrectionC],
    pub(crate) payload: *const u8,
    pub(crate) payload_bytes: u32,
    pub(crate) dicts: &'a1 [*const SiftDictEnc],
    pub(crate) is_dict_leaf: &'a2 [bool],
    pub(crate) ncols: c_int,
    pub(crate) intern_cb: SiftCorrInternFn,
    pub(crate) cb_ctx: *mut core::ffi::c_void,
    pub(crate) out_ok: &'a3 mut bool,
}
pub(crate) unsafe fn sift_rs_preagg_scan_corr_missing_dicts(
    SiftRsPreaggScanCorrMissingDictsArgs {
        corrs,
        payload,
        payload_bytes,
        dicts,
        is_dict_leaf,
        ncols,
        intern_cb,
        cb_ctx,
        out_ok,
    }: SiftRsPreaggScanCorrMissingDictsArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nc = ncols.max(0) as usize;
        let (corr_spans, pay_sl, dict_vecs) = {
            let cs: Vec<(u32, u32)> = corrs
                .iter()
                .map(|c| (c.payload_off, c.payload_len))
                .collect();
            let ps = if payload.is_null() || payload_bytes == 0 {
                &[][..]
            } else {
                opt_slice(payload, payload_bytes as usize)
            };
            let dptrs = dicts;
            let dl = is_dict_leaf;
            let mut dv = Vec::with_capacity(nc);
            for i in 0..nc {
                if dl[i] && !dptrs[i].is_null() {
                    dv.push(Some(borrow_one_dict(&*dptrs[i])));
                } else {
                    dv.push(None);
                }
            }
            (cs, ps, dv)
        };
        let dict_refs: Vec<Option<&[&[u8]]>> = dict_vecs.iter().map(|o| o.as_deref()).collect();
        let missing = find_missing_corr_dict_strings(&corr_spans, pay_sl, &dict_refs);
        let mut all_ok = true;
        for (leaf, s) in missing {
            let mut ok = false;
            let mut eb = SiftErrBuf::default();
            let rc = intern_cb(
                cb_ctx,
                leaf as i32,
                s.as_ptr().cast::<c_char>(),
                s.len() as u32,
                &mut ok,
                &mut eb,
            );
            if rc != SiftStatus::Ok || !ok {
                all_ok = false;
                break;
            }
        }
        *out_ok = all_ok;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_preagg_build_dict_remap(
    old_d: &SiftDictEnc,
    new_d: &SiftDictEnc,
    remap_out: *mut u32,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ov, nv) = (borrow_one_dict(old_d), borrow_one_dict(new_d));
        let res = build_dict_remap(&ov, &nv);
        {
            if let Some(rm) = res {
                if !rm.is_empty() {
                    opt_slice_mut(remap_out, rm.len()).copy_from_slice(&rm);
                }
                *out_ok = true;
            } else {
                *out_ok = false;
            }
        }
        Ok(())
    }
}
