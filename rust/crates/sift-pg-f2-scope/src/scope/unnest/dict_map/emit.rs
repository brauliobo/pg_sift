//! Dictionary-level emission & LEFT JOIN bypass (`dict_emit.c`) moved 100% into Rust.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::f2::scope::unnest::dict_map::{
    UnDictMapState, dict_cache_valid, resolve_todo_all, use_dict_inner,
};
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::two::stream_core::{
    gather_fixed, resolve_codes, sift_rs_unnest_dict_scatter_keep,
};
use crate::host::sift_f2rs_unnest_dict_pair_finish;
use crate::host::sift_f2rs_unnest_dict_pair_lookup;
use crate::host::sift_f2rs_unnest_gather_1key;
use crate::host::sift_f2rs_unnest_gather_u32;
use crate::host::sift_gather_width;
use crate::host::sift_rs_mask_has_nan;
use crate::host::sift_rs_pipe_is_pure;
use crate::host::sift_rs_pipe_run_pg;
use crate::host::sift_rs_pipe_run_pure;
use crate::host::sift_rs_star_probe;
use crate::host::sift_un_emit_row_numbers;
use crate::host::sift_vec_gather;
use crate::host::sift_vec_gather_nan;
use crate::shared::CSiftF2ElemStream;
use crate::shared::CSiftF2ExtBatch;
use crate::shared::CSiftStrView;
use crate::shared::CSiftVec;
use sift_abi::agg::SVEC_DICT32;
use sift_abi::agg::SVEC_I64;
use sift_abi::agg::SVEC_STRVIEW;
use sift_f2_agg::unnest::two_stream_exec::fill_dense_mask;

/// # Safety
/// `u`, `b`, `ev`, and `err` must be valid.
pub(crate) unsafe fn dict_begin_batch(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    _ev: &mut [CSiftVec; UN_XELEM_COLS],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if u.dict_map.is_null() {
        return SiftStatus::Ok;
    }
    let dm = unsafe { &mut *u.dict_map.cast::<UnDictMapState>() };
    // SAFETY: the batch retains its optional element stream until the next batch.
    let stream = unsafe { b.elem.cast::<CSiftF2ElemStream>().as_ref() };
    let Some(es) =
        stream.filter(|es| es.child_type[0] == SVEC_DICT32 && !es.child_dict[0].is_null())
    else {
        dm.batch_active = false;
        return SiftStatus::Ok;
    };
    dm.batch_active = true;
    dm.dict = es.child_dict[0];
    dm.codes = es.child_data[0].cast();
    dm.valid0 = es.child_valid[0];
    let mut ok = false;
    crate::try_status!(unsafe { use_dict_inner(u, dm, dm.dict, &mut ok, err) });
    if !ok {
        dm.batch_active = false;
    }
    SiftStatus::Ok
}

/// # Safety
/// `u`, `b`, `ev`, `keep_out`, and `err` must be valid.
pub(crate) unsafe fn dict_elem_keep(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    _ev: &[CSiftVec; UN_XELEM_COLS],
    keep_out: &mut *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *keep_out = ptr::null();
        if u.dict_map.is_null() || u.eev.is_null() {
            return SiftStatus::Ok;
        }
        let es = &*b.elem.cast::<CSiftF2ElemStream>();
        if es.child_type[0] != SVEC_DICT32
            || es.child_dict[0].is_null()
            || sift_agg_elem_eval_cols(u.eev) != 1
        {
            return SiftStatus::Ok;
        }
        let dm = &mut *u.dict_map.cast::<UnDictMapState>();
        let dict = es.child_dict[0];
        let dref = &*dict;
        if !dict_cache_valid(dict, dm.keep_gen) || dm.dict_keep.is_null() {
            let mut ok = false;
            crate::try_status!(use_dict_inner(u, dm, dict, &mut ok, err));
            if !ok {
                return SiftStatus::Ok;
            }
            let nent = (dref.n + 1) as usize;
            let kw = nent.div_ceil(64) + 1;
            let sv = u_pg_alloc(
                u.bcx,
                ptr::null_mut(),
                0,
                (nent * size_of::<CSiftStrView>()).max(1) + UN_VEC_PAD,
                UN_VEC_ALIGN,
                true,
                err,
            )
            .cast::<CSiftStrView>();
            let sv_valid = u_pg_alloc(
                u.bcx,
                ptr::null_mut(),
                0,
                kw * size_of::<u64>(),
                0,
                true,
                err,
            )
            .cast::<u64>();
            dm.dict_keep = u_pg_alloc(
                dm.gcx,
                ptr::null_mut(),
                0,
                kw * size_of::<u64>(),
                0,
                true,
                err,
            )
            .cast::<u64>();
            if sv.is_null() || sv_valid.is_null() || dm.dict_keep.is_null() {
                return status_from_err(err);
            }
            for c in 0..(dref.n as usize) {
                *sv.add(c) = *dm.dict_sv.add(c);
                *sv_valid.add(c >> 6) |= 1u64 << (c & 63);
            }
            let mut dv: CSiftVec = core::mem::zeroed();
            dv.r#type = SVEC_STRVIEW;
            dv.data = sv.cast();
            dv.valid = sv_valid;
            dv.len = nent.min(usize::from(u16::MAX)) as u16;
            dv.dense = true;
            crate::try_status!(u_pg_elem_eval(
                u.eev,
                &dv,
                0,
                nent as u32,
                ptr::null(),
                dm.dict_keep,
                err
            ));
            dm.keep_gen = dref.gcx_gen;
        }
        let words = ((es.n_elems as usize).div_ceil(64) + 1) as u32;
        if words > dm.batch_keep_cap {
            dm.batch_keep = u_pg_alloc(
                dm.cx,
                ptr::null_mut(),
                0,
                (words as usize) * size_of::<u64>(),
                0,
                true,
                err,
            )
            .cast();
            if dm.batch_keep.is_null() {
                return status_from_err(err);
            }
            dm.batch_keep_cap = words;
        }
        {
            sift_rs_unnest_dict_scatter_keep(
                es.child_data[0].cast::<u32>(),
                es.child_valid[0],
                dref.n,
                dm.dict_keep,
                es.elem_lo,
                es.elem_hi,
                dm.batch_keep,
            );
        }
        *keep_out = dm.batch_keep;
        SiftStatus::Ok
    }
}

fn gather_elem0_sv(u: &mut CUnRun, dm: &UnDictMapState, m: u32) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let slot0 = u.ncols as usize;
        let (n, dst, valid) = (
            (*dm.dict).n,
            (*u.em.out_data.add(slot0)).cast::<CSiftStrView>(),
            *u.em.out_valid.add(slot0),
        );
        ptr::write_bytes(valid, 0, VEC_WORDS);
        let mut all_valid = true;
        for i in 0..(m as usize) {
            let code = dm.codes_out[i];
            if code < n {
                *dst.add(i) = *dm.dict_sv.add(code as usize);
                *valid.add(i >> 6) |= 1u64 << (i & 63);
            } else {
                *dst.add(i) = CSiftStrView::empty();
                all_valid = false;
            }
        }
        {
            let out0 = &mut **u.em.out.add(slot0);
            *out0 = core::mem::zeroed();
            out0.data = dst.cast();
            out0.valid = valid;
            out0.len = m as u16;
            out0.all_valid = all_valid;
            out0.dense = true;
            out0.r#type = SVEC_STRVIEW;
        }
    }
}

fn bind_elem0_dict(
    u: &mut CUnRun,
    dm: &mut UnDictMapState,
    elem0: &CSiftVec,
    m: u32,
    all_valid: bool,
) {
    let slot0 = u.ncols as usize;
    unsafe {
        let out0 = &mut **u.em.out.add(slot0);
        *out0 = core::mem::zeroed();
        out0.data = dm.codes_out.as_mut_ptr().cast();
        out0.valid = if all_valid {
            ptr::null_mut()
        } else {
            *u.em.out_valid.add(slot0)
        };
        out0.len = m as u16;
        out0.all_valid = all_valid;
        out0.dense = true;
        out0.r#type = SVEC_DICT32;
        out0.dict = elem0.dict;
    }
}

unsafe fn resolve_2key_matches(
    u: &mut CUnRun,
    dm: &mut UnDictMapState,
    fact: *const CSiftVec,
    d: usize,
    m: u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let dim_p = (*u.pipe).dim[d];
        let (dim, dn) = (&*dim_p, (*dm.dict).n);
        let dd = &mut dm.dims[d];
        let av = &*fact.add(dd.attr_slot as usize);
        let mut miss_row = [0u16; VEC_LEN];
        let mut miss_uid = [0u16; VEC_LEN];
        let mut uniq_attr = [0i64; VEC_LEN];
        let mut uniq_code = [0u32; VEC_LEN];
        let mut uniq_slot = [0u32; VEC_LEN];
        let mut nuniq = 0u32;
        let mut nmiss = 0u32;
        let mut has_multi = sift_f2rs_unnest_dict_pair_lookup(
            u.pidx,
            dm.codes_out.as_ptr(),
            m,
            dn,
            !dd.dim_kexpr.is_null(),
            dd.kexpr_valid,
            av.r#type,
            av.all_valid,
            av.valid,
            av.data,
            u32::from(av.len),
            dd.pair_ht,
            &mut dd.pair_used,
            dd.match_buf.as_mut_ptr(),
            uniq_attr.as_mut_ptr(),
            uniq_code.as_mut_ptr(),
            uniq_slot.as_mut_ptr(),
            miss_row.as_mut_ptr(),
            miss_uid.as_mut_ptr(),
            &mut nuniq,
            &mut nmiss,
        );
        if nuniq > 0 {
            let mut ma = [0i64; VEC_LEN];
            let mut ms = [CSiftStrView::empty(); VEC_LEN];
            let mut mk = [0u8; VEC_LEN * 32 + UN_VEC_PAD];
            let mut active = [0u64; VEC_WORDS];
            let mut mmatch = [0u32; VEC_LEN];
            fill_dense_mask(&mut active, nuniq as usize);
            for j in 0..(nuniq as usize) {
                ma[j] = uniq_attr[j];
                if dd.dim_kexpr.is_null() {
                    ms[j] = *dm.dict_sv.add(uniq_code[j] as usize);
                } else {
                    let dst = if dd.dim_ktype == SVEC_STRVIEW {
                        ms.as_mut_ptr().cast::<u8>()
                    } else {
                        mk.as_mut_ptr()
                    };

                    ptr::copy_nonoverlapping(
                        dd.kexpr_data
                            .cast::<u8>()
                            .add((uniq_code[j] as usize) * dd.dim_kwidth),
                        dst.add(j * dd.dim_kwidth),
                        dd.dim_kwidth,
                    );
                }
            }
            let mut va: CSiftVec = core::mem::zeroed();
            va.r#type = SVEC_I64;
            va.data = ma.as_mut_ptr().cast();
            va.len = nuniq as u16;
            va.all_valid = true;
            va.dense = true;
            let mut ve: CSiftVec = core::mem::zeroed();
            ve.len = nuniq as u16;
            ve.all_valid = true;
            ve.dense = true;
            if dd.dim_kexpr.is_null() {
                ve.r#type = SVEC_STRVIEW;
                ve.data = ms.as_mut_ptr().cast();
            } else {
                ve.r#type = dd.dim_ktype;
                ve.data = if dd.dim_ktype == SVEC_STRVIEW {
                    ms.as_mut_ptr().cast()
                } else {
                    mk.as_mut_ptr().cast()
                };
                if dd.dim_ktype == SVEC_DATUM {
                    ve.typid = (*dd.dim_kexpr.cast::<CSiftAggPgExprHdr>()).restype;
                }
                ve.typlen = dd.dim_ktyplen;
                ve.typbyval = dd.dim_ktypbyval;
            }
            let mut pr: crate::shared::CSiftStarProbe = core::mem::zeroed();
            pr.n = nuniq as u16;
            pr.active = active.as_ptr();
            pr.key[dd.attr_key_idx as usize] = &raw const va;
            pr.key[dd.elem_key_idx as usize] = &raw const ve;

            (*u.stats).dim_probes += u64::from(nuniq);
            sift_rs_star_probe(dim_p, &pr, mmatch.as_mut_ptr());

            has_multi |= sift_f2rs_unnest_dict_pair_finish(
                mmatch.as_ptr(),
                nuniq,
                dim.unique_keys,
                dim.next,
                dim.nrows,
                uniq_slot.as_ptr(),
                miss_row.as_ptr(),
                miss_uid.as_ptr(),
                nmiss,
                dd.pair_ht,
                dd.match_buf.as_mut_ptr(),
                m,
            );
        }
        has_multi
    }
}

#[inline]
unsafe fn gather_fact_col(u: &CUnRun, fact: *const CSiftVec, slot: usize, m: u32) -> *mut CSiftVec {
    unsafe {
        let dst = *u.em.out.add(slot);
        sift_vec_gather(
            dst,
            *u.em.out_valid.add(slot),
            *u.em.out_data.add(slot),
            fact.add(slot),
            u.em.pidx,
            m,
        );
        sift_vec_gather_nan(dst, *u.em.out_nan.add(slot), fact.add(slot), u.em.pidx, m);
        dst
    }
}

/// # Safety
/// `u`, `fact`, `elems`, `handled_out`, and `err` must be valid.
pub(crate) unsafe fn dict_emit_pairs_inner(
    u: &mut CUnRun,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
    handled_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *handled_out = false;
    if u.dict_map.is_null() || elems.is_null() {
        return SiftStatus::Ok;
    }
    let (dm, elem0) = unsafe { (&mut *u.dict_map.cast::<UnDictMapState>(), &*elems) };
    if !dm.batch_active || elem0.r#type != SVEC_DICT32 {
        return SiftStatus::Ok;
    }
    let dn = unsafe { (*dm.dict).n };
    let e0_valid = if u.eused[0] {
        unsafe { *u.em.out_valid.add(u.ncols as usize) }
    } else {
        ptr::null_mut()
    };
    // SAFETY: the active batch owns the index and dictionary arrays and optional validity mask.
    let (ntodo, elem0_all_valid) = unsafe {
        resolve_codes(
            u.eidx,
            dm.codes,
            dm.valid0,
            &mut dm.codes_out[..m as usize],
            e0_valid,
            dm.seen,
            &mut dm.todo,
            dn,
        )
    };
    if ntodo > 0 {
        crate::try_status!(unsafe { resolve_todo_all(u, dm, ntodo, err) });
    }
    u.obs.n_raw = m as u16;
    u.obs.n_active = m as u16;
    u.obs.all_active = true;
    u.obs.has_sel = false;
    fill_dense_mask(&mut u.obs.mask, m as usize);
    for i in 0..(u.em.ncols as usize) {
        if dm.fact_need[i] {
            unsafe {
                let out_i = gather_fact_col(u, fact, i, m);
                if *u.em.nan_refused.add(i) {
                    if sift_rs_mask_has_nan((*out_i).nan, u.obs.mask.as_ptr(), u.obs.n_raw) {
                        crate::host::write_err_buf(
                            err,
                            SiftStatus::ErrUnsupported,
                            "a numeric NaN cannot be used by this aggregate on the stored values",
                            None,
                            Some("Run the statement with sift.enable_agg = off."),
                        );
                        return SiftStatus::ErrUnsupported;
                    }
                }
            }
        }
    }
    if u.eused[0] && dm.need_elem0_sv {
        if !elem0.dict.is_null() {
            bind_elem0_dict(u, dm, elem0, m, elem0_all_valid);
        } else {
            gather_elem0_sv(u, dm, m);
        }
    }
    for c in 1..(u.nel as usize) {
        if u.eused[c] {
            let slot = u.ncols as usize + c;
            unsafe {
                sift_vec_gather(
                    *u.em.out.add(slot),
                    *u.em.out_valid.add(slot),
                    *u.em.out_data.add(slot),
                    elems.add(c),
                    u.eidx,
                    m,
                );
            }
        }
    }
    for k in 0..(u.ntests as usize) {
        if u.flag_used[k] {
            let slot = flag_slot(u, k);
            unsafe {
                sift_vec_gather(
                    *u.em.out.add(slot),
                    *u.em.out_valid.add(slot),
                    *u.em.out_data.add(slot),
                    &u.flagv[k],
                    u.pidx,
                    m,
                );
            }
        }
    }
    let spec = unsafe { &*u.spec };
    let nd = spec.nderive.max(0) as usize;
    for k in 0..nd {
        if dm.drv[k].active {
            let dr = dm.drv[k];
            let slot = dr.slot;
            let (odata, ovalid) = unsafe { (*u.em.out_data.add(slot), *u.em.out_valid.add(slot)) };
            // SAFETY: the active derived column owns a value per code and a vector-sized mask.
            let av = unsafe {
                gather_fixed(
                    dr.data.cast::<u8>(),
                    dr.valid,
                    dn,
                    &dm.codes_out[..m as usize],
                    sift_gather_width(dr.vtype),
                    odata.cast::<u8>(),
                    ovalid,
                )
            };
            unsafe {
                let ov = &mut *u.em.outv.add(slot);
                *ov = core::mem::zeroed();
                ov.data = odata;
                ov.valid = ovalid;
                ov.len = m as u16;
                ov.all_valid = av;
                ov.dense = true;
                ov.r#type = dr.vtype;
                ov.typid = (*dr.pg.cast::<CSiftAggPgExprHdr>()).restype;
                ov.typlen = dr.typlen;
                ov.typbyval = dr.typbyval;
                *u.em.out.add(slot) = ov;
            }
        }
    }
    if dm.any_drv {
        for k in 0..nd {
            if !dm.drv[k].active {
                if spec.derive[k].kind == UN_SVD_PG_EXPR {
                    crate::try_status!(unsafe {
                        u_pg_un_emit_op(&mut u.em, 1, ptr::null(), ptr::null(), 0, k as c_int, err)
                    });
                } else {
                    crate::try_status!(unsafe {
                        u_pg_un_emit_op(&mut u.em, 3, ptr::null(), ptr::null(), m, k as c_int, err)
                    });
                }
            }
        }
    } else if nd > 0 {
        crate::try_status!(unsafe {
            u_pg_un_emit_op(&mut u.em, 2, ptr::null(), ptr::null(), m, 0, err)
        });
    }
    if u.row_slot >= 0 {
        // SAFETY: direct Rust `sift_un_emit_row_numbers`.
        unsafe { sift_un_emit_row_numbers(&mut u.em, m) };
    }
    if u.obs.n_active == 0 {
        *handled_out = true;
        return SiftStatus::Ok;
    }
    let mut pre_mask = u.parent_match_mask;
    let pipe = unsafe { &mut *u.pipe };
    if dm.direct_sink && !pipe.sink.is_null() && pre_mask == 0 && dm.dim_mask == 0 {
        let nv = spec_nvec(spec);
        for k in 0..(spec.nkeys.max(0) as usize) {
            unsafe { *pipe.keyvec.add(k) = *u.em.out.add(*pipe.key_slot.add(k) as usize) };
        }
        for (v, &asl) in unsafe { sift_pg_base::guard::opt_slice(pipe.arg_slot, nv) }
            .iter()
            .enumerate()
        {
            unsafe {
                *pipe.argvec.add(v) = if asl >= 0 {
                    *u.em.out.add(asl as usize)
                } else {
                    ptr::null_mut()
                };
            }
        }
        pipe.rows_out += u64::from(u.obs.n_active);
        crate::try_status!(unsafe { u_pg_pipe_sink(u.pipe, &u.obs, err) });
        *handled_out = true;
        return SiftStatus::Ok;
    }
    let mut pre_match: [*const u32; UN_STAR_MAX_DIMS] = [ptr::null(); UN_STAR_MAX_DIMS];
    let mut pm = pre_mask;
    while pm != 0 {
        let d = pm.trailing_zeros() as usize;
        pm &= pm - 1;
        let dst = u.parent_match_out[d];
        unsafe { sift_f2rs_unnest_gather_u32(u.parent_match[d], VEC_LEN as u32, u.pidx, m, dst) };
        pre_match[d] = dst;
    }
    let mut any_multi = false;
    let mut bm = dm.dim_mask;
    while bm != 0 {
        let d = bm.trailing_zeros() as usize;
        bm &= bm - 1;
        let has_multi = if dm.dims[d].dim_1key {
            let dd = &mut dm.dims[d];
            unsafe {
                sift_f2rs_unnest_gather_1key(
                    dd.dim_row,
                    dd.dim_multi,
                    dn + 1,
                    dm.codes_out.as_ptr(),
                    m,
                    dd.match_buf.as_mut_ptr(),
                )
            }
        } else {
            unsafe { resolve_2key_matches(u, dm, fact, d, m) }
        };
        if has_multi {
            if !dm.dims[d].dim_1key {
                let asl = dm.dims[d].attr_slot as usize;
                if !dm.fact_need[asl] {
                    unsafe {
                        let _ = gather_fact_col(u, fact, asl, m);
                    }
                }
            }
            any_multi = true;
        } else {
            pre_mask |= 1u32 << d;
            pre_match[d] = dm.dims[d].match_buf.as_ptr();
        }
    }
    if any_multi && u.eused[0] && !dm.need_elem0_sv {
        if !elem0.dict.is_null() {
            bind_elem0_dict(u, dm, elem0, m, elem0_all_valid);
        } else {
            gather_elem0_sv(u, dm, m);
        }
    }
    if pre_mask != 0 {
        unsafe {
            (*u.pipe).pre_mask = pre_mask;
            let mut m2 = pre_mask;
            while m2 != 0 {
                let d = m2.trailing_zeros() as usize;
                m2 &= m2 - 1;
                (*u.pipe).pre_match[d] = pre_match[d];
            }
        }
    }
    let st = if unsafe { sift_rs_pipe_is_pure(u.pipe, ptr::null()) } {
        unsafe { sift_rs_pipe_run_pure(u.pipe, u.em.out.cast(), (&raw mut u.obs).cast()) };
        SiftStatus::Ok
    } else {
        unsafe {
            crate::guard::run_ffi(err, || {
                sift_rs_pipe_run_pg(u.pipe, u.em.out.cast(), (&raw mut u.obs).cast())
            })
        }
    };
    if pre_mask != 0 {
        unsafe { (*u.pipe).pre_mask = 0 };
    }
    crate::try_status!(st);
    *handled_out = true;
    SiftStatus::Ok
}
