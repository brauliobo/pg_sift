use crate::abi::consts::{SPK_F64, SPK_INT, SPK_STR, SPO_IN, SPO_IS_NULL};
use crate::f2::consts::SPO_EQ;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::col_index;
use crate::host::{
    SiftRsAggTidMaskArgs, SiftRsAggVetMaskArgs, sift_agg_unnest_cardinality, sift_agg_vis_part,
    sift_agg_vis_part_visible, sift_clause_eval, sift_in_set_build, sift_rs_agg_tid_mask,
    sift_rs_agg_vet_mask, sift_rs_col_key_preds, sift_rs_star_probe, sift_star_apply,
};
use crate::shared::{
    CSiftF2ElemStream, CSiftF2ExtBatch, CSiftPred, CSiftPredStr, CSiftPredValue, CSiftVec,
    SiftColPred,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::col::{SIFT_COL_CMP_EQ, SIFT_COL_CMP_IN};
use sift_f2_agg::unnest::exec::{
    count_active_bits, drop_failed_mask, mask_and_any, merge_heap_mask, split_heap_mask,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) unsafe fn vet_rows(u: &mut CUnRun, b: &CSiftF2ExtBatch) -> Result<u16, SiftError> {
    unsafe {
        let mut visible = b.visible;
        sift_agg_vis_part(u.vis.as_mut_ptr().cast(), b.part.cast());
        if !visible && !b.part.is_null() {
            let pgen = (&*b.part).part_gen;
            if !u.vis_part_set || pgen != u.vis_part_gen {
                u.vis_part_set = true;
                u.vis_part_gen = pgen;
                u.vis_part_ok = sift_agg_vis_part_visible(
                    u.vis.as_mut_ptr().cast(),
                    (&raw mut u.vet).cast(),
                    b.part.cast(),
                );
            }
            visible = u.vis_part_ok;
        }
        let spec = &*u.spec;
        if spec.tid_range {
            let mut t_act = 0u16;
            crate::call_host_ptr(|err| {
                sift_rs_agg_tid_mask(SiftRsAggTidMaskArgs {
                    v: &raw mut u.vet,
                    lo: spec.tid_lo,
                    hi: spec.tid_hi,
                    tid: b.tid,
                    off: 0,
                    n: c_int::from(b.n),
                    bs: &mut u.bs,
                    active_out: &mut t_act,
                    err,
                })
            })?;
            if t_act == 0 {
                return Ok(0);
            }
        }
        let why = sift_pg_agg_exec::scan::vet::vet_why(visible, !b.part.is_null());
        let mut active_out = 0u16;
        crate::call_host_ptr(|err| {
            sift_rs_agg_vet_mask(SiftRsAggVetMaskArgs {
                v: &raw mut u.vet,
                tid: b.tid,
                off: 0,
                why,
                n: c_int::from(b.n),
                bs: &mut u.bs,
                active_out: &mut active_out,
                err,
            })
        })?;
        Ok(active_out)
    }
}
fn pre_vet_plain_col(u: &CUnRun, leaf: c_int) -> c_int {
    for (i, c) in unsafe { sift_pg_base::guard::opt_slice(u.cols, u.ncols as usize) }
        .iter()
        .enumerate()
    {
        if c.leaf == leaf && !c.member && c.mask == 0 && !c.month && !c.json && !c.jtype {
            return i as i32;
        }
    }
    -1
}
fn pre_vet_vec_slot(u: &mut CUnRun, ci: c_int) -> c_int {
    for i in 0..(u.npv_cols as usize) {
        if u.pv_col[i] == ci {
            return i as i32;
        }
    }
    if u.npv_cols >= UN_CLAUSE_MAX_PREDS as i32 {
        return -1;
    }
    let idx = u.npv_cols;
    u.pv_col[idx as usize] = ci;
    u.npv_cols += 1;
    idx
}
fn pre_vet_add_isnull(u: &mut CUnRun, r: &CUnLeaves, leaf: c_int) {
    unsafe {
        let ncols = (&*r.schema).ncols;
        if leaf < 0 || leaf >= ncols || u.pre_vet.npred + 1 > UN_CLAUSE_MAX_PREDS as i32 {
            return;
        }
        let ci = pre_vet_plain_col(u, leaf);
        if ci < 0 {
            return;
        }
        let vec = pre_vet_vec_slot(u, ci);
        if vec < 0 {
            return;
        }
        let mut p: CSiftPred = FromZeros::new_zeroed();
        p.op = SPO_IS_NULL;
        p.kind = SPK_INT;
        p.group = 0;
        p.vec = vec;
        u.pre_vet.pred[u.pre_vet.npred as usize] = p;
        u.pre_vet.npred += 1;
    }
}
pub(crate) unsafe fn pre_vet_add(
    u: &mut CUnRun,
    r: &CUnLeaves,
    key: &CScanKeyData,
    allow_null: bool,
    next_group: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let att = key.sk_attno as usize;
        let first_leaf = opt_slice(r.first, att + 1)[att];
        if (key.sk_flags & UN_SK_SEARCHNULL) != 0 {
            pre_vet_add_isnull(u, r, first_leaf);
            return Ok(());
        }
        let mut store = ptr::null();
        let mut td = ptr::null_mut();
        let mut hdrless = false;
        let mut natts = 0i32;
        u_pg_rel_meta(
            u.host.cast(),
            &mut store,
            false,
            &mut td,
            &mut hdrless,
            &mut natts,
        )?;
        let sch = &*r.schema;
        let mut ck = make_col_keys(sch, r.first, td, false, false);
        let mut pred: SiftColPred = FromZeros::new_zeroed();
        let mut ok = false;
        crate::call_host_ptr(|err| {
            sift_rs_col_key_preds(
                core::ptr::from_ref(key).cast(),
                1,
                &mut ck,
                &mut pred,
                &mut ok,
                err,
            )
        })?;
        if !ok {
            if allow_null {
                pre_vet_add_isnull(u, r, first_leaf);
            }
            return Ok(());
        }
        if pred.col < 0
            || ck.recheck
            || (pred.op != SIFT_COL_CMP_EQ && pred.op != SIFT_COL_CMP_IN)
            || pred.nvals <= 0
        {
            return Ok(());
        }
        let ci = pre_vet_plain_col(u, pred.col);
        if ci < 0 {
            return Ok(());
        }
        let d = &opt_slice(sch.cols, sch.ncols.max(0) as usize)[pred.col as usize];
        let uc_cls = opt_slice(u.cols, u.ncols.max(0) as usize)[ci as usize].cls;
        let kind = if d.store == UN_COLS_INT
            && d.r#type != UN_COLT_NUMERIC
            && (uc_cls == UN_CLS_I32 || uc_cls == UN_CLS_I64 || uc_cls == UN_CLS_BOOL)
        {
            SPK_INT
        } else if (d.store == UN_COLS_F8 || d.store == UN_COLS_F4) && uc_cls == UN_CLS_F64 {
            SPK_F64
        } else if d.store == UN_COLS_STR
            && d.r#type == UN_COLT_TEXT
            && uc_cls == UN_CLS_TEXT
            && sift_text_bytes_equal(pred.collid)
        {
            SPK_STR
        } else {
            return Ok(());
        };
        let need_n = if allow_null { 2 } else { 1 };
        if u.pre_vet.npred + need_n > UN_CLAUSE_MAX_PREDS as i32 {
            return Ok(());
        }
        let vec = pre_vet_vec_slot(u, ci);
        if vec < 0 {
            return Ok(());
        }
        let grp = if allow_null {
            *next_group += 1;
            *next_group
        } else {
            0
        };
        let mut p: CSiftPred = FromZeros::new_zeroed();
        p.kind = kind;
        p.group = grp;
        p.vec = vec;
        if pred.op == SIFT_COL_CMP_EQ || pred.nvals == 1 {
            p.op = SPO_EQ;
            let v0 = &*pred.vals;
            if kind == SPK_INT {
                p.i = v0.v.i;
            } else if kind == SPK_F64 {
                p.f = v0.v.f;
            } else {
                p.s = CSiftPredStr {
                    bytes: v0.v.s.cast::<u8>(),
                    len: v0.len,
                };
            }
        } else {
            p.op = SPO_IN;
            p.set.kind = kind;
            p.set.n = pred.nvals as u32;
            p.set.values =
                pg_alloc_slice::<CSiftPredValue>(ptr::null_mut(), pred.nvals as usize, true)?;
            let dst_vals = opt_slice_mut(p.set.values, pred.nvals as usize);
            for (dst, vj) in dst_vals
                .iter_mut()
                .zip(opt_slice(pred.vals, pred.nvals as usize))
            {
                if kind == SPK_INT {
                    dst.i = vj.v.i;
                } else if kind == SPK_F64 {
                    let fv = vj.v.f;
                    dst.f = fv;
                    p.set.has_nan |= fv.is_nan();
                } else {
                    dst.s = CSiftPredStr {
                        bytes: vj.v.s.cast::<u8>(),
                        len: vj.len,
                    };
                }
            }
            let cur_cx = u_pg_mcxt_ctx(ptr::null_mut(), 1);
            sift_in_set_build(&mut p.set, cur_cx);
        }
        u.pre_vet.pred[u.pre_vet.npred as usize] = p;
        u.pre_vet.npred += 1;
        if allow_null {
            let mut np: CSiftPred = FromZeros::new_zeroed();
            np.op = SPO_IS_NULL;
            np.kind = kind;
            np.group = grp;
            np.vec = vec;
            u.pre_vet.pred[u.pre_vet.npred as usize] = np;
            u.pre_vet.npred += 1;
        }
        Ok(())
    }
}
pub(crate) fn restrict_pre_vet(u: &mut CUnRun, b: &CSiftF2ExtBatch) -> bool {
    unsafe {
        let mut vecs: [*mut CSiftVec; UN_CLAUSE_MAX_PREDS] = [ptr::null_mut(); UN_CLAUSE_MAX_PREDS];
        let bcols = opt_slice(b.col, u.ncols.max(0) as usize);
        for i in 0..(u.npv_cols as usize) {
            vecs[i] = core::ptr::from_ref(&bcols[u.pv_col[i] as usize]).cast_mut();
        }
        let mut keep = [0u64; VEC_WORDS];
        sift_clause_eval(
            &u.pre_vet,
            vecs.as_ptr(),
            u32::from(b.n),
            u.bs.mask.as_ptr(),
            keep.as_mut_ptr(),
        );
        mask_and_any(&mut u.bs.mask, &keep, usize::from(b.n).div_ceil(64))
    }
}
unsafe fn ensure_parent_match(u: &mut CUnRun, d: usize) -> Result<*mut u32, SiftError> {
    unsafe {
        if u.parent_match[d].is_null() {
            let parent = u_pg_mcxt_ctx(u.bcx, 0);
            u.parent_match[d] = pg_alloc_slice::<u32>(parent, VEC_LEN, false)?;
            u.parent_match_out[d] = pg_alloc_slice::<u32>(parent, VEC_LEN, false)?;
        }
        Ok(u.parent_match[d])
    }
}
fn fact_keys(
    u: &CUnRun,
    d: usize,
    b: &CSiftF2ExtBatch,
    allow_left: bool,
    pr: &mut crate::shared::CSiftStarProbe,
) -> bool {
    unsafe {
        let (p, x) = (&*u.pipe, &*u.x);
        let xd = &x.dim[d];
        let dim_p = p.dim[d];
        let mode = dim_p.as_ref().map_or(0, |d| d.shape.mode);
        if allow_left {
            if dim_p.is_null() {
                return false;
            }
            let dim = &*dim_p;
            if mode != UN_J_LEFT_EQUI
                || !dim.unique_keys
                || !x.on[d].is_null()
                || !dim.lazy.is_null()
                || dim.nrows == 0
            {
                return false;
            }
        } else if !star_emptied_by_dim(mode) {
            return false;
        }
        if x.quals_first
            || !p.found[d].is_null()
            || p.nparts[d] > 1
            || xd.first_row
            || xd.probed
            || xd.nkeys == 0
        {
            return false;
        }
        let ucols = opt_slice(u.cols, u.ncols.max(0) as usize);
        let bcols = opt_slice(b.col, u.ncols.max(0) as usize);
        for k in 0..(xd.nkeys as usize) {
            let i = p.fslot[d][k];
            if !xdim_key_is_col(xd, k) || xd.fsrc[k] != UN_SRC_ATTR || i < 0 || i >= u.ncols {
                return false;
            }
            let uc = &ucols[i as usize];
            if uc.mask > 0 || uc.member || uc.json || uc.month {
                return false;
            }
            pr.key[k] = &bcols[i as usize];
        }
        true
    }
}
pub(crate) unsafe fn star_filter(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    keep_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let nd = {
            let (p, x) = (&*u.pipe, &*u.x);
            if x.elem.semi { p.ndims } else { x.td_after }
        }
        .max(0) as usize;
        u.parent_match_mask = 0;
        for pass in 0..2 {
            for d in 0..nd {
                let dim_p = (&*u.pipe).dim[d];
                let Some(dim_ref) = dim_p.as_ref() else {
                    continue;
                };
                let mode = dim_ref.shape.mode;
                if star_period(mode) != (pass == 0) {
                    continue;
                }
                let mut pr: crate::shared::CSiftStarProbe = FromZeros::new_zeroed();
                pr.n = b.n;
                pr.active = u.bs.mask.as_ptr();
                if !fact_keys(u, d, b, false, &mut pr) {
                    continue;
                }
                let nact = count_active_bits(&u.bs.mask, usize::from(b.n));
                if nact == 0 {
                    *keep_out = false;
                    return Ok(());
                }
                (&mut *u.stats).dim_probes += u64::from(nact);
                let retain = (&*u.x).on[d].is_null() && (dim_ref.unique_keys || star_filters(mode));
                let dst = if retain {
                    ensure_parent_match(u, d)?
                } else {
                    (&*u.pipe).r#match
                };
                sift_rs_star_probe(dim_ref, &pr, dst);
                sift_star_apply(dim_p, dst, ptr::null(), b.n, u.bs.mask.as_mut_ptr());
                if retain {
                    u.parent_match_mask |= 1u32 << d;
                }
            }
        }
        *keep_out = count_active_bits(&u.bs.mask, usize::from(b.n)) != 0;
        Ok(())
    }
}
pub(crate) unsafe fn star_parent_left(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
) -> Result<(), SiftError> {
    unsafe {
        if u.bs.n_active == 0 {
            return Ok(());
        }
        let nd = {
            let (p, x) = (&*u.pipe, &*u.x);
            if x.elem.semi { p.ndims } else { x.td_after }
        }
        .max(0) as usize;
        for d in 0..nd {
            if ((u.parent_match_mask >> d) & 1) != 0 {
                continue;
            }
            let mut pr: crate::shared::CSiftStarProbe = FromZeros::new_zeroed();
            pr.n = b.n;
            pr.active = u.bs.mask.as_ptr();
            if !fact_keys(u, d, b, true, &mut pr) {
                continue;
            }
            (&mut *u.stats).dim_probes += u64::from(u.bs.n_active);
            let dst = ensure_parent_match(u, d)?;
            let dim_p = (&*u.pipe).dim[d];
            sift_rs_star_probe(&*dim_p, &pr, dst);
            u.parent_match_mask |= 1u32 << d;
        }
        Ok(())
    }
}
pub(crate) unsafe fn restrict_quals(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    active_out: &mut u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut heap = [0u64; VEC_WORDS];
        let mut cardinality = [0i64; VEC_LEN + UN_VEC_PAD / size_of::<i64>()];
        let active = split_heap_mask(&mut u.bs.mask, &u.heap, &mut heap, usize::from(b.n));
        u.bs.n_active = active;
        u.bs.all_active = active == u.bs.n_raw;
        u.bs.has_sel = false;
        if active > 0 {
            let es0 = &*b.elem.cast::<CSiftF2ElemStream>();
            let fvs = opt_slice(u.fv, u.ncols.max(0) as usize);
            for i in 0..(u.nbq.max(0) as usize) {
                if u.bqcol[i] < 0 {
                    u.bqv[i] = sift_agg_unnest_cardinality(
                        &es0.layout,
                        es0.doc_valid,
                        cardinality.as_mut_ptr(),
                    );
                } else {
                    u.bqv[i] = fvs[u.bqcol[i] as usize];
                }
            }
            u_pg_bq_filter(u.bq, &mut u.bs)?;
        }
        let final_act = merge_heap_mask(&mut u.bs.mask, &heap, usize::from(b.n));
        u.bs.n_active = final_act;
        u.bs.all_active = final_act == u.bs.n_raw;
        u.bs.has_sel = false;
        *active_out = final_act;
        Ok(())
    }
}
pub(crate) fn drop_failed(u: &mut CUnRun, n: usize) -> bool {
    let active = drop_failed_mask(
        &mut u.held,
        &u.failed,
        &u.raised,
        &mut u.bs.mask,
        &mut u.heap,
        n,
    );
    u.bs.n_active = active;
    u.bs.all_active = active == u.bs.n_raw;
    u.bs.has_sel = false;
    active > 0
}
struct BqCbArg<'a> {
    u: *mut CUnRun,
    r: &'a CUnLeaves,
    err: Option<SiftError>,
}
unsafe extern "C" fn bq_col_cb(arg: *mut c_void, c: *const CSiftAggInCol) -> *const CSiftVec {
    sift_pg_base::ffi_catch_or!(core::ptr::null(), {
        unsafe {
            let ba = &mut *arg.cast::<BqCbArg<'_>>();
            let (u, ic) = (&mut *ba.u, &*c);
            let att = c_int::from(ic.attno);
            let col = if vatt_is_json(att) {
                sift_agg_spec_vatt_col(u.spec, att, ic.typid, c_int::from(ic.scale))
            } else {
                CSiftAggCol {
                    attno: att,
                    typid: ic.typid,
                    scale: c_int::from(ic.scale),
                    ..Default::default()
                }
            };
            let xe = &(&*u.x).elem;
            let is_card = xe.r#fn == UN_E_UNNEST
                && xe.group_leaf >= 0
                && ic.typid == UN_OID_INT4
                && att == UN_VATT_JHELD + xe.group_leaf;
            let idx = u.nbq as usize;
            if is_card {
                u.bqcol[idx] = -1;
            } else if ba.err.is_none() {
                match col_index(u, ba.r, &col, false) {
                    Ok(ci) => u.bqcol[idx] = ci,
                    Err(e) => ba.err = Some(e),
                }
            }
            u.nbq += 1;
            &raw const u.bqv[idx]
        }
    })
}
pub(crate) unsafe fn setup_bq(u: &mut CUnRun, r: &CUnLeaves) -> Result<(), SiftError> {
    unsafe {
        if (&*u.spec).vqual.is_null() {
            return Ok(());
        }
        let mut cb = BqCbArg { u, r, err: None };
        u_pg_bq_open(u, bq_col_cb, (&raw mut cb).cast())?;
        if let Some(e) = cb.err {
            return Err(e);
        }
        Ok(())
    }
}
pub(crate) unsafe fn scope_filter(u: &mut CUnRun, b: &CSiftF2ExtBatch) -> Result<bool, SiftError> {
    crate::scope::leaf::call_host_init(false, |any_out, err| unsafe {
        let w = (&*u.spec).scope_weights;
        let sc_idx = u.scope_col as usize;
        let member: *const CSiftVec = &opt_slice(b.col, sc_idx + 1)[sc_idx];
        let words = (b.n as usize).div_ceil(64);
        let mut any = 0u64;
        for word in 0..words {
            let mut kept = 0u64;
            let mut bits = u.bs.mask[word];
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                let row = (word as u16) * 64 + (bit as u16);
                if u_pg_scope_row_wanted(w, member, row, err) {
                    kept |= 1u64 << (row & 63);
                }
                if (&*err).status != 0 {
                    return status_from_err(err);
                }
            }
            u.bs.mask[word] = kept;
            any |= kept;
        }
        *any_out = any != 0;
        SiftStatus::Ok
    })
}
pub(crate) fn restrict_where(u: &mut CUnRun, b: &CSiftF2ExtBatch) {
    unsafe {
        let nf = (&*u.spec).nfcols.max(0) as usize;
        let wcols = opt_slice(u.wcol, nf);
        let wvecs = opt_slice_mut(u.wvecs, nf);
        let bcols = opt_slice(b.col, u.ncols.max(0) as usize);
        for (wv, &wc) in wvecs.iter_mut().zip(wcols) {
            if wc >= 0 {
                *wv = core::ptr::from_ref(&bcols[wc as usize]).cast_mut();
            }
        }
        let mut keep = [0u64; VEC_WORDS];
        sift_clause_eval(
            &u.r#where,
            u.wvecs,
            u32::from(b.n),
            ptr::null(),
            keep.as_mut_ptr(),
        );
        let words = (b.n as usize).div_ceil(64);
        for w in 0..words {
            let extra = if u.where_flags { !u.held[w] } else { 0 };
            u.bs.mask[w] &= keep[w] | extra;
        }
    }
}
/* ---- Rust-owned XTest engine (`xtest.c`) ---- */
pub(crate) use super::xtest::{decide_tests, xtest_close_inner, xtest_open_inner};
