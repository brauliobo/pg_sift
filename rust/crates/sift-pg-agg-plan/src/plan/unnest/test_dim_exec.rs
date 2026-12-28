use crate::abi::consts::SSC_STR;
use crate::hooks::{
    SiftRsUnDimFilterOnArgs, agg_class_of_oid, sift_gather_width, sift_rs_un_dim_apply_res,
    sift_rs_un_dim_filter_on, sift_rs_un_dim_pay_vec_type, sift_vec_gather,
};
use crate::plan::abi::star::CSiftStarProbe;
use crate::plan::abi::unnest::{
    CSiftAggPgIn, SAGG_J_INNER_EQUI, SAGG_SRC_ATTR, SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_MAX_COLS,
    SIFT_VEC_ALIGN, SIFT_VEC_PAD, batch_sel_zero, sift_vec_dense, sift_vec_zero, xdim_key_is_col,
};
use crate::plan::star::probe::{
    sift_star_apply, sift_star_gather_bits, sift_star_gather_datum, sift_star_gather_str,
};
use crate::plan::unnest::host::{
    agg_type_native, expr_type, get_base_type, get_typlenbyvalalign, list_len, list_nth,
    mcxt_alloc, mcxt_alloc_aligned, node_inspect, requests,
};
use crate::plan::unnest::host_plan::{
    pgexpr_derive, pgexpr_eval, pgexpr_info, pgexpr_open, pgexpr_renumber, pgexpr_vars, star_dim,
    star_probe, xdim_key_col,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_VEC_WORDS, SVEC_DATUM, SVEC_STRVIEW};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggXDim, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftVxOut};
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftVec};
use sift_vec::VEC_LEN;
#[repr(C)]
struct DimTestPred {
    pg: *mut c_void,
    col: [CSiftAggCol; SIFT_AGG_MAX_COLS],
    attr_slot: [c_int; SIFT_AGG_MAX_COLS],
    gdata: [*mut c_void; SIFT_AGG_MAX_COLS],
    gvalid: [[u64; SIFT_VEC_WORDS]; SIFT_AGG_MAX_COLS],
    pdata: [*mut c_void; SIFT_AGG_MAX_COLS],
    pvalid: [[u64; SIFT_VEC_WORDS]; SIFT_AGG_MAX_COLS],
    typlen: [i16; SIFT_AGG_MAX_COLS],
    typbyval: [bool; SIFT_AGG_MAX_COLS],
    ptype: [u32; SIFT_AGG_MAX_COLS],
}
#[repr(C)]
struct DimTestLookup {
    key_attr_slot: [c_int; SIFT_STAR_MAX_KEYS],
    gdata: [*mut c_void; SIFT_STAR_MAX_KEYS],
    gvalid: [[u64; SIFT_VEC_WORDS]; SIFT_STAR_MAX_KEYS],
    r#match: *mut u32,
    kpg: [*mut c_void; SIFT_STAR_MAX_KEYS],
    kout: [CSiftVxOut; SIFT_STAR_MAX_KEYS],
    krcol: [[c_int; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_gdata: [[*mut c_void; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_gvalid: [[*mut u64; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_pdata: [[*mut c_void; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_pvalid: [[*mut u64; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_ptype: [[u32; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_typlen: [[i16; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_typbyval: [[bool; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    key_pdata: [*mut c_void; SIFT_STAR_MAX_KEYS],
    key_pvalid: [*mut u64; SIFT_STAR_MAX_KEYS],
    key_ptype: [u32; SIFT_STAR_MAX_KEYS],
    key_typlen: [i16; SIFT_STAR_MAX_KEYS],
    key_typbyval: [bool; SIFT_STAR_MAX_KEYS],
    on_pred: *mut DimTestPred,
}
#[repr(C)]
#[derive(Debug)]
pub struct DimTestRes {
    x: *const CSiftAggExt,
    xt_dim: c_int,
    nlookups: c_int,
    lookups: *mut DimTestLookup,
    res: *mut DimTestPred,
    need_main_dim: u32,
    m_match: [*mut u32; SIFT_STAR_MAX_DIMS],
    m_gdata: [[*mut c_void; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    m_gvalid: [[*mut u64; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
}
fn dim_pay_vec_type(typid: u32) -> Result<u32, SiftError> {
    Ok(sift_rs_un_dim_pay_vec_type(
        agg_type_native(typid)?,
        agg_class_of_oid(typid),
    ))
}
fn alloc_dim_pay(
    cx: *mut sift_abi::HostMemCtx,
    typid: u32,
    ptype: &mut u32,
    pdata: &mut *mut sift_abi::PgNode,
    pvalid: Option<&mut *mut u64>,
    typlen: &mut i16,
    typbyval: &mut bool,
) -> Result<(), SiftError> {
    *ptype = dim_pay_vec_type(typid)?;
    let w = sift_gather_width(*ptype);
    *pdata = mcxt_alloc_aligned(cx, VEC_LEN * w + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)?;
    if let Some(pv) = pvalid {
        *pv = mcxt_alloc(cx, SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
    }
    if *ptype == SVEC_DATUM {
        let (len, bv, _) = get_typlenbyvalalign(typid)?;
        *typlen = len;
        *typbyval = bv;
    }
    Ok(())
}
unsafe fn open_pred(
    cx: *mut sift_abi::HostMemCtx,
    x: &CSiftAggExt,
    spec: *const sift_abi::PgList,
    params: *mut sift_abi::handles::ParamListInfoData,
    need_main_dim: &mut u32,
) -> Result<*mut DimTestPred, SiftError> {
    unsafe {
        let pr = mcxt_alloc(cx, size_of::<DimTestPred>(), true)?.cast::<DimTestPred>();
        let ccols = node_inspect(list_nth(spec.cast(), 1)?)?;
        let mut dr = requests::Datum::default();
        dr.i32s[0] = 5;
        dr.u64s[0] = ccols.u64s[0];
        let detoast = dr.execute()?;
        let bptr = detoast.arg0.cast::<u8>();
        let blen = detoast.u32s[0] as usize;
        let nin = (blen / size_of::<CSiftAggCol>()) as c_int;
        let mut pin = [CSiftAggPgIn::default(); SIFT_AGG_MAX_COLS];
        for i in 0..nin as usize {
            ptr::copy_nonoverlapping(
                bptr.add(i * size_of::<CSiftAggCol>()).cast::<CSiftAggCol>(),
                &raw mut (*pr).col[i],
                1,
            );
            (*pr).attr_slot[i] = -1;
            pin[i] = CSiftAggPgIn {
                typid: (*pr).col[i].typid,
                scale: (*pr).col[i].scale,
            };
            if (*pr).col[i].src == SAGG_SRC_ATTR {
                (*pr).gdata[i] = mcxt_alloc_aligned(
                    cx,
                    VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    0,
                )?
                .cast();
            } else if (*pr).col[i].src == SAGG_SRC_DIM {
                if (*pr).col[i].dim < x.nmain {
                    *need_main_dim |= 1u32 << ((*pr).col[i].dim as u32);
                }
                alloc_dim_pay(
                    cx,
                    (*pr).col[i].typid,
                    &mut (*pr).ptype[i],
                    &mut *(&raw mut (*pr).pdata[i]).cast(),
                    None,
                    &mut (*pr).typlen[i],
                    &mut (*pr).typbyval[i],
                )?;
            }
        }
        (*pr).pg = pgexpr_open(
            cx,
            ptr::null_mut(),
            list_nth(spec.cast(), 0)?,
            nin,
            pin.as_ptr(),
        )?
        .cast();
        if !params.is_null() {
            let _ = pgexpr_info((*pr).pg.cast(), params.cast(), 0)?;
        }
        Ok(pr)
    }
}
pub unsafe fn dim_test_open_inner(
    cx: *mut sift_abi::HostMemCtx,
    x_ptr: *const CSiftAggExt,
    xt_dim: c_int,
    nlookups: c_int,
    res: *const sift_abi::PgNode,
    on_list: *const sift_abi::PgList,
    params: *mut sift_abi::PgNode,
) -> Result<*mut DimTestRes, SiftError> {
    unsafe {
        let x = &*x_ptr;
        let dr = mcxt_alloc(cx, size_of::<DimTestRes>(), true)?.cast::<DimTestRes>();
        (*dr).x = x_ptr;
        (*dr).xt_dim = xt_dim;
        (*dr).nlookups = if xt_dim >= 0 { nlookups.max(1) } else { 0 };
        if (*dr).nlookups > 0 {
            (*dr).lookups = mcxt_alloc(
                cx,
                ((*dr).nlookups as usize) * size_of::<DimTestLookup>(),
                true,
            )?
            .cast();
        }
        (*dr).res = open_pred(cx, x, res.cast(), params.cast(), &mut (*dr).need_main_dim)?;
        let on_len = list_len(on_list.cast())?;
        for li in 0..(*dr).nlookups as usize {
            let lk = &mut *(*dr).lookups.add(li);
            let xd = &x.dim[(xt_dim as usize) + li];
            lk.key_attr_slot.fill(-1);
            for c in 0..xd.nkeys as usize {
                if xd.kx[c] > 0 {
                    let ke = list_nth(x.kexpr.cast(), xd.kx[c] - 1)?;
                    let (_, vars) = pgexpr_vars(ke, 1, 0)?;
                    let knin = list_len(vars.cast())?;
                    let mut kpin = [CSiftAggPgIn::default(); SIFT_AGG_MAX_COLS];
                    for j in 0..knin as usize {
                        let vn = node_inspect(list_nth(vars.cast(), j as i32)?)?;
                        let ri = (vn.i32s[1] - 1) as usize;
                        let rc = &x.rcol[ri];
                        lk.krcol[c][j] = ri as c_int;
                        kpin[j] = CSiftAggPgIn {
                            typid: rc.typid,
                            scale: rc.scale,
                        };
                        if rc.src == SAGG_SRC_ATTR {
                            lk.k_gdata[c][j] = mcxt_alloc_aligned(
                                cx,
                                VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                                SIFT_VEC_ALIGN,
                                0,
                            )?
                            .cast();
                            lk.k_gvalid[c][j] =
                                mcxt_alloc(cx, SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
                        } else if rc.src == SAGG_SRC_DIM {
                            if rc.dim < x.nmain {
                                (*dr).need_main_dim |= 1u32 << (rc.dim as u32);
                            }
                            alloc_dim_pay(
                                cx,
                                rc.typid,
                                &mut lk.k_ptype[c][j],
                                &mut *(&raw mut lk.k_pdata[c][j]).cast(),
                                Some(&mut lk.k_pvalid[c][j]),
                                &mut lk.k_typlen[c][j],
                                &mut lk.k_typbyval[c][j],
                            )?;
                        }
                    }
                    let renum = pgexpr_renumber(ke, 1, 0, vars)?;
                    lk.kpg[c] =
                        pgexpr_open(cx, ptr::null_mut(), renum, knin, kpin.as_ptr())?.cast();
                    let rt = get_base_type(expr_type(ke)?)?;
                    let _ = pgexpr_info(lk.kpg[c].cast(), params, rt)?;
                    crate::hooks::sift_vx_out_init(&mut lk.kout[c], cx);
                } else if xd.fsrc[c] == SAGG_SRC_DIM {
                    if xd.fdim[c] < x.nmain {
                        (*dr).need_main_dim |= 1u32 << (xd.fdim[c] as u32);
                    }
                    alloc_dim_pay(
                        cx,
                        xd.ftype[c],
                        &mut lk.key_ptype[c],
                        &mut *(&raw mut lk.key_pdata[c]).cast(),
                        Some(&mut lk.key_pvalid[c]),
                        &mut lk.key_typlen[c],
                        &mut lk.key_typbyval[c],
                    )?;
                }
            }
            lk.r#match = mcxt_alloc(cx, VEC_LEN * size_of::<u32>(), true)?.cast();
            if !on_list.is_null() && (li as i32) < on_len {
                let on_spec = list_nth(on_list.cast(), li as i32)?;
                if !on_spec.is_null() {
                    lk.on_pred = open_pred(
                        cx,
                        x,
                        on_spec.cast(),
                        params.cast(),
                        &mut (*dr).need_main_dim,
                    )?;
                }
            }
        }
        for md in 0..x.nmain as usize {
            if (((*dr).need_main_dim >> md) & 1) != 0 {
                (*dr).m_match[md] = mcxt_alloc(cx, VEC_LEN * size_of::<u32>(), true)?.cast();
                for mk in 0..x.dim[md].nkeys as usize {
                    (*dr).m_gdata[md][mk] = mcxt_alloc_aligned(
                        cx,
                        VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                        SIFT_VEC_ALIGN,
                        0,
                    )?
                    .cast();
                    (*dr).m_gvalid[md][mk] =
                        mcxt_alloc(cx, SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
                }
            }
        }
        Ok(dr)
    }
}
unsafe fn dim_key_slot(
    dim: &CSiftAggXDim,
    key: usize,
    slot: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol) -> c_int>,
    arg: *mut sift_abi::PgNode,
) -> Result<c_int, SiftError> {
    if xdim_key_is_col(dim, key) && dim.fsrc[key] == SAGG_SRC_ATTR {
        let col = xdim_key_col(dim, key as i32)?;
        if let Some(f) = slot {
            return Ok(unsafe { f(arg.cast(), &col) });
        }
    }
    Ok(-1)
}
unsafe fn bind_pred(
    pr: &mut DimTestPred,
    slot: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol) -> c_int>,
    arg: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let (nin, _, _) = pgexpr_info(pr.pg.cast(), ptr::null_mut(), 0)?;
    for i in 0..nin as usize {
        if pr.col[i].src == SAGG_SRC_ATTR
            && let Some(f) = slot
        {
            pr.attr_slot[i] = unsafe { f(arg.cast(), &pr.col[i]) };
        }
    }
    Ok(())
}
pub struct DimTestBindInnerArgs<'a0> {
    pub cx: *mut sift_abi::HostMemCtx,
    pub x_ptr: *const CSiftAggExt,
    pub dr_ptr: *mut DimTestRes,
    pub xt_dim: c_int,
    pub slot: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol) -> c_int>,
    pub arg: *mut sift_abi::PgNode,
    pub rcol_slot: *mut c_int,
    pub main_key_slot: &'a0 mut [[c_int; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
}
impl core::fmt::Debug for DimTestBindInnerArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DimTestBindInnerArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn dim_test_bind_inner(
    DimTestBindInnerArgs {
        cx,
        x_ptr,
        dr_ptr,
        xt_dim,
        slot,
        arg,
        rcol_slot,
        main_key_slot,
    }: DimTestBindInnerArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let x = &*x_ptr;
        let dr = &mut *dr_ptr;
        for li in 0..dr.nlookups as usize {
            let lk = &mut *dr.lookups.add(li);
            let xd = &x.dim[(xt_dim as usize) + li];
            for c in 0..xd.nkeys as usize {
                lk.key_attr_slot[c] = dim_key_slot(xd, c, slot, arg)?;
                if lk.key_attr_slot[c] >= 0 {
                    lk.gdata[c] = mcxt_alloc_aligned(
                        cx,
                        VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                        SIFT_VEC_ALIGN,
                        0,
                    )?
                    .cast();
                }
                if !lk.kpg[c].is_null() {
                    let (knin, _, _) = pgexpr_info(lk.kpg[c].cast(), ptr::null_mut(), 0)?;
                    for j in 0..knin as usize {
                        let ri = lk.krcol[c][j] as usize;
                        if x.rcol[ri].src == SAGG_SRC_ATTR
                            && let Some(f) = slot
                        {
                            *rcol_slot.add(ri) = f(arg.cast(), &x.rcol[ri]);
                        }
                    }
                }
            }
            if !lk.on_pred.is_null() {
                bind_pred(&mut *lk.on_pred, slot, arg)?;
            }
        }
        bind_pred(&mut *dr.res, slot, arg)?;
        for md in 0..x.nmain as usize {
            if ((dr.need_main_dim >> md) & 1) != 0 {
                for c in 0..x.dim[md].nkeys as usize {
                    main_key_slot[md][c] = dim_key_slot(&x.dim[md], c, slot, arg)?;
                }
            }
        }
        Ok(())
    }
}
#[inline]
fn slice_vec(dst: &mut CSiftVec, src: &CSiftVec, at: u32, cnt: u32) {
    unsafe {
        *dst = *src;
        if !dst.data.is_null() {
            dst.data = dst
                .data
                .byte_add(at as usize * sift_gather_width(dst.r#type))
                .cast();
        }
        if !dst.valid.is_null() {
            dst.valid = dst.valid.add((at / 64) as usize);
        }
        dst.len = cnt as u16;
    }
}
struct GatherStarColArgs<'a0> {
    dim: *const CSiftStarDim,
    slot: c_int,
    matches: *const u32,
    cnt: u32,
    ptype: u32,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    pdata: *mut sift_abi::PgNode,
    pvalid: *mut u64,
    out: &'a0 mut CSiftVec,
}
unsafe fn gather_star_col(
    GatherStarColArgs {
        dim,
        slot,
        matches,
        cnt,
        ptype,
        typid,
        typlen,
        typbyval,
        pdata,
        pvalid,
        out,
    }: GatherStarColArgs<'_>,
) {
    *out = sift_vec_dense(pdata.cast(), pvalid, cnt as u16, ptype);
    out.typid = typid;
    out.typlen = typlen;
    out.typbyval = typbyval;
    unsafe {
        if dim.is_null() || ((*dim).nrows == 0 && (*dim).lazy.is_null()) || matches.is_null() {
            ptr::write_bytes(pvalid, 0, SIFT_VEC_WORDS);
            return;
        }
        if ptype == SVEC_STRVIEW {
            sift_star_gather_str(dim, slot, matches, cnt as u16, pdata.cast(), pvalid);
        } else if ptype == SVEC_DATUM && (*dim).shape.pcls[slot as usize] == SSC_STR {
            sift_star_gather_datum(dim, slot, matches, cnt as u16, pdata.cast(), pvalid);
        } else {
            sift_star_gather_bits(dim, slot, matches, cnt as u16, pdata.cast(), pvalid);
        }
    }
}
struct GatherBoundFactColArgs<'a0> {
    slot: c_int,
    msg: &'a0 str,
    out: *mut CSiftVec,
    gvalid: *mut u64,
    gdata: *mut sift_abi::PgNode,
    col: *const CSiftVec,
    idx: *const u32,
    cnt: u32,
}
unsafe fn gather_bound_fact_col(
    GatherBoundFactColArgs {
        slot,
        msg,
        out,
        gvalid,
        gdata,
        col,
        idx,
        cnt,
    }: GatherBoundFactColArgs<'_>,
) -> Result<(), SiftError> {
    if slot < 0 {
        return Err(SiftError::invariant(msg.to_owned()));
    }
    unsafe { sift_vec_gather(out, gvalid, gdata.cast(), col.add(slot as usize), idx, cnt) };
    Ok(())
}
unsafe fn dim_and_match(
    x: &CSiftAggExt,
    dr: &DimTestRes,
    star: *const sift_abi::PgNode,
    mdims: &[*const CSiftStarDim; SIFT_STAR_MAX_DIMS],
    dim: c_int,
) -> Result<(*const CSiftStarDim, *const u32), SiftError> {
    if dim < x.nmain {
        Ok((mdims[dim as usize], dr.m_match[dim as usize]))
    } else {
        let sm = unsafe { (*dr.lookups.add((dim - dr.xt_dim) as usize)).r#match };
        Ok((star_dim(star, dim)?, sm))
    }
}
struct ProbeMainDimsArgs<'a0, 'a1, 'a2, 'a3> {
    x: &'a0 CSiftAggExt,
    star: *const sift_abi::PgNode,
    dr: &'a1 mut DimTestRes,
    main_key_slot: &'a2 [[c_int; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    col: *const CSiftVec,
    idx: *const u32,
    cnt: u32,
    mask: *const u64,
    mdims: &'a3 mut [*const CSiftStarDim; SIFT_STAR_MAX_DIMS],
}
unsafe fn probe_main_dims(
    ProbeMainDimsArgs {
        x,
        star,
        dr,
        main_key_slot,
        col,
        idx,
        cnt,
        mask,
        mdims,
    }: ProbeMainDimsArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        for md in 0..x.nmain as usize {
            mdims[md] = ptr::null();
            if ((dr.need_main_dim >> md) & 1) == 0 {
                continue;
            }
            mdims[md] = star_dim(star, md as i32)?;
            if mdims[md].is_null() || ((*mdims[md]).nrows == 0 && (*mdims[md]).lazy.is_null()) {
                continue;
            }
            let mxd = &x.dim[md];
            let mut mpr = CSiftStarProbe {
                key: [ptr::null(); SIFT_STAR_MAX_KEYS],
                n: cnt as u16,
                active: mask,
            };
            let mut mkv = [sift_vec_zero(); SIFT_STAR_MAX_KEYS];
            for mk in 0..mxd.nkeys as usize {
                gather_bound_fact_col(GatherBoundFactColArgs {
                    slot: main_key_slot[md][mk],
                    msg: "main dim key slot is bound for test_dim probe",
                    out: &mut mkv[mk],
                    gvalid: dr.m_gvalid[md][mk],
                    gdata: dr.m_gdata[md][mk].cast(),
                    col,
                    idx,
                    cnt,
                })?;
                mpr.key[mk] = &raw const mkv[mk];
            }
            star_probe(mdims[md], &mpr, dr.m_match[md])?;
        }
        Ok(())
    }
}
struct EvalPredArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    x: &'a0 CSiftAggExt,
    star: *const sift_abi::PgNode,
    dr: &'a1 DimTestRes,
    pr: &'a2 mut DimTestPred,
    ev: *const CSiftVec,
    col: *const CSiftVec,
    idx: *const u32,
    at: u32,
    cnt: u32,
    mdims: &'a3 [*const CSiftStarDim; SIFT_STAR_MAX_DIMS],
    bs: &'a4 CSiftBatchSel,
}
unsafe fn eval_pred(
    EvalPredArgs {
        x,
        star,
        dr,
        pr,
        ev,
        col,
        idx,
        at,
        cnt,
        mdims,
        bs,
    }: EvalPredArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (nin, _, _) = pgexpr_info(pr.pg.cast(), ptr::null_mut(), 0)?;
        let mut iv = [sift_vec_zero(); SIFT_AGG_MAX_COLS];
        let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
        for i in 0..nin as usize {
            let c = &pr.col[i];
            if c.src == SAGG_SRC_ELEM {
                slice_vec(&mut iv[i], &*ev.add(c.slot as usize), at, cnt);
            } else if c.src == SAGG_SRC_ATTR {
                sift_vec_gather(
                    &mut iv[i],
                    pr.gvalid[i].as_mut_ptr(),
                    pr.gdata[i],
                    col.add(pr.attr_slot[i] as usize),
                    idx,
                    cnt,
                );
            } else {
                let (sd, sm) = dim_and_match(x, dr, star, mdims, c.dim)?;
                gather_star_col(GatherStarColArgs {
                    dim: sd,
                    slot: c.slot,
                    matches: sm,
                    cnt,
                    ptype: pr.ptype[i],
                    typid: c.typid,
                    typlen: pr.typlen[i],
                    typbyval: pr.typbyval[i],
                    pdata: pr.pdata[i].cast(),
                    pvalid: pr.pvalid[i].as_mut_ptr(),
                    out: &mut iv[i],
                });
            }
            inp[i] = &raw const iv[i];
        }
        pgexpr_eval(pr.pg.cast(), inp.as_ptr(), bs)
    }
}
#[repr(C)]
struct DimOnCtx {
    x: *const CSiftAggExt,
    star: *const c_void,
    dr: *const DimTestRes,
    lk: *mut DimTestLookup,
    ev: *const CSiftVec,
    col: *const CSiftVec,
    idx: *const u32,
    at: u32,
    cnt: u32,
    mdims: *const [*const CSiftStarDim; SIFT_STAR_MAX_DIMS],
}
unsafe fn dim_on_pred_cb(
    arg: *mut c_void,
    mask: *const u64,
    isnull_out: *mut *const bool,
    vals_out: *mut *const usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let c = &*arg.cast::<DimOnCtx>();
            let mut obs = batch_sel_zero(c.cnt as u16);
            ptr::copy_nonoverlapping(mask, obs.mask.as_mut_ptr(), c.cnt.div_ceil(64) as usize);
            let on_pred = &mut *(*c.lk).on_pred;
            eval_pred(EvalPredArgs {
                x: &*c.x,
                star: c.star.cast(),
                dr: &*c.dr,
                pr: on_pred,
                ev: c.ev,
                col: c.col,
                idx: c.idx,
                at: c.at,
                cnt: c.cnt,
                mdims: &*c.mdims,
                bs: &obs,
            })?;
            let (_, isnull, vals) = pgexpr_info(on_pred.pg.cast(), ptr::null_mut(), 0)?;
            *isnull_out = isnull;
            *vals_out = vals.cast();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
#[derive(Debug)]
pub struct DimTestEvalInnerArgs<'a0> {
    pub x_ptr: *const CSiftAggExt,
    pub star: *const sift_abi::PgNode,
    pub dr_ptr: *mut DimTestRes,
    pub rcol_slot: *const c_int,
    pub main_key_slot: &'a0 [[c_int; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    pub row_idx: *mut u32,
    pub keep: *mut u64,
    pub ev: *const CSiftVec,
    pub col: *const CSiftVec,
    pub par: *const u32,
    pub row: u32,
    pub lo: u32,
    pub hi: u32,
}
pub unsafe fn dim_test_eval_inner(
    DimTestEvalInnerArgs {
        x_ptr,
        star,
        dr_ptr,
        rcol_slot,
        main_key_slot,
        row_idx,
        keep,
        ev,
        col,
        par,
        row,
        lo,
        hi,
    }: DimTestEvalInnerArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let x = &*x_ptr;
        let dr = &mut *dr_ptr;
        if par.is_null() {
            let n = (hi - lo).min(VEC_LEN as u32) as usize;
            for i in 0..n {
                *row_idx.add(i) = row;
            }
        }
        let mut at = lo - (lo % 64);
        while at < hi {
            let cnt = (hi - at).min(VEC_LEN as u32);
            let words = cnt.div_ceil(64) as usize;
            let idx = if !par.is_null() {
                par.add(at as usize)
            } else {
                row_idx
            };
            let mut bs = batch_sel_zero(cnt as u16);
            for w in 0..words {
                bs.mask[w] = *keep.add((at / 64) as usize + w);
            }
            if at < lo {
                bs.mask[0] &= !0u64 << (lo - at);
            }
            if (cnt & 63) != 0 {
                bs.mask[words - 1] &= (1u64 << (cnt & 63)) - 1;
            }
            let mut any = 0u64;
            for w in 0..words {
                any |= bs.mask[w];
            }
            if any == 0 {
                at += VEC_LEN as u32;
                continue;
            }
            let mut mdims = [ptr::null::<CSiftStarDim>(); SIFT_STAR_MAX_DIMS];
            if dr.need_main_dim != 0 {
                probe_main_dims(ProbeMainDimsArgs {
                    x,
                    star,
                    dr,
                    main_key_slot,
                    col,
                    idx,
                    cnt,
                    mask: bs.mask.as_ptr(),
                    mdims: &mut mdims,
                })?;
            }
            let mut kv = [sift_vec_zero(); SIFT_STAR_MAX_KEYS];
            for li in 0..dr.nlookups as usize {
                let lk = &mut *dr.lookups.add(li);
                let dim_idx = dr.xt_dim + li as c_int;
                let xd = &x.dim[dim_idx as usize];
                let dim = star_dim(star, dim_idx)?;
                if !dim.is_null() && ((*dim).nrows > 0 || !(*dim).lazy.is_null()) {
                    let mut pr = CSiftStarProbe {
                        key: [ptr::null(); SIFT_STAR_MAX_KEYS],
                        n: cnt as u16,
                        active: bs.mask.as_ptr(),
                    };
                    for c in 0..xd.nkeys as usize {
                        if xd.kx[c] > 0 {
                            let (knin, _, _) = pgexpr_info(lk.kpg[c].cast(), ptr::null_mut(), 0)?;
                            let mut kin_v = [sift_vec_zero(); SIFT_AGG_MAX_COLS];
                            let mut kin = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
                            for j in 0..knin as usize {
                                let ri = lk.krcol[c][j] as usize;
                                let rc = &x.rcol[ri];
                                if rc.src == SAGG_SRC_DIM {
                                    let (sd, sm) = dim_and_match(x, dr, star, &mdims, rc.dim)?;
                                    gather_star_col(GatherStarColArgs {
                                        dim: sd,
                                        slot: rc.slot,
                                        matches: sm,
                                        cnt,
                                        ptype: lk.k_ptype[c][j],
                                        typid: rc.typid,
                                        typlen: lk.k_typlen[c][j],
                                        typbyval: lk.k_typbyval[c][j],
                                        pdata: lk.k_pdata[c][j].cast(),
                                        pvalid: lk.k_pvalid[c][j],
                                        out: &mut kin_v[j],
                                    });
                                } else if rc.src == SAGG_SRC_ELEM {
                                    slice_vec(&mut kin_v[j], &*ev.add(rc.slot as usize), at, cnt);
                                } else {
                                    gather_bound_fact_col(GatherBoundFactColArgs {
                                        slot: *rcol_slot.add(ri),
                                        msg: "test_dim kexpr attribute slot is bound",
                                        out: &mut kin_v[j],
                                        gvalid: lk.k_gvalid[c][j],
                                        gdata: lk.k_gdata[c][j].cast(),
                                        col,
                                        idx,
                                        cnt,
                                    })?;
                                }
                                kin[j] = &raw const kin_v[j];
                            }
                            pgexpr_derive(lk.kpg[c].cast(), kin.as_ptr(), &bs, &mut lk.kout[c])?;
                            pr.key[c] = &raw const lk.kout[c].vec;
                            continue;
                        }
                        if xd.fsrc[c] == SAGG_SRC_ELEM {
                            slice_vec(&mut kv[c], &*ev.add(xd.fslot[c] as usize), at, cnt);
                        } else if xd.fsrc[c] == SAGG_SRC_DIM {
                            let fd = xd.fdim[c];
                            let sd = if fd < x.nmain {
                                mdims[fd as usize]
                            } else {
                                star_dim(star, fd)?
                            };
                            let sm = if fd < x.nmain {
                                dr.m_match[fd as usize]
                            } else {
                                (*dr.lookups.add((fd - dr.xt_dim) as usize)).r#match
                            };
                            gather_star_col(GatherStarColArgs {
                                dim: sd,
                                slot: xd.fslot[c],
                                matches: sm,
                                cnt,
                                ptype: lk.key_ptype[c],
                                typid: xd.ftype[c],
                                typlen: lk.key_typlen[c],
                                typbyval: lk.key_typbyval[c],
                                pdata: lk.key_pdata[c].cast(),
                                pvalid: lk.key_pvalid[c],
                                out: &mut kv[c],
                            });
                        } else {
                            let kas = lk.key_attr_slot[c];
                            if kas < 0 || lk.gdata[c].is_null() {
                                return Err(SiftError::invariant(
                                    "test_dim key attribute slot is bound",
                                ));
                            }
                            sift_vec_gather(
                                &mut kv[c],
                                lk.gvalid[c].as_mut_ptr(),
                                lk.gdata[c],
                                col.add(kas as usize),
                                idx,
                                cnt,
                            );
                        }
                        pr.key[c] = &raw const kv[c];
                    }
                    star_probe(dim, &pr, lk.r#match)?;
                    if !lk.on_pred.is_null() {
                        let mut ctx = DimOnCtx {
                            x: x_ptr,
                            star: star.cast(),
                            dr: dr_ptr,
                            lk,
                            ev,
                            col,
                            idx,
                            at,
                            cnt,
                            mdims: &raw const mdims,
                        };
                        crate::guard::call_host(|eb| {
                            sift_rs_un_dim_filter_on(SiftRsUnDimFilterOnArgs {
                                cnt,
                                bs_mask: bs.mask.as_ptr(),
                                matches: lk.r#match,
                                dense: (*dim).dense,
                                next_chain: (*dim).next,
                                dim_nrows: (*dim).nrows,
                                cb_ctx: (&raw mut ctx).cast(),
                                eval_cb: dim_on_pred_cb,
                                err: eb,
                            })
                        })?;
                    }
                    if xd.mode == SAGG_J_INNER_EQUI {
                        any = 0;
                        sift_star_apply(
                            dim,
                            lk.r#match,
                            ptr::null(),
                            cnt as u16,
                            bs.mask.as_mut_ptr(),
                        );
                        for w in 0..words {
                            any |= bs.mask[w];
                            *keep.add((at / 64) as usize + w) &= bs.mask[w];
                        }
                        if any == 0 {
                            break;
                        }
                    }
                } else if xd.mode == SAGG_J_INNER_EQUI {
                    for w in 0..words {
                        *keep.add((at / 64) as usize + w) &= !bs.mask[w];
                    }
                    any = 0;
                    break;
                } else {
                    ptr::write_bytes(lk.r#match, 0, cnt as usize);
                }
            }
            if any == 0 {
                at += VEC_LEN as u32;
                continue;
            }
            let res_pred = &mut *dr.res;
            eval_pred(EvalPredArgs {
                x,
                star,
                dr,
                pr: res_pred,
                ev,
                col,
                idx,
                at,
                cnt,
                mdims: &mdims,
                bs: &bs,
            })?;
            let (_, isnull, vals) = pgexpr_info(res_pred.pg.cast(), ptr::null_mut(), 0)?;
            sift_rs_un_dim_apply_res(keep, at / 64, bs.mask.as_ptr(), cnt, isnull, vals.cast());
            at += VEC_LEN as u32;
        }
        Ok(())
    }
}
