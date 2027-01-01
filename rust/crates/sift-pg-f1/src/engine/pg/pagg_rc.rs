use crate::abi::pg_req::F1A_TAG_CONST as TAG_CONST;
use crate::abi::pg_req::F1A_TAG_OPER_EXPR as TAG_OPER_EXPR;
use crate::abi::pg_req::F1A_TAG_RELABEL as TAG_RELABEL;
use crate::abi::pg_req::F1A_TAG_VAR as TAG_VAR;
use crate::abi::pg_req::{ParallelBuild, ParallelJson, ParallelPlanner, RootDescriptor, RootOptions};
use crate::abi::ws::{SiftF1ScanC, SiftSrcUnitC};
use crate::core::store_card::SiftSrcLayoutC;
use crate::engine::cube_abi::SiftF1UnitSinkC;
use crate::engine::pagg_sql::sift_rs_col_unit_pagg_sql;
use crate::engine::pg::cal_key::SiftSrcFoldArgsC;
use crate::engine::pg::preagg_pred::{count_clauses, count_only_reader, heap_att_leaf_impl};
use crate::engine::preagg_eval::sift_rs_eng_range_narrow_int;
use crate::engine::stored::UnitReader;
use crate::engine::{
    BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL, SCL_SCALAR, SCV_CODE, SCV_I32, SCV_I64,
};
use crate::host::sift_col_key_numeric;
use crate::leaf::pg;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::pg_callbacks::{cstr_of, list_pair, palloc_cur, pg_error};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::ktab::sift_ktab_spec;
use core::ffi::CStr;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::col::{
    SIFT_COLS_F4, SIFT_COLS_INT, SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2,
    SIFT_COLT_INT4, SIFT_COLT_NUMERIC,
};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::consts::ERRCODE_NULL_NOT_ALLOWED;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::Node;
#[inline]
fn oid_is_int(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}
pub unsafe extern "C" fn sift_col_pagg_spec(index: *mut HostRel, spec: *mut SiftCPaggSpecC) {
    unsafe {
        pg_global::result(|| {
            let r = pg_leaf!(RootOptions; i32s_0: 2, p0: index).try_run()?;
            let pagg = &*r.p4.cast::<SiftCPaggSpecC>();
            let schema = r.p3.cast::<SiftColSchema>();
            *spec = *pagg;
            sift_ktab_spec(&*schema, &mut *spec.cast());
            Ok(())
        });
    }
}
pub(crate) unsafe fn preagg_schema(index: &HostRel) -> Result<Option<&SiftColSchema>, SiftError> {
    unsafe {
        let format = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: index.as_ptr()).try_run()?;
        if format.u32s_0 as u16 == 2 {
            return Ok(None);
        }
        let options = pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr()).try_run()?;
        Ok(Some(&*options.p3.cast()))
    }
}
pub(crate) unsafe fn sift_cpg_pagg_attname(index: &HostRel, attno: i16) -> Result<Option<&CStr>, SiftError> {
    unsafe {
        let r = pg_leaf!(RootDescriptor; i32s_0: i32::from(attno), p0: index.as_ptr()).try_run()?;
        Ok((!r.p1.is_null()).then(|| CStr::from_ptr(r.p1.cast())))
    }
}
pub(crate) unsafe fn key_text(index: &HostRel, def: &SiftColDef, key: i64) -> Result<usize, SiftError> {
    unsafe {
        if def.lane > 0 || def.lanes > 1 {
            let s = cstr_of(&format!("{key}"));
            let rt = pg::f4_datum(0, false, 0.0, true, s.as_ptr().cast(), s.as_bytes().len() as u32, false, 0)?;
            return Ok(rt as usize);
        }
        let rtd = pg_leaf!(RootDescriptor; i32s_0: i32::from(def.attno), p0: index.as_ptr()).try_run()?;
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
            SIFT_COLT_INT2 => sift_abi::datum::from_i16(key as i16) as u64,
            SIFT_COLT_INT4 | SIFT_COLT_DATE => sift_abi::datum::from_i32(key as i32) as u64,
            SIFT_COLT_NUMERIC => sift_col_key_numeric(c_int::from(def.scale), key) as u64,
            SIFT_COLT_FLOAT4 => {
                let f = sift_codec::f8_from_key(key);
                pg::f4_datum(0, true, f, false, core::ptr::null_mut(), 0, false, 0)?
            }
            SIFT_COLT_FLOAT8 => sift_codec::f8_from_key(key).to_bits(),
            _ => key as u64,
        };
        let ro = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 3, u32s_0: typid, u64s_0: d, b0: true).try_run()?;
        Ok(ro.u64s_1 as usize)
    }
}
pub(crate) fn w128_numeric(value: crate::core::wide::SiftW128C, scale: c_int) -> Result<usize, SiftError> {
    let r = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 4, u64s_0: value.lo, i64s_0: value.hi, i32s_2: scale).try_run()?
    };
    Ok(r.u64s_0 as usize)
}
unsafe fn unit_preaggs(fcinfo: &sift_abi::HostCallInfo, hist: bool) -> Result<(), SiftError> {
    let (func, column) = if hist { ("sift.col_unit_hist", "dim") } else { ("sift.col_unit_agg", "leaf") };
    for (argno, name) in [(0, "index"), (1, column)] {
        if unsafe { crate::col::pg_prim::sift_cpg_arg_isnull(fcinfo.as_ptr(), argno) } {
            return pg_error(
                ERRCODE_NULL_NOT_ALLOWED,
                &format!("{func}: the argument {name} must not be NULL"),
                None,
                None,
            );
        }
    }
    unsafe { sift_rs_col_unit_pagg_sql(fcinfo, hist) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_unit_aggs_sql(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { pg_global::result(|| unit_preaggs(&*fcinfo, false)) };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_unit_hists_sql(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { pg_global::result(|| unit_preaggs(&*fcinfo, true)) };
    0
}
/* ---- RangeCount unit sink ---- */
pub(crate) use crate::scan::SiftColRangeC;
struct SegCount {
    seg: crate::engine::stored::SegmentId,
    counted: bool,
    read: *mut sift_abi::PgBitmapset,
}
#[allow(missing_debug_implementations)]
pub struct RangeCount {
    sink: SiftF1UnitSinkC,
    next: *const SiftF1UnitSinkC,
    group: *mut c_void,
    stats: *mut c_void,
    cx: *mut HostMemCtx,
    leaf: c_int,
    range: SiftColRangeC,
    segs: Vec<SegCount>,
}
fn rc_offer_impl(c: &mut RangeCount, reader: &UnitReader<'_>) -> Result<bool, SiftError> {
    let (rd, src, unit) = reader.raw_parts();
    let u = unsafe { &*unit };
    let next_call = |c: &RangeCount| unsafe { reader.offer_to(c.next) };
    let Some(seg) = reader.segment()? else { return next_call(c) };
    let pos = c.segs.iter().position(|it| it.seg == seg);
    let idx = if let Some(p) = pos {
        p
    } else {
        let rtk = unsafe { pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 0, p0: c.group).try_run()? };
        if !rtk.b0 {
            return next_call(c);
        }
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(c.cx) };
        let mut rrc = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 11, p0: rd.cast_mut(), p1: src, p2: unit.cast_mut(), i32s_3: c.leaf, p3: ptr::from_ref(&c.range).cast_mut(), p4: c.cx);
        let rc_res = unsafe { rrc.try_call() };
        drop(_old_mcxt);
        rc_res?;
        let counted = rrc.b0;
        let rows = rrc.u64s_0;
        let read = rrc.p5;
        c.segs.push(SegCount { seg, counted, read: read.cast() });
        if counted {
            let mut acc = Acc::default();
            acc.n = rows as i64;
            let _rm = unsafe {
                pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: c.group, p2: ptr::from_ref(&acc).cast_mut(), u32s_0: 1).try_run()?
            };
        }
        c.segs.len() - 1
    };
    let sc = &c.segs[idx];
    let rbm = unsafe { sift_pg_base::pg::externs::bms_is_member(u.sb as i32, sc.read.cast()) };
    if !sc.counted || rbm {
        return next_call(c);
    }
    crate::engine::pg::cube::sift_cpg_f1_stats_add(unsafe { &mut *c.stats.cast() }, 0, 1, 0, 0, 0, 0);
    Ok(true)
}
fn rc_str_side(range: &mut SiftColRangeC, upper: bool, bytes: &[u8], exclusive: bool) -> Result<bool, SiftError> {
    let (p, len, excl) = if upper {
        (&mut range.shi, &mut range.shilen, &mut range.shi_excl)
    } else {
        (&mut range.slo, &mut range.slolen, &mut range.slo_excl)
    };
    unsafe {
        if !p.is_null() {
            return Ok(*excl == exclusive && crate::guard::opt_slice((*p).cast::<u8>(), *len as usize) == bytes);
        }
        let dst = palloc_cur(bytes.len() + 1, false)?;
        bytes.as_ptr().copy_to_nonoverlapping(dst, bytes.len());
        *dst.add(bytes.len()) = 0;
        *p = dst.cast();
        *len = bytes.len() as u32;
        *excl = exclusive;
        Ok(true)
    }
}
unsafe fn rc_bind(
    c: &mut RangeCount,
    host: &HostRel,
    lay: &SiftSrcLayoutC,
    clause: PgRef<'_, Node>,
) -> Result<bool, SiftError> {
    unsafe {
        let rni = pg::inspect_node(Some(clause)).unwrap_or_default();
        if rni.0 != TAG_OPER_EXPR || rni.args().len() != 2 {
            return Ok(false);
        }
        let opno = rni.1;
        let (a0, a1) = list_pair(rni.args().as_ptr().cast());
        let rki = pg::inspect_node(sift_pg_base::pg::borrow::PgRef::from_raw(a1.cast())).unwrap_or_default();
        if rki.0 != TAG_CONST || rki.4 {
            return Ok(false);
        }
        let mut vn = a0;
        let mut rvi = pg::inspect_node(sift_pg_base::pg::borrow::PgRef::from_raw(vn.cast())).unwrap_or_default();
        if rvi.0 == TAG_RELABEL {
            vn = rvi.3.map_or(core::ptr::null_mut(), |n| n.as_ptr()).cast();
            rvi = pg::inspect_node(sift_pg_base::pg::borrow::PgRef::from_raw(vn.cast())).unwrap_or_default();
        }
        if rvi.0 != TAG_VAR || rvi.7 != 1 || rvi.9 != 0 || rvi.8 <= 0 {
            return Ok(false);
        }
        let var_attno = rvi.8;
        let var_type = rvi.1;
        c.range.is_str = var_type == TEXTOID;
        let Some(l) = heap_att_leaf_impl(host, lay, var_attno)? else {
            return Ok(false);
        };
        let type_ok = if c.range.is_str { l.vtype == SCV_CODE } else { l.vtype == SCV_I32 || l.vtype == SCV_I64 };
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
            let collid = rni.2;
            if rki.1 != TEXTOID || collid == 0 || (c.range.collid != 0 && c.range.collid != collid) {
                return Ok(false);
            }
            if !rni.5 {
                return Ok(false);
            }
            c.range.collid = collid;
            let rt = pg::scan_datum_get_text_pp(rki.6)?;
            let bytes = crate::guard::opt_slice(rt.0.cast(), rt.1 as usize);
            if matches!(strat, BT_LESS | BT_LESS_EQUAL | BT_EQUAL)
                && !rc_str_side(&mut c.range, true, bytes, strat == BT_LESS)?
            {
                return Ok(false);
            }
            if matches!(strat, BT_GREATER | BT_GREATER_EQUAL | BT_EQUAL) {
                return rc_str_side(&mut c.range, false, bytes, strat == BT_GREATER);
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
unsafe fn bind_range_count(
    a: &SiftSrcFoldArgsC,
    scan: Option<&SiftF1ScanC>,
    cx: McxtRef<'_>,
) -> Result<Option<RangeCount>, SiftError> {
    let Some(rd) = (unsafe { count_only_reader(a, scan) }) else { return Ok(None) };
    let caps = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 14, p0: ptr::from_ref(rd).cast_mut()).try_run()?
    };
    if !caps.b3 {
        return Ok(None);
    }
    let _in_cx = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) };
    let lay = unsafe { super::cube::layout_of(a)? };
    let mut rc = RangeCount {
        sink: SiftF1UnitSinkC { offer: Some(rc_offer_c_tramp), arg: ptr::null_mut() },
        next: ptr::null(),
        group: a.group,
        stats: a.stats,
        cx: cx.as_ptr(),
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
    };
    for clause in unsafe { count_clauses(a) } {
        let Some(clause) = clause else { return Ok(None) };
        if !unsafe { rc_bind(&mut rc, &*a.host, lay, clause)? } {
            return Ok(None);
        }
    }
    Ok((rc.leaf >= 0).then_some(rc))
}
pub unsafe extern "C" fn sift_f1_range_count_begin(
    a: *const SiftSrcFoldArgsC,
    scan: *const SiftF1ScanC,
    cx: *mut HostMemCtx,
    next: *mut SiftF1UnitSinkC,
) -> *mut SiftF1UnitSinkC {
    unsafe {
        pg_global::result_out(next, |out| {
            let cx = McxtRef::from_raw(cx);
            if let Some(mut rc) = bind_range_count(&*a, scan.as_ref(), cx)? {
                rc.next = next;
                let (raw, _) = crate::pg::mcxt::pg_own_box(cx.as_ptr(), rc)?;
                (*raw).sink.arg = raw.cast();
                *out = ptr::addr_of_mut!((*raw).sink);
            }
            Ok(())
        })
    }
}
unsafe extern "C" fn rc_offer_c_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_global::result(|| {
            out = rc_offer_impl(&mut *arg.cast(), &UnitReader::new(rd, src, &*unit))?;
            Ok(())
        });
    }
    out
}
