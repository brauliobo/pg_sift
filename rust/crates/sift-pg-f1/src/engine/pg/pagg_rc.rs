//! `SIFT_HOST_TRY`-guarded Format 1 unit pre-aggregate SQL entrypoints
//! (`sift_col_pagg_spec`, `sift_col_unit_aggs_sql`, `sift_col_unit_hists_sql`)
//! and range-count sink (`sift_r3_eng_range_count_begin`) (`f1_pg_parallel_build.c` op 2/3).

use crate::abi::pg_req::{
    ParallelBuild, ParallelJson, ParallelPlanner, ParallelWorker, RootDescriptor, RootOptions,
};
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::ws::SiftSrcUnitC;
use crate::amscan::pg::status_from_res;
use crate::core::store_card::SiftSrcLayoutC;
use crate::engine::cube_abi::SiftF1UnitSinkC;
use crate::engine::pagg_sql::{PaggSqlCbs, sift_rs_col_unit_pagg_sql};
use crate::engine::pg::cal_key::SiftSrcFoldArgsC;
use crate::engine::pg::preagg_pred::count_only_reader_impl;
use crate::engine::pg::preagg_pred::heap_att_leaf_impl;
use crate::engine::preagg_eval::sift_rs_eng_range_narrow_int;
use crate::engine::preagg_orch::AggAccC;
use crate::engine::{SCL_SCALAR, SCV_CODE, SCV_I32, SCV_I64};
use crate::host::sift_col_key_numeric;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::pg_callbacks::{
    cstr_of, list_len, list_nth_ptr, mcxt_switch, palloc_cur, pg_error,
};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::ktab::sift_ktab_spec;
use sift_pg_base::abi::consts::ERRCODE_NULL_NOT_ALLOWED;

use sift_abi::col::{
    SIFT_COLS_F4, SIFT_COLS_INT, SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_FLOAT4,
    SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_NUMERIC,
};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};

use crate::abi::pg_req::{
    F1A_TAG_CONST as TAG_CONST, F1A_TAG_OPER_EXPR as TAG_OPER_EXPR, F1A_TAG_RELABEL as TAG_RELABEL,
    F1A_TAG_VAR as TAG_VAR,
};
use crate::engine::{BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL};

#[inline]
fn oid_is_int(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}

/// Public C entrypoint `sift_col_pagg_spec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_pagg_spec(index: *mut HostRel, spec: *mut SiftCPaggSpecC) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let r = pg_leaf!(RootOptions; i32s_0: 2, p0: index).try_run()?;
            let pagg = &*r.p4.cast::<SiftCPaggSpecC>();
            let schema = r.p3.cast::<SiftColSchema>();
            *spec = *pagg;
            sift_ktab_spec(schema, spec.cast());
            Ok(())
        });
    }
}

pub(crate) unsafe fn sift_cpg_pagg_index_info(
    index: *mut HostRel,
    major_out: &mut u16,
    schema_out: &mut *const SiftColSchema,
    desc_out: &mut *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds PG leaf call invariants.
    let rfm =
        unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: index).try_run()? };
    let major = rfm.u32s_0 as u16;
    *major_out = major;
    if major != 2 {
        // SAFETY: caller upholds PG leaf call invariants.
        let rcr = unsafe { pg_leaf!(RootOptions; i32s_0: 2, p0: index).try_run()? };
        *schema_out = rcr.p3.cast();
        // Pass `index` itself as opaque `desc` handle; `sift_cpg_pagg_attname` reads via `op 4`.
        *desc_out = index.cast();
    }
    Ok(())
}

pub(crate) unsafe fn sift_cpg_pagg_attname(desc: *mut c_void, attno: i16) -> *const c_char {
    let mut r = pg_leaf!(RootDescriptor; i32s_0: i32::from(attno), p0: desc);
    unsafe {
        let _ = r.try_call();
    };
    r.p1.cast()
}

unsafe fn key_text_impl(
    index: *mut HostRel,
    def: &SiftColDef,
    key: i64,
) -> Result<usize, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if def.lane > 0 || def.lanes > 1 {
            let s = cstr_of(&format!("{key}"));
            let rt = pg::f4_datum(
                0,
                false,
                0.0,
                true,
                s.as_ptr().cast_mut().cast(),
                s.as_bytes().len() as u32,
                false,
                0,
            )?;
            return Ok(rt as usize);
        }
        let rtd = pg_leaf!(RootDescriptor; i32s_0: i32::from(def.attno), p0: index).try_run()?;
        let mut typid = rtd.u32s_0;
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
                let rf4 = pg::f4_datum(0, true, f, false, core::ptr::null_mut(), 0, false, 0)?;
                rf4
            }
            SIFT_COLT_FLOAT8 => sift_codec::f8_from_key(key).to_bits(),
            _ => key as u64,
        };
        let mut ro =
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 3, u32s_0: typid, u64s_0: d, b0: true);
        ro.try_call()?;
        Ok(ro.u64s_1 as usize)
    }
}

unsafe extern "C" fn pagg_key_text_cb(
    index: *mut HostRel,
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
    let mut r =
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 4, u64s_0: lo, i64s_0: hi, i32s_2: scale);
    let res = unsafe { r.try_call() };
    if res.is_ok() {
        unsafe { *out = r.u64s_0 as usize };
    }
    status_from_res(res, eb)
}

static PAGG_SQL_CBS: PaggSqlCbs = PaggSqlCbs {
    key_text: pagg_key_text_cb,
    w128_numeric: pagg_w128_num_cb,
};

unsafe fn check_arg_required(
    fcinfo: *mut sift_abi::HostCallInfo,
    argno: c_int,
    func: &str,
    name: &str,
) -> Result<(), SiftError> {
    if unsafe { crate::col::pg_prim::sift_cpg_arg_isnull(fcinfo, argno) } {
        return unsafe {
            pg_error(
                ERRCODE_NULL_NOT_ALLOWED,
                &format!("{func}: the argument {name} must not be NULL"),
                None,
                None,
            )
        };
    }
    Ok(())
}

/// Public PG SQL entrypoint `sift_col_unit_aggs_sql`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_unit_aggs_sql(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> usize {
    unsafe {
        pg_result(ptr::null_mut(), || {
            check_arg_required(fcinfo, 0, "sift.col_unit_agg", "index")?;
            check_arg_required(fcinfo, 1, "sift.col_unit_agg", "leaf")?;
            sift_rs_col_unit_pagg_sql(fcinfo, false, &PAGG_SQL_CBS)
        });
    }
    0
}

/// Public PG SQL entrypoint `sift_col_unit_hists_sql`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_unit_hists_sql(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> usize {
    unsafe {
        pg_result(ptr::null_mut(), || {
            check_arg_required(fcinfo, 0, "sift.col_unit_hist", "index")?;
            check_arg_required(fcinfo, 1, "sift.col_unit_hist", "dim")?;
            sift_rs_col_unit_pagg_sql(fcinfo, true, &PAGG_SQL_CBS)
        });
    }
    0
}

/* ---- RangeCount unit sink ---- */

pub(crate) use crate::scan::SiftColRangeC;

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
    let (c, u) = unsafe { (&mut *arg.cast::<RangeCount>(), &*unit) };
    let seg: *const sift_pg_col::host::types::SiftColSegmentC = if u.nsu == 0 {
        let mut r = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 8, p0: rd.cast_mut(), p1: src, p2: unit.cast_mut());
        unsafe { r.try_call()? };
        r.p3.cast()
    } else {
        ptr::null()
    };
    let next_call = |c: &RangeCount| -> Result<bool, SiftError> {
        if c.next.is_null() {
            return Ok(false);
        }
        // SAFETY: caller upholds PG leaf call invariants.
        let r = unsafe {
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 3, p0: c.next.cast_mut(), p1: rd.cast_mut(), p2: src, p3: unit.cast_mut()).try_run()?
        };
        Ok(r.b0)
    };
    let pos = if !seg.is_null() {
        c.segs.iter().position(|it| it.seg == seg.cast())
    } else {
        None
    };
    if seg.is_null() {
        return next_call(c);
    }
    let idx = if let Some(p) = pos {
        p
    } else {
        // SAFETY: caller upholds PG leaf call invariants.
        let rtk = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 0, p0: c.group).try_run()?
        };
        if !rtk.b0 {
            return next_call(c);
        }
        let old = unsafe { mcxt_switch(c.cx) };
        let mut rrc = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 11, p0: rd.cast_mut(), p1: src, p2: unit.cast_mut(), i32s_3: c.leaf, p3: ptr::from_ref(&c.range).cast_mut(), p4: c.cx);
        let rc_res = unsafe { rrc.try_call() };
        unsafe { mcxt_switch(old) };
        rc_res?;
        let counted = rrc.b0;
        let rows = rrc.u64s_0;
        let read = rrc.p5;
        c.segs.push(SegCount {
            seg: seg.cast(),
            counted,
            read,
        });
        if counted {
            let mut acc = AggAccC::default();
            acc.n = rows as i64;
            // SAFETY: caller upholds PG leaf call invariants.
            let _rm = unsafe {
                pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: c.group, p2: ptr::from_ref(&acc).cast_mut(), u32s_0: 1).try_run()?
            };
        }
        c.segs.len() - 1
    };
    let sc = &c.segs[idx];
    let rbm = unsafe { pg::bms_is_member(u.sb as i32, sc.read) };
    if !sc.counted || rbm {
        return next_call(c);
    }
    unsafe { crate::engine::pg::cube::sift_cpg_f1_stats_add(c.stats, 0, 1, 0, 0, 0, 0) };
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rni = pg::inspect_node(clause).unwrap_or_default();
        if rni.0 != TAG_OPER_EXPR || list_len(rni.3.cast()) != 2 {
            return Ok(false);
        }
        let opno = rni.1;
        let (a0, a1) = (list_nth_ptr(rni.3.cast(), 0), list_nth_ptr(rni.3.cast(), 1));
        let rki = pg::inspect_node(a1).unwrap_or_default();
        if rki.0 != TAG_CONST || rki.4 {
            return Ok(false);
        }
        let mut vn = a0;
        let mut rvi = pg::inspect_node(vn).unwrap_or_default();
        if rvi.0 == TAG_RELABEL {
            vn = rvi.3;
            rvi = pg::inspect_node(vn).unwrap_or_default();
        }
        if rvi.0 != TAG_VAR || rvi.7 != 1 || rvi.9 != 0 || rvi.8 <= 0 {
            return Ok(false);
        }
        let var_attno = rvi.8;
        let var_type = rvi.1;
        c.range.is_str = var_type == TEXTOID;
        let lp = heap_att_leaf_impl(host.cast(), lay, var_attno)?;
        if lp.is_null() {
            return Ok(false);
        }
        let l = &*lp;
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
        let ropc = pg::scan_default_btree_opclass(var_type)?;
        let ropf = pg::get_opclass_family(ropc)?;
        let rs = pg::get_op_opfamily_strategy(opno, ropf)?;
        let strat = rs as i32;
        if strat == 0 {
            return Ok(false);
        }
        if c.range.is_str {
            // Read `OpExpr.inputcollid` — check via `f1_pg_index_scan.c`? Note `op == 1, k == 1, m == 0` doesn't return `inputcollid`;
            // let's read `inputcollid` from `f1_pg_index_scan.c` `op == 1, k == 1, m == 0` (`r->u32[1]`)!
            let collid = rni.2;
            if rki.1 != TEXTOID || collid == 0 || (c.range.collid != 0 && c.range.collid != collid)
            {
                return Ok(false);
            }
            // Check collation deterministic via `rni.5` (added in `f1_pg_index_scan.c` op 1, k=1, m=0)!
            if !rni.5 {
                return Ok(false);
            }
            c.range.collid = collid;
            let rt = pg::scan_datum_get_text_pp(rki.6)?;
            if (strat == BT_LESS || strat == BT_LESS_EQUAL || strat == BT_EQUAL)
                && !rc_str_side(
                    &mut c.range.shi,
                    &mut c.range.shilen,
                    &mut c.range.shi_excl,
                    rt.0.cast(),
                    rt.1,
                    strat == BT_LESS,
                )?
            {
                return Ok(false);
            }
            if strat == BT_GREATER || strat == BT_GREATER_EQUAL || strat == BT_EQUAL {
                return rc_str_side(
                    &mut c.range.slo,
                    &mut c.range.slolen,
                    &mut c.range.slo_excl,
                    rt.0.cast(),
                    rt.1,
                    strat == BT_GREATER,
                );
            }
            return Ok(true);
        }
        let ctype = rki.1;
        let cval = rki.6;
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
        sift_rs_eng_range_narrow_int(strat, x, &mut c.range.lo, &mut c.range.hi);
        Ok(true)
    }
}

pub(crate) unsafe fn sift_r3_eng_range_count_begin(
    va: *const c_void,
    vscan: *const c_void,
    vcx: *mut c_void,
    vnext: *mut c_void,
    out_sink: *mut *mut c_void,
) -> Result<(), SiftError> {
    let a = unsafe { &*va.cast::<SiftSrcFoldArgsC>() };
    let cx = vcx.cast::<HostMemCtx>();
    unsafe { *out_sink = vnext };
    let rd = unsafe { count_only_reader_impl(a, vscan.cast()) };
    if rd.is_null() {
        return Ok(());
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let rcaps = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 14, p0: rd.cast_mut()).try_run()?
    };
    if !rcaps.b3 {
        return Ok(());
    }
    let old = unsafe { mcxt_switch(cx) };
    let mut rlay =
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: a.host, b0: a.is_table);
    let lay_res = unsafe { rlay.try_call() };
    let spec = unsafe { &*a.spec.cast::<crate::abi::src::SiftAggSpecC>() };
    let vqual = spec.vqual;
    let quals = a.quals;
    let n1 = unsafe { list_len(vqual.cast()) };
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
        let lay = rlay.p3.cast::<SiftSrcLayoutC>();
        let mut bound = (n1 + n2) > 0;
        for i in 0..n1 {
            if !bound {
                break;
            }
            let t = unsafe { list_nth_ptr(vqual.cast(), i) };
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
        // SAFETY: caller upholds PG leaf call invariants.
        let rt = unsafe { pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()? };
        let cb_tbl = rt.p0.cast::<*mut c_void>();
        let raw = Box::into_raw(rc);
        unsafe {
            let mut eb2 = SiftErrBuf::zeroed();
            let mut slot = ptr::null_mut();
            let st = crate::col::pg_prim::sift_cpg_mcxt_register_drop(
                cx,
                raw.cast(),
                drop_range_count,
                &mut slot,
                &mut eb2,
            );
            crate::common::check_host_st(st, &eb2)?;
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
}

unsafe extern "C" fn rc_offer_c_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = rc_offer_impl(arg, rd, src, unit)?;
            Ok(())
        });
    }
    out
}
