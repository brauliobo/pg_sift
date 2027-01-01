use crate::consts::{
    MJ_SRC_ELEM0, MJ_SRC_KDIM, SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_JOINED_DIM, SIFT_AGG_MAX_COLS, SVD_PG_EXPR,
};
use crate::map::abi::{CMapPreagg, SIFT_AGG_MAX_KEYS};
use crate::map::dim::sift_agg_map_dim_ldim_first;
use crate::preagg::cells::view::{PreaggCells, StoredCell};
pub use crate::preagg::core::abi::CSiftAggPgItem;
use crate::preagg::elem::range::pay_part;
use crate::preagg::elem_month::SIFT_PDIM_DICT32;
use core::iter::successors;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_I32, SVEC_STRVIEW};
use sift_f2_agg::key_buf::KeyPart;
use sift_f2_agg::map_preagg::fold_cover::star_probe;
use sift_f2_agg::map_preagg::kmap::{
    KmapInjectiveSet, StarChainDistinct, kdim_attr_type_ok, star_hash_bytes64, star_mix64,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::expr_str::{CSiftAggCol, CSiftAggDerive};
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftStrView, CSiftVec};
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_vec::VEC_LEN;
#[inline]
pub unsafe fn sift_agg_pgexpr_item(s: *const CSiftAggSpec, d: *const CSiftAggDerive, out: *mut CSiftAggPgItem) {
    unsafe { sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_item(s.cast(), d, out.cast()) };
}
use sift_pg_agg_plan::plan::node::datum::sift_agg_key_generic;
#[inline]
unsafe fn sift_granule_dict_code(v: i64, d: *const CSiftGranuleDict) -> u32 {
    unsafe { sift_pg_col::gran::tramps_b::sift_granule_dict_code(v, d.cast()) }
}
/// Whether the rows of one key fall into different groups of the payloads `pays`.
fn chain_distinct_ok(dim: StarDimView<'_>, pays: &[usize], head: u32) -> bool {
    let rows = || successors(Some(head), |&row| Some(dim.next_row(row))).take_while(|&row| row != 0);
    let mut seen = StarChainDistinct::with_capacity(rows().count());
    rows().all(|row| seen.insert_unique(pays.iter().map(|&pay| pay_part(dim, pay, row - 1))))
}
pub(crate) fn kdim_attr_type_ok_rs(base_typid: u32) -> bool {
    kdim_attr_type_ok(base_typid)
}
pub(crate) fn sift_agg_map_ldim_distinct_ok(mr: &CMapPreagg<'_>) -> bool {
    let (dc, dim) = (&mr.dim_ctx, mr.run.dim(mr.dim_ctx.ldim));
    if !mr.has_count_rows || dim.unique_keys() {
        return true;
    }
    if dc.njexpr > 0 || dc.nresid > 0 {
        return false;
    }
    let common = mr.run.common_keys();
    let mut pays = Vec::new();
    for (i, k) in mr.run.keys().iter().enumerate() {
        if (common >> i) & 1 == 0 || k.derive != 0 || k.src != SAGG_SRC_DIM || k.dim != dc.ldim {
            continue;
        }
        // SAFETY: both are references.
        if unsafe { sift_agg_key_generic(mr.run.spec(), k) } {
            return false;
        }
        pays.push(k.slot as usize);
    }
    !pays.is_empty() && dim.head().iter().all(|&head| dim.next_row(head) == 0 || chain_distinct_ok(dim, &pays, head))
}
pub(crate) unsafe fn sift_agg_map_dim_kdim_first(mr: &CMapPreagg<'_>, cell: StoredCell<'_>) -> u32 {
    unsafe {
        let (dc, pb) = (&mr.dim_ctx, &mr.pb);
        let dim = mr.run.dim(dc.kdim);
        let kd = pb.key_dim;
        if dim.nrows() == 0 || kd < 0 || ((cell.dim_null_mask >> (kd as u32)) & 1) != 0 {
            return 0;
        }
        let dict = &pb.dict[kd as usize].d;
        let code = sift_granule_dict_code(cell.keys[kd as usize], dict) as usize;
        let doffs = opt_slice(dict.off, code + 2);
        let (eoff0, eoff1) = (doffs[code] as usize, doffs[code + 1] as usize);
        let elen = eoff1 - eoff0;
        let ep = if elen == 0 { &[] } else { opt_slice(dict.bytes.cast::<u8>().add(eoff0), elen) };
        let (mut attr_str, mut attr_i) = (false, 0i64);
        let mut ap: &[u8] = &[];
        if dc.kdim_attr_key >= 0 {
            let kr = dc.kdim_req as usize;
            let rb = &pb.db.req[kr];
            attr_str = dc.req[kr].is_str;
            if rb.dim < 0 {
                if mr.req_const_null[kr] {
                    return 0;
                }
                attr_i = mr.req_const_val[kr];
            } else {
                let rd = rb.dim as usize;
                if ((cell.dim_null_mask >> (rd as u32)) & 1) != 0 {
                    return 0;
                }
                if attr_str {
                    let adict = &pb.dict[rd].d;
                    let acode = sift_granule_dict_code(cell.keys[rd], adict) as usize;
                    let aoffs = opt_slice(adict.off, acode + 2);
                    let (aoff0, aoff1) = (aoffs[acode] as usize, aoffs[acode + 1] as usize);
                    let alen = aoff1 - aoff0;
                    ap = if alen == 0 { &[] } else { opt_slice(adict.bytes.cast::<u8>().add(aoff0), alen) };
                } else {
                    attr_i = cell.keys[rd];
                }
            }
        }
        let keys = 0..dim.nkeys();
        let wanted = |key: usize| if key as i32 == dc.kdim_elem_key { Some(ep) } else { attr_str.then_some(ap) };
        let hashes = keys.clone().map(|key| wanted(key).map_or_else(|| star_mix64(attr_i as u64), star_hash_bytes64));
        star_probe(dim.head(), hashes, |row| {
            keys.clone().all(|key| {
                dim.nulls(key)[row] == 0
                    && match wanted(key) {
                        Some(text) => dim.str_bytes(key, row) == text,
                        None => dim.cols(key)[row] == attr_i as u64,
                    }
            })
        })
    }
}
pub(crate) fn sift_agg_map_dim_kdim_next(mr: &CMapPreagg<'_>, dr: u32) -> u32 {
    mr.run.dim(mr.dim_ctx.kdim).next_row(dr)
}
fn kmap_col_depends(mr: &CMapPreagg<'_>, c: &CSiftAggCol) -> bool {
    unsafe {
        let (spec, dc) = (mr.run.spec(), &mr.dim_ctx);
        if c.derive > 0 {
            let d = &spec.derive[(c.derive - 1) as usize];
            if d.kind != SVD_PG_EXPR {
                for i in 0..(d.ncond.max(0) as usize) {
                    if kmap_col_depends(mr, &d.cond[i]) {
                        return true;
                    }
                }
                return kmap_col_depends(mr, &d.src);
            }
            let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
            sift_agg_pgexpr_item(mr.run.spec(), d, &mut it);
            for i in 0..(it.nin.max(0) as usize).min(SIFT_AGG_MAX_COLS) {
                if kmap_col_depends(mr, &it.col[i]) {
                    return true;
                }
            }
            return false;
        }
        if c.src == SAGG_SRC_ELEM && c.slot == 0 {
            return true;
        }
        if dc.kdim >= 0 && c.src == SAGG_SRC_DIM && c.dim == dc.kdim {
            return true;
        }
        if c.src == SAGG_SRC_DIM && c.dim == SIFT_AGG_JOINED_DIM {
            for j in 0..(dc.njexpr.max(0) as usize) {
                let je = &dc.jexpr[j];
                if je.is_jexpr && je.idx == c.slot {
                    for i in 0..(je.nin.max(0) as usize) {
                        if je.src_kind[i] == MJ_SRC_KDIM || je.src_kind[i] == MJ_SRC_ELEM0 {
                            return true;
                        }
                    }
                    return false;
                }
            }
        }
        false
    }
}
fn collect_kmap_keys(mr: &CMapPreagg<'_>, kidx: &mut [usize; SIFT_AGG_MAX_KEYS]) -> Option<usize> {
    let (common, mut nk) = (mr.run.common_keys(), 0);
    for (i, k) in mr.run.keys().iter().enumerate() {
        if (common >> i) & 1 == 0 || !kmap_col_depends(mr, k) {
            continue;
        }
        // SAFETY: both are references.
        if unsafe { sift_agg_key_generic(mr.run.spec(), k) } {
            return None;
        }
        kidx[nk] = i;
        nk += 1;
    }
    Some(nk)
}
pub(crate) fn sift_agg_map_dim_kmap_keys_ok(mr: &CMapPreagg<'_>) -> bool {
    let mut kidx = [0usize; SIFT_AGG_MAX_KEYS];
    collect_kmap_keys(mr, &mut kidx).is_some()
}
fn inj_check_cell(
    inj: &mut KmapInjectiveSet,
    mr: &CMapPreagg<'_>,
    cell: StoredCell<'_>,
    key_dim: usize,
    kidx: &[usize],
    r: usize,
) -> bool {
    let mut parts: [KeyPart<'_>; SIFT_AGG_MAX_KEYS] = [KeyPart::Null; SIFT_AGG_MAX_KEYS];
    let keyvecs = unsafe { opt_slice(mr.keyvec, SIFT_AGG_MAX_KEYS) };
    for (i, &ki) in kidx.iter().enumerate() {
        parts[i] = unsafe {
            let v: &CSiftVec = &*keyvecs[ki];
            let ok = v.all_valid || ((opt_slice(v.valid_mut_ptr(), (r >> 6) + 1)[r >> 6] >> (r & 63)) & 1) != 0;
            if !ok {
                KeyPart::Null
            } else if v.ty() == SVEC_STRVIEW {
                let svp: *const CSiftStrView = v.data_mut_ptr().cast();
                KeyPart::Bytes(opt_slice(svp, r + 1)[r].as_bytes())
            } else if v.ty() == SVEC_I32 {
                KeyPart::Word(i64::from(core::ptr::read_unaligned(v.data_mut_ptr().cast::<i32>().add(r))) as u64)
            } else if v.ty() == SVEC_BOOL {
                KeyPart::Word(u64::from(opt_slice(v.data_mut_ptr().cast::<u8>(), r + 1)[r] != 0))
            } else {
                KeyPart::Word(core::ptr::read_unaligned(v.data_mut_ptr().cast::<u64>().add(r)))
            }
        };
    }
    let ndims = (cell.cube().ndims as usize).min(cell.keys.len());
    inj.check_insert(
        cell.dim_null_mask,
        &cell.keys[..ndims],
        key_dim,
        parts[..kidx.len()].iter().copied(),
        cell.keys[key_dim],
    )
}
pub(crate) unsafe fn map_dim_kmap_gran_injective_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cells: PreaggCells<'_>,
    nmatch: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let key_dim = mr.pb.key_dim;
        let mut kidx = [0usize; SIFT_AGG_MAX_KEYS];
        if key_dim < 0 || cells.cube().dim_kind[key_dim as usize] != SIFT_PDIM_DICT32 {
            return Ok(false);
        }
        let Some(nk) = collect_kmap_keys(mr, &mut kidx) else {
            return Ok(false);
        };
        let mut inj = KmapInjectiveSet::with_capacity(cells.len() as usize);
        let mut cell_idx = [0u32; VEC_LEN];
        let (mut n, mut ok) = (0u32, true);
        mr.has_period_row = false;
        if mr.range_dim >= 0 && nmatch > 0 {
            mr.period_row = mr.match_rows.first(1)[0];
        }
        crate::map::fold::batch_reset_impl(mr);
        for c in 0..=cells.len() {
            if !ok {
                break;
            }
            if c < cells.len() {
                let cell = cells.get(c);
                if cell.row_count == 0 {
                    continue;
                }
                let passes = crate::map::fold::sift_agg_map_cell_passes(mr, o, cell)?;
                if !passes {
                    continue;
                }
                if mr.use_month_cells {
                    if crate::map::dim::cell_periods(mr, cell).is_none() {
                        continue;
                    }
                    mr.period_row = mr.match_rows.first(1)[0];
                }
                if mr.dim_ctx.ldim >= 0 {
                    let lr = sift_agg_map_dim_ldim_first(mr, cell);
                    if lr == 0 {
                        continue;
                    }
                    mr.dim_ctx.ldim_row = lr;
                }
                mr.dim_ctx.kdim_row = sift_agg_map_dim_kdim_first(mr, cell);
                cell_idx[n as usize] = c;
                crate::map_helpers::map_cell_dims_rs(mr, cell, n)?;
                n += 1;
                if (n as usize) < VEC_LEN {
                    continue;
                }
            }
            if n > 0 {
                let bs = &*mr.run.out().batch();
                crate::map::fold::prep_batch_rs(mr, n, true)?;
                let keyvecs = opt_slice(mr.keyvec, SIFT_AGG_MAX_KEYS);
                for &ki in &kidx[..nk] {
                    if (*keyvecs[ki]).ty() == SVEC_DATUM {
                        ok = false;
                        break;
                    }
                }
                let nwords = (n as usize).div_ceil(64);
                for (w, &word) in bs.mask[..nwords].iter().enumerate() {
                    if !ok {
                        break;
                    }
                    let mut bits = word;
                    while ok && bits != 0 {
                        let r = w * 64 + (bits.trailing_zeros() as usize);
                        bits &= bits - 1;
                        let cell = cells.get(cell_idx[r]);
                        if !inj_check_cell(&mut inj, mr, cell, key_dim as usize, &kidx[..nk], r) {
                            ok = false;
                        }
                    }
                }
                crate::map::fold::batch_reset_impl(mr);
                n = 0;
            }
        }
        Ok(ok)
    }
}
