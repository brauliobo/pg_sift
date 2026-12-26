//! `SIFT_HOST_TRY`-guarded Format 1 unit pre-aggregate SQL entrypoints
//! (`sift_col_pagg_spec`, `sift_col_unit_aggs_sql`, `sift_col_unit_hists_sql`)
//! and range-count sink (`sift_r3_eng_range_count_begin`) (`f1_leaf_a2.c` op 2/3).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_ktab::sift_ktab_spec;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::flip2_f1::store_card::SiftSrcLayoutC;
use crate::flip7_core_root::col_types::{sift_col_def_typid, sift_col_key_numeric};
use crate::r3_f1_bm_ffi::f1_engine::cube_abi::SiftF1UnitSinkC;
use crate::r3_f1_bm_ffi::f1_engine::pagg_sql::{PaggSqlCbs, sift_rs_col_unit_pagg_sql};
use crate::r3_f1_bm_ffi::f1_engine::pg_cal_key::SiftSrcFoldArgsC;
use crate::r3_f1_bm_ffi::f1_engine::pg_preagg_pred::{count_only_reader_impl, heap_att_leaf_impl};
use crate::r3_f1_bm_ffi::f1_engine::preagg_eval_ffi::sift_rs_eng_range_narrow_int;
use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::AggAccC;
use crate::r3_f1_bm_ffi::f1_engine::{SCL_SCALAR, SCV_CODE, SCV_I32, SCV_I64};
use crate::r3_f1_bm_ffi::pg_req_a::{ERRCODE_INVALID_PARAM, SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    call3, call3_infallible, cstr_of, list_len, list_nth_ptr, mcxt_switch, palloc_cur, pg_error,
};
use crate::r3_f1_ws_ffi::abi::SiftSrcUnitC;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};

use sift_abi::col::{
    SIFT_COLS_F4, SIFT_COLS_INT, SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_FLOAT4,
    SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_NUMERIC,
};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};

use crate::r3_f1_bm_ffi::f1_engine::{
    BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL,
};
use crate::r3_f1_bm_ffi::pg_req_a::{
    F1A_TAG_CONST as TAG_CONST, F1A_TAG_OP_EXPR as TAG_OP_EXPR, F1A_TAG_RELABEL as TAG_RELABEL,
    F1A_TAG_VAR as TAG_VAR,
};

#[inline]
fn oid_is_int(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}

/// Public C entrypoint `sift_col_pagg_spec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_pagg_spec(index: *mut c_void, spec: *mut SiftCPaggSpecC) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut r = SiftF1APgReq::sub(2).p(0, index);
                call3(5, &mut r)?;
                let pagg = &*r.p[4].cast::<SiftCPaggSpecC>();
                let schema = r.p[3].cast::<SiftColSchema>();
                *spec = *pagg;
                sift_ktab_spec(schema, spec.cast());
                Ok(())
            })
        });
    }
}

pub(crate) unsafe fn sift_cpg_pagg_index_info(
    index: *mut c_void,
    major_out: *mut u16,
    schema_out: *mut *const SiftColSchema,
    desc_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut rfm = SiftF1APgReq::sub(0).i(1, 1).i(2, 4).p(0, index);
        unsafe { f1a2_try(1, &mut rfm)? };
        let major = rfm.u32s[0] as u16;
        unsafe { *major_out = major };
        if major != 2 {
            let mut rcr = SiftF1APgReq::sub(2).p(0, index);
            unsafe { call3(5, &mut rcr)? };
            unsafe {
                *schema_out = rcr.p[3].cast();
                // Pass `index` itself as opaque `desc` handle; `sift_cpg_pagg_attname` reads via `op 4`.
                *desc_out = index;
            }
        }
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn sift_cpg_pagg_attname(desc: *mut c_void, attno: i16) -> *const c_char {
    let mut r = SiftF1APgReq::sub(i32::from(attno)).p(0, desc);
    unsafe { call3_infallible(4, &mut r) };
    r.p[1].cast()
}

unsafe fn key_text_impl(
    index: *mut c_void,
    def: &SiftColDef,
    key: i64,
) -> Result<usize, SiftError> {
    if def.lane > 0 || def.lanes > 1 {
        let s = cstr_of(&format!("{key}"));
        let mut rt = SiftF1APgReq::sub(2)
            .i(1, 4)
            .i(2, 3)
            .p(0, s.as_ptr().cast_mut().cast())
            .u(0, s.as_bytes().len() as u32)
            .b(1, true);
        unsafe { call1(0, &mut rt)? };
        return Ok(rt.u64s[0] as usize);
    }
    // Look up attribute typid via `f1_leaf_a3.c` op 4 when plain, or fall back to `sift_col_def_typid`.
    let mut rtd = SiftF1APgReq::sub(i32::from(def.attno)).p(0, index);
    unsafe { call3(4, &mut rtd)? };
    let mut typid = rtd.u32s[0];
    if def.col_type == SIFT_COLT_BOOL {
        typid = 16;
    } else if def.col_type == SIFT_COLT_INT2 {
        typid = INT2OID;
    } else if def.col_type == SIFT_COLT_INT4 {
        typid = INT4OID;
    } else if def.col_type == SIFT_COLT_DATE {
        typid = DATEOID;
    } else if def.col_type == SIFT_COLT_FLOAT4 {
        typid = 700;
    } else if def.col_type == SIFT_COLT_FLOAT8 {
        typid = 701;
    } else if def.col_type == SIFT_COLT_NUMERIC {
        typid = 1700;
    }
    let _ = sift_col_def_typid;

    let kind = if def.store == SIFT_COLS_INT {
        def.col_type
    } else if def.store == SIFT_COLS_F4 {
        SIFT_COLT_FLOAT4
    } else {
        SIFT_COLT_FLOAT8
    };
    let d: u64 = match kind {
        SIFT_COLT_BOOL => u64::from(key != 0),
        SIFT_COLT_INT2 => (key as i16) as u16 as u64,
        SIFT_COLT_INT4 | SIFT_COLT_DATE => (key as i32) as u32 as u64,
        SIFT_COLT_NUMERIC => sift_col_key_numeric(c_int::from(def.scale), key) as u64,
        SIFT_COLT_FLOAT4 => {
            let f = sift_codec::f8_from_key(key);
            let mut rf4 = SiftF1APgReq::sub(2).i(1, 4).i(2, 3).f64v(0, f).b(0, true);
            unsafe { call1(0, &mut rf4)? };
            rf4.u64s[0]
        }
        SIFT_COLT_FLOAT8 => sift_codec::f8_from_key(key).to_bits(),
        _ => key as u64,
    };
    let mut ro = SiftF1APgReq::sub(0)
        .i(1, 3)
        .u(0, typid)
        .u64v(0, d)
        .b(0, true);
    unsafe { f1a2_try(2, &mut ro)? };
    Ok(ro.u64s[1] as usize)
}

unsafe extern "C" fn pagg_key_text_cb(
    index: *mut c_void,
    def: *const SiftColDef,
    key: i64,
    out: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let d = unsafe { key_text_impl(index, &*def, key)? };
            unsafe { *out = d };
            Ok(())
        })(),
        eb,
    )
}

unsafe extern "C" fn pagg_w128_num_cb(
    lo: u64,
    hi: i64,
    scale: c_int,
    out: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 4)
        .u64v(0, lo)
        .i64v(0, hi)
        .i(2, scale);
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.u64s[0] as usize };
    }
    status_from_res(res, eb)
}

static PAGG_SQL_CBS: PaggSqlCbs = PaggSqlCbs {
    key_text: pagg_key_text_cb,
    w128_numeric: pagg_w128_num_cb,
};

unsafe fn check_arg_required(
    fcinfo: *mut c_void,
    argno: c_int,
    func: &str,
    name: &str,
) -> Result<(), SiftError> {
    if unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_arg_isnull(fcinfo, argno) } {
        return unsafe {
            pg_error(
                ERRCODE_INVALID_PARAM,
                &format!("{func}: {name} must not be null"),
                None,
                None,
            )
        };
    }
    Ok(())
}

/// Public PG SQL entrypoint `sift_col_unit_aggs_sql`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_unit_aggs_sql(fcinfo: *mut c_void) -> usize {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                check_arg_required(fcinfo, 0, "sift.col_unit_agg", "index")?;
                check_arg_required(fcinfo, 1, "sift.col_unit_agg", "leaf")?;
                let mut eb2 = SiftErrBuf::zeroed();
                let st = sift_rs_col_unit_pagg_sql(fcinfo, false, &PAGG_SQL_CBS, &mut eb2);
                crate::r3_f1_bm_ffi::check_host_st(st, &eb2)
            })
        });
    }
    0
}

/// Public PG SQL entrypoint `sift_col_unit_hists_sql`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_unit_hists_sql(fcinfo: *mut c_void) -> usize {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                check_arg_required(fcinfo, 0, "sift.col_unit_hist", "index")?;
                check_arg_required(fcinfo, 1, "sift.col_unit_hist", "dim")?;
                let mut eb2 = SiftErrBuf::zeroed();
                let st = sift_rs_col_unit_pagg_sql(fcinfo, true, &PAGG_SQL_CBS, &mut eb2);
                crate::r3_f1_bm_ffi::check_host_st(st, &eb2)
            })
        });
    }
    0
}

/* ---- RangeCount unit sink ---- */

pub(crate) use crate::r3_f1_ws_ffi::scan::SiftColRangeC;

struct SegCount {
    seg: *const c_void,
    counted: bool,
    read: *mut c_void,
}

struct RangeCount {
    sink: SiftF1UnitSinkC,
    next: *const SiftF1UnitSinkC,
    group: *mut c_void,
    stats: *mut c_void,
    cx: *mut HostMemCtx,
    leaf: c_int,
    range: SiftColRangeC,
    segs: Vec<SegCount>,
}

unsafe extern "C" fn drop_range_count(p: *mut c_void) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p.cast::<RangeCount>())) };
    }
}

pub(crate) unsafe fn rc_offer_impl(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
) -> Result<bool, SiftError> {
    let c = unsafe { &mut *arg.cast::<RangeCount>() };
    let u = unsafe { &*unit };
    let seg: *const c_void = if u.nsu == 0 {
        let mut r = SiftF1APgReq::sub(1)
            .i(1, 1)
            .i(2, 8)
            .p(0, rd.cast_mut())
            .p(1, src)
            .p(2, unit.cast_mut().cast());
        unsafe { f1a2_try(2, &mut r)? };
        r.p[3]
    } else {
        ptr::null()
    };
    let next_call = |c: &RangeCount| -> Result<bool, SiftError> {
        if c.next.is_null() {
            return Ok(false);
        }
        let mut r = SiftF1APgReq::sub(1)
            .i(1, 3)
            .p(0, c.next.cast_mut().cast())
            .p(1, rd.cast_mut())
            .p(2, src)
            .p(3, unit.cast_mut().cast());
        unsafe { f1a2_try(2, &mut r)? };
        Ok(r.b[0])
    };
    let pos = if !seg.is_null() {
        c.segs.iter().position(|it| it.seg == seg)
    } else {
        None
    };
    if seg.is_null() {
        return next_call(c);
    }
    let idx = if let Some(p) = pos {
        p
    } else {
        let mut rtk = SiftF1APgReq::sub(1).i(1, 0).i(2, 0).p(0, c.group);
        unsafe { f1a2_try(3, &mut rtk)? };
        if !rtk.b[0] {
            return next_call(c);
        }
        let old = unsafe { mcxt_switch(c.cx) };
        let mut rrc = SiftF1APgReq::sub(1)
            .i(1, 1)
            .i(2, 11)
            .p(0, rd.cast_mut())
            .p(1, src)
            .p(2, unit.cast_mut().cast())
            .i(3, c.leaf)
            .p(3, ptr::from_ref(&c.range).cast_mut().cast())
            .p(4, c.cx.cast());
        let rc_res = unsafe { f1a2_try(2, &mut rrc) };
        unsafe { mcxt_switch(old) };
        rc_res?;
        let counted = rrc.b[0];
        let rows = rrc.u64s[0];
        let read = rrc.p[5];
        c.segs.push(SegCount { seg, counted, read });
        if counted {
            let mut acc: AggAccC = unsafe { core::mem::zeroed() };
            acc.n = rows as i64;
            let mut rm = SiftF1APgReq::sub(1)
                .i(1, 0)
                .i(2, 1)
                .p(0, c.group)
                .p(2, ptr::from_ref(&acc).cast_mut().cast())
                .u(0, 1);
            unsafe { f1a2_try(3, &mut rm)? };
        }
        c.segs.len() - 1
    };
    let sc = &c.segs[idx];
    let mut rbm = SiftF1APgReq::sub(3)
        .i(1, 1)
        .i(2, 5)
        .p(0, sc.read)
        .i(3, u.sb as i32);
    unsafe { call1_infallible(1, &mut rbm) };
    if !sc.counted || rbm.b[0] {
        return next_call(c);
    }
    unsafe {
        crate::r3_f1_bm_ffi::f1_engine::pg_cube_ops::sift_cpg_f1_stats_add(
            c.stats, 0, 1, 0, 0, 0, 0,
        );
    }
    Ok(true)
}

unsafe fn rc_str_side(
    p: &mut *const c_char,
    len: &mut u32,
    excl: &mut bool,
    src_bytes: *const u8,
    n: u32,
    x: bool,
) -> Result<bool, SiftError> {
    if !p.is_null() {
        return Ok(*len == n
            && *excl == x
            && unsafe {
                core::slice::from_raw_parts((*p).cast::<u8>(), n as usize)
                    == core::slice::from_raw_parts(src_bytes, n as usize)
            });
    }
    let dst = unsafe { palloc_cur(n as usize + 1, false)? };
    unsafe {
        ptr::copy_nonoverlapping(src_bytes, dst, n as usize);
        *dst.add(n as usize) = 0;
    }
    *p = dst.cast();
    *len = n;
    *excl = x;
    Ok(true)
}

unsafe fn rc_bind(
    c: &mut RangeCount,
    host: *mut c_void,
    lay: *const SiftSrcLayoutC,
    clause: *mut c_void,
) -> Result<bool, SiftError> {
    let mut rni = SiftF1APgReq::sub(1).i(1, 0).p(0, clause);
    unsafe { call1_infallible(1, &mut rni) };
    if rni.i32s[2] != TAG_OP_EXPR || unsafe { list_len(rni.p[1]) } != 2 {
        return Ok(false);
    }
    let opno = rni.u32s[0];
    let a0 = unsafe { list_nth_ptr(rni.p[1], 0) };
    let a1 = unsafe { list_nth_ptr(rni.p[1], 1) };
    let mut rki = SiftF1APgReq::sub(1).i(1, 0).p(0, a1);
    unsafe { call1_infallible(1, &mut rki) };
    if rki.i32s[2] != TAG_CONST || rki.b[0] {
        return Ok(false);
    }
    let mut vn = a0;
    let mut rvi = SiftF1APgReq::sub(1).i(1, 0).p(0, vn);
    unsafe { call1_infallible(1, &mut rvi) };
    if rvi.i32s[2] == TAG_RELABEL {
        vn = rvi.p[1];
        rvi = SiftF1APgReq::sub(1).i(1, 0).p(0, vn);
        unsafe { call1_infallible(1, &mut rvi) };
    }
    if rvi.i32s[2] != TAG_VAR || rvi.i32s[3] != 1 || rvi.i32s[5] != 0 || rvi.i32s[4] <= 0 {
        return Ok(false);
    }
    let var_attno = rvi.i32s[4];
    let var_type = rvi.u32s[0];
    c.range.is_str = var_type == TEXTOID;
    let lp = unsafe { heap_att_leaf_impl(host, lay, var_attno)? };
    if lp.is_null() {
        return Ok(false);
    }
    let l = unsafe { &*lp };
    let type_ok = if c.range.is_str {
        l.vtype == SCV_CODE
    } else {
        l.vtype == SCV_I32 || l.vtype == SCV_I64
    };
    if l.kind != SCL_SCALAR
        || l.parent >= 0
        || !l.path.is_null()
        || l.wide
        || l.lossy
        || l.astext
        || l.scope
        || l.typid != var_type
        || !type_ok
        || (c.leaf >= 0 && c.leaf != l.id)
    {
        return Ok(false);
    }
    c.leaf = l.id;
    let mut ropc = SiftF1APgReq::sub(0).i(1, 3).i(2, 3).u(0, var_type);
    unsafe { call1(1, &mut ropc)? };
    let mut ropf = SiftF1APgReq::sub(0).i(1, 3).i(2, 4).u(0, ropc.u32s[1]);
    unsafe { call1(1, &mut ropf)? };
    let mut rs = SiftF1APgReq::sub(0)
        .i(1, 3)
        .i(2, 6)
        .u(0, opno)
        .u(2, ropf.u32s[1]);
    unsafe { call1(1, &mut rs)? };
    let strat = rs.u32s[1] as i32;
    if strat == 0 {
        return Ok(false);
    }
    if c.range.is_str {
        // Read `OpExpr.inputcollid` — check via `f1_leaf_a1.c`? Note `op == 1, k == 1, m == 0` doesn't return `inputcollid`;
        // let's read `inputcollid` from `f1_leaf_a1.c` `op == 1, k == 1, m == 0` (`r->u32[1]`)!
        let collid = rni.u32s[1];
        if rki.u32s[0] != TEXTOID
            || collid == 0
            || (c.range.collid != 0 && c.range.collid != collid)
        {
            return Ok(false);
        }
        // Check collation deterministic via `rni.b[1]` (added in `f1_leaf_a1.c` op 1, k=1, m=0)!
        if !rni.b[1] {
            return Ok(false);
        }
        c.range.collid = collid;
        let mut rt = SiftF1APgReq::sub(2).i(1, 1).u64v(0, rki.u64s[0]);
        unsafe { call1(1, &mut rt)? };
        if (strat == BT_LESS || strat == BT_LESS_EQUAL || strat == BT_EQUAL)
            && !unsafe {
                rc_str_side(
                    &mut c.range.shi,
                    &mut c.range.shilen,
                    &mut c.range.shi_excl,
                    rt.p[1].cast(),
                    rt.u32s[0],
                    strat == BT_LESS,
                )?
            }
        {
            return Ok(false);
        }
        if strat == BT_GREATER || strat == BT_GREATER_EQUAL || strat == BT_EQUAL {
            return unsafe {
                rc_str_side(
                    &mut c.range.slo,
                    &mut c.range.slolen,
                    &mut c.range.slo_excl,
                    rt.p[1].cast(),
                    rt.u32s[0],
                    strat == BT_GREATER,
                )
            };
        }
        return Ok(true);
    }
    let ctype = rki.u32s[0];
    let cval = rki.u64s[0];
    let x: i64 = if oid_is_int(var_type) && oid_is_int(ctype) {
        match ctype {
            INT2OID => (cval as i16) as i64,
            INT4OID => (cval as i32) as i64,
            _ => cval as i64,
        }
    } else if ctype != var_type {
        return Ok(false);
    } else if var_type == DATEOID {
        (cval as i32) as i64
    } else if var_type == TIMESTAMPOID || var_type == TIMESTAMPTZOID {
        cval as i64
    } else {
        return Ok(false);
    };
    unsafe { sift_rs_eng_range_narrow_int(strat, x, &mut c.range.lo, &mut c.range.hi) };
    Ok(true)
}

pub(crate) unsafe fn sift_r3_eng_range_count_begin(
    va: *const c_void,
    vscan: *const c_void,
    vcx: *mut c_void,
    vnext: *mut c_void,
    out_sink: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let a = unsafe { &*va.cast::<SiftSrcFoldArgsC>() };
        let cx = vcx.cast::<HostMemCtx>();
        unsafe { *out_sink = vnext };
        let rd = unsafe { count_only_reader_impl(a, vscan.cast()) };
        if rd.is_null() {
            return Ok(());
        }
        let mut rcaps = SiftF1APgReq::sub(1).i(1, 1).i(2, 14).p(0, rd.cast_mut());
        unsafe { f1a2_try(2, &mut rcaps)? };
        if !rcaps.b[3] {
            return Ok(());
        }
        let old = unsafe { mcxt_switch(cx) };
        let mut rlay = SiftF1APgReq::sub(1)
            .i(1, 0)
            .i(2, 1)
            .p(0, a.host)
            .b(0, a.is_table);
        let lay_res = unsafe { f1a2_try(2, &mut rlay) };
        let spec = unsafe { &*a.spec.cast::<crate::r3_f1_ws_ffi::abi_src::SiftAggSpecC>() };
        let vqual = spec.vqual;
        let quals = a.quals;
        let n1 = unsafe { list_len(vqual) };
        let n2 = unsafe { list_len(quals) };
        let mut rc = Box::new(RangeCount {
            sink: SiftF1UnitSinkC {
                offer: None,
                arg: ptr::null_mut(),
            },
            next: vnext.cast(),
            group: a.group,
            stats: a.stats,
            cx,
            leaf: -1,
            range: SiftColRangeC {
                is_str: false,
                lo: i64::MIN,
                hi: i64::MAX,
                slo: ptr::null(),
                shi: ptr::null(),
                slolen: 0,
                shilen: 0,
                slo_excl: false,
                shi_excl: false,
                collid: 0,
            },
            segs: Vec::new(),
        });
        let bind_res = lay_res.and_then(|()| {
            let lay = rlay.p[3].cast::<SiftSrcLayoutC>();
            let mut bound = (n1 + n2) > 0;
            for i in 0..n1 {
                if !bound {
                    break;
                }
                let t = unsafe { list_nth_ptr(vqual, i) };
                bound = unsafe { rc_bind(&mut rc, a.host, lay, t)? };
            }
            for i in 0..n2 {
                if !bound {
                    break;
                }
                let t = unsafe { list_nth_ptr(quals, i) };
                bound = unsafe { rc_bind(&mut rc, a.host, lay, t)? };
            }
            Ok(bound)
        });
        unsafe { mcxt_switch(old) };
        if bind_res? {
            let mut rt = SiftF1APgReq::sub(0).i(1, 7);
            unsafe { f1a2_try(0, &mut rt)? };
            let cb_tbl = rt.p[0].cast::<*mut c_void>();
            let raw = Box::into_raw(rc);
            unsafe {
                let mut eb2 = SiftErrBuf::zeroed();
                let mut slot = ptr::null_mut();
                let st = crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_register_drop(
                    cx,
                    raw.cast(),
                    drop_range_count,
                    &mut slot,
                    &mut eb2,
                );
                crate::r3_f1_bm_ffi::check_host_st(st, &eb2)?;
                // `f1a2_cb_table[1]` = `f1a2_rc_offer` (zero transmute: use `rc_offer_c_tramp`!).
                let _ = cb_tbl;
                (*raw).sink = SiftF1UnitSinkC {
                    offer: Some(rc_offer_c_tramp),
                    arg: raw.cast(),
                };
                *out_sink = ptr::addr_of_mut!((*raw).sink).cast();
            }
        }
        Ok(())
    })();
    status_from_res(res, eb)
}

unsafe extern "C" fn rc_offer_c_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = rc_offer_impl(arg, rd, src, unit)?;
                Ok(())
            })
        });
    }
    out
}
