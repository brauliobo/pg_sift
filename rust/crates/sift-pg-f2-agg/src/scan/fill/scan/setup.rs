use crate::common::call_eb;
use crate::consts::{SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_JVIRT_VATT, SIFT_COL_ARRLEN_LANES};
pub(crate) use crate::consts::{SIFT_AGG_MAX_COLS, SIFT_COL_MAX_LANES, SVD_PG_EXPR};
use crate::scan::fill::array::ScanArray;
use crate::scan::fill::member::{member_end_impl, member_new_impl};
use crate::scan::fill::opt_ptr;
use crate::scan::fill::pg_scan::{
    get_typlenbyval_pg, mcxt_create_exact_rs, sift_f2agg_mcxt_create, sift_pg_scan_rel_meta,
};
use crate::scan::fill::scan::filter::filter_proof_setup_impl;
use crate::scan::fill::scan::pipe_setup::{planned_col_slots, setup_derived, setup_pipe};
use crate::scan::fill::{
    AGG_DCAP_GROUP, CAggBin, CAggCol, CAggScan, SIFT_AGG_SCORE_ATTNO, SIFT_VEC_ALIGN, SIFT_VEC_PAD, ScanSchema,
    cols_setup_impl,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_DATUM, SAGG_COUNT_DISTINCT};
use sift_abi::col::{SIFT_COLD_SHAPE, SIFT_COLS_F8, SIFT_COLT_VARLENA};
use sift_abi::pg::{BPCHAROID, BYTEAOID, INT8OID, JSONBOID, NAMEOID, TEXTOID, VARCHAROID};
use sift_f2_agg::scan::fill_engine::{SAGG_STAGE_ARG, SAGG_STAGE_JOIN};
use sift_f2_agg::scan::plan::{AGG_DCAP_BLOCK, AGG_DCAP_FILTER, leaf_json_tag, vec_dict_cap};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::common::vec_takes_nan;
use sift_pg_agg_exec::compat::agg1_exec_ffi::agg_class_of_oid;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::topn_rows::sift_agg_rows_code_key;
use sift_pg_agg_exec::expr_str::{CSiftAggCol, CSiftAggDerive};
pub(crate) use sift_pg_agg_exec::shared::plan::consts::SVD_NUM_EXPR;
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInCol;
use sift_pg_agg_plan::plan::node::pipe::exports::{sift_agg_pipe_dim_slot, sift_agg_vec_col};
pub(crate) use sift_pg_base::abi::SAGG_SRC_ATTR;
use sift_pg_base::abi::consts::SIFT_AGG_SCALE_DATUM;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mem::{alloc_typed, palloc_aligned_in_checked};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_pg_f2_storage::storage::leaf;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) const SIZEOF_SIFT_I256: usize = 32;
pub(crate) struct SyncVec(pub CSiftVec);
unsafe impl Sync for SyncVec {}
pub(crate) static NO_VEC: SyncVec = SyncVec(CSiftVec::empty_typed(0));
#[inline]
pub(crate) unsafe fn sift_agg_xdim_key_col(xd: *const sift_abi::handles::SiftAggXDim, k: c_int) -> CSiftAggCol {
    unsafe { sift_pg_agg_plan::ile::host_spec::sift_agg_xdim_key_col(xd.cast(), k) }
}
#[inline]
pub(crate) unsafe fn sift_agg_derive_vec_type(spec: *const CSiftAggSpec, d: *const CSiftAggDerive) -> u32 {
    unsafe { sift_pg_agg_plan::plan::s1::exports::sift_agg_derive_vec_type(spec.cast(), d.cast()) }
}
#[inline]
pub(crate) fn sift_agg_spec_pg_inputs(spec: &CSiftAggSpec) -> c_int {
    sift_pg_agg_plan::plan::s1::exports::sift_agg_spec_pg_inputs(spec)
}
pub(crate) use sift_pg_f2_scope::scope::unnest::run::host::sift_agg_key_takes_nan;
#[inline]
pub(crate) const fn agg_col_class(c: &CSiftAggCol) -> u32 {
    if c.scale == SIFT_AGG_SCALE_DATUM || c.typid == JSONBOID { SAGG_C_DATUM } else { agg_class_of_oid(c.typid) }
}
#[inline]
pub(crate) const fn f2_type_bare_bytes(typid: u32) -> bool {
    matches!(typid, TEXTOID | VARCHAROID | BPCHAROID | BYTEAOID | NAMEOID)
}
#[inline]
pub(crate) const fn col_def_value_lanes(d: &SiftColDef) -> c_int {
    let arrlen_head =
        d.col_type == SIFT_COLT_VARLENA && d.lanes == SIFT_COL_ARRLEN_LANES && (d.flags & SIFT_COLD_SHAPE) == 0;
    if arrlen_head || (d.flags & SIFT_COLD_SHAPE) != 0 || d.lanes < 2 { 1 } else { d.lanes as c_int }
}
#[inline]
const fn reads_fact(c: &CSiftAggCol) -> bool {
    c.src != SAGG_SRC_DIM && c.src != SAGG_SRC_ELEM
}
#[inline]
pub(crate) fn spec_distinct(spec: &CSiftAggSpec) -> bool {
    (&*spec.calls).iter().any(|a| a.kind == SAGG_COUNT_DISTINCT)
}
#[inline]
unsafe fn sourceless(s: &CAggScan<'_>, c: &CSiftAggCol) -> Result<bool, SiftError> {
    if c.derive <= 0 {
        return Ok(false);
    }
    let mut matched = false;
    unsafe {
        let spec = &*s.spec;
        pg_try(|eb| {
            leaf::preaggregate::agg_pgexpr_sourceless(
                crate::common::host_arg(s.spec),
                ptr::from_ref(&spec.derive[(c.derive - 1) as usize]).cast_mut().cast(),
                &mut matched,
                eb,
            )
        })?;
    }
    Ok(matched)
}
#[inline]
fn col_gate(cr: &mut CAggCol, gate: c_int) {
    if gate > 0 {
        cr.gates |= 1u64 << (gate - 1);
    }
    if gate < 0 {
        cr.fcol_used = true;
    }
    if gate == 0 {
        cr.ungated = true;
    }
}
fn col_init(
    sr: &mut CAggScan<'_>,
    leaf: c_int,
    c: &CSiftAggCol,
    key: bool,
    dcap: u8,
    takes_nan: bool,
    headerless: bool,
) -> Result<(), SiftError> {
    let jbase = if c.jtype { sr.schema.def(leaf).map_or(0, |d| leaf_json_tag(d.col_type)) } else { 0 };
    let is_tbl = sr.is_table && c.jleaf == 0;
    let n = sr.cols.push(FromZeros::new_zeroed())?;
    n.leaf = leaf;
    n.attno = c.attno;
    n.scale = c.scale;
    n.json = c.jleaf > 0;
    n.jtype = c.jtype;
    n.jsonb_cast = c.jsonb_cast;
    n.jint = c.jint;
    n.jbase = jbase;
    n.typid = c.typid;
    n.cls = agg_col_class(c);
    n.nan_ok = takes_nan;
    n.key_only = key;
    n.dict_caps = dcap;
    n.is_table = is_tbl;
    n.stage = SAGG_STAGE_ARG;
    n.bare = is_tbl && headerless && f2_type_bare_bytes(c.typid);
    Ok(())
}
fn lane_cols(sr: &mut CAggScan<'_>, head: c_int, headerless: bool) -> Result<(), SiftError> {
    let lanes = if sr.is_table { 1 } else { sr.schema.def(head).map_or(1, col_def_value_lanes) };
    for k in 1..lanes {
        let prev_attno = sr.cols.last().map_or(0, |c| c.attno);
        let lc = CSiftAggCol { attno: prev_attno, typid: INT8OID, ..Default::default() };
        col_init(sr, head + k, &lc, false, AGG_DCAP_BLOCK, false, headerless)?;
        if let Some(last) = sr.cols.last_mut() {
            last.lane = true;
        }
    }
    Ok(())
}
unsafe fn member_cols(
    sr: &mut CAggScan<'_>,
    col_idx: usize,
    c: &CSiftAggCol,
    headerless: bool,
) -> Result<(), SiftError> {
    unsafe {
        let m_ptr = member_new_impl(sr, &*c)?;
        let Some(m) = m_ptr.as_ref() else {
            return Ok(());
        };
        if let Some(n) = sr.cols.get_mut(col_idx) {
            n.member = m_ptr;
        }
        let is_f8 = sr.schema.def(c.jleaf - 1).is_some_and(|d| d.store == SIFT_COLS_F8);
        sr.members |= m.group >= 0 || (c.typid != sift_abi::pg::FLOAT8OID && is_f8);
        if m.group < 0 || m.length {
            return Ok(());
        }
        init_member_lane_col(sr, m.group, c.attno, INT8OID, false, headerless)?;
        init_member_lane_col(sr, m.key, c.attno, TEXTOID, true, headerless)
    }
}
fn init_member_lane_col(
    sr: &mut CAggScan<'_>,
    leaf: c_int,
    attno: c_int,
    typid: u32,
    member_key: bool,
    headerless: bool,
) -> Result<(), SiftError> {
    let col = CSiftAggCol { attno, typid, ..Default::default() };
    col_init(sr, leaf, &col, false, AGG_DCAP_BLOCK, false, headerless)?;
    if let Some(last) = sr.cols.last_mut() {
        last.lane = true;
        if member_key {
            last.member_key = true;
        }
    }
    Ok(())
}
pub(crate) unsafe fn col_for(
    sr: &mut CAggScan<'_>,
    first: *const c_int,
    mut c: CSiftAggCol,
    key: bool,
    dcap: u8,
    takes_nan: bool,
    gate: c_int,
    headerless: bool,
) -> Result<usize, SiftError> {
    unsafe {
        if c.derive > 0 {
            c = (&*sr.spec).derive[(c.derive - 1) as usize].src;
        }
        if c.attno >= SIFT_AGG_JVIRT_VATT {
            let mut vc = CSiftAggCol::default();
            pg_try(|eb| {
                leaf::custom_scan::AggSpecVattCol::new(
                    c.attno,
                    c.scale as c_int,
                    c.typid,
                    crate::common::host_arg(sr.spec),
                    ptr::addr_of_mut!(vc).cast(),
                )
                .call(eb)
            })?;
            c = vc;
        }
        let leaf = if c.attno == SIFT_AGG_SCORE_ATTNO {
            -1
        } else if c.jleaf > 0 {
            c.jleaf - 1
        } else {
            opt_slice(first, (c.attno as usize) + 1).last().copied().unwrap_or(0)
        };
        let cls = agg_col_class(&c);
        for (idx, ci) in sr.cols.iter_mut().enumerate() {
            if ci.leaf == leaf
                && !ci.lane
                && ci.jmember == c.jmember
                && ci.jtype == c.jtype
                && ci.jsonb_cast == c.jsonb_cast
                && ci.jint == c.jint
                && ci.cls == cls
            {
                ci.key_only &= key;
                ci.dict_caps |= dcap;
                ci.nan_ok &= takes_nan || ci.cls == SAGG_C_DATUM;
                col_gate(ci, gate);
                return Ok(idx);
            }
        }
        col_init(sr, leaf, &c, key, dcap, takes_nan, headerless)?;
        let idx = sr.cols.len() - 1;
        let is_datum = {
            let nr = &mut sr.cols[idx];
            col_gate(nr, gate);
            nr.jmember = c.jmember;
            nr.cls == SAGG_C_DATUM
        };
        if c.jmember > 0 {
            member_cols(sr, idx, &c, headerless)?;
        } else if is_datum {
            let def = sr.schema.def(leaf).map_or(ptr::null(), ptr::from_ref);
            let nr = &mut sr.cols[idx];
            nr.nan_ok = true;
            nr.def = def;
            (nr.typlen, nr.typbyval) = get_typlenbyval_pg(c.typid)?;
            lane_cols(sr, leaf, headerless)?;
        }
        Ok(idx)
    }
}
pub(crate) unsafe fn slot_of(
    sr: &mut CAggScan<'_>,
    first: *const c_int,
    c: &CSiftAggCol,
    takes_nan: bool,
    headerless: bool,
) -> Result<c_int, SiftError> {
    unsafe {
        if c.derive > 0 {
            return Ok(sr.cols.count() + c.derive - 1);
        }
        if c.src == SAGG_SRC_DIM {
            return Ok(sift_agg_pipe_dim_slot(sr.pipe_ptr().cast(), c.dim, c.slot));
        }
        let idx = col_for(sr, first, *c, false, AGG_DCAP_BLOCK, takes_nan, 0, headerless)?;
        Ok(idx as c_int)
    }
}
struct BqColsCtx<'a> {
    s: *mut CAggScan<'a>,
    first: *const c_int,
    stage: u8,
    headerless: bool,
    err: Option<SiftError>,
}
unsafe fn input_col_cb(b: &mut BqColsCtx<'_>, c: &CSiftAggInCol, takes_nan: bool) -> *const CSiftVec {
    unsafe {
        if b.err.is_some() {
            return ptr::null();
        }
        let sr = &mut *b.s;
        let dcap = if (&*sr.spec).ext.is_null() { AGG_DCAP_FILTER } else { AGG_DCAP_BLOCK };
        let sc = CSiftAggCol {
            attno: c_int::from(c.attno),
            typid: c.typid,
            scale: c_int::from(c.scale),
            ..Default::default()
        };
        let idx = match col_for(sr, b.first, sc, false, dcap, takes_nan, 0, b.headerless) {
            Ok(idx) => idx,
            Err(e) => {
                b.err = Some(e);
                return ptr::null();
            }
        };
        let cr = &mut sr.cols[idx];
        if b.stage < cr.stage {
            cr.stage = b.stage;
        }
        ptr::from_ref(&cr.vec)
    }
}
unsafe extern "C" fn bq_col_cb(arg: *mut c_void, c: *const CSiftAggInCol) -> *const CSiftVec {
    unsafe { input_col_cb(&mut *arg.cast::<BqColsCtx<'_>>(), &*c, false) }
}
unsafe extern "C" fn pg_col_cb(arg: *mut c_void, c: *const CSiftAggInCol) -> *const CSiftVec {
    unsafe { input_col_cb(&mut *arg.cast::<BqColsCtx<'_>>(), &*c, true) }
}
type Qualifier<'a> = Option<&'a sift_abi::handles::SiftAggBoolQual>;
unsafe fn scan_open_bq<'a>(
    sr: &mut CAggScan<'a>,
    first: *const c_int,
    headerless: bool,
) -> Result<(Qualifier<'a>, Qualifier<'a>), SiftError> {
    let spec = sr.spec;
    if spec.vqual.is_null() {
        return Ok((None, None));
    }
    unsafe {
        let s_raw = ptr::from_mut(sr);
        let mut bq_ctx = BqColsCtx { s: s_raw, first, stage: 1, headerless, err: None };
        let mut input: sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput =
            sift_pg_base::zero::FromZeros::new_zeroed();
        let mut init = leaf::custom_scan::AggInputInitRel::new(
            !sr.is_table,
            ptr::from_mut(&mut input).cast(),
            opt_ptr(sr.host).cast(),
        );
        pg_try(|eb| init.call(eb))?;
        let mut bind = |stage| {
            let open = if stage == crate::consts::SAGG_STAGE_WHERE {
                leaf::preaggregate::agg_bq_open
            } else {
                leaf::preaggregate::agg_bq_open_uncast
            };
            bq_ctx.stage = stage;
            let mut query = spec.vqual;
            let result = pg_try(|eb| {
                open(
                    (&raw mut query).cast(),
                    ptr::from_mut(&mut input).cast(),
                    (bq_col_cb as *mut u8).cast(),
                    ptr::from_mut(&mut bq_ctx).cast(),
                    spec.exec.cast(),
                    spec.vqual_ordered,
                    eb,
                )
            });
            if let Some(e) = bq_ctx.err.take() {
                return Err(e);
            }
            result?;
            Ok(query.cast::<sift_abi::handles::SiftAggBoolQual>().as_ref())
        };
        let qualified = bind(crate::consts::SAGG_STAGE_WHERE)?;
        let uncast = bind(crate::consts::SAGG_STAGE_UNCAST_WHERE)?;
        Ok((qualified, uncast))
    }
}
unsafe fn setup_spec(sr: &mut CAggScan<'_>, first: *const c_int, headerless: bool) -> Result<(), SiftError> {
    unsafe {
        let spec_ptr = sr.spec;
        let spec = &*spec_ptr;
        let x = spec.ext;
        let fvec = spec.filter_vec();
        let nvec = spec.vectors();
        for (i, &kcol) in spec.keys.iter().enumerate() {
            if reads_fact(&kcol) && !sourceless(sr, &kcol)? {
                let k_ok = x.is_null() && (!spec.rows || sift_agg_rows_code_key(spec, i as c_int));
                let takes_nan = sift_agg_key_takes_nan(spec, i as c_int);
                let idx = col_for(
                    sr,
                    first,
                    kcol,
                    k_ok,
                    if k_ok { AGG_DCAP_GROUP } else { AGG_DCAP_BLOCK },
                    takes_nan,
                    0,
                    headerless,
                )?;
                sr.keyvec[i] = &raw mut sr.cols[idx].vec;
            }
        }
        let aggs = &*spec.calls;
        for v in 0..nvec {
            let vc = sift_agg_vec_col(spec, v as c_int);
            if let Some(vcr) = vc.as_ref()
                && reads_fact(vcr)
                && !sourceless(sr, vcr)?
            {
                let gate = if v >= fvec {
                    -1
                } else {
                    sift_pg_agg_plan::plan::node::pipe::exports::sift_agg_vec_fclause(spec, v as c_int)
                };
                let ak = aggs.get(v).map_or(0, |a| a.kind);
                let dcap = vec_dict_cap(!x.is_null(), v as i32, fvec as i32, spec.calls.count(), ak);
                let idx = col_for(sr, first, *vcr, false, dcap, vec_takes_nan(spec, v as c_int), gate, headerless)?;
                sr.argvec[v] = &raw mut sr.cols[idx].vec;
            }
        }
        if let Some(xr) = x.as_ref() {
            for d in 0..(xr.ndims.max(0) as usize) {
                let xd = &xr.dim[d];
                for k in 0..(xd.nkeys.max(0) as usize) {
                    if xd.kx[k] == 0 && xd.fsrc[k] == SAGG_SRC_ATTR {
                        let key = sift_agg_xdim_key_col(ptr::from_ref(xd).cast(), k as c_int);
                        let idx = col_for(
                            sr,
                            first,
                            key,
                            false,
                            AGG_DCAP_BLOCK,
                            key.scale == SIFT_AGG_SCALE_DATUM,
                            0,
                            headerless,
                        )?;
                        let cr = &mut sr.cols[idx];
                        if SAGG_STAGE_JOIN < cr.stage {
                            cr.stage = SAGG_STAGE_JOIN;
                        }
                    }
                }
            }
            for i in 0..(xr.nrcol.max(0) as usize) {
                let rc = xr.rcol[i];
                if rc.src == SAGG_SRC_ATTR && rc.derive == 0 {
                    let idx = col_for(sr, first, rc, false, AGG_DCAP_BLOCK, true, 0, headerless)?;
                    let cr = &mut sr.cols[idx];
                    if SAGG_STAGE_JOIN < cr.stage {
                        cr.stage = SAGG_STAGE_JOIN;
                    }
                }
            }
        }
        setup_derived(sr, first, headerless)?;
        for i in 0..(spec.nfcols.max(0) as usize) {
            let drv = spec.fcol[i].derive;
            if drv > 0 {
                sr.argvec[fvec + i] = &raw mut sr.derived[(drv - 1) as usize].out_vec;
            }
        }
        (sr.bq, sr.bq_uncast) = scan_open_bq(sr, first, headerless)?;
        let s_raw = ptr::from_mut(sr);
        for k in 0..spec.nderive.max(0) as usize {
            let dv = &mut *(&*s_raw).derived.slot(k);
            let dr = &*dv.d.cast::<CSiftAggDerive>();
            if dr.kind == SVD_PG_EXPR {
                let mut pg_ctx = BqColsCtx { s: s_raw, first, stage: SAGG_STAGE_ARG, headerless, err: None };
                let mut pg: *mut c_void = crate::common::host_arg(spec_ptr);
                let bind_res = pg_try(|eb| {
                    leaf::preaggregate::agg_pgexpr_bind(
                        &mut pg,
                        crate::common::host_arg(dv.d),
                        (pg_col_cb as *mut u8).cast(),
                        ptr::addr_of_mut!(pg_ctx).cast(),
                        dv.pgin.as_mut_ptr().cast(),
                        eb,
                    )
                });
                if let Some(e) = pg_ctx.err {
                    return Err(e);
                }
                bind_res?;
                dv.pg = pg.cast();
            }
        }
        let nb = spec.nbins.max(0) as usize;
        sr.bins = ScanArray::with_capacity_in(McxtRef::from_raw(sr.cx_ptr()), nb)?;
        for sb in &spec.bin[..nb] {
            let bn = sr.bins.push(CAggBin { key: sb.key, ..FromZeros::new_zeroed() })?;
            let mut dst: *mut c_void = bn.bin.as_mut_ptr().cast();
            pg_try(|eb| leaf::preaggregate::agg_datebin(crate::common::host_arg(ptr::from_ref(sb)), &mut dst, eb))?;
            let ku = bn.key as usize;
            bn.src = sr.keyvec[ku];
            bn.out = palloc_aligned_in_checked(
                ptr::null_mut(),
                VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
            )?
            .cast::<i64>();
            bn.nulls = alloc_typed::<u64>(VEC_WORDS, true)?;
            sr.keyvec[ku] = &raw mut bn.vec;
        }
        Ok(())
    }
}
pub(crate) unsafe fn col_slots(s: &CAggScan<'_>, first: *const c_int, c: &CSiftAggCol) -> Result<c_int, SiftError> {
    unsafe {
        if !reads_fact(c) || sourceless(s, c)? {
            return Ok(0);
        }
        if c.jmember > 0 {
            return Ok(3);
        }
        if s.is_table || c.jleaf > 0 {
            return Ok(1);
        }
        if c.attno > 0
            && let Some(&lf) = opt_slice(first, (c.attno as usize) + 1).last()
            && lf >= 0
        {
            return Ok(s.schema.def(lf).map_or(1, col_def_value_lanes));
        }
        Ok(1)
    }
}
pub(crate) unsafe fn scan_setup_impl(
    sr: &mut CAggScan<'_>,
    schema: ScanSchema,
    first: *const c_int,
    star: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let stats = sr.stats.ok_or_else(|| SiftError::invariant("aggregate scan requires statistics"))?;
        let headerless = if sr.is_table && sr.host.is_some() {
            sift_pg_scan_rel_meta(opt_ptr(sr.host).cast(), true)?.headerless
        } else {
            false
        };
        let spec = &*sr.spec;
        let cx = mcxt_create_exact_rs(None, c"sift agg scan")?;
        if cx.is_null() {
            return Err(SiftError::invariant("aggregate scan context was not created"));
        }
        sr.cx = PgMemCtx::from_owned(cx);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        sr.schema = schema;
        sr.star = star.cast::<sift_abi::handles::SiftAggStarRun>().as_ref();
        sr.grans0 = stats.as_ref().grans;
        sr.first = first;
        sr.cols = ScanArray::with_capacity_in(McxtRef::from_raw(cx), planned_col_slots(sr, first)? as usize)?;
        sr.keyvec = ScanArray::zeroed_in(McxtRef::from_raw(cx), spec.keys.len())?;
        sr.argvec = ScanArray::zeroed_in(McxtRef::from_raw(cx), spec.vectors())?;
        setup_spec(sr, first, headerless)?;
        if let Some(sw) = spec.scope_weights.as_ref() {
            let idx = col_for(sr, first, sw.col, false, AGG_DCAP_BLOCK, false, 0, headerless)?;
            sr.scope_member_col = Some(idx);
        }
        if sr.batch_cx.is_none() && sr.cols.iter().any(|ci| ci.json || ci.cls == SAGG_C_DATUM) {
            let cx = call_eb(|eb| sift_f2agg_mcxt_create(ptr::null_mut(), c"sift agg json exceptions".as_ptr(), eb))?;
            sr.batch_cx = PgMemCtx::from_owned(cx);
        }
        cols_setup_impl(sr)?;
        if !spec.ext.is_null() {
            let x: &CSiftAggExt = &*spec.ext;
            if x.ndims > 0 || x.series.lo > 0 {
                setup_pipe(sr, first, star, headerless)?;
            }
        }
        filter_proof_setup_impl(sr)
    }
}
pub(crate) unsafe fn scan_end_impl(sr: &mut CAggScan<'_>) -> Result<(), SiftError> {
    unsafe {
        member_end_impl(sr)?;
        sr.map_lay_cx = None;
        sr.batch_cx = None;
        sr.cx = None;
        Ok(())
    }
}
pub unsafe fn sift_f2_agg_scan_end(s: Option<&mut CAggScan<'_>>) {
    unsafe {
        if let Some(sr) = s {
            pg_global::result(|| scan_end_impl(sr));
        }
    }
}
