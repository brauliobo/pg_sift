use crate::common::{call_eb, host_alloc_in};
use crate::consts::{SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_JVIRT_VATT, SIFT_COL_ARRLEN_LANES};
pub(crate) use crate::consts::{SIFT_AGG_MAX_COLS, SIFT_COL_MAX_LANES, SVD_PG_EXPR};
use crate::scan::fill::member::{member_end_impl, member_new_impl};
use crate::scan::fill::pg_scan::{
    get_typlenbyval_pg, pg_mcxt_create_exact, scan_open_bq, sift_f2agg_mcxt_create,
    sift_host_pg_mcxt_delete, sift_pg_scan_rel_meta,
};
use crate::scan::fill::scan::filter::filter_proof_setup_impl;
use crate::scan::fill::scan::pipe_setup::{planned_col_slots, setup_derived, setup_pipe};
use crate::scan::fill::{
    AGG_DCAP_GROUP, CAggBin, CAggCol, CAggScan, SIFT_AGG_SCORE_ATTNO, SIFT_VEC_ALIGN, SIFT_VEC_PAD,
    cols_setup_impl, spec_fvec,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{
    SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_DATUM, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR,
    SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM, SAGG_SUM_DISTINCT,
};
use sift_abi::col::{SIFT_COLD_SHAPE, SIFT_COLS_F8, SIFT_COLT_VARLENA};
use sift_abi::pg::{
    BPCHAROID, BYTEAOID, INT8OID, JSONBOID, NAMEOID, NUMERICOID, TEXTOID, VARCHAROID,
};
use sift_f2_agg::scan::fill_engine::{SAGG_STAGE_ARG, SAGG_STAGE_JOIN};
use sift_f2_agg::scan::plan::{AGG_DCAP_BLOCK, AGG_DCAP_FILTER, leaf_json_tag, vec_dict_cap};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::agg1_exec_ffi::agg_class_of_oid;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::topn_rows::sift_agg_rows_code_key;
use sift_pg_agg_exec::expr_str::{CSiftAggCol, CSiftAggDerive};
pub(crate) use sift_pg_agg_exec::shared::plan::consts::SVD_NUM_EXPR;
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInCol;
use sift_pg_agg_plan::plan::node::pipe::exports::{sift_agg_pipe_dim_slot, sift_agg_vec_col};
pub(crate) use sift_pg_base::abi::SAGG_SRC_ATTR;
use sift_pg_base::abi::consts::SIFT_AGG_SCALE_DATUM;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_pg_f2_storage::storage::leaf;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) const SIZEOF_SIFT_I256: usize = 32;
pub(crate) struct SyncVec(pub CSiftVec);
unsafe impl Sync for SyncVec {}
pub(crate) static NO_VEC: SyncVec = SyncVec(CSiftVec {
    data: ptr::null_mut(),
    valid: ptr::null_mut(),
    sel: ptr::null_mut(),
    len: 0,
    all_valid: false,
    dense: false,
    r#type: 0,
    scale: 0,
    nan: ptr::null(),
    dict: ptr::null(),
    typid: 0,
    typlen: 0,
    typbyval: false,
});
#[inline]
pub(crate) unsafe fn sift_agg_xdim_key_col(
    xd: *const sift_abi::handles::SiftAggXDim,
    k: c_int,
) -> CSiftAggCol {
    unsafe { sift_pg_agg_plan::ile::host_spec::sift_agg_xdim_key_col(xd.cast(), k) }
}
#[inline]
pub(crate) unsafe fn sift_agg_derive_vec_type(
    spec: *const CSiftAggSpec,
    d: *const CSiftAggDerive,
) -> u32 {
    unsafe { sift_pg_agg_plan::plan::s1::exports::sift_agg_derive_vec_type(spec.cast(), d.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_agg_spec_pg_inputs(spec: *const CSiftAggSpec) -> c_int {
    sift_pg_agg_plan::plan::s1::exports::sift_agg_spec_pg_inputs(spec.cast())
}
pub(crate) use sift_pg_f2_scope::scope::unnest::run::host::sift_agg_key_takes_nan;
#[inline]
unsafe fn sift_agg_vec_of_gen(spec: *const CSiftAggSpec, v: c_int) -> bool {
    unsafe { sift_pg_agg_exec::gen_exports::sift_agg_vec_of_gen(spec.cast(), v) }
}
#[inline]
pub(crate) const fn agg_col_class(c: &CSiftAggCol) -> u32 {
    if c.scale == SIFT_AGG_SCALE_DATUM || c.typid == JSONBOID {
        SAGG_C_DATUM
    } else {
        agg_class_of_oid(c.typid)
    }
}
#[inline]
pub(crate) const fn f2_type_bare_bytes(typid: u32) -> bool {
    matches!(typid, TEXTOID | VARCHAROID | BPCHAROID | BYTEAOID | NAMEOID)
}
#[inline]
pub(crate) const fn col_def_value_lanes(d: &SiftColDef) -> c_int {
    let arrlen_head = d.col_type == SIFT_COLT_VARLENA
        && d.lanes == SIFT_COL_ARRLEN_LANES
        && (d.flags & SIFT_COLD_SHAPE) == 0;
    if arrlen_head || (d.flags & SIFT_COLD_SHAPE) != 0 || d.lanes < 2 {
        1
    } else {
        d.lanes as c_int
    }
}
#[inline]
const fn reads_fact(c: &CSiftAggCol) -> bool {
    c.src != SAGG_SRC_DIM && c.src != SAGG_SRC_ELEM
}
#[inline]
pub(crate) fn spec_nvec(spec: &CSiftAggSpec) -> usize {
    spec_fvec(spec) + spec.nfcols.max(0) as usize
}
#[inline]
pub(crate) fn spec_distinct(spec: &CSiftAggSpec) -> bool {
    unsafe { opt_slice(spec.agg, spec.naggs.max(0) as usize) }
        .iter()
        .any(|a| a.kind == SAGG_COUNT_DISTINCT)
}
#[inline]
pub(crate) fn vec_takes_nan(spec: &CSiftAggSpec, v: c_int) -> bool {
    unsafe {
        let fvec = spec_fvec(spec) as c_int;
        let f = v - fvec;
        if f >= 0 && f < spec.nfcols {
            let fc = &spec.fcol[f as usize];
            return fc.typid == NUMERICOID && fc.derive == 0;
        }
        if v >= 2 * spec.naggs {
            return true;
        }
        if v >= 0
            && opt_slice(spec.agg, spec.naggs.max(0) as usize)
                .get(v as usize)
                .is_some_and(|a| agg_item_reads_input(a.kind, a.nxcols))
        {
            return true;
        }
        sift_agg_vec_of_gen(spec, v)
    }
}
#[inline]
unsafe fn sourceless(s: &CAggScan, c: &CSiftAggCol) -> Result<bool, SiftError> {
    if c.derive <= 0 {
        return Ok(false);
    }
    let mut matched = false;
    unsafe {
        let spec = &*s.spec;
        pg_try(|eb| {
            leaf::preaggregate::agg_pgexpr_sourceless(
                crate::common::host_arg(s.spec),
                ptr::from_ref(&spec.derive[(c.derive - 1) as usize])
                    .cast_mut()
                    .cast(),
                &mut matched,
                eb,
            )
        })?;
    }
    Ok(matched)
}
#[inline]
unsafe fn col_gate(c: *mut CAggCol, gate: c_int) -> *mut CAggCol {
    unsafe {
        let cr = &mut *c;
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
    c
}
unsafe fn col_init(
    sr: &mut CAggScan,
    leaf: c_int,
    c: &CSiftAggCol,
    key: bool,
    dcap: u8,
    takes_nan: bool,
    headerless: bool,
) -> Result<(), SiftError> {
    unsafe {
        if sr.ncols >= sr.cols_cap {
            return Err(SiftError::invariant("sift agg scan column slot overflow"));
        }
        let jbase = if c.jtype {
            opt_slice(sr.defs, (leaf as usize) + 1)
                .last()
                .map_or(0, |d| leaf_json_tag(d.col_type))
        } else {
            0
        };
        let is_tbl = sr.is_table && c.jleaf == 0;
        let Some(n) =
            opt_slice_mut(sr.cols, sr.cols_cap.max(0) as usize).get_mut(sr.ncols as usize)
        else {
            return Err(SiftError::invariant("sift agg scan column slot overflow"));
        };
        *n = sift_pg_base::zero::FromZeros::new_zeroed();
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
        sr.ncols += 1;
        Ok(())
    }
}
unsafe fn lane_cols(sr: &mut CAggScan, head: c_int, headerless: bool) -> Result<(), SiftError> {
    unsafe {
        let lanes = if sr.is_table {
            1
        } else {
            opt_slice(sr.defs, (head as usize) + 1)
                .last()
                .map_or(1, col_def_value_lanes)
        };
        for k in 1..lanes {
            let prev_attno = sr.columns().last().map_or(0, |c| c.attno);
            let lc = CSiftAggCol {
                attno: prev_attno,
                typid: INT8OID,
                ..Default::default()
            };
            col_init(sr, head + k, &lc, false, AGG_DCAP_BLOCK, false, headerless)?;
            if let Some(last) = opt_slice_mut(sr.cols, sr.ncols.max(0) as usize).last_mut() {
                last.lane = true;
            }
        }
        Ok(())
    }
}
unsafe fn member_cols(
    sr: &mut CAggScan,
    col_idx: usize,
    c: &CSiftAggCol,
    headerless: bool,
) -> Result<(), SiftError> {
    unsafe {
        let m_ptr = member_new_impl(sr, c)?;
        let Some(m) = m_ptr.as_ref() else {
            return Ok(());
        };
        if let Some(n) = opt_slice_mut(sr.cols, sr.ncols.max(0) as usize).get_mut(col_idx) {
            n.member = m_ptr;
        }
        let is_f8 = opt_slice(sr.defs, c.jleaf as usize)
            .last()
            .is_some_and(|d| d.store == SIFT_COLS_F8);
        sr.members |= m.group >= 0 || (c.typid != sift_abi::pg::FLOAT8OID && is_f8);
        if m.group < 0 || m.length {
            return Ok(());
        }
        init_member_lane_col(sr, m.group, c.attno, INT8OID, false, headerless)?;
        init_member_lane_col(sr, m.key, c.attno, TEXTOID, true, headerless)
    }
}
#[inline]
fn agg_item_reads_input(kind: u32, nxcols: c_int) -> bool {
    if kind == SAGG_COUNT_STAR || kind == SAGG_GROUPING {
        return false;
    }
    if nxcols > 0 {
        return true;
    }
    matches!(
        kind,
        SAGG_COUNT
            | SAGG_SUM
            | SAGG_AVG
            | SAGG_MIN
            | SAGG_MAX
            | SAGG_SUM_DISTINCT
            | SAGG_AVG_DISTINCT
            | SAGG_COUNT_DISTINCT
    )
}
unsafe fn init_member_lane_col(
    sr: &mut CAggScan,
    leaf: c_int,
    attno: c_int,
    typid: u32,
    member_key: bool,
    headerless: bool,
) -> Result<(), SiftError> {
    unsafe {
        let col = CSiftAggCol {
            attno,
            typid,
            ..Default::default()
        };
        col_init(sr, leaf, &col, false, AGG_DCAP_BLOCK, false, headerless)?;
        if let Some(last) = opt_slice_mut(sr.cols, sr.ncols.max(0) as usize).last_mut() {
            last.lane = true;
            if member_key {
                last.member_key = true;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn col_for(
    s: *mut CAggScan,
    first: *const c_int,
    mut c: CSiftAggCol,
    key: bool,
    dcap: u8,
    takes_nan: bool,
    gate: c_int,
    headerless: bool,
) -> Result<*mut CAggCol, SiftError> {
    unsafe {
        let sr = &mut *s;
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
            opt_slice(first, (c.attno as usize) + 1)
                .last()
                .copied()
                .unwrap_or(0)
        };
        let cls = agg_col_class(&c);
        for ci in opt_slice_mut(sr.cols, sr.ncols.max(0) as usize) {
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
                return Ok(col_gate(ci, gate));
            }
        }
        col_init(sr, leaf, &c, key, dcap, takes_nan, headerless)?;
        let idx = (sr.ncols - 1) as usize;
        let n = col_gate(sr.cols.add(idx), gate);
        let is_datum = {
            let nr = &mut *n;
            nr.jmember = c.jmember;
            nr.cls == SAGG_C_DATUM
        };
        if c.jmember > 0 {
            member_cols(sr, idx, &c, headerless)?;
        } else if is_datum {
            {
                let nr = &mut *n;
                nr.nan_ok = true;
                nr.def = sr.defs.add(leaf as usize);
                call_eb(|eb| get_typlenbyval_pg(c.typid, &mut nr.typlen, &mut nr.typbyval, eb))?;
            }
            lane_cols(sr, leaf, headerless)?;
        }
        Ok(n)
    }
}
pub(crate) unsafe fn slot_of(
    s: *mut CAggScan,
    first: *const c_int,
    c: &CSiftAggCol,
    takes_nan: bool,
    headerless: bool,
) -> Result<c_int, SiftError> {
    unsafe {
        let sr = &*s;
        if c.derive > 0 {
            return Ok(sr.ncols + c.derive - 1);
        }
        if c.src == SAGG_SRC_DIM {
            return Ok(sift_agg_pipe_dim_slot(sr.pipe.cast(), c.dim, c.slot));
        }
        let col = col_for(s, first, *c, false, AGG_DCAP_BLOCK, takes_nan, 0, headerless)?;
        if col.is_null() {
            return Ok(0);
        }
        Ok(col.offset_from((&*s).cols) as c_int)
    }
}
struct BqColsCtx {
    s: *mut CAggScan,
    first: *const c_int,
    stage: u8,
    headerless: bool,
    err: Option<SiftError>,
}
unsafe fn input_col_cb(arg: *mut BqColsCtx, c: &CSiftAggInCol, takes_nan: bool) -> *const CSiftVec {
    unsafe {
        let b = &mut *arg;
        if b.err.is_some() {
            return ptr::null();
        }
        let dcap = if (&*(&*b.s).spec).ext.is_null() {
            AGG_DCAP_FILTER
        } else {
            AGG_DCAP_BLOCK
        };
        let sc = CSiftAggCol {
            attno: c_int::from(c.attno),
            typid: c.typid,
            scale: c_int::from(c.scale),
            ..Default::default()
        };
        let col = match col_for(b.s, b.first, sc, false, dcap, takes_nan, 0, b.headerless) {
            Ok(col) => col,
            Err(e) => {
                b.err = Some(e);
                return ptr::null();
            }
        };
        let Some(cr) = col.as_mut() else {
            return ptr::null();
        };
        if b.stage < cr.stage {
            cr.stage = b.stage;
        }
        ptr::from_ref(&cr.vec)
    }
}
unsafe extern "C" fn bq_col_cb(arg: *mut c_void, c: *const CSiftAggInCol) -> *const CSiftVec {
    unsafe { input_col_cb(arg.cast(), &*(c), false) }
}
unsafe extern "C" fn pg_col_cb(arg: *mut c_void, c: *const CSiftAggInCol) -> *const CSiftVec {
    unsafe { input_col_cb(arg.cast(), &*(c), true) }
}
unsafe fn setup_spec(
    s: *mut CAggScan,
    first: *const c_int,
    headerless: bool,
) -> Result<(), SiftError> {
    unsafe {
        let (spec_ptr, keyvec_ptr, argvec_ptr) = {
            let sr = &*s;
            (sr.spec, sr.keyvec, sr.argvec)
        };
        let spec = &*spec_ptr;
        let x = spec.ext;
        let fvec = spec_fvec(spec);
        let nvec = spec_nvec(spec);
        let keyvec = opt_slice_mut(keyvec_ptr, spec.nkeys.max(0) as usize);
        let argvec = opt_slice_mut(argvec_ptr, nvec);
        for (i, &kcol) in opt_slice(spec.key, spec.nkeys.max(0) as usize).iter().enumerate() {
            if reads_fact(&kcol) && !sourceless(&*s, &kcol)? {
                let k_ok = x.is_null() && (!spec.rows || sift_agg_rows_code_key(spec, i as c_int));
                let takes_nan = sift_agg_key_takes_nan(spec, i as c_int);
                let col = col_for(
                    s,
                    first,
                    kcol,
                    k_ok,
                    if k_ok { AGG_DCAP_GROUP } else { AGG_DCAP_BLOCK },
                    takes_nan,
                    0,
                    headerless,
                )?;
                if let Some(slot) = keyvec.get_mut(i) {
                    *slot = &raw mut (&mut *col).vec;
                }
            }
        }
        let aggs = opt_slice(spec.agg, spec.naggs.max(0) as usize);
        for v in 0..nvec {
            let vc = sift_agg_vec_col(spec, v as c_int);
            if let Some(vcr) = vc.as_ref()
                && reads_fact(vcr)
                && !sourceless(&*s, vcr)?
            {
                let gate = if v >= fvec {
                    -1
                } else {
                    sift_pg_agg_plan::plan::node::pipe::exports::sift_agg_vec_fclause(
                        spec, v as c_int,
                    )
                };
                let ak = aggs.get(v).map_or(0, |a| a.kind);
                let dcap = vec_dict_cap(!x.is_null(), v as i32, fvec as i32, spec.naggs, ak);
                let col = col_for(
                    s,
                    first,
                    *vcr,
                    false,
                    dcap,
                    vec_takes_nan(spec, v as c_int),
                    gate,
                    headerless,
                )?;
                if let Some(slot) = argvec.get_mut(v) {
                    *slot = &raw mut (&mut *col).vec;
                }
            }
        }
        if let Some(xr) = x.as_ref() {
            for d in 0..(xr.ndims.max(0) as usize) {
                let xd = &xr.dim[d];
                for k in 0..(xd.nkeys.max(0) as usize) {
                    if xd.kx[k] == 0 && xd.fsrc[k] == SAGG_SRC_ATTR {
                        let key = sift_agg_xdim_key_col(ptr::from_ref(xd).cast(), k as c_int);
                        let col = col_for(
                            s,
                            first,
                            key,
                            false,
                            AGG_DCAP_BLOCK,
                            key.scale == SIFT_AGG_SCALE_DATUM,
                            0,
                            headerless,
                        )?;
                        let cr = &mut *col;
                        if SAGG_STAGE_JOIN < cr.stage {
                            cr.stage = SAGG_STAGE_JOIN;
                        }
                    }
                }
            }
            for i in 0..(xr.nrcol.max(0) as usize) {
                let rc = xr.rcol[i];
                if rc.src == SAGG_SRC_ATTR && rc.derive == 0 {
                    let col = col_for(s, first, rc, false, AGG_DCAP_BLOCK, true, 0, headerless)?;
                    let cr = &mut *col;
                    if SAGG_STAGE_JOIN < cr.stage {
                        cr.stage = SAGG_STAGE_JOIN;
                    }
                }
            }
        }
        setup_derived(s, first, headerless)?;
        let derived = {
            let sr = &*s;
            opt_slice_mut(sr.derived, sr.nderived.max(0) as usize)
        };
        for i in 0..(spec.nfcols.max(0) as usize) {
            let drv = spec.fcol[i].derive;
            if drv > 0
                && let Some(dv) = derived.get_mut((drv - 1) as usize)
                && let Some(slot) = argvec.get_mut(fvec + i)
            {
                *slot = &raw mut dv.out_vec;
            }
        }
        if !spec.vqual.is_null() {
            let mut bq_ctx = BqColsCtx {
                s,
                first,
                stage: 1,
                headerless,
                err: None,
            };
            let stage_ptr = ptr::addr_of_mut!(bq_ctx.stage);
            let open_res = scan_open_bq(
                &mut *s,
                (bq_col_cb as *mut u8).cast(),
                ptr::addr_of_mut!(bq_ctx).cast(),
                &mut *stage_ptr,
            );
            if let Some(e) = bq_ctx.err {
                return Err(e);
            }
            open_res?;
        }
        for dv in derived {
            let dr = &*dv.d.cast::<CSiftAggDerive>();
            if dr.kind == SVD_PG_EXPR {
                let mut pg_ctx = BqColsCtx {
                    s,
                    first,
                    stage: SAGG_STAGE_ARG,
                    headerless,
                    err: None,
                };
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
        let sr = &mut *s;
        let nb = spec.nbins.max(0) as usize;
        sr.bins = host_alloc_in(ptr::null_mut(), nb.max(1) * size_of::<CAggBin>(), 8, true)
            .cast::<CAggBin>();
        if sr.bins.is_null() {
            return Ok(());
        }
        for (bn, sb) in opt_slice_mut(sr.bins, nb).iter_mut().zip(&spec.bin[..nb]) {
            sr.nbins += 1;
            bn.key = sb.key;
            let mut dst: *mut c_void = bn.bin.as_mut_ptr().cast();
            pg_try(|eb| {
                leaf::preaggregate::agg_datebin(
                    crate::common::host_arg(ptr::from_ref(sb)),
                    &mut dst,
                    eb,
                )
            })?;
            let ku = bn.key as usize;
            bn.src = keyvec.get(ku).copied().unwrap_or(ptr::null_mut());
            bn.out = host_alloc_in(
                ptr::null_mut(),
                VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
            )
            .cast::<i64>();
            bn.nulls =
                host_alloc_in(ptr::null_mut(), VEC_WORDS * size_of::<u64>(), 8, true).cast::<u64>();
            if let Some(slot) = keyvec.get_mut(ku) {
                *slot = &raw mut bn.vec;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn col_slots(
    s: &CAggScan,
    first: *const c_int,
    c: &CSiftAggCol,
) -> Result<c_int, SiftError> {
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
            return Ok(opt_slice(s.defs, (lf as usize) + 1)
                .last()
                .map_or(1, col_def_value_lanes));
        }
        Ok(1)
    }
}
pub(crate) unsafe fn scan_setup_impl(
    s: *mut CAggScan,
    defs: *const SiftColDef,
    first: *const c_int,
    star: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *s;
        let headerless = if sr.is_table && !sr.host.is_null() {
            sift_pg_scan_rel_meta(sr.host.cast(), true)?.headerless
        } else {
            false
        };
        let spec = &*sr.spec;
        let nvec = spec_nvec(spec);
        let cx = call_eb(|eb| {
            pg_mcxt_create_exact(ptr::null_mut(), c"sift agg scan".as_ptr(), &mut *eb)
        })?
        .cast::<sift_abi::HostMemCtx>();
        if cx.is_null() {
            return Ok(());
        }
        sr.cx = cx;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        sr.defs = defs;
        sr.star = star;
        sr.grans0 = sr.stats.as_ref().map_or(0, |st| st.grans);
        sr.first = first;
        sr.cols_cap = planned_col_slots(sr, first)?;
        sr.cols = host_alloc_in(
            ptr::null_mut(),
            (sr.cols_cap.max(1) as usize) * size_of::<CAggCol>(),
            8,
            true,
        )
        .cast::<CAggCol>();
        sr.keyvec = host_alloc_in(
            ptr::null_mut(),
            (spec.nkeys.max(1) as usize) * size_of::<*mut CSiftVec>(),
            8,
            true,
        )
        .cast::<*mut CSiftVec>();
        sr.argvec = host_alloc_in(
            ptr::null_mut(),
            nvec.max(1) * size_of::<*mut CSiftVec>(),
            8,
            true,
        )
        .cast::<*mut CSiftVec>();
        setup_spec(s, first, headerless)?;
        if !spec.scope_weights.is_null() {
            let sw = &*spec
                .scope_weights
                .cast::<sift_pg_agg_plan::plan::abi::scope::CSiftScopeWeights>();
            let sc: CSiftAggCol = *ptr::from_ref(&sw.col).cast::<CSiftAggCol>();
            let col = col_for(s, first, sc, false, AGG_DCAP_BLOCK, false, 0, headerless)?;
            if let Some(cr) = col.as_ref() {
                sr.scope_member = ptr::from_ref(&cr.vec);
            }
        }
        if sr.batch_cx.is_null()
            && sr.columns().iter().any(|ci| ci.json || ci.cls == SAGG_C_DATUM)
        {
            sr.batch_cx = call_eb(|eb| {
                sift_f2agg_mcxt_create(ptr::null_mut(), c"sift agg json exceptions".as_ptr(), eb)
            })?;
        }
        cols_setup_impl(s)?;
        if !spec.ext.is_null() {
            let x: &CSiftAggExt = &*spec.ext;
            if x.ndims > 0 || x.series.lo > 0 {
                setup_pipe(s, first, star, headerless)?;
            }
        }
        filter_proof_setup_impl(s)
    }
}
pub unsafe extern "C" fn sift_f2_agg_scan_setup(
    s: *mut CAggScan,
    defs: *const SiftColDef,
    first: *const c_int,
    star: *mut sift_abi::handles::SiftAggStarRun,
) {
    unsafe {
        pg_global::result(|| scan_setup_impl(s, defs, first, star.cast()));
    }
}
pub(crate) unsafe fn scan_end_impl(s: *mut CAggScan) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *s;
        member_end_impl(sr)?;
        if !sr.cx.is_null() {
            pg_try(|eb| sift_host_pg_mcxt_delete(sr.cx, eb))?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2_agg_scan_end(s: *mut CAggScan) {
    unsafe {
        pg_global::result(|| scan_end_impl(s));
    }
}
