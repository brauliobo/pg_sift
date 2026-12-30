use crate::common::finish_out;
use crate::consts::{
    MJ_SRC_ELEM0, MJ_SRC_KDIM, SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_JOINED_DIM, SIFT_AGG_MAX_COLS,
    SVD_PG_EXPR,
};
use crate::map::abi::{CMapPreagg, SIFT_AGG_MAX_KEYS};
use crate::map::dim::sift_agg_map_dim_ldim_first;
pub use crate::preagg::core::abi::CSiftAggPgItem;
use crate::preagg::elem::range::sift_agg_preagg_cell_range_matches;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32};
use crate::preagg::live::CLiveGran;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_I32, SVEC_STRVIEW};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::key_buf::KeyPart;
use sift_f2_agg::map_preagg::kmap::{
    KmapInjectiveSet, StarChainDistinct, canonical_f64_distinct_bits, kdim_attr_type_ok,
    star_hash_bytes64, star_mix64,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::agg_tail_ffi::sift_agg_ldim_keys_unique;
use sift_pg_agg_exec::expr_str::{CSiftAggCol, CSiftAggDerive};
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftStrView, CSiftVec};
use sift_pg_agg_plan::plan::abi::star::{
    CSiftStarDim, SIFT_STAR_MAX_PAY, SSC_F64, SSC_STR,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_vec::VEC_LEN;
#[inline]
pub unsafe fn sift_agg_pgexpr_item(
    s: *const CSiftAggSpec,
    d: *const CSiftAggDerive,
    out: *mut CSiftAggPgItem,
) {
    unsafe { sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_item(s.cast(), d, out.cast()) };
}
use sift_pg_agg_plan::plan::node::datum::sift_agg_key_generic;
#[inline]
unsafe fn sift_granule_dict_code(v: i64, d: *const CSiftGranuleDict) -> u32 {
    unsafe { sift_pg_col::gran::tramps_b::sift_granule_dict_code(v, d.cast()) }
}
#[inline]
fn star_pay_null(d: &CSiftStarDim, pay: usize, i: usize) -> bool {
    unsafe {
        if d.dense {
            ((*d.dnull[pay].add(i >> 6) >> (i & 63)) & 1) != 0
        } else {
            opt_slice(d.null[d.shape.nkeys as usize + pay], i + 1)[i] != 0
        }
    }
}
#[inline]
fn star_pay_bits(d: &CSiftStarDim, pay: usize, i: usize) -> u64 {
    unsafe { crate::two::core::abi_ops::star_pay_bits(d, pay, i as u32) }
}
#[inline]
fn star_pay_len(d: &CSiftStarDim, pay: usize, i: usize) -> u32 {
    let p = if d.dense {
        d.dlen[pay]
    } else {
        d.len[d.shape.nkeys as usize + pay]
    };
    unsafe { opt_slice(p, i + 1)[i] }
}
#[inline]
fn star_row_null_key(d: &CSiftStarDim, i: usize) -> bool {
    if d.dense {
        return false;
    }
    let nk = d.shape.nkeys.max(0) as usize;
    for k in 0..nk {
        if ((d.shape.null_safe >> k) & 1) == 0 && unsafe { opt_slice(d.null[k], i + 1)[i] != 0 } {
            return true;
        }
    }
    false
}
#[inline]
fn star_rows_equal(d: &CSiftStarDim, a: usize, b: usize) -> bool {
    let nk = d.shape.nkeys.max(0) as usize;
    let hi = a.max(b) + 1;
    for k in 0..nk {
        unsafe {
            let nulls = opt_slice(d.null[k], hi);
            let (na, nb) = (nulls[a] != 0, nulls[b] != 0);
            if na || nb {
                if na != nb {
                    return false;
                }
                continue;
            }
            let cols = opt_slice(d.col[k], hi);
            if d.shape.kcls[k] == SSC_STR {
                let lens = opt_slice(d.len[k], hi);
                let (la, lb) = (lens[a] as usize, lens[b] as usize);
                if la != lb {
                    return false;
                }
                if la > 0 {
                    let arena = d.arena.cast::<u8>();
                    let sa = opt_slice(arena.add(cols[a] as usize), la);
                    let sb = opt_slice(arena.add(cols[b] as usize), lb);
                    if sa != sb {
                        return false;
                    }
                }
            } else if cols[a] != cols[b] {
                return false;
            }
        }
    }
    true
}
fn chain_distinct_ok(d: &CSiftStarDim, pay: &[usize], head: u32, len: u32) -> bool {
    unsafe {
        let mut set = StarChainDistinct::with_capacity(len as usize);
        let mut parts: [KeyPart<'_>; SIFT_STAR_MAX_PAY] = [KeyPart::Null; SIFT_STAR_MAX_PAY];
        let next = opt_slice(d.next, d.nrows.max(0) as usize);
        let mut r = head;
        while r != 0 {
            let ri = (r - 1) as usize;
            for (k, &p) in pay.iter().enumerate() {
                parts[k] = if star_pay_null(d, p, ri) {
                    KeyPart::Null
                } else if d.shape.pcls[p] == SSC_STR {
                    let off = star_pay_bits(d, p, ri) as usize;
                    let slen = star_pay_len(d, p, ri) as usize;
                    let bytes = if slen == 0 {
                        &[]
                    } else {
                        opt_slice(d.arena.cast::<u8>().add(off), slen)
                    };
                    KeyPart::Bytes(bytes)
                } else if d.shape.pcls[p] == SSC_F64 {
                    KeyPart::Word(canonical_f64_distinct_bits(star_pay_bits(d, p, ri)))
                } else {
                    KeyPart::Word(star_pay_bits(d, p, ri))
                };
            }
            if !set.insert_unique(parts[..pay.len()].iter().copied()) {
                return false;
            }
            r = next[ri];
        }
        true
    }
}
pub(crate) fn kdim_attr_type_ok_rs(base_typid: u32) -> bool {
    kdim_attr_type_ok(base_typid)
}
pub(crate) unsafe fn sift_agg_map_ldim_distinct_ok(m: *const CMapPreagg) -> bool {
    if m.is_null() {
        return false;
    }
    unsafe {
        let mr = &*m;
        let (spec, dc) = (&*mr.spec, &mr.dim_ctx);
        let dim = &*(*(*mr.u).pipe).dim[dc.ldim as usize].cast::<CSiftStarDim>();
        if !mr.has_count_rows || sift_agg_ldim_keys_unique(dim) {
            return true;
        }
        if dc.njexpr > 0 || dc.nresid > 0 {
            return false;
        }
        let mut common_mask = !0u32;
        let set_masks = opt_slice(spec.set_mask, spec.nsets.max(0) as usize);
        for &sm in set_masks {
            common_mask &= sm;
        }
        let mut pay = [0usize; SIFT_STAR_MAX_PAY];
        let mut np = 0usize;
        let keys = opt_slice(spec.key, spec.nkeys.max(0) as usize);
        for (i, k) in keys.iter().enumerate() {
            if spec.nsets > 0 && ((common_mask >> i) & 1) == 0 {
                continue;
            }
            if k.derive != 0 || k.src != SAGG_SRC_DIM || k.dim != dc.ldim {
                continue;
            }
            if sift_agg_key_generic(mr.spec, k) {
                return false;
            }
            let slot = k.slot as usize;
            if !pay[..np].contains(&slot) {
                if np >= SIFT_STAR_MAX_PAY {
                    return false;
                }
                pay[np] = slot;
                np += 1;
            }
        }
        if np == 0 {
            return false;
        }
        let head = opt_slice(dim.head, dim.ht_cap as usize);
        let next = opt_slice(dim.next, dim.nrows.max(0) as usize);
        for &h in head {
            if h == 0 || next[(h - 1) as usize] == 0 {
                continue;
            }
            let (mut len, mut r) = (0u32, h);
            while r != 0 {
                len += 1;
                r = next[(r - 1) as usize];
            }
            if !chain_distinct_ok(dim, &pay[..np], h, len) {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_agg_kmap_dim_keys_unique(dim: *const CSiftStarDim) -> bool {
    if dim.is_null() {
        return true;
    }
    unsafe {
        let d = &*dim;
        if d.unique_keys {
            return true;
        }
        let head = opt_slice(d.head, d.ht_cap as usize);
        let next = opt_slice(d.next, d.nrows.max(0) as usize);
        for &h in head {
            if h == 0 || next[(h - 1) as usize] == 0 {
                continue;
            }
            let mut ra = h;
            while ra != 0 {
                let a = (ra - 1) as usize;
                if !star_row_null_key(d, a) {
                    let mut rb = next[a];
                    while rb != 0 {
                        let b = (rb - 1) as usize;
                        if !star_row_null_key(d, b) && star_rows_equal(d, a, b) {
                            return false;
                        }
                        rb = next[b];
                    }
                }
                ra = next[a];
            }
        }
        true
    }
}
#[inline]
fn star_dim_str_eq(dim: &CSiftStarDim, c: usize, r0: usize, want: &[u8]) -> bool {
    unsafe {
        let dl = opt_slice(dim.len[c], r0 + 1)[r0] as usize;
        dl == want.len()
            && (dl == 0
                || opt_slice(
                    dim.arena
                        .cast::<u8>()
                        .add(opt_slice(dim.col[c], r0 + 1)[r0] as usize),
                    dl,
                ) == want)
    }
}
pub(crate) unsafe fn sift_agg_map_dim_kdim_first(
    m: *const CMapPreagg,
    grp: *const CSiftPreaggGroupHdr,
) -> u32 {
    if m.is_null() || grp.is_null() {
        return 0;
    }
    unsafe {
        let (mr, grp) = (&*m, &*grp);
        let (dc, pb) = (&mr.dim_ctx, &mr.pb);
        let dim = &*(*(*mr.u).pipe).dim[dc.kdim as usize].cast::<CSiftStarDim>();
        let kd = pb.key_dim;
        if dim.nrows == 0 || kd < 0 || ((grp.dim_null_mask >> (kd as u32)) & 1) != 0 {
            return 0;
        }
        let dict = &pb.dict[kd as usize].d;
        let code = sift_granule_dict_code(grp.keys[kd as usize], dict) as usize;
        let doffs = opt_slice(dict.off, code + 2);
        let (eoff0, eoff1) = (doffs[code] as usize, doffs[code + 1] as usize);
        let elen = eoff1 - eoff0;
        let ep = if elen == 0 {
            &[]
        } else {
            opt_slice(dict.bytes.cast::<u8>().add(eoff0), elen)
        };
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
                if ((grp.dim_null_mask >> (rd as u32)) & 1) != 0 {
                    return 0;
                }
                if attr_str {
                    let adict = &pb.dict[rd].d;
                    let acode = sift_granule_dict_code(grp.keys[rd], adict) as usize;
                    let aoffs = opt_slice(adict.off, acode + 2);
                    let (aoff0, aoff1) = (aoffs[acode] as usize, aoffs[acode + 1] as usize);
                    let alen = aoff1 - aoff0;
                    ap = if alen == 0 {
                        &[]
                    } else {
                        opt_slice(adict.bytes.cast::<u8>().add(aoff0), alen)
                    };
                } else {
                    attr_i = grp.keys[rd];
                }
            }
        }
        let mut h = 0u64;
        let nk = dim.shape.nkeys.max(0) as usize;
        for c in 0..nk {
            let kh = if c as i32 == dc.kdim_elem_key {
                star_hash_bytes64(ep)
            } else if attr_str {
                star_hash_bytes64(ap)
            } else {
                star_mix64(attr_i as u64)
            };
            h = star_mix64(h.wrapping_mul(31).wrapping_add(kh));
        }
        let head = opt_slice(dim.head, dim.ht_cap as usize);
        let mask = dim.ht_cap - 1;
        let mut slot = (h as u32) & mask;
        while head[slot as usize] != 0 {
            let head_row = head[slot as usize];
            let r0 = (head_row - 1) as usize;
            let mut matched = true;
            for c in 0..nk {
                if opt_slice(dim.null[c], r0 + 1)[r0] != 0 {
                    matched = false;
                    break;
                }
                if c as i32 == dc.kdim_elem_key {
                    if !star_dim_str_eq(dim, c, r0, ep) {
                        matched = false;
                        break;
                    }
                } else if attr_str {
                    if !star_dim_str_eq(dim, c, r0, ap) {
                        matched = false;
                        break;
                    }
                } else if opt_slice(dim.col[c], r0 + 1)[r0] != attr_i as u64 {
                    matched = false;
                    break;
                }
            }
            if matched {
                return head_row;
            }
            slot = (slot + 1) & mask;
        }
        0
    }
}
pub(crate) unsafe fn sift_agg_map_dim_kdim_next(m: *const CMapPreagg, dr: u32) -> u32 {
    if m.is_null() || dr == 0 {
        return 0;
    }
    unsafe {
        let mr = &*m;
        let dim = &*(*(*mr.u).pipe).dim[mr.dim_ctx.kdim as usize].cast::<CSiftStarDim>();
        let ri = (dr - 1) as usize;
        opt_slice(dim.next, ri + 1)[ri]
    }
}
fn kmap_col_depends(mr: &CMapPreagg, c: &CSiftAggCol) -> bool {
    unsafe {
        let (spec, dc) = (&*mr.spec, &mr.dim_ctx);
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
            sift_agg_pgexpr_item(mr.spec, d, &mut it);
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
fn collect_kmap_keys(mr: &CMapPreagg, kidx: &mut [usize; SIFT_AGG_MAX_KEYS]) -> Option<usize> {
    unsafe {
        let spec = &*mr.spec;
        let mut common_mask = !0u32;
        for &sm in opt_slice(spec.set_mask, spec.nsets.max(0) as usize) {
            common_mask &= sm;
        }
        let mut nk = 0usize;
        let keys = opt_slice(spec.key, spec.nkeys.max(0) as usize);
        for (i, k) in keys.iter().enumerate() {
            if spec.nsets > 0 && ((common_mask >> i) & 1) == 0 {
                continue;
            }
            if kmap_col_depends(mr, k) {
                if sift_agg_key_generic(mr.spec, k) {
                    return None;
                }
                kidx[nk] = i;
                nk += 1;
            }
        }
        Some(nk)
    }
}
pub(crate) unsafe fn sift_agg_map_dim_kmap_keys_ok(m: *const CMapPreagg) -> bool {
    if m.is_null() {
        return false;
    }
    let mut kidx = [0usize; SIFT_AGG_MAX_KEYS];
    unsafe { collect_kmap_keys(&*m, &mut kidx).is_some() }
}
fn inj_check_cell(
    inj: &mut KmapInjectiveSet,
    mr: &CMapPreagg,
    cd: &CSiftPreaggCubeDesc,
    grp: &CSiftPreaggGroupHdr,
    key_dim: usize,
    kidx: &[usize],
    r: usize,
) -> bool {
    let mut parts: [KeyPart<'_>; SIFT_AGG_MAX_KEYS] = [KeyPart::Null; SIFT_AGG_MAX_KEYS];
    let keyvecs = unsafe { opt_slice(mr.keyvec, SIFT_AGG_MAX_KEYS) };
    for (i, &ki) in kidx.iter().enumerate() {
        parts[i] = unsafe {
            let v: &CSiftVec = &*keyvecs[ki];
            let ok = v.all_valid || ((opt_slice(v.valid, (r >> 6) + 1)[r >> 6] >> (r & 63)) & 1) != 0;
            if !ok {
                KeyPart::Null
            } else if v.r#type == SVEC_STRVIEW {
                let svp: *const CSiftStrView = v.data.cast();
                KeyPart::Bytes(opt_slice(svp, r + 1)[r].as_bytes())
            } else if v.r#type == SVEC_I32 {
                KeyPart::Word(
                    i64::from(core::ptr::read_unaligned(v.data.cast::<i32>().add(r))) as u64,
                )
            } else if v.r#type == SVEC_BOOL {
                KeyPart::Word(u64::from(opt_slice(v.data.cast::<u8>(), r + 1)[r] != 0))
            } else {
                KeyPart::Word(core::ptr::read_unaligned(v.data.cast::<u64>().add(r)))
            }
        };
    }
    let ndims = (cd.ndims as usize).min(grp.keys.len());
    inj.check_insert(
        grp.dim_null_mask,
        &grp.keys[..ndims],
        key_dim,
        parts[..kidx.len()].iter().copied(),
        grp.keys[key_dim],
    )
}
pub(crate) unsafe fn map_dim_kmap_gran_injective_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    nmatch: u32,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: bool = (|| -> bool {
            if m.is_null() || o.is_null() || cd.is_null() || gran.is_null() {
                return false;
            }
            let mr = &mut *m;
            let (cdr, gr, key_dim) = (&*cd, &*gran, mr.pb.key_dim);
            let mut kidx = [0usize; SIFT_AGG_MAX_KEYS];
            if key_dim < 0 || cdr.dim_kind[key_dim as usize] != SIFT_PDIM_DICT32 {
                return false;
            }
            let Some(nk) = collect_kmap_keys(mr, &mut kidx) else {
                return false;
            };
            let mut inj = KmapInjectiveSet::with_capacity(gr.ncells as usize);
            let mut cell_idx = [0u32; VEC_LEN];
            let (mut n, mut ok) = (0u32, true);
            let stride = cdr.cell_size();
            mr.has_period_row = false;
            if mr.range_dim >= 0 && !mr.match_rows.is_null() && nmatch > 0 {
                mr.period_row = *mr.match_rows;
            }
            crate::map::fold::batch_reset_impl(m);
            for c in 0..=gr.ncells {
                if !ok {
                    break;
                }
                if c < gr.ncells {
                    let grp = gr
                        .cells
                        .add((c as usize) * stride)
                        .cast::<CSiftPreaggGroupHdr>();
                    let (grpr, mut cmatch) = (&*grp, 1u32);
                    if grpr.row_count == 0 {
                        continue;
                    }
                    let passes = crate::map::fold::sift_agg_map_cell_passes(m, o, cd, grp);
                    let passes = crate::common::or_err(err, passes, false);
                    return_on_error!(err, false);
                    if !passes {
                        continue;
                    }
                    if mr.use_month_cells {
                        let rmd = mr.pb.eb.range_month_dim;
                        if ((grpr.dim_null_mask >> (rmd as u32)) & 1) != 0
                            || !sift_agg_preagg_cell_range_matches(
                                (*(*mr.u).pipe).dim[mr.range_dim as usize].cast(),
                                cd,
                                grp,
                                rmd,
                                mr.has_count_rows,
                                mr.dist_rpay.as_ptr(),
                                (*mr.spec).nkeys,
                                mr.match_rows,
                                &mut cmatch,
                            )
                            || cmatch == 0
                        {
                            continue;
                        }
                        mr.period_row = *mr.match_rows;
                    }
                    if mr.dim_ctx.ldim >= 0 {
                        let lr = sift_agg_map_dim_ldim_first(m, grp);
                        if lr == 0 {
                            continue;
                        }
                        mr.dim_ctx.ldim_row = lr;
                    }
                    mr.dim_ctx.kdim_row = sift_agg_map_dim_kdim_first(m, grp);
                    cell_idx[n as usize] = c;
                    crate::map_helpers::map_cell_dims_rs(m, grp, n, err);
                    return_on_error!(err, false);
                    n += 1;
                    if (n as usize) < VEC_LEN {
                        continue;
                    }
                }
                if n > 0 {
                    let bs = &*(*mr.u).em.obs;
                    crate::map::fold::prep_batch_rs(m, n, true, err);
                    return_on_error!(err, false);
                    let keyvecs = opt_slice(mr.keyvec, SIFT_AGG_MAX_KEYS);
                    for &ki in &kidx[..nk] {
                        if (*keyvecs[ki]).r#type == SVEC_DATUM {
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
                            let ci = cell_idx[r] as usize;
                            let grp = &*gr.cells.add(ci * stride).cast::<CSiftPreaggGroupHdr>();
                            if !inj_check_cell(
                                &mut inj,
                                mr,
                                cdr,
                                grp,
                                key_dim as usize,
                                &kidx[..nk],
                                r,
                            ) {
                                ok = false;
                            }
                        }
                    }
                    crate::map::fold::batch_reset_impl(m);
                    n = 0;
                }
            }
            ok
        })();
        finish_out(out, err, _res)
    }
}
