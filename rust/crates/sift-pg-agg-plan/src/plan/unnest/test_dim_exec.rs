use crate::abi::consts::SSC_STR;
use crate::hooks::{
    SiftRsUnDimFilterOnArgs, agg_class_of_oid, gather_rows, sift_gather_width, sift_rs_un_dim_apply_res,
    sift_rs_un_dim_filter_on, sift_rs_un_dim_pay_vec_type,
};
use crate::pg::NodeOpt;
use crate::plan::abi::star::CSiftStarProbe;
use crate::plan::abi::unnest::{
    CSiftAggPgIn, SAGG_J_INNER_EQUI, SAGG_SRC_ATTR, SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_MAX_COLS, SIFT_VEC_ALIGN,
    SIFT_VEC_PAD, batch_sel_zero, sift_vec_zero, xdim_key_is_col,
};
use crate::plan::star::probe::{sift_star_apply, sift_star_gather_bits, sift_star_gather_datum, sift_star_gather_str};
use crate::plan::unnest::host::{
    agg_type_native, expr_type, get_base_type, get_typlenbyvalalign, list_first, list_nth, mcxt_alloc_aligned,
    node_inspect, requests,
};
use crate::plan::unnest::host_plan::{
    pgexpr_derive, pgexpr_eval, pgexpr_info, pgexpr_open, pgexpr_renumber, pgexpr_vars, star_dim, star_probe,
    xdim_key_col,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_VEC_WORDS, SVEC_DATUM, SVEC_STRVIEW};
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggXDim, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftVxOut};
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_vec::VEC_LEN;

fn vx_out_zero() -> CSiftVxOut {
    CSiftVxOut { vec: sift_vec_zero(), data: ptr::null_mut(), valid: [0; SIFT_VEC_WORDS], nan: [0; SIFT_VEC_WORDS] }
}

#[derive(Debug)]
struct DimTestPred {
    pg: *mut PgNode,
    col: [CSiftAggCol; SIFT_AGG_MAX_COLS],
    attr_slot: [c_int; SIFT_AGG_MAX_COLS],
    gdata: [*mut u8; SIFT_AGG_MAX_COLS],
    gvalid: [[u64; SIFT_VEC_WORDS]; SIFT_AGG_MAX_COLS],
    pdata: [*mut u8; SIFT_AGG_MAX_COLS],
    pvalid: [[u64; SIFT_VEC_WORDS]; SIFT_AGG_MAX_COLS],
    typlen: [i16; SIFT_AGG_MAX_COLS],
    typbyval: [bool; SIFT_AGG_MAX_COLS],
    ptype: [u32; SIFT_AGG_MAX_COLS],
}

impl DimTestPred {
    fn new() -> Box<Self> {
        Box::new(Self {
            pg: ptr::null_mut(),
            col: [CSiftAggCol::default(); SIFT_AGG_MAX_COLS],
            attr_slot: [0; SIFT_AGG_MAX_COLS],
            gdata: [ptr::null_mut(); SIFT_AGG_MAX_COLS],
            gvalid: [[0; SIFT_VEC_WORDS]; SIFT_AGG_MAX_COLS],
            pdata: [ptr::null_mut(); SIFT_AGG_MAX_COLS],
            pvalid: [[0; SIFT_VEC_WORDS]; SIFT_AGG_MAX_COLS],
            typlen: [0; SIFT_AGG_MAX_COLS],
            typbyval: [false; SIFT_AGG_MAX_COLS],
            ptype: [0; SIFT_AGG_MAX_COLS],
        })
    }
}

#[derive(Debug)]
struct DimTestLookup {
    key_attr_slot: [c_int; SIFT_STAR_MAX_KEYS],
    gdata: [*mut u8; SIFT_STAR_MAX_KEYS],
    gvalid: [[u64; SIFT_VEC_WORDS]; SIFT_STAR_MAX_KEYS],
    r#match: Vec<u32>,
    kpg: [*mut PgNode; SIFT_STAR_MAX_KEYS],
    kout: [CSiftVxOut; SIFT_STAR_MAX_KEYS],
    krcol: [[c_int; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_gdata: [[*mut u8; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_gvalid: [[Vec<u64>; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_pdata: [[*mut u8; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_pvalid: [[Vec<u64>; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_ptype: [[u32; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_typlen: [[i16; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    k_typbyval: [[bool; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
    key_pdata: [*mut u8; SIFT_STAR_MAX_KEYS],
    key_pvalid: [Vec<u64>; SIFT_STAR_MAX_KEYS],
    key_ptype: [u32; SIFT_STAR_MAX_KEYS],
    key_typlen: [i16; SIFT_STAR_MAX_KEYS],
    key_typbyval: [bool; SIFT_STAR_MAX_KEYS],
    on_pred: Option<Box<DimTestPred>>,
}

impl DimTestLookup {
    fn new() -> Self {
        Self {
            key_attr_slot: [-1; SIFT_STAR_MAX_KEYS],
            gdata: [ptr::null_mut(); SIFT_STAR_MAX_KEYS],
            gvalid: [[0; SIFT_VEC_WORDS]; SIFT_STAR_MAX_KEYS],
            r#match: vec![0u32; VEC_LEN],
            kpg: [ptr::null_mut(); SIFT_STAR_MAX_KEYS],
            kout: core::array::from_fn(|_| vx_out_zero()),
            krcol: [[0; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
            k_gdata: [[ptr::null_mut(); SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
            k_gvalid: core::array::from_fn(|_| core::array::from_fn(|_| Vec::new())),
            k_pdata: [[ptr::null_mut(); SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
            k_pvalid: core::array::from_fn(|_| core::array::from_fn(|_| Vec::new())),
            k_ptype: [[0; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
            k_typlen: [[0; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
            k_typbyval: [[false; SIFT_AGG_MAX_COLS]; SIFT_STAR_MAX_KEYS],
            key_pdata: [ptr::null_mut(); SIFT_STAR_MAX_KEYS],
            key_pvalid: core::array::from_fn(|_| Vec::new()),
            key_ptype: [0; SIFT_STAR_MAX_KEYS],
            key_typlen: [0; SIFT_STAR_MAX_KEYS],
            key_typbyval: [false; SIFT_STAR_MAX_KEYS],
            on_pred: None,
        }
    }
}

#[derive(Debug)]
pub struct DimTestRes {
    xt_dim: c_int,
    lookups: Vec<DimTestLookup>,
    res: Box<DimTestPred>,
    need_main_dim: u32,
    m_match: [Vec<u32>; SIFT_STAR_MAX_DIMS],
    m_gdata: [[*mut u8; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    m_gvalid: [[Vec<u64>; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
}

fn dim_pay_vec_type(typid: u32) -> Result<u32, SiftError> {
    Ok(sift_rs_un_dim_pay_vec_type(agg_type_native(typid)?, agg_class_of_oid(typid)))
}

fn alloc_dim_pay(
    cx: sift_pg_base::pg::McxtRef<'_>,
    typid: u32,
    ptype: &mut u32,
    pdata: &mut *mut u8,
    pvalid: Option<&mut Vec<u64>>,
    typlen: &mut i16,
    typbyval: &mut bool,
) -> Result<(), SiftError> {
    *ptype = dim_pay_vec_type(typid)?;
    let w = sift_gather_width(*ptype);
    *pdata = mcxt_alloc_aligned(Some(cx), VEC_LEN * w + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)?.cast();
    if let Some(pv) = pvalid {
        *pv = vec![0u64; SIFT_VEC_WORDS];
    }
    if *ptype == SVEC_DATUM {
        let (len, bv, _) = get_typlenbyvalalign(typid)?;
        *typlen = len;
        *typbyval = bv;
    }
    Ok(())
}

unsafe fn open_pred(
    cx: sift_pg_base::pg::McxtRef<'_>,
    x: &CSiftAggExt,
    spec: PgListRef<'_, sift_pg_sys::pg::Node>,
    params: Option<PgRef<'_, sift_pg_sys::pg::ParamListInfoData>>,
    need_main_dim: &mut u32,
) -> Result<Box<DimTestPred>, SiftError> {
    let mut pr = DimTestPred::new();
    let ccols = node_inspect(list_nth(spec.as_ptr().cast(), 1)?)?;
    let mut dr = requests::Datum::default();
    dr.i32s[0] = 5;
    dr.u64s[0] = ccols.u64s[0];
    let detoast = dr.execute()?;
    let bptr = detoast.arg0.cast::<u8>();
    let nin = ((detoast.u32s[0] as usize) / size_of::<CSiftAggCol>()) as i32;
    let mut pin = [CSiftAggPgIn::default(); SIFT_AGG_MAX_COLS];
    for i in 0..nin as usize {
        // SAFETY: `bptr` holds `nin` packed `CSiftAggCol` structs from detoasted bytea.
        unsafe {
            sift_pg_base::guard::copy_opt(
                bptr.add(i * size_of::<CSiftAggCol>()).cast::<CSiftAggCol>(),
                &raw mut pr.col[i],
                1,
            );
        }
        pr.attr_slot[i] = -1;
        pin[i] = CSiftAggPgIn { typid: pr.col[i].typid, scale: pr.col[i].scale };
        if pr.col[i].src == SAGG_SRC_ATTR {
            pr.gdata[i] =
                mcxt_alloc_aligned(Some(cx), VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)?
                    .cast();
        } else if pr.col[i].src == SAGG_SRC_DIM {
            if pr.col[i].dim < x.nmain {
                *need_main_dim |= 1u32 << (pr.col[i].dim as u32);
            }
            alloc_dim_pay(
                cx,
                pr.col[i].typid,
                &mut pr.ptype[i],
                &mut pr.pdata[i],
                None,
                &mut pr.typlen[i],
                &mut pr.typbyval[i],
            )?;
        }
    }
    pr.pg = pgexpr_open(cx, list_first(spec.as_ptr().cast())?, &pin[..nin as usize])?;
    if let Some(params) = params {
        let _ = pgexpr_info(pr.pg, params.as_ptr().cast(), 0)?;
    }
    Ok(pr)
}

pub unsafe fn dim_test_open_inner(
    cx: sift_pg_base::pg::McxtRef<'_>,
    x: &CSiftAggExt,
    xt_dim: c_int,
    nlookups: c_int,
    res: NodeOpt<'_>,
    on_list: PgListRef<'_, sift_pg_sys::pg::Node>,
    params: NodeOpt<'_>,
) -> Result<DimTestRes, SiftError> {
    // SAFETY: caller provides live PG handles `cx`, `x`, `res`, `on_list`, and `params`.
    unsafe {
        let nlookups = if xt_dim >= 0 { nlookups.max(1) as usize } else { 0 };
        let mut need_main_dim = 0u32;
        let res_pred = open_pred(
            cx,
            x,
            PgListRef::from_raw(res.as_ptr().cast()),
            PgRef::from_raw(params.as_ptr().cast()),
            &mut need_main_dim,
        )?;
        let mut on_specs = crate::plan::node::pg_list_ptrs(on_list.as_ptr().cast());
        let mut lookups = Vec::with_capacity(nlookups);
        for li in 0..nlookups {
            let mut lk = DimTestLookup::new();
            let xd = &x.dim[(xt_dim as usize) + li];
            for c in 0..xd.nkeys as usize {
                if xd.kx[c] > 0 {
                    let ke = list_nth(x.kexpr.cast(), xd.kx[c] - 1)?;
                    let (_, vars) = pgexpr_vars(PgRef::from_raw(ke), 1, 0)?;
                    let vars_iter = crate::plan::unnest::host::list_ptrs(vars.cast());
                    let knin = vars_iter.len() as i32;
                    let mut kpin = [CSiftAggPgIn::default(); SIFT_AGG_MAX_COLS];
                    for (j, var) in vars_iter.enumerate() {
                        let vn = node_inspect(var)?;
                        let ri = (vn.i32s[1] - 1) as usize;
                        let rc = &x.rcol[ri];
                        lk.krcol[c][j] = ri as c_int;
                        kpin[j] = CSiftAggPgIn { typid: rc.typid, scale: rc.scale };
                        if rc.src == SAGG_SRC_ATTR {
                            lk.k_gdata[c][j] = mcxt_alloc_aligned(
                                Some(cx),
                                VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                                SIFT_VEC_ALIGN,
                                0,
                            )?
                            .cast();
                            lk.k_gvalid[c][j] = vec![0u64; SIFT_VEC_WORDS];
                        } else if rc.src == SAGG_SRC_DIM {
                            if rc.dim < x.nmain {
                                need_main_dim |= 1u32 << (rc.dim as u32);
                            }
                            alloc_dim_pay(
                                cx,
                                rc.typid,
                                &mut lk.k_ptype[c][j],
                                &mut lk.k_pdata[c][j],
                                Some(&mut lk.k_pvalid[c][j]),
                                &mut lk.k_typlen[c][j],
                                &mut lk.k_typbyval[c][j],
                            )?;
                        }
                    }
                    let renum = pgexpr_renumber(PgRef::from_raw(ke), 1, 0, PgRef::from_raw(vars))?;
                    lk.kpg[c] = pgexpr_open(cx, renum, &kpin[..knin as usize])?;
                    let rt = get_base_type(expr_type(ke)?)?;
                    let _ = pgexpr_info(lk.kpg[c], params.as_ptr(), rt)?;
                    crate::hooks::sift_vx_out_init(&mut lk.kout[c], cx.as_ptr());
                } else if xd.fsrc[c] == SAGG_SRC_DIM {
                    if xd.fdim[c] < x.nmain {
                        need_main_dim |= 1u32 << (xd.fdim[c] as u32);
                    }
                    alloc_dim_pay(
                        cx,
                        xd.ftype[c],
                        &mut lk.key_ptype[c],
                        &mut lk.key_pdata[c],
                        Some(&mut lk.key_pvalid[c]),
                        &mut lk.key_typlen[c],
                        &mut lk.key_typbyval[c],
                    )?;
                }
            }
            if let Some(on_spec) = on_specs.next().filter(|p| !p.is_null()) {
                lk.on_pred = Some(open_pred(
                    cx,
                    x,
                    PgListRef::from_raw(on_spec.cast()),
                    PgRef::from_raw(params.as_ptr().cast()),
                    &mut need_main_dim,
                )?);
            }
            lookups.push(lk);
        }
        let mut m_match: [Vec<u32>; SIFT_STAR_MAX_DIMS] = core::array::from_fn(|_| Vec::new());
        let mut m_gdata = [[ptr::null_mut(); SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS];
        let mut m_gvalid: [[Vec<u64>; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS] =
            core::array::from_fn(|_| core::array::from_fn(|_| Vec::new()));
        for md in 0..x.nmain as usize {
            if ((need_main_dim >> md) & 1) != 0 {
                m_match[md] = vec![0u32; VEC_LEN];
                for mk in 0..x.dim[md].nkeys as usize {
                    m_gdata[md][mk] = mcxt_alloc_aligned(
                        Some(cx),
                        VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                        SIFT_VEC_ALIGN,
                        0,
                    )?
                    .cast();
                    m_gvalid[md][mk] = vec![0u64; SIFT_VEC_WORDS];
                }
            }
        }
        Ok(DimTestRes { xt_dim, lookups, res: res_pred, need_main_dim, m_match, m_gdata, m_gvalid })
    }
}

unsafe fn dim_key_slot(
    dim: &CSiftAggXDim,
    key: usize,
    slot: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol) -> c_int>,
    arg: NodeOpt<'_>,
) -> Result<c_int, SiftError> {
    if xdim_key_is_col(dim, key) && dim.fsrc[key] == SAGG_SRC_ATTR {
        let col = xdim_key_col(dim, key as i32)?;
        if let Some(f) = slot {
            // SAFETY: caller provides a valid `slot` callback and `arg`.
            return Ok(unsafe { f(arg.as_ptr().cast(), &col) });
        }
    }
    Ok(-1)
}

unsafe fn bind_pred(
    pr: &mut DimTestPred,
    slot: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol) -> c_int>,
    arg: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let (nin, _, _) = pgexpr_info(pr.pg, ptr::null_mut(), 0)?;
    for i in 0..nin as usize {
        if pr.col[i].src == SAGG_SRC_ATTR
            && let Some(f) = slot
        {
            // SAFETY: caller provides a valid `slot` callback and `arg`.
            pr.attr_slot[i] = unsafe { f(arg.as_ptr().cast(), &pr.col[i]) };
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn dim_test_bind_inner(
    cx: sift_pg_base::pg::McxtRef<'_>,
    x: &CSiftAggExt,
    dr: &mut DimTestRes,
    xt_dim: c_int,
    slot: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol) -> c_int>,
    arg: NodeOpt<'_>,
    rcol_slot: &mut [c_int],
    main_key_slot: &mut [[c_int; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
) -> Result<(), SiftError> {
    // SAFETY: caller provides live `cx`, `x`, and valid `slot`/`arg` callback pair.
    unsafe {
        for (li, lk) in dr.lookups.iter_mut().enumerate() {
            let xd = &x.dim[(xt_dim as usize) + li];
            for c in 0..xd.nkeys as usize {
                lk.key_attr_slot[c] = dim_key_slot(xd, c, slot, arg)?;
                if lk.key_attr_slot[c] >= 0 {
                    lk.gdata[c] = mcxt_alloc_aligned(
                        Some(cx),
                        VEC_LEN * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                        SIFT_VEC_ALIGN,
                        0,
                    )?
                    .cast();
                }
                if !lk.kpg[c].is_null() {
                    let (knin, _, _) = pgexpr_info(lk.kpg[c], ptr::null_mut(), 0)?;
                    for j in 0..knin as usize {
                        let ri = lk.krcol[c][j] as usize;
                        if x.rcol[ri].src == SAGG_SRC_ATTR
                            && let Some(f) = slot
                        {
                            rcol_slot[ri] = f(arg.as_ptr().cast(), &x.rcol[ri]);
                        }
                    }
                }
            }
            if let Some(on_pred) = lk.on_pred.as_mut() {
                bind_pred(on_pred, slot, arg)?;
            }
        }
        bind_pred(&mut dr.res, slot, arg)?;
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
unsafe fn slice_vec(dst: &mut CSiftVec, src: &CSiftVec, at: u32, cnt: u32) -> Result<(), SiftError> {
    // SAFETY: caller ensures `src` buffers cover `[at..at + cnt)`.
    unsafe {
        let mut parts = src.parts();
        if !parts.data.is_null() {
            parts.data = parts.data.byte_add(at as usize * sift_gather_width(parts.r#type)).cast();
        }
        if !parts.valid.is_null() {
            parts.valid = parts.valid.add((at / 64) as usize);
        }
        parts.len = cnt as u16;
        *dst = CSiftVec::from_parts(parts)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn gather_star_col(
    dim: *const CSiftStarDim,
    slot: c_int,
    matches: &[u32],
    cnt: u32,
    ptype: u32,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    pdata: NodeOpt<'_>,
    pvalid: &mut [u64],
    out: &mut CSiftVec,
) -> Result<(), SiftError> {
    unsafe {
        *out = CSiftVec::from_parts(CSiftVecParts {
            data: pdata.as_ptr().cast(),
            valid: pvalid.as_mut_ptr(),
            len: cnt as u16,
            r#type: ptype,
            dense: true,
            typid,
            typlen,
            typbyval,
            ..Default::default()
        })?;
        if dim.is_null() || ((*dim).nrows == 0 && (*dim).lazy.is_null()) || matches.is_empty() {
            let fill_len = SIFT_VEC_WORDS.min(pvalid.len());
            pvalid[..fill_len].fill(0);
            return Ok(());
        }
        if ptype == SVEC_STRVIEW {
            sift_star_gather_str(
                &*dim,
                slot,
                &matches[..cnt as usize],
                crate::guard::opt_slice_mut(pdata.as_ptr().cast(), cnt as usize),
                pvalid,
            );
        } else if ptype == SVEC_DATUM && (*dim).shape.pcls[slot as usize] == SSC_STR {
            sift_star_gather_datum(
                &*dim,
                slot,
                &matches[..cnt as usize],
                crate::guard::opt_slice_mut(pdata.as_ptr().cast(), cnt as usize),
                pvalid,
            );
        } else {
            sift_star_gather_bits(
                &*dim,
                slot,
                &matches[..cnt as usize],
                crate::guard::opt_slice_mut(pdata.as_ptr().cast(), cnt as usize),
                pvalid,
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn gather_bound_fact_col(
    slot: c_int,
    msg: &str,
    out: &mut CSiftVec,
    gvalid: &mut [u64],
    gdata: NodeOpt<'_>,
    col: *const CSiftVec,
    idx: *const u32,
    cnt: u32,
) -> Result<(), SiftError> {
    if slot < 0 {
        return Err(SiftError::invariant(msg.to_owned()));
    }
    // SAFETY: `slot >= 0`, `col` holds `slot + 1` vectors, `gdata`/`gvalid`/`idx` are valid for `cnt`.
    unsafe {
        gather_rows(
            (&raw mut *out).cast::<core::mem::MaybeUninit<_>>().as_mut(),
            gvalid.as_mut_ptr().cast::<[_; _]>().as_mut(),
            sift_pg_base::pg::borrow::PgRef::from_raw(gdata.as_ptr().cast()),
            col.add(slot as usize).as_ref(),
            sift_pg_base::guard::opt_slice(idx, sift_pg_agg_exec::gather::gather_len(cnt)?),
            cnt,
        )?
    };
    Ok(())
}

fn dim_and_match<'a>(
    x: &CSiftAggExt,
    dr: &'a DimTestRes,
    star: NodeOpt<'_>,
    mdims: &[*const CSiftStarDim; SIFT_STAR_MAX_DIMS],
    dim: c_int,
) -> Result<(*const CSiftStarDim, &'a [u32]), SiftError> {
    if dim < x.nmain {
        Ok((mdims[dim as usize], &dr.m_match[dim as usize]))
    } else {
        Ok((star_dim(star, dim)?, &dr.lookups[(dim - dr.xt_dim) as usize].r#match))
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn probe_main_dims(
    x: &CSiftAggExt,
    star: NodeOpt<'_>,
    dr: &mut DimTestRes,
    main_key_slot: &[[c_int; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    col: *const CSiftVec,
    idx: *const u32,
    cnt: u32,
    mask: *const u64,
    mdims: &mut [*const CSiftStarDim; SIFT_STAR_MAX_DIMS],
) -> Result<(), SiftError> {
    // SAFETY: `star`, `col`, `idx`, `mask`, and `dr.m_gdata` are live for `cnt` rows.
    unsafe {
        for md in 0..x.nmain as usize {
            mdims[md] = ptr::null();
            if ((dr.need_main_dim >> md) & 1) == 0 {
                continue;
            }
            mdims[md] = star_dim(star, md as i32)?;
            if mdims[md].as_ref().is_none_or(|d| d.nrows == 0 && d.lazy.is_null()) {
                continue;
            }
            let mxd = &x.dim[md];
            let mut mpr = CSiftStarProbe { key: [ptr::null(); SIFT_STAR_MAX_KEYS], n: cnt as u16, active: mask };
            let mut mkv = [sift_vec_zero(); SIFT_STAR_MAX_KEYS];
            for mk in 0..mxd.nkeys as usize {
                gather_bound_fact_col(
                    main_key_slot[md][mk],
                    "main dim key slot is bound for test_dim probe",
                    &mut mkv[mk],
                    &mut dr.m_gvalid[md][mk],
                    PgRef::from_raw(dr.m_gdata[md][mk].cast()),
                    col,
                    idx,
                    cnt,
                )?;
                mpr.key[mk] = &raw const mkv[mk];
            }
            star_probe(mdims[md], &mpr, dr.m_match[md].as_mut_ptr())?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn eval_pred(
    x: &CSiftAggExt,
    star: NodeOpt<'_>,
    dr: &DimTestRes,
    pr: &mut DimTestPred,
    ev: *const CSiftVec,
    col: *const CSiftVec,
    idx: *const u32,
    at: u32,
    cnt: u32,
    mdims: &[*const CSiftStarDim; SIFT_STAR_MAX_DIMS],
    bs: &CSiftBatchSel,
) -> Result<(), SiftError> {
    // SAFETY: `pr.pg`, `ev`, `col`, `idx`, and `mdims` are valid for `[at..at + cnt)`.
    unsafe {
        let (nin, _, _) = pgexpr_info(pr.pg, ptr::null_mut(), 0)?;
        let mut iv = [sift_vec_zero(); SIFT_AGG_MAX_COLS];
        let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
        for i in 0..nin as usize {
            let c = &pr.col[i];
            if c.src == SAGG_SRC_ELEM {
                slice_vec(&mut iv[i], &crate::guard::opt_slice(ev, c.slot as usize + 1)[c.slot as usize], at, cnt)?;
            } else if c.src == SAGG_SRC_ATTR {
                gather_rows(
                    (&raw mut iv[i]).cast::<core::mem::MaybeUninit<_>>().as_mut(),
                    pr.gvalid[i].as_mut_ptr().cast::<[_; _]>().as_mut(),
                    sift_pg_base::pg::borrow::PgRef::from_raw(pr.gdata[i].cast()),
                    col.add(pr.attr_slot[i] as usize).as_ref(),
                    sift_pg_base::guard::opt_slice(idx, sift_pg_agg_exec::gather::gather_len(cnt)?),
                    cnt,
                )?;
            } else {
                let (sd, sm) = dim_and_match(x, dr, star, mdims, c.dim)?;
                gather_star_col(
                    sd,
                    c.slot,
                    sm,
                    cnt,
                    pr.ptype[i],
                    c.typid,
                    pr.typlen[i],
                    pr.typbyval[i],
                    PgRef::from_raw(pr.pdata[i].cast()),
                    &mut pr.pvalid[i],
                    &mut iv[i],
                )?;
            }
            inp[i] = &raw const iv[i];
        }
        pgexpr_eval(PgRef::from_raw(pr.pg), &inp, bs)
    }
}

struct DimOnCtx<'a> {
    x: &'a CSiftAggExt,
    star: *const PgNode,
    dr: &'a DimTestRes,
    on_pred: &'a mut DimTestPred,
    ev: *const CSiftVec,
    col: *const CSiftVec,
    idx: *const u32,
    at: u32,
    cnt: u32,
    mdims: &'a [*const CSiftStarDim; SIFT_STAR_MAX_DIMS],
}

unsafe fn dim_on_pred_cb(
    arg: *mut c_void,
    mask: *const u64,
    isnull_out: *mut *const bool,
    vals_out: *mut *const usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `dim_test_eval_inner` passes `&mut DimOnCtx` live for the duration of `sift_rs_un_dim_filter_on`.
    unsafe {
        crate::guard::run_ffi(err, || {
            let c = &mut *arg.cast::<DimOnCtx<'_>>();
            let mut obs = batch_sel_zero(c.cnt as u16);
            sift_pg_base::guard::copy_opt(mask, obs.mask.as_mut_ptr(), c.cnt.div_ceil(64) as usize);
            eval_pred(c.x, PgRef::from_raw(c.star), c.dr, c.on_pred, c.ev, c.col, c.idx, c.at, c.cnt, c.mdims, &obs)?;
            let (_, isnull, vals) = pgexpr_info(c.on_pred.pg, ptr::null_mut(), 0)?;
            *isnull_out = isnull;
            *vals_out = vals.cast();
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn dim_test_eval_inner(
    x: &CSiftAggExt,
    star: NodeOpt<'_>,
    dr: &mut DimTestRes,
    rcol_slot: &[c_int],
    main_key_slot: &[[c_int; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    row_idx: &mut [u32],
    keep: *mut u64,
    ev: *const CSiftVec,
    col: *const CSiftVec,
    par: *const u32,
    row: u32,
    lo: u32,
    hi: u32,
) -> Result<(), SiftError> {
    // SAFETY: caller provides live `x`, `star`, `keep`, `ev`, `col`, and optional `par`.
    unsafe {
        if par.is_null() {
            let n = (hi - lo).min(VEC_LEN as u32) as usize;
            row_idx[..n].fill(row);
        }
        for at in ((lo - (lo % 64))..hi).step_by(VEC_LEN) {
            let cnt = (hi - at).min(VEC_LEN as u32);
            let words = cnt.div_ceil(64) as usize;
            let idx = if !par.is_null() { par.add(at as usize) } else { row_idx.as_ptr() };
            let mut bs = batch_sel_zero(cnt as u16);
            let mask = keep.add((at / 64) as usize);
            bs.mask[..words].copy_from_slice(crate::guard::opt_slice(mask, words));
            if at < lo {
                bs.mask[0] &= !0u64 << (lo - at);
            }
            if (cnt & 63) != 0 {
                bs.mask[words - 1] &= (1u64 << (cnt & 63)) - 1;
            }
            let mut any = bs.mask[..words].iter().fold(0u64, |acc, &w| acc | w);
            if any == 0 {
                continue;
            }
            let mut mdims = [ptr::null::<CSiftStarDim>(); SIFT_STAR_MAX_DIMS];
            if dr.need_main_dim != 0 {
                probe_main_dims(x, star, dr, main_key_slot, col, idx, cnt, bs.mask.as_ptr(), &mut mdims)?;
            }
            let mut kv = [sift_vec_zero(); SIFT_STAR_MAX_KEYS];
            for li in 0..dr.lookups.len() {
                let dim_idx = dr.xt_dim + li as c_int;
                let xd = &x.dim[dim_idx as usize];
                let dim = star_dim(star, dim_idx)?;
                if dim.as_ref().is_some_and(|d| d.nrows > 0 || !d.lazy.is_null()) {
                    let (prior, current) = dr.lookups.split_at_mut(li);
                    let lk = &mut current[0];
                    let mut pr = CSiftStarProbe {
                        key: [ptr::null(); SIFT_STAR_MAX_KEYS],
                        n: cnt as u16,
                        active: bs.mask.as_ptr(),
                    };
                    for c in 0..xd.nkeys as usize {
                        if xd.kx[c] > 0 {
                            let (knin, _, _) = pgexpr_info(lk.kpg[c], ptr::null_mut(), 0)?;
                            let mut kin_v = [sift_vec_zero(); SIFT_AGG_MAX_COLS];
                            let mut kin = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
                            for j in 0..knin as usize {
                                let ri = lk.krcol[c][j] as usize;
                                let rc = &x.rcol[ri];
                                if rc.src == SAGG_SRC_DIM {
                                    let sd =
                                        if rc.dim < x.nmain { mdims[rc.dim as usize] } else { star_dim(star, rc.dim)? };
                                    let sm: &[u32] = if rc.dim < x.nmain {
                                        &dr.m_match[rc.dim as usize]
                                    } else {
                                        &prior[(rc.dim - dr.xt_dim) as usize].r#match
                                    };
                                    gather_star_col(
                                        sd,
                                        rc.slot,
                                        sm,
                                        cnt,
                                        lk.k_ptype[c][j],
                                        rc.typid,
                                        lk.k_typlen[c][j],
                                        lk.k_typbyval[c][j],
                                        PgRef::from_raw(lk.k_pdata[c][j].cast()),
                                        &mut lk.k_pvalid[c][j],
                                        &mut kin_v[j],
                                    )?;
                                } else if rc.src == SAGG_SRC_ELEM {
                                    slice_vec(
                                        &mut kin_v[j],
                                        &crate::guard::opt_slice(ev, rc.slot as usize + 1)[rc.slot as usize],
                                        at,
                                        cnt,
                                    )?;
                                } else {
                                    gather_bound_fact_col(
                                        rcol_slot[ri],
                                        "test_dim kexpr attribute slot is bound",
                                        &mut kin_v[j],
                                        &mut lk.k_gvalid[c][j],
                                        PgRef::from_raw(lk.k_gdata[c][j].cast()),
                                        col,
                                        idx,
                                        cnt,
                                    )?;
                                }
                                kin[j] = &raw const kin_v[j];
                            }
                            pgexpr_derive(PgRef::from_raw(lk.kpg[c]), &kin, &bs, &mut lk.kout[c])?;
                            pr.key[c] = &raw const lk.kout[c].vec;
                            continue;
                        }
                        if xd.fsrc[c] == SAGG_SRC_ELEM {
                            slice_vec(
                                &mut kv[c],
                                &crate::guard::opt_slice(ev, xd.fslot[c] as usize + 1)[xd.fslot[c] as usize],
                                at,
                                cnt,
                            )?;
                        } else if xd.fsrc[c] == SAGG_SRC_DIM {
                            let fd = xd.fdim[c];
                            let sd = if fd < x.nmain { mdims[fd as usize] } else { star_dim(star, fd)? };
                            let sm: &[u32] = if fd < x.nmain {
                                &dr.m_match[fd as usize]
                            } else {
                                &prior[(fd - dr.xt_dim) as usize].r#match
                            };
                            gather_star_col(
                                sd,
                                xd.fslot[c],
                                sm,
                                cnt,
                                lk.key_ptype[c],
                                xd.ftype[c],
                                lk.key_typlen[c],
                                lk.key_typbyval[c],
                                PgRef::from_raw(lk.key_pdata[c].cast()),
                                &mut lk.key_pvalid[c],
                                &mut kv[c],
                            )?;
                        } else {
                            let kas = lk.key_attr_slot[c];
                            if kas < 0 || lk.gdata[c].is_null() {
                                return Err(SiftError::invariant("test_dim key attribute slot is bound"));
                            }
                            gather_rows(
                                (&raw mut kv[c]).cast::<core::mem::MaybeUninit<_>>().as_mut(),
                                lk.gvalid[c].as_mut_ptr().cast::<[_; _]>().as_mut(),
                                sift_pg_base::pg::borrow::PgRef::from_raw(lk.gdata[c].cast()),
                                col.add(kas as usize).as_ref(),
                                sift_pg_base::guard::opt_slice(idx, sift_pg_agg_exec::gather::gather_len(cnt)?),
                                cnt,
                            )?;
                        }
                        pr.key[c] = &raw const kv[c];
                    }
                    star_probe(dim, &pr, lk.r#match.as_mut_ptr())?;
                    if let Some(mut on_pred) = lk.on_pred.take() {
                        let matches_ptr = dr.lookups[li].r#match.as_mut_ptr();
                        let filter_res = {
                            let mut ctx = DimOnCtx {
                                x,
                                star: star.as_ptr(),
                                dr,
                                on_pred: &mut on_pred,
                                ev,
                                col,
                                idx,
                                at,
                                cnt,
                                mdims: &mdims,
                            };
                            crate::guard::call_host(|eb| {
                                sift_rs_un_dim_filter_on(SiftRsUnDimFilterOnArgs {
                                    cnt,
                                    bs_mask: bs.mask.as_ptr(),
                                    matches: matches_ptr,
                                    dense: (*dim).dense,
                                    next_chain: (*dim).next,
                                    dim_nrows: (*dim).nrows,
                                    cb_ctx: (&raw mut ctx).cast(),
                                    eval_cb: dim_on_pred_cb,
                                    err: eb,
                                })
                            })
                        };
                        dr.lookups[li].on_pred = Some(on_pred);
                        filter_res?;
                    }
                    if xd.mode == SAGG_J_INNER_EQUI {
                        any = 0;
                        sift_star_apply((&*dim).shape.mode, &dr.lookups[li].r#match[..cnt as usize], &mut bs.mask);
                        let mask_s = crate::guard::opt_slice_mut(mask, words);
                        for w in 0..words {
                            any |= bs.mask[w];
                            mask_s[w] &= bs.mask[w];
                        }
                        if any == 0 {
                            break;
                        }
                    }
                } else if xd.mode == SAGG_J_INNER_EQUI {
                    let mask_s = crate::guard::opt_slice_mut(mask, words);
                    for w in 0..words {
                        mask_s[w] &= !bs.mask[w];
                    }
                    any = 0;
                    break;
                } else {
                    dr.lookups[li].r#match[..cnt as usize].fill(0);
                }
            }
            if any == 0 {
                continue;
            }
            let mut res_pred = core::mem::replace(&mut dr.res, DimTestPred::new());
            let eval_res = eval_pred(x, star, dr, &mut res_pred, ev, col, idx, at, cnt, &mdims, &bs);
            dr.res = res_pred;
            eval_res?;
            let (_, isnull, vals) = pgexpr_info(dr.res.pg, ptr::null_mut(), 0)?;
            sift_rs_un_dim_apply_res(keep, at / 64, bs.mask.as_ptr(), cnt, isnull, vals.cast());
        }
        Ok(())
    }
}
