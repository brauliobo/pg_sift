use super::*;
use crate::leaf::ops::sift_f2pg_two_part_dict_load;
use crate::preagg::cells::view::{PreaggCells, StoredCell};
use crate::preagg::cells::{code_past_dictionary, dict_code};
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PDIM_DICT32, SIFT_PREAGG_MAX_DIMS};
use crate::preagg::scope::CSiftKeyDict;
use core::ffi::{c_int, c_void};
use sift_f2_agg::bound_agg::{BoundAgg, DistSource};
use sift_host::SiftError;
use sift_pg_agg_abi::svec_typed::SvecMut;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
pub fn sift_agg_preagg_fn_map(fn_id: u32) -> bool {
    fn_id >= SAGG_E_EACH
}
pub fn sift_agg_preagg_fn_ok(fn_id: u32) -> bool {
    sift_agg_preagg_fn_map(fn_id) || fn_id == SAGG_E_RECORDSET || fn_id == SAGG_E_ELEMS_TEXT || fn_id == SAGG_E_MEMBERS
}
#[inline]
fn find_leaf_in(leaves: &[u16], count: u8, leaf: c_int) -> c_int {
    let n = usize::from(count).min(leaves.len());
    for (i, &l) in leaves[..n].iter().enumerate() {
        if c_int::from(l) == leaf {
            return i as i32;
        }
    }
    -1
}
pub unsafe fn sift_agg_preagg_find_dim(cd: *const CSiftPreaggCubeDesc, leaf: c_int) -> c_int {
    unsafe { cd.as_ref() }.map_or(-1, |cdr| find_leaf_in(&cdr.dim_leaf, cdr.ndims, leaf))
}
pub unsafe fn sift_agg_preagg_find_meas(cd: *const CSiftPreaggCubeDesc, leaf: c_int) -> c_int {
    unsafe { cd.as_ref() }.map_or(-1, |cdr| find_leaf_in(&cdr.meas_leaf, cdr.nmeasures, leaf))
}
pub unsafe fn sift_agg_preagg_find_dist(cd: *const CSiftPreaggCubeDesc, leaf: c_int) -> c_int {
    unsafe { cd.as_ref() }.map_or(-1, |cdr| find_leaf_in(&cdr.dist_leaf, cdr.ndistinct, leaf))
}
fn make_key_dict(o: &GranuleOffer<'_>, pd: &CSiftPartDict) -> CSiftKeyDict {
    unsafe {
        let pgen = o.read_gen();
        let gen_id = sift_agg_dict_gen(o.rel().cast(), pgen);
        CSiftKeyDict { d: CSiftGranuleDict { n: pd.n, off: pd.off, bytes: pd.bytes, part: true, gcx_gen: 0 }, gen_id }
    }
}
unsafe fn make_list_dict(derived: *const c_void, leaf: u16) -> CSiftKeyDict {
    unsafe {
        let pd = sift_derived_list_dict(derived.cast(), c_int::from(leaf - SIFT_DERIVED_LEAF_BASE));
        if pd.is_null() {
            return CSiftKeyDict::zero();
        }
        let pdr = &*pd;
        CSiftKeyDict {
            d: CSiftGranuleDict { n: pdr.n, off: pdr.off, bytes: pdr.bytes, part: true, gcx_gen: 0 },
            gen_id: 0,
        }
    }
}
pub unsafe fn sift_agg_preagg_rebind_list_dicts(
    cd: *const CSiftPreaggCubeDesc,
    dict: *mut CSiftKeyDict,
    derived: *const c_void,
) {
    unsafe {
        if cd.is_null() || dict.is_null() {
            return;
        }
        let cdr = &*cd;
        let nd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let dict_sl = opt_slice_mut(dict, nd);
        for d in 0..nd {
            if cdr.dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE {
                dict_sl[d] = make_list_dict(derived, cdr.dim_leaf[d]);
            }
        }
    }
}
pub unsafe fn sift_agg_preagg_dim_dicts(
    o: &GranuleOffer<'_>,
    cd: *const CSiftPreaggCubeDesc,
    dict: *mut CSiftKeyDict,
    derived: *const c_void,
) -> Result<bool, SiftError> {
    unsafe {
        if cd.is_null() || dict.is_null() {
            return Ok(false);
        }
        let (or, cdr) = (o, &*cd);
        let nd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let dict_sl = opt_slice_mut(dict, nd);
        for d in 0..nd {
            let kind = cdr.dim_kind[d];
            if !is_dict_dim(kind) {
                continue;
            }
            let leaf = cdr.dim_leaf[d];
            if !derived.is_null() && leaf >= SIFT_DERIVED_LEAF_BASE {
                dict_sl[d] = make_list_dict(derived, leaf);
                continue;
            }
            let pd = sift_f2pg_two_part_dict_load(
                or.rel().cast(),
                or.part().cast(),
                c_int::from(leaf),
                SIFT_DICT_KIND_STR as u8,
            )?;
            if pd.is_null() && kind == SIFT_PDIM_DICT32 {
                return Ok(false);
            }
            dict_sl[d] = if pd.is_null() { CSiftKeyDict::zero() } else { make_key_dict(or, &*pd) };
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_agg_preagg_dist_dict(
    o: &GranuleOffer<'_>,
    leaf: c_int,
    kind: u32,
    out: *mut CSiftKeyDict,
) -> Result<bool, SiftError> {
    unsafe {
        let kind = kind as u8;
        if out.is_null() {
            return Ok(false);
        }
        let pd = sift_f2pg_two_part_dict_load(o.rel().cast(), o.part().cast(), leaf, SIFT_DICT_KIND_STR as u8)?;
        if kind != SIFT_PDIM_IMAGE32 && (kind == SIFT_PDIM_DICT32) != !pd.is_null() {
            return Ok(false);
        }
        if !pd.is_null() {
            *out = make_key_dict(o, &*pd);
        }
        Ok(true)
    }
}
pub unsafe fn sift_agg_preagg_dict_str_vec(
    v: *mut CSiftVec,
    dict: *const CSiftKeyDict,
    code_key: i64,
    n: u32,
) -> Result<(), SiftError> {
    unsafe { v.as_ref().map_or(Ok(()), |vr| put_dict_vals(vr, dict, &[code_key], n as usize)) }
}
#[inline]
pub(crate) unsafe fn put_dict_vals(
    v: &CSiftVec,
    dict: *const CSiftKeyDict,
    vals: &[i64],
    row: usize,
) -> Result<(), SiftError> {
    unsafe {
        match SvecMut::from_raw(v.ty(), v.data_mut_ptr(), row + vals.len())? {
            SvecMut::StrView(xs) => {
                let d = dict
                    .as_ref()
                    .map(|kd| &kd.d)
                    .filter(|d| !d.off.is_null() && !d.bytes.is_null())
                    .ok_or_else(code_past_dictionary)?;
                let offs = opt_slice(d.off, d.n as usize + 1);
                for (x, &val) in xs[row..].iter_mut().zip(vals) {
                    let code = dict_code(val, d)? as usize;
                    let (start, end) = (offs[code], offs[code + 1]);
                    x.write(make_strview(d.bytes.add(start as usize), end - start));
                }
            }
            mut dst => {
                let mut it = vals.iter();
                dst.fill_scalars(row..row + vals.len(), || it.next().copied().unwrap_or(0) as u64)?;
            }
        }
        Ok(())
    }
}
/// Whether the chosen cells store all values of the sets that the aggregates read: a set that grew too large has none.
pub(crate) fn dist_sets_ok(cells: PreaggCells<'_>, sel: Option<&[u32]>, aggs: &[BoundAgg], by_bin: bool) -> bool {
    let nb = if cells.cube().bin_meas != 0 { SIFT_PAG_NBINS + 1 } else { 1 };
    let mut sets: Vec<(usize, bool)> = Vec::new();
    for agg in aggs {
        let DistSource::List(d) = agg.dist else {
            continue;
        };
        for b in (0..nb).filter(|&b| !by_bin || nb == 1 || agg.reads_bin(b)) {
            let set = (d as usize * nb + b, agg.is_text());
            if !sets.contains(&set) {
                sets.push(set);
            }
        }
    }
    let complete = |cell: StoredCell<'_>| {
        cell.row_count == 0
            || sets.iter().all(|&(slot, is_text)| match cell.dist(slot).mode & SIFT_PDIST_MODE_MASK {
                SIFT_PDIST_EMPTY => true,
                mode if is_text => mode == SIFT_PDIST_U32_LIST || mode == SIFT_PDIST_DICT_BM,
                mode => sift_f2_preagg::merge_exec::is_int_dist_mode(mode),
            })
    };
    sets.is_empty() || sel.map_or_else(|| cells.iter().all(complete), |sel| sel.iter().all(|&i| complete(cells.get(i))))
}
fn is_nullflag_pred(o: &GranuleOffer<'_>, cd: &CSiftPreaggCubeDesc, nf_dim: usize, p: &SiftColPred) -> bool {
    if p.op != SIFT_COL_CMP_ISNULL && p.op != SIFT_COL_CMP_NOTNULL {
        return false;
    }
    let d = &o.columns()[p.col as usize];
    let phys = o.leaf(p.col);
    d.lanes <= 1 && d.parent < 0 && d.lane == 0 && c_int::from(cd.dim_leaf[nf_dim]) == phys
}
pub unsafe fn sift_agg_preagg_bind_nullflag_preds(
    o: &GranuleOffer<'_>,
    cd: *const CSiftPreaggCubeDesc,
    preds: *const SiftColPred,
    npred: c_int,
    nf_dim: c_int,
    pb: *mut CSiftPreaggPredBind,
    nf_covered: &mut c_int,
) {
    unsafe {
        *nf_covered = 0;
        if cd.is_null() || pb.is_null() {
            return;
        }
        let (or, cdr, pbr) = (o, &*cd, &mut *pb);
        pbr.nf_dim = nf_dim;
        pbr.nf_want = 2;
        let np = npred.max(0) as usize;
        let nf_dim_sl = opt_slice_mut(pbr.pred_nf_dim, np);
        let nf_want_sl = opt_slice_mut(pbr.pred_nf_want, np);
        let preds_sl = opt_slice(preds, np);
        for k in 0..np {
            nf_dim_sl[k] = -1;
            nf_want_sl[k] = 2;
            if nf_dim >= 0 {
                let imp = sift_f2e_pg_bms_is_member(k as i32, pbr.implied);
                let pk = &preds_sl[k];
                if !imp && is_nullflag_pred(or, cdr, nf_dim as usize, pk) {
                    let want = u8::from(pk.op == SIFT_COL_CMP_NOTNULL);
                    nf_dim_sl[k] = nf_dim;
                    nf_want_sl[k] = want;
                    pbr.nf_want = if pbr.nf_want == 2 || pbr.nf_want == want { want } else { 3 };
                    *nf_covered += 1;
                }
            }
        }
    }
}
