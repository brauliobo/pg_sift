use super::*;
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_DIST,
};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use sift_pg_agg_exec::{
    CSiftGranuleDict, CSiftStrView, CSiftVec, SVEC_BOOL, SVEC_DICT32, SVEC_I32, SVEC_STRVIEW,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
pub fn sift_agg_preagg_fn_map(fn_id: u32) -> bool {
    fn_id >= SAGG_E_EACH
}
pub fn sift_agg_preagg_fn_ok(fn_id: u32) -> bool {
    sift_agg_preagg_fn_map(fn_id)
        || fn_id == SAGG_E_RECORDSET
        || fn_id == SAGG_E_ELEMS_TEXT
        || fn_id == SAGG_E_MEMBERS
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
fn make_key_dict(o: &CSiftF2GranOffer, pd: &CSiftPartDict) -> CSiftKeyDict {
    unsafe {
        let pgen = crate::abi_readers::desc_part_gen(o.desc.cast());
        let gen_id = sift_agg_dict_gen(o.rel.cast(), pgen);
        CSiftKeyDict {
            d: CSiftGranuleDict {
                n: pd.n,
                off: pd.off,
                bytes: pd.bytes,
                part: true,
                gcx_gen: 0,
            },
            gen_id,
        }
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
            d: CSiftGranuleDict {
                n: pdr.n,
                off: pdr.off,
                bytes: pdr.bytes,
                part: true,
                gcx_gen: 0,
            },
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
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    dict: *mut CSiftKeyDict,
    derived: *const c_void,
) -> bool {
    unsafe {
        if o.is_null() || cd.is_null() || dict.is_null() {
            return false;
        }
        let (or, cdr) = (&*o, &*cd);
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
            let pd = sift_f2e_pg_part_dict_load(
                or.rel,
                or.part.cast(),
                c_int::from(leaf),
                SIFT_DICT_KIND_STR as u32,
            );
            if pd.is_null() && kind == SIFT_PDIM_DICT32 {
                return false;
            }
            dict_sl[d] = if pd.is_null() {
                CSiftKeyDict::zero()
            } else {
                make_key_dict(or, &*pd)
            };
        }
        true
    }
}
pub(crate) unsafe fn sift_agg_preagg_dist_dict(
    o: *const CSiftF2GranOffer,
    leaf: c_int,
    kind: u32,
    out: *mut CSiftKeyDict,
) -> bool {
    unsafe {
        let kind = kind as u8;
        if o.is_null() || out.is_null() {
            return false;
        }
        let or = &*o;
        let pd = sift_f2e_pg_part_dict_load(
            or.rel,
            or.part.cast(),
            leaf,
            SIFT_DICT_KIND_STR as u32,
        );
        if kind != SIFT_PDIM_IMAGE32 && (kind == SIFT_PDIM_DICT32) != !pd.is_null() {
            return false;
        }
        if !pd.is_null() {
            *out = make_key_dict(or, &*pd);
        }
        true
    }
}
pub unsafe extern "C" fn sift_agg_preagg_dict_str_vec(
    v: *mut CSiftVec,
    dict: *const CSiftKeyDict,
    code_key: i64,
    n: u32,
) {
    unsafe {
        if v.is_null() {
            return;
        }
        let (vr, idx) = (&*v, n as usize);
        if vr.r#type == SVEC_STRVIEW {
            if dict.is_null() {
                return;
            }
            let kd = &*dict;
            let d = &kd.d;
            if code_key < 0
                || (code_key as u64) >= u64::from(d.n)
                || d.off.is_null()
                || d.bytes.is_null()
            {
                return;
            }
            let code = code_key as usize;
            let off_sl = opt_slice(d.off, code + 2);
            let (start, end) = (off_sl[code], off_sl[code + 1]);
            let sv = make_strview(d.bytes.add(start as usize), end - start);
            let sv_ptr: *mut MaybeUninit<CSiftStrView> = vr.data.cast();
            opt_slice_mut(sv_ptr, idx + 1)[idx].write(sv);
        } else if vr.r#type == SVEC_BOOL {
            opt_slice_mut(vr.data.cast::<u8>(), idx + 1)[idx] = u8::from(code_key != 0);
        } else if vr.r#type == SVEC_I32 || vr.r#type == SVEC_DICT32 {
            core::ptr::write_unaligned(vr.data.cast::<i32>().add(idx), code_key as i32);
        } else {
            core::ptr::write_unaligned(vr.data.cast::<i64>().add(idx), code_key);
        }
    }
}
pub unsafe fn sift_agg_preagg_dist_cells_ok(
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CSiftPreaggGranPrefix,
    cells: *const u32,
    ncells: u32,
    naggs: c_int,
    dist: *const c_int,
    dist_str: *const bool,
    bin_mask: *const u8,
) -> bool {
    unsafe {
        if cd.is_null() || gran.is_null() || naggs <= 0 {
            return true;
        }
        let (cdr, gr) = (&*cd, &*gran);
        let n = if cells.is_null() { gr.ncells } else { ncells };
        if n == 0 {
            return true;
        }
        let nb = if cdr.bin_meas != 0 {
            SIFT_PAG_NBINS + 1
        } else {
            1
        };
        let csize = cdr.cell_size();
        let base = gr.cells.cast::<u8>();
        let mut ud_s = [0i32; SIFT_PREAGG_MAX_DIST];
        let mut us_s = [false; SIFT_PREAGG_MAX_DIST];
        let mut ub_s = [0u8; SIFT_PREAGG_MAX_DIST];
        let mut nu = 0usize;
        let na = naggs as usize;
        let dist_str_sl = opt_slice(dist_str, na);
        let bin_mask_sl = opt_slice(bin_mask, na);
        for (j, &d) in opt_slice(dist, na).iter().enumerate() {
            if d < 0 {
                continue;
            }
            let is_str = dist_str_sl[j];
            let bm = if cdr.bin_meas != 0 {
                bin_mask_sl.get(j).copied().unwrap_or(0xff)
            } else {
                0xff
            };
            let mut dup = false;
            for k in 0..nu {
                if ud_s[k] == d && us_s[k] == is_str {
                    ub_s[k] |= bm;
                    dup = true;
                    break;
                }
            }
            if !dup && nu < SIFT_PREAGG_MAX_DIST {
                ud_s[nu] = d;
                us_s[nu] = is_str;
                ub_s[nu] = bm;
                nu += 1;
            }
        }
        if nu == 0 {
            return true;
        }
        let mut slot_off = [0usize; SIFT_PREAGG_MAX_DIST * (SIFT_PAG_NBINS + 1)];
        let mut slot_str = [false; SIFT_PREAGG_MAX_DIST * (SIFT_PAG_NBINS + 1)];
        let mut nslots = 0usize;
        for j in 0..nu {
            for b in 0..nb {
                if !bin_mask.is_null() && cdr.bin_meas != 0 && ((ub_s[j] >> b) & 1) == 0 {
                    continue;
                }
                let dist_idx = if cdr.bin_meas != 0 {
                    (ud_s[j] as u32) * ((SIFT_PAG_NBINS as u32) + 1) + (b as u32)
                } else {
                    ud_s[j] as u32
                };
                slot_off[nslots] = cdr.dist_offset(dist_idx as usize);
                slot_str[nslots] = us_s[j];
                nslots += 1;
            }
        }
        if nslots == 0 {
            return true;
        }
        let cells_sl = opt_slice(cells, n as usize);
        for i in 0..n as usize {
            let c = cells_sl.get(i).map_or(i, |&v| v as usize);
            let cell_ptr = base.add(c * csize);
            let hdr_ref = &*cell_ptr.cast::<CSiftPreaggGroupHdr>();
            if hdr_ref.row_count == 0 {
                continue;
            }
            for s in 0..nslots {
                let r_ptr: *const CSiftPreaggDistRef = cell_ptr.add(slot_off[s]).cast();
                let r = &*r_ptr;
                let mode = r.mode & SIFT_PDIST_MODE_MASK;
                if mode == SIFT_PDIST_EMPTY {
                    continue;
                }
                let mode_ok = if slot_str[s] {
                    mode == SIFT_PDIST_U32_LIST || mode == SIFT_PDIST_DICT_BM
                } else {
                    sift_f2_preagg::merge_exec::is_int_dist_mode(mode)
                };
                if mode == SIFT_PDIST_OVERFLOW || !mode_ok {
                    return false;
                }
            }
        }
        true
    }
}
fn is_nullflag_pred(
    o: &CSiftF2GranOffer,
    cd: &CSiftPreaggCubeDesc,
    nf_dim: usize,
    p: &SiftColPred,
) -> bool {
    if p.op != SIFT_COL_CMP_ISNULL && p.op != SIFT_COL_CMP_NOTNULL {
        return false;
    }
    let schema = unsafe { &*o.schema };
    let d = unsafe { &opt_slice(schema.cols, (p.col as usize) + 1)[p.col as usize] };
    let phys = unsafe { o.offer_leaf(p.col) };
    d.lanes <= 1 && d.parent < 0 && d.lane == 0 && c_int::from(cd.dim_leaf[nf_dim]) == phys
}
pub unsafe fn sift_agg_preagg_bind_nullflag_preds(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    preds: *const SiftColPred,
    npred: c_int,
    nf_dim: c_int,
    pb: *mut CSiftPreaggPredBind,
    nf_covered: &mut c_int,
) {
    unsafe {
        *nf_covered = 0;
        if o.is_null() || cd.is_null() || pb.is_null() {
            return;
        }
        let (or, cdr, pbr) = (&*o, &*cd, &mut *pb);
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
                    pbr.nf_want = if pbr.nf_want == 2 || pbr.nf_want == want {
                        want
                    } else {
                        3
                    };
                    *nf_covered += 1;
                }
            }
        }
    }
}
