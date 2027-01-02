use crate::f2::scope::unnest::dict_map::codes::{gather_fixed, resolve_codes};
use crate::f2::scope::unnest::dict_map::{UnDictMapState, dict_cache_valid, resolve_todo_all, use_dict_inner};
use crate::f2::scope::unnest::run::abi::*;
use crate::host::{
    gather_rows, pipe_is_pure, pipe_run_host, sift_gather_width, sift_rs_mask_has_nan, sift_rs_star_probe,
    sift_un_emit_row_numbers, sift_vec_gather_nan,
};
use crate::shared::{CSiftF2ElemStream, CSiftF2ExtBatch, CSiftStrView, CSiftVec, CSiftVecParts};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::agg::{SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_f2_agg::unnest::dict_pair::{
    UDM_PAIR_HT_CAP, dict_pair_finish_batch, dict_pair_lookup_batch, gather_1key_dim_matches, gather_u32_indexed,
};
use sift_f2_agg::unnest::two_stream_exec::{dict_scatter_keep, fill_dense_mask};
use sift_host::SiftError;
use sift_pg_agg_plan::plan::views::UnnestPipeView;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::zero::FromZeros;
use sift_vec::{VEC_LEN, VEC_WORDS};
crate::scope::leaf::pg_safe_fns! {
pub(crate) fn dict_begin_batch(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    _ev: &mut [CSiftVec; UN_XELEM_COLS],
) -> Result<(), SiftError> {
            if u.dict_map.is_null() {
            return Ok(());
        }
        let dm = &mut *u.dict_map.cast::<UnDictMapState>();
        let stream = b.elem.cast::<CSiftF2ElemStream>().as_ref();
        let Some(es) = stream.filter(|es| es.child_type[0] == SVEC_DICT32 && !es.child_dict[0].is_null()) else {
            dm.batch_active = false;
            return Ok(());
        };
        dm.batch_active = true;
        dm.dict = es.child_dict[0];
        dm.codes = es.child_data[0].cast();
        dm.valid0 = es.child_valid[0];
        if !use_dict_inner(u, dm, &*dm.dict)? {
            dm.batch_active = false;
        }
        Ok(())

}
}
pub(crate) fn dict_elem_keep(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    _ev: &[CSiftVec; UN_XELEM_COLS],
    keep_out: &mut *const u64,
) -> Result<(), SiftError> {
    unsafe {
        *keep_out = ptr::null();
        if u.dict_map.is_null() || u.eev.is_null() {
            return Ok(());
        }
        let es = &*b.elem.cast::<CSiftF2ElemStream>();
        if es.child_type[0] != SVEC_DICT32
            || es.child_dict[0].is_null()
            || sift_agg_elem_eval_cols(sift_pg_base::pg::borrow::PgRef::from_raw(u.eev)) != 1
        {
            return Ok(());
        }
        let dm = &mut *u.dict_map.cast::<UnDictMapState>();
        let dict = es.child_dict[0];
        let dref = &*dict;
        if !dict_cache_valid(Some(dref), dm.keep_gen) || dm.dict_keep.is_null() {
            if !use_dict_inner(u, dm, &*dict)? {
                return Ok(());
            }
            let nent = (dref.n + 1) as usize;
            let kw = nent.div_ceil(64) + 1;
            let sv = pg_alloc_rs(
                u.bcx,
                ptr::null_mut(),
                0,
                (nent * size_of::<CSiftStrView>()).max(1) + UN_VEC_PAD,
                UN_VEC_ALIGN,
                true,
            )?
            .cast::<CSiftStrView>();
            let sv_valid = pg_alloc_rs(u.bcx, ptr::null_mut(), 0, kw * size_of::<u64>(), 0, true)?.cast::<u64>();
            dm.dict_keep = pg_alloc_rs(dm.gcx, ptr::null_mut(), 0, kw * size_of::<u64>(), 0, true)?.cast::<u64>();
            let sv_s = opt_slice_mut(sv, nent);
            let sv_valid_s = opt_slice_mut(sv_valid, kw);
            let dict_sv_s = opt_slice(dm.dict_sv, dref.n as usize);
            for (c, &dsv) in dict_sv_s.iter().enumerate() {
                sv_s[c] = dsv;
                sv_valid_s[c >> 6] |= 1u64 << (c & 63);
            }
            let dv = CSiftVec::from_parts(CSiftVecParts {
                r#type: SVEC_STRVIEW,
                data: sv.cast(),
                valid: sv_valid,
                len: nent.min(usize::from(u16::MAX)) as u16,
                dense: true,
                ..Default::default()
            })?;
            u_pg_elem_eval(&mut *u.eev, &dv, 0, nent as u32, None, &mut *dm.dict_keep)?;
            dm.keep_gen = dref.gcx_gen;
        }
        let words = ((es.n_elems as usize).div_ceil(64) + 1) as u32;
        if words > dm.batch_keep_cap {
            dm.batch_keep =
                pg_alloc_rs(dm.cx, ptr::null_mut(), 0, (words as usize) * size_of::<u64>(), 0, true)?.cast();
            dm.batch_keep_cap = words;
        }
        let (codes, valid) = (es.child_data[0].cast::<u32>(), es.child_valid[0]);
        let (lo, hi) = (es.elem_lo as usize, es.elem_hi as usize);
        if !codes.is_null() && lo < hi {
            let valid = (!valid.is_null()).then(|| opt_slice(valid, hi.div_ceil(64)));
            let dict_keep = opt_slice(dm.dict_keep, (dref.n as usize + 1).div_ceil(64));
            let batch_keep = opt_slice_mut(dm.batch_keep, hi.div_ceil(64));
            dict_scatter_keep(opt_slice(codes, hi), valid, dref.n, dict_keep, lo, hi, batch_keep);
        }
        *keep_out = dm.batch_keep;
        Ok(())
    }
}
crate::scope::leaf::pg_safe_fns! {
fn gather_elem0_sv(u: &mut CUnRun, dm: &UnDictMapState, m: u32) -> Result<(), SiftError> {
            let slot0 = u.ncols as usize;
        let n = (&*dm.dict).n;
        let view = UnnestPipeView::new(&u.em);
        let dst = view.out_data(slot0 + 1)[slot0].as_ptr().cast::<CSiftStrView>();
        let valid = view.out_valid(slot0 + 1)[slot0].as_ptr().cast();
        let valid_s = opt_slice_mut(valid, VEC_WORDS);
        valid_s.fill(0);
        let dst_s = opt_slice_mut(dst, m as usize);
        let dict_sv_s = opt_slice(dm.dict_sv, n as usize);
        let mut all_valid = true;
        for (i, dslot) in dst_s.iter_mut().enumerate() {
            let code = dm.codes_out[i];
            if code < n {
                *dslot = dict_sv_s[code as usize];
                valid_s[i >> 6] |= 1u64 << (i & 63);
            } else {
                *dslot = CSiftStrView::empty();
                all_valid = false;
            }
        }
        let out0 = &mut *view.out(slot0 + 1)[slot0].as_ptr();
        out0.write(CSiftVec::from_parts(CSiftVecParts {
            data: dst.cast(),
            valid,
            len: m as u16,
            all_valid,
            dense: true,
            r#type: SVEC_STRVIEW,
            ..Default::default()
        })?);
        Ok(())

}
fn bind_elem0_dict(
    u: &mut CUnRun,
    dm: &mut UnDictMapState,
    elem0: &CSiftVec,
    m: u32,
    all_valid: bool,
) -> Result<(), SiftError> {
    let slot0 = u.ncols as usize;
    let view = UnnestPipeView::new(&u.em);
    {
        let out0 = &mut *view.out(slot0 + 1)[slot0].as_ptr();
        out0.write(CSiftVec::from_parts(CSiftVecParts {
            data: dm.codes_out.as_mut_ptr().cast(),
            valid: if all_valid { ptr::null_mut() } else { view.out_valid(slot0 + 1)[slot0].as_ptr().cast() },
            len: m as u16,
            all_valid,
            dense: true,
            r#type: SVEC_DICT32,
            dict: elem0.dict_ptr(),
            ..Default::default()
        })?);
        Ok(())
    }
}
fn resolve_2key_matches(
    u: &mut CUnRun,
    dm: &mut UnDictMapState,
    fact: &[CSiftVec],
    d: usize,
    m: u32,
) -> Result<bool, SiftError> {
            let dim_p = (&*u.pipe).dim[d];
        let (dim, dn) = (&*dim_p, (&*dm.dict).n);
        let dd = &mut dm.dims[d];
        let av = &fact[dd.attr_slot as usize];
        let mut miss_row = [0u16; VEC_LEN];
        let mut miss_uid = [0u16; VEC_LEN];
        let mut uniq_attr = [0i64; VEC_LEN];
        let mut uniq_code = [0u32; VEC_LEN];
        let mut uniq_slot = [0u32; VEC_LEN];
        let count = m as usize;
        let pairs = opt_slice_mut(dd.pair_ht, UDM_PAIR_HT_CAP);
        let kexpr = !dd.dim_kexpr.is_null();
        let valid = if kexpr { opt_slice(dd.kexpr_valid, (dn as usize + 1).div_ceil(64) + 1) } else { &[] };
        let result = dict_pair_lookup_batch(
            opt_slice(u.pidx, count),
            &dm.codes_out[..count],
            count,
            dn,
            kexpr,
            valid,
            |row| (row < av.len() && av.valid_at(row)).then(|| av.int_at(row)),
            pairs,
            &mut dd.pair_used,
            &mut dd.match_buf[..count],
            &mut uniq_attr,
            &mut uniq_code,
            &mut uniq_slot,
            &mut miss_row,
            &mut miss_uid,
        );
        let (nuniq, nmiss, mut has_multi) = (result.nuniq, result.nmiss as usize, result.has_multi);
        if nuniq > 0 {
            let mut ma = [0i64; VEC_LEN];
            let mut ms = [CSiftStrView::empty(); VEC_LEN];
            let mut mk = [0u8; VEC_LEN * 32 + UN_VEC_PAD];
            let mut active = [0u64; VEC_WORDS];
            let mut mmatch = [core::mem::MaybeUninit::new(0u32); VEC_LEN];
            fill_dense_mask(&mut active, nuniq as usize);
            ma[..nuniq as usize].copy_from_slice(&uniq_attr[..nuniq as usize]);
            let dict_sv_s = opt_slice(dm.dict_sv, dn as usize);
            let ve =
                super::build_dim_key_vec(dd, dict_sv_s, &[], &uniq_code[..nuniq as usize], &mut ms, &mut mk, None)?;
            let va = CSiftVec::from_parts(CSiftVecParts {
                data: ma.as_mut_ptr().cast(),
                len: nuniq as u16,
                all_valid: true,
                r#type: SVEC_I64,
                dense: true,
                ..Default::default()
            })?;
            let mut pr: crate::shared::CSiftStarProbe = FromZeros::new_zeroed();
            pr.n = nuniq as u16;
            pr.active = active.as_ptr();
            pr.key[dd.attr_key_idx as usize] = &raw const va;
            pr.key[dd.elem_key_idx as usize] = &raw const ve;
            (&mut *u.stats).dim_probes += u64::from(nuniq);
            sift_rs_star_probe(&*dim_p, &pr, &mut mmatch[..usize::from(pr.n)]);
            has_multi |= dict_pair_finish_batch(
                opt_slice(mmatch.as_ptr().cast(), nuniq as usize),
                dim.unique_keys,
                if dim.unique_keys { &[] } else { opt_slice(dim.next, dim.nrows as usize) },
                &uniq_slot[..nuniq as usize],
                &miss_row[..nmiss],
                &miss_uid[..nmiss],
                pairs,
                &mut dd.match_buf[..count],
            );
        }
        Ok(has_multi)

}
}
#[inline]
fn gather_fact_col(u: &CUnRun, fact: &[CSiftVec], slot: usize, m: u32) -> Result<*mut CSiftVec, SiftError> {
    unsafe {
        let view = UnnestPipeView::new(&u.em);
        let nc = u.ncols as usize;
        let dst = view.out(nc)[slot].as_ptr();
        let src = &fact[slot];
        let rows = view.pidx(sift_pg_agg_exec::gather::gather_len(m)?);
        gather_rows(
            dst.as_mut(),
            view.out_valid(nc)[slot].as_ptr().cast::<[_; _]>().as_mut(),
            view.out_data(nc)[slot],
            Some(src),
            rows,
            m,
        )?;
        let dst = dst.cast::<CSiftVec>();
        let nan = opt_slice(u.em.out_nan, nc)[slot].cast::<[u64; VEC_WORDS]>();
        sift_vec_gather_nan(dst.as_mut(), nan.as_mut(), src, rows)?;
        Ok(dst)
    }
}
crate::scope::leaf::pg_safe_fns! {
pub(crate) fn dict_emit_pairs_inner(
    u: &mut CUnRun,
    fact: &[CSiftVec],
    elems: Option<&[CSiftVec]>,
    m: u32,
    handled_out: &mut bool,
) -> Result<(), SiftError> {
            *handled_out = false;
        let Some(elems) = elems else {
            return Ok(());
        };
        if u.dict_map.is_null() || elems.is_empty() {
            return Ok(());
        }
        let (dm, elem0) = (&mut *u.dict_map.cast::<UnDictMapState>(), &elems[0]);
        if !dm.batch_active || elem0.ty() != SVEC_DICT32 {
            return Ok(());
        }
        let dn = (&*dm.dict).n;
        let e0_valid: *mut u64 = if u.eused[0] {
            let s0 = u.ncols as usize;
            UnnestPipeView::new(&u.em).out_valid(s0 + 1)[s0].as_ptr().cast()
        } else {
            ptr::null_mut()
        };
        let (ntodo, elem0_all_valid) = if u.eidx.is_null() || dm.codes.is_null() || dm.seen.is_null() {
            (0, true)
        } else {
            let indices = opt_slice(u.eidx, m as usize);
            let len = indices.iter().copied().filter(|&i| i != u32::MAX).max().map_or(0, |i| i as usize + 1);
            resolve_codes(
                indices,
                opt_slice(dm.codes, len),
                (!dm.valid0.is_null()).then(|| opt_slice(dm.valid0, len.div_ceil(64))),
                &mut dm.codes_out[..m as usize],
                e0_valid.cast::<[u64; VEC_WORDS]>().as_mut(),
                opt_slice_mut(dm.seen, dn as usize + 1),
                &mut dm.todo,
                dn,
            )
        };
        if ntodo > 0 {
            resolve_todo_all(u, dm, ntodo)?;
        }
        u.obs.n_raw = m as u16;
        u.obs.n_active = m as u16;
        u.obs.all_active = true;
        u.obs.has_sel = false;
        fill_dense_mask(&mut u.obs.mask, m as usize);
        let em_ncols = u.em.ncols as usize;
        let nan_refused = UnnestPipeView::new(&u.em).nan_refused();
        for i in 0..em_ncols {
            if dm.fact_need[i] {
                let out_i = gather_fact_col(u, fact, i, m)?;
                if nan_refused[i]
                    && sift_rs_mask_has_nan(
                        opt_slice((&*out_i).nan_ptr(), usize::from(u.obs.n_raw).div_ceil(64).min(VEC_WORDS)),
                        &u.obs.mask,
                        u.obs.n_raw,
                    )
                {
                    return Err(crate::err_of_hint(
                        SiftStatus::ErrUnsupported,
                        "a numeric NaN cannot be used by this aggregate on the stored values",
                        "Run the statement with sift.enable_agg = off.",
                    ));
                }
            }
        }
        if u.eused[0] && dm.need_elem0_sv {
            if !elem0.dict_ptr().is_null() {
                bind_elem0_dict(u, dm, elem0, m, elem0_all_valid)?;
            } else {
                gather_elem0_sv(u, dm, m)?;
            }
        }
        let view = UnnestPipeView::new(&u.em);
        let slots = view.nslots();
        let data = view.out_data(slots);
        let valid = view.out_valid(slots);
        let out = view.out(slots);
        let count = sift_pg_agg_exec::gather::gather_len(m)?;
        let gather = |slot: usize, src: &CSiftVec, rows: &[u32]| {
            gather_rows(
                out[slot].as_ptr().as_mut(),
                valid[slot].as_ptr().cast::<[_; _]>().as_mut(),
                data[slot],
                Some(src),
                rows,
                m,
            )
        };
        for (c, elem) in elems.iter().enumerate().skip(1) {
            if u.eused[c] {
                gather(u.ncols as usize + c, elem, view.eidx(count))?;
            }
        }
        for k in 0..u.ntests as usize {
            if u.flag_used[k] {
                gather(flag_slot(u, k), &u.flagv[k], view.pidx(count))?;
            }
        }
        let spec = &*u.spec;
        let nd = spec.nderive.max(0) as usize;
        for k in 0..nd {
            if dm.drv[k].active {
                let dr = dm.drv[k];
                let slot = dr.slot;
                let len = slot + 1;
                let odata = data[slot].as_ptr();
                let ovalid: *mut u64 = valid[slot].as_ptr().cast();
                let width = sift_gather_width(dr.vtype);
                let dlen = dn as usize + 1;
                let av = if dr.data.is_null() || odata.is_null() || ovalid.is_null() || width == 0 {
                    true
                } else {
                    gather_fixed(
                        opt_slice(dr.data.cast::<u8>(), dlen * width),
                        (!dr.valid.is_null()).then(|| opt_slice(dr.valid, dlen.div_ceil(64))),
                        &dm.codes_out[..m as usize],
                        width,
                        opt_slice_mut(odata.cast::<u8>(), (m as usize) * width),
                        &mut *ovalid.cast::<[u64; VEC_WORDS]>(),
                    )
                };
                let ov = &mut opt_slice_mut(u.em.outv, len)[slot];
                *ov = CSiftVec::from_parts(CSiftVecParts {
                    data: odata.cast(),
                    valid: ovalid,
                    len: m as u16,
                    all_valid: av,
                    dense: true,
                    r#type: dr.vtype,
                    typid: (&*dr.pg.cast::<CSiftAggPgExprHdr>()).restype,
                    typlen: dr.typlen,
                    typbyval: dr.typbyval,
                    ..Default::default()
                })?;
                opt_slice_mut(u.em.out, len)[slot] = ov;
            }
        }
        if dm.any_drv {
            for k in 0..nd {
                if !dm.drv[k].active {
                    if spec.derive[k].kind == UN_SVD_PG_EXPR {
                        u_pg_un_emit_op(&mut u.em, 1, None, None, 0, k as i32)?;
                    } else {
                        u_pg_un_emit_op(&mut u.em, 3, None, None, m, k as i32)?;
                    }
                }
            }
        } else if nd > 0 {
            u_pg_un_emit_op(&mut u.em, 2, None, None, m, 0)?;
        }
        if u.row_slot >= 0 {
            sift_un_emit_row_numbers(&u.em, m);
        }
        if u.obs.n_active == 0 {
            *handled_out = true;
            return Ok(());
        }
        let mut pre_mask = u.parent_match_mask;
        let pipe = &mut *u.pipe;
        if dm.direct_sink && !pipe.sink.is_null() && pre_mask == 0 && dm.dim_mask == 0 {
            let nkeys = spec.keys.len();
            let key_slots = opt_slice(pipe.key_slot, nkeys);
            let keyvecs = opt_slice_mut(pipe.keyvec, nkeys);
            for (kv, &ksl) in keyvecs.iter_mut().zip(key_slots) {
                let s = ksl as usize;
                *kv = opt_slice(u.em.out, s + 1)[s];
            }
            let nv = spec.vectors();
            let arg_slots = opt_slice(pipe.arg_slot, nv);
            let argvecs = opt_slice_mut(pipe.argvec, nv);
            for (av, &asl) in argvecs.iter_mut().zip(arg_slots) {
                *av = if asl >= 0 {
                    let s = asl as usize;
                    opt_slice(u.em.out, s + 1)[s]
                } else {
                    ptr::null_mut()
                };
            }
            pipe.rows_out += u64::from(u.obs.n_active);
            u_pg_pipe_sink(&mut *u.pipe, &u.obs)?;
            *handled_out = true;
            return Ok(());
        }
        let mut pre_match: [*const u32; UN_STAR_MAX_DIMS] = [ptr::null(); UN_STAR_MAX_DIMS];
        let mut pm = pre_mask;
        while pm != 0 {
            let d = pm.trailing_zeros() as usize;
            pm &= pm - 1;
            let dst = u.parent_match_out[d];
            gather_u32_indexed(
                opt_slice(u.parent_match[d], VEC_LEN),
                opt_slice(u.pidx, m as usize),
                opt_slice_mut(dst, m as usize),
            );
            pre_match[d] = dst;
        }
        let (mut any_multi, mut bm) = (false, dm.dim_mask);
        while bm != 0 {
            let d = bm.trailing_zeros() as usize;
            bm &= bm - 1;
            let has_multi = if dm.dims[d].dim_1key {
                let dd = &mut dm.dims[d];
                let cap = dn as usize + 1;
                gather_1key_dim_matches(
                    opt_slice(dd.dim_row, cap),
                    opt_slice(dd.dim_multi, cap),
                    &dm.codes_out[..m as usize],
                    &mut dd.match_buf[..m as usize],
                )
            } else {
                resolve_2key_matches(u, dm, fact, d, m)?
            };
            if has_multi {
                if !dm.dims[d].dim_1key {
                    let asl = dm.dims[d].attr_slot as usize;
                    if !dm.fact_need[asl] {
                        gather_fact_col(u, fact, asl, m)?;
                    }
                }
                any_multi = true;
            } else {
                pre_mask |= 1u32 << d;
                pre_match[d] = dm.dims[d].match_buf.as_ptr();
            }
        }
        if any_multi && u.eused[0] && !dm.need_elem0_sv {
            if !elem0.dict_ptr().is_null() {
                bind_elem0_dict(u, dm, elem0, m, elem0_all_valid)?;
            } else {
                gather_elem0_sv(u, dm, m)?;
            }
        }
        if pre_mask != 0 {
            let pipe = &mut *u.pipe;
            pipe.pre_mask = pre_mask;
            let mut m2 = pre_mask;
            while m2 != 0 {
                let d = m2.trailing_zeros() as usize;
                m2 &= m2 - 1;
                pipe.pre_match[d] = pre_match[d];
            }
        }
        let res =
            sift_pg_agg_exec::pipe::exec::PipeInput::from_raw(u.pipe, u.em.out, &raw mut u.obs).and_then(|input| {
                let pure = pipe_is_pure(input.pipe, (*u.pipe).gate.is_null());
                pipe_run_host(input, pure)
            });
        if pre_mask != 0 {
            (&mut *u.pipe).pre_mask = 0;
        }
        res?;
        *handled_out = true;
        Ok(())

}
}
