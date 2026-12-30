use crate::abi::vec::CSiftStrView;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::test::pg::{
    SiftTestPgArgs, TestResult, fc_arg, fc_bool, fc_i32, fc_i64, fc_oid, fc_string, form_tuple,
    init_srf, make_i64_array, make_text_array, pg_datum_fmt, pg_op, pg_palloc_aligned, pg_raise,
    read_i32_arr, read_text_arr, srf_put, str_to_text_datum,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, Ordering};
use sift_abi::SiftErrBuf;
use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SVEC_BOOL,
    SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW,
};
use sift_abi::pg::{FLOAT4OID, INT2OID};
use sift_pg_base::zero::FromZeros;
use std::ffi::CString;
use std::sync::Mutex;
#[repr(C)]
struct CStoreAtt {
    attno: i16,
    _pad0: i16,
    typid: u32,
    typmod: i32,
    vec_type: u32,
    scale: i16,
    prec: i16,
    is_wide: bool,
    _pad1: [u8; 3],
}
#[repr(C)]
struct CStoreSchema {
    natts: c_int,
    _pad0: c_int,
    atts: *const CStoreAtt,
    _rest: [u8; 48],
}
sift_pg_base::from_zeros!(CStoreSchema);
#[repr(C)]
#[derive(Default)]
struct CStoreStats {
    live_rows: f64,
    stored_bytes: u64,
    allvis_frac: f64,
    _rest: [u8; 16],
}
#[repr(C)]
struct CStoreOpsHead {
    name: *const c_char,
    any_am: bool,
    owns_rel: Option<unsafe extern "C" fn(u32, bool) -> bool>,
    schema: Option<unsafe extern "C" fn(u32, bool, *mut CStoreSchema) -> bool>,
    stats: Option<unsafe extern "C" fn(u32, bool, *mut CStoreStats) -> bool>,
    open: Option<
        unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void, bool) -> *mut CStoreSource,
    >,
    leaf_holds: Option<unsafe extern "C" fn(u32, bool, c_int, c_int) -> bool>,
}
#[repr(C)]
struct CStoreBatch {
    n: u16,
    _pad: [u8; 6],
    col: *const CSiftVec,
    masks: *const c_void,
    mask: *const u64,
    tag: *const u64,
    _rest: [u8; 8],
}
sift_pg_base::from_zeros!(CStoreBatch);
#[repr(C)]
struct CStoreSource {
    next: Option<unsafe extern "C" fn(*mut CStoreSource, *mut CStoreBatch) -> bool>,
    skip: *const c_void,
    fetch: Option<
        unsafe extern "C" fn(
            *mut CStoreSource,
            u64,
            *const i16,
            c_int,
            *mut u64,
            *mut bool,
        ) -> bool,
    >,
    close: Option<unsafe extern "C" fn(*mut CStoreSource)>,
    _rest: [u8; 16],
}
#[inline]
const fn store_att_class(vec_type: u32) -> c_int {
    (match vec_type {
        SVEC_BOOL => SAGG_C_BOOL,
        SVEC_I32 => SAGG_C_I32,
        SVEC_I64 | SVEC_NUM64 => SAGG_C_I64,
        SVEC_F64 => SAGG_C_F64,
        SVEC_STRVIEW => SAGG_C_TEXT,
        _ => SAGG_C_DATUM,
    }) as i32
}
pub fn run_store_ops(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    unsafe {
        let relid = fc_oid(fcinfo, 0, err)?;
        let is_table = fc_bool(fcinfo, 1, err)?;
        let mut a = SiftTestPgArgs {
            u0: u64::from(relid),
            b0: is_table,
            n0: 0,
            ..Default::default()
        };
        pg_op(13, &mut a, err)?;
        if a.p0.is_null() {
            return Ok((0, true));
        }
        let ops = &*a.p0.cast::<CStoreOpsHead>();
        let name_s = sift_pg_base::cstr::cstr_lossy(ops.name);
        let mut schema: CStoreSchema = FromZeros::new_zeroed();
        if let Some(f) = ops.schema {
            f(relid, is_table, &mut schema);
        }
        if schema.atts.is_null() {
            let vals = [str_to_text_datum(&name_s, err)?, 0, 0, 0, 0, 0];
            let nulls = [false, true, true, true, true, true];
            return Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false));
        }
        let mut stats = CStoreStats::default();
        if let Some(f) = ops.stats {
            f(relid, is_table, &mut stats);
        }
        let (mut types, mut holds) = (String::new(), String::new());
        for att in 1..=(schema.natts as usize) {
            let s = &*schema.atts.add(att - 1);
            if att > 1 {
                types.push(',');
            }
            types.push_str(&format!(
                "{}{}",
                s.vec_type,
                if s.is_wide { "w" } else { "" }
            ));
            let h = ops.leaf_holds.map_or(false, |f| {
                f(relid, is_table, att as i32, store_att_class(s.vec_type))
            });
            holds.push(if h { '1' } else { '0' });
        }
        let vals = [
            str_to_text_datum(&name_s, err)?,
            str_to_text_datum(&types, err)?,
            stats.live_rows.to_bits(),
            stats.stored_bytes,
            stats.allvis_frac.to_bits(),
            str_to_text_datum(&holds, err)?,
        ];
        let nulls = [false; 6];
        Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false))
    }
}
pub fn run_store_rows(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    unsafe {
        let rsi = init_srf(fcinfo, err)?;
        let relid = fc_oid(fcinfo, 0, err)?;
        let is_table = fc_bool(fcinfo, 1, err)?;
        let (want, _) = read_i32_arr(fcinfo, 2, &mut *err)?;
        let (_, q_null, _) = fc_arg(fcinfo, 3, err)?;
        let mut oa = SiftTestPgArgs {
            u0: u64::from(relid),
            b0: is_table,
            n0: 0,
            ..Default::default()
        };
        pg_op(13, &mut oa, err)?;
        if oa.p0.is_null() {
            return Err(pg_raise(
                0,
                &format!("no storage format owns relation {relid}"),
                err,
            ));
        }
        let ops = &*oa.p0.cast::<CStoreOpsHead>();
        let _estate_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let mut ea = SiftTestPgArgs {
            n0: 2,
            ..Default::default()
        };
        pg_op(13, &mut ea, err)?;
        let (estate, _old_cx) = (ea.p0, ea.p1);
        let mut schema: CStoreSchema = FromZeros::new_zeroed();
        if let Some(f) = ops.schema {
            f(relid, is_table, &mut schema);
        }
        let in_buf = pg_palloc_aligned(10_632, 8, true, err)?;
        let inp = in_buf.cast::<CSiftAggInput>();
        let mut ia = SiftTestPgArgs {
            p0: in_buf,
            u0: u64::from(relid),
            b0: is_table,
            n0: 1,
            ..Default::default()
        };
        pg_op(13, &mut ia, err)?;
        let mut outfns = Vec::with_capacity(want.len());
        for (i, &att) in want.iter().enumerate() {
            let sa = &*schema.atts.add((att - 1) as usize);
            let cls = store_att_class(sa.vec_type);
            if !ops
                .leaf_holds
                .map_or(false, |f| f(relid, is_table, att, cls))
            {
                return Err(pg_raise(
                    0,
                    &format!("attribute {att} of relation {relid} is not a leaf"),
                    err,
                ));
            }
            let col = &mut (*inp).col[i];
            col.attno = att as i16;
            col.typid = sa.typid;
            col.r#type = sa.vec_type;
            col.scale = sa.scale;
            col.prec = sa.prec as u8;
            let mut fa = SiftTestPgArgs {
                n0: 10,
                n1: sa.typid as i32,
                ..Default::default()
            };
            pg_op(8, &mut fa, err)?;
            outfns.push(fa.u0 as u32);
        }
        (*inp).ncols = want.len() as i32;
        let mut ba = SiftTestPgArgs {
            p0: in_buf,
            p1: estate,
            n0: 5,
            ..Default::default()
        };
        pg_op(13, &mut ba, err)?;
        let quals_ptr = if !q_null {
            let qatt = fc_i32(fcinfo, 3, err)?;
            let qval = fc_i64(fcinfo, 4, err)?;
            let sa = &*schema.atts.add((qatt - 1) as usize);
            let key_att = if is_table {
                qatt
            } else {
                i32::from((*inp).keys[(qatt - 1) as usize])
            };
            let qb = pg_palloc_aligned(41_616, 8, true, err)?;
            let mut qa = SiftTestPgArgs {
                p0: in_buf,
                p1: qb,
                u0: u64::from(sa.typid),
                i0: qval,
                n0: 4,
                n1: key_att,
                ..Default::default()
            };
            pg_op(13, &mut qa, err)?;
            if !qa.b0 {
                return Err(pg_raise(
                    0,
                    &format!("the engine does not compile the qual on attribute {qatt}"),
                    err,
                ));
            }
            qb
        } else {
            ptr::null_mut()
        };
        let src = match ops.open {
            Some(f) => f(estate, in_buf, quals_ptr, false),
            None => ptr::null_mut(),
        };
        let mut b: CStoreBatch = FromZeros::new_zeroed();
        let (mut batch_num, next_fn) = (0i32, (*src).next);
        while let Some(nf) = next_fn {
            if !nf(src, &mut b) {
                break;
            }
            batch_num += 1;
            for r in 0..(b.n as usize) {
                if !b.mask.is_null() && ((*b.mask.add(r >> 6)) >> (r & 63)) & 1 == 0 {
                    continue;
                }
                let tag = *b.tag.add(r);
                let tid_p = pg_palloc_aligned(6, 2, true, err)?;
                let blk = (tag >> 16) as u32;
                let off = (tag & 0xFFFF) as u16;
                let tp = tid_p.cast::<u16>();
                *tp = (blk >> 16) as u16;
                *tp.add(1) = (blk & 0xFFFF) as u16;
                *tp.add(2) = off;
                let mut row_strs: Vec<Option<String>> = Vec::with_capacity(want.len());
                for (i, &att) in want.iter().enumerate() {
                    let v = &*b.col.add(i);
                    let valid = ((*v.valid.add(r >> 6)) >> (r & 63)) & 1 != 0;
                    let nan = !v.nan.is_null() && ((*v.nan.add(r >> 6)) >> (r & 63)) & 1 != 0;
                    if nan {
                        row_strs.push(Some("NaN".to_owned()));
                    } else if !valid {
                        row_strs.push(None);
                    } else {
                        let sa = &*schema.atts.add((att - 1) as usize);
                        let s = match v.r#type {
                            SVEC_BOOL => {
                                let bv = *v.data.cast::<u8>().add(r) != 0;
                                if bv { "true" } else { "false" }.to_owned()
                            }
                            SVEC_STRVIEW => {
                                let sv = &*v.data.cast::<CSiftStrView>().add(r);
                                String::from_utf8_lossy(sv.as_bytes()).into_owned()
                            }
                            _ => {
                                let d = match v.r#type {
                                    SVEC_I32 => {
                                        let x =
                                            core::ptr::read_unaligned(v.data.cast::<i32>().add(r));
                                        if sa.typid == INT2OID {
                                            (x as i16) as u64
                                        } else {
                                            x as u64
                                        }
                                    }
                                    SVEC_I64 => {
                                        core::ptr::read_unaligned(v.data.cast::<i64>().add(r))
                                            as u64
                                    }
                                    SVEC_F64 => {
                                        let fv =
                                            core::ptr::read_unaligned(v.data.cast::<f64>().add(r));
                                        if sa.typid == FLOAT4OID {
                                            let mut fa = SiftTestPgArgs {
                                                n0: 9,
                                                f0: fv,
                                                ..Default::default()
                                            };
                                            pg_op(8, &mut fa, err)?;
                                            fa.u0
                                        } else {
                                            fv.to_bits()
                                        }
                                    }
                                    SVEC_NUM64 => {
                                        let iv =
                                            core::ptr::read_unaligned(v.data.cast::<i64>().add(r));
                                        let mut na = SiftTestPgArgs {
                                            n0: 7,
                                            i0: iv,
                                            n1: i32::from(v.scale),
                                            ..Default::default()
                                        };
                                        pg_op(8, &mut na, err)?;
                                        na.u0
                                    }
                                    _ => core::ptr::read_unaligned(v.data.cast::<u64>().add(r)),
                                };
                                pg_datum_fmt(4, d, 0.0, outfns[i] as i32, err)?
                            }
                        };
                        row_strs.push(Some(s));
                    }
                }
                let row_arr = make_text_array(&row_strs, err)?;
                let mut attnos: Vec<i16> = Vec::with_capacity(want.len());
                for &att in &want {
                    attnos.push(if is_table {
                        att as i16
                    } else {
                        (*inp).keys[(att - 1) as usize]
                    });
                }
                let mut fvals = vec![0u64; want.len()];
                let mut fnulls = vec![false; want.len()];
                let fetched_ok = (*src).fetch.map_or(false, |ff| {
                    ff(
                        src,
                        tag,
                        attnos.as_ptr(),
                        want.len() as i32,
                        fvals.as_mut_ptr(),
                        fnulls.as_mut_ptr(),
                    )
                });
                let fetched_arr = if fetched_ok {
                    let mut fstrs = Vec::with_capacity(want.len());
                    for i in 0..want.len() {
                        if fnulls[i] {
                            fstrs.push(None);
                        } else {
                            let s = if { (*b.col.add(i)).r#type } == SVEC_BOOL {
                                if fvals[i] != 0 { "true" } else { "false" }.to_owned()
                            } else {
                                pg_datum_fmt(4, fvals[i], 0.0, outfns[i] as i32, err)?
                            };
                            fstrs.push(Some(s));
                        }
                    }
                    Some(make_text_array(&fstrs, err)?)
                } else {
                    None
                };
                let out_vals = [
                    batch_num as u64,
                    u64::from(b.n),
                    tid_p as usize as u64,
                    row_arr,
                    fetched_arr.unwrap_or(0),
                ];
                let out_nulls = [false, false, false, false, fetched_arr.is_none()];
                srf_put(rsi.cast(), &out_vals, &out_nulls, err)?;
            }
        }
        if let Some(cf) = (*src).close {
            cf(src);
        }
        drop(_estate_mcxt);
        let mut ca = SiftTestPgArgs {
            p0: estate,
            n0: 3,
            ..Default::default()
        };
        pg_op(13, &mut ca, err)?;
        Ok((0, true))
    }
}
static BRIDGE_ENABLED: AtomicI32 = AtomicI32::new(0);
#[derive(Copy, Clone, Default)]
struct CardResult {
    npreds: i32,
    nrest: i32,
    replaced: bool,
    pg_rows: f64,
    rows: f64,
    calls: i32,
}
static CARD_RESULT: Mutex<CardResult> = Mutex::new(CardResult {
    npreds: 0,
    nrest: 0,
    replaced: false,
    pg_rows: 0.0,
    rows: 0.0,
    calls: 0,
});
fn dispatch_bridge_hook(n0: i32, en: i32, a: &mut SiftTestPgArgs) {
    let mut eb = SiftErrBuf::default();
    a.n0 = n0;
    a.n1 = en;
    let _ = pg_op(14, a, &mut eb);
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bridge_upper_hook(
    root: *mut sift_abi::HostPlannerInfo,
    stage: c_int,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    extra: *mut c_void,
) {
    let en = BRIDGE_ENABLED.load(Ordering::Relaxed);
    if (en & 7) != 0 {
        let mut a = SiftTestPgArgs {
            p0: root.cast(),
            p1: input_rel,
            p2: output_rel,
            p3: extra,
            i0: i64::from(stage),
            ..Default::default()
        };
        dispatch_bridge_hook(13, en, &mut a);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bridge_rel_hook(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
    rti: u32,
    rte: *mut c_void,
) {
    let en = BRIDGE_ENABLED.load(Ordering::Relaxed);
    if (en & 24) != 0 {
        let mut a = SiftTestPgArgs {
            p0: root.cast(),
            p1: rel.cast(),
            p2: rte,
            u0: u64::from(rti),
            ..Default::default()
        };
        dispatch_bridge_hook(14, en, &mut a);
        if a.b1
            && let Ok(mut g) = CARD_RESULT.lock()
        {
            g.npreds = a.i0 as i32;
            g.nrest = a.i1 as i32;
            g.pg_rows = a.f0;
            g.replaced = a.b0;
            g.rows = a.f1;
            g.calls += 1;
        }
    }
}
pub fn run_agg_guards(
    _fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let mut a = SiftTestPgArgs {
        n0: 15,
        ..Default::default()
    };
    pg_op(14, &mut a, err)?;
    Ok((a.n1 as u64, false))
}
pub fn run_agg_query_rls(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let sql = fc_string(fcinfo, 0, err)?;
    let cs = CString::new(sql).unwrap_or_default();
    let mut a = SiftTestPgArgs {
        p0: cs.as_ptr().cast_mut().cast(),
        n0: 6,
        ..Default::default()
    };
    pg_op(14, &mut a, err)?;
    Ok((u64::from(a.b0), false))
}
fn spi_run_lines(sql: &str, bridges: i32, err: *mut SiftErrBuf) -> TestResult<Vec<String>> {
    let was = BRIDGE_ENABLED.swap(bridges, Ordering::SeqCst);
    let mut h_on = SiftTestPgArgs {
        n0: 2,
        b0: bridges == 0,
        ..Default::default()
    };
    pg_op(14, &mut h_on, err)?;
    let cs = CString::new(sql).unwrap_or_default();
    let mut ex = SiftTestPgArgs {
        p0: cs.as_ptr().cast_mut().cast(),
        n0: 4,
        ..Default::default()
    };
    let res = pg_op(14, &mut ex, err);
    let mut lines = Vec::new();
    if res.is_ok() {
        for r in 0..ex.u0 {
            let mut line = String::new();
            for c in 1..=ex.n1 {
                let mut gv = SiftTestPgArgs {
                    u0: r,
                    n0: 5,
                    n1: c,
                    ..Default::default()
                };
                pg_op(14, &mut gv, err)?;
                if c > 1 {
                    line.push('|');
                }
                if gv.p0.is_null() {
                    line.push_str("NULL");
                } else {
                    line.push_str(&unsafe {
                        sift_pg_base::cstr::cstr_lossy(gv.p0.cast::<c_char>())
                    });
                }
            }
            lines.push(line);
        }
    }
    let mut h_off = SiftTestPgArgs {
        n0: 3,
        ..Default::default()
    };
    let restored = pg_op(14, &mut h_off, err);
    BRIDGE_ENABLED.store(was, Ordering::SeqCst);
    res?;
    restored?;
    Ok(lines)
}
pub fn run_agg_check(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let sql = fc_string(fcinfo, 0, err)?;
    let node = fc_string(fcinfo, 1, err)?;
    let (_, b_null, _) = fc_arg(fcinfo, 2, err)?;
    let bridges = if b_null {
        0
    } else {
        let (names, _) = read_text_arr(fcinfo, 2, err)?;
        let mut m = 0;
        for s in names {
            m |= match s.as_str() {
                "topn" => 1,
                "window" => 2,
                "stream" => 4,
                "sip" => 8,
                "card" => 16,
                _ => 0,
            };
        }
        m
    };
    let ordered = fc_bool(fcinfo, 3, err)?;
    pg_op(
        14,
        &mut SiftTestPgArgs {
            n0: 0,
            ..Default::default()
        },
        err,
    )?;
    let plan = spi_run_lines(&format!("EXPLAIN (COSTS OFF) {sql}"), bridges, err)?;
    let needle = if node.is_empty() {
        "Custom Scan (Sift "
    } else {
        node.as_str()
    };
    let found = plan.iter().any(|l| l.contains(needle));
    let mut with = spi_run_lines(&sql, bridges, err)?;
    let mut without = spi_run_lines(&sql, 0, err)?;
    pg_op(
        14,
        &mut SiftTestPgArgs {
            n0: 1,
            ..Default::default()
        },
        err,
    )?;
    let verdict = if !node.is_empty() && !found {
        "the plan has no such node".to_owned()
    } else if node.is_empty() && found {
        "the plan has a node of the bridges".to_owned()
    } else if with.len() != without.len() {
        format!(
            "{} rows with the bridges, {} without",
            with.len(),
            without.len()
        )
    } else {
        if !ordered {
            with.sort();
            without.sort();
        }
        let mut v = "ok".to_owned();
        for (i, (a, b)) in with.iter().zip(without.iter()).enumerate() {
            if a != b {
                v = format!("row {}: {a}, without the bridges {b}", i + 1);
                break;
            }
        }
        v
    };
    Ok((str_to_text_datum(&verdict, err)?, false))
}
fn heap_value(
    row: *mut c_void,
    desc: *mut sift_abi::PgTupleDesc,
    att: i32,
    err: *mut SiftErrBuf,
) -> TestResult<Option<u64>> {
    let mut a = SiftTestPgArgs {
        p0: row,
        p1: desc.cast(),
        n0: 8,
        n1: att,
        ..Default::default()
    };
    pg_op(14, &mut a, err)?;
    Ok((!a.b0).then_some(a.u0))
}
fn filter_ids(
    input: &crate::shared::plan::expr_lower::CSiftAggInput,
    prog: *const c_void,
    tcx: *mut sift_abi::HostMemCtx,
    table: &SiftTestPgArgs,
    id_att: i32,
    err: *mut SiftErrBuf,
) -> TestResult<Vec<u64>> {
    use crate::abi::pg_leaves::c_try;
    use crate::vexpr::dkey::sift_vexpr_ctx_new;
    use crate::vexpr::eval::CSiftVexprMaskIn;
    use sift_abi::agg::SVEC_DATUM;
    use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS};
    let fail = |e| unsafe { crate::guard::write_error(err, &e) };
    let ctx = unsafe { c_try(|| sift_vexpr_ctx_new(tcx.cast())) }.map_err(fail)?;
    let cols = &input.col[..input.ncols as usize];
    let masks = &input.mask[..input.nmasks as usize];
    let mut vecs = Vec::with_capacity(cols.len());
    for col in cols {
        let mut v = CSiftVec::empty_typed(col.r#type);
        v.data = pg_palloc_aligned((VEC_LEN + VEC_PAD) * 8, VEC_ALIGN, true, err)?.cast();
        v.valid = pg_palloc_aligned(VEC_WORDS * 8, VEC_ALIGN, true, err)?.cast();
        v.scale = col.scale;
        if col.r#type == SVEC_DATUM {
            v.typid = col.typid;
            v.typlen = -1;
            v.typbyval = false;
        }
        vecs.push(v);
    }
    let mut bools = vec![([0u64; VEC_WORDS], [0u64; VEC_WORDS]); masks.len()];
    let rows =
        unsafe { crate::guard::opt_slice(table.p1.cast::<*mut c_void>(), table.u1 as usize) };
    let mut ids = Vec::new();
    for chunk in rows.chunks(VEC_LEN) {
        let attr = |row, key: i16| {
            heap_value(
                row,
                table.p3.cast(),
                input.keys[key as usize - 1].into(),
                err,
            )
        };
        for (v, col) in vecs.iter_mut().zip(cols) {
            v.len = chunk.len() as u16;
            let valid = unsafe { crate::guard::opt_slice_mut(v.valid, VEC_WORDS) };
            valid.fill(0);
            for (r, &row) in chunk.iter().enumerate() {
                let Some(d) = attr(row, col.attno)? else {
                    continue;
                };
                valid[r / 64] |= 1 << (r % 64);
                let value = match col.r#type {
                    SVEC_F64 if col.typid == FLOAT4OID => {
                        unsafe { crate::host::sift_f4_datum_wide(d as usize) }.to_bits()
                    }
                    SVEC_NUM64 => crate::win::winx_glue::numeric_scaled(d, col.scale.into())
                        .map_err(fail)?
                        .ok_or_else(|| pg_raise(0, "invalid scaled numeric", err))?
                        as u64,
                    _ if col.typid == INT2OID => d as i16 as u64,
                    _ => d,
                };
                unsafe {
                    if col.r#type == SVEC_I32 {
                        core::ptr::write_unaligned(v.data.cast::<i32>().add(r), value as i32);
                    } else {
                        core::ptr::write_unaligned(v.data.cast::<u64>().add(r), value);
                    }
                }
            }
        }
        for ((bits, valid), m) in bools.iter_mut().zip(masks) {
            bits.fill(0);
            valid.fill(0);
            for (r, &row) in chunk.iter().enumerate() {
                if let Some(d) = attr(row, m.attno)? {
                    valid[r / 64] |= 1 << (r % 64);
                    if d != 0 {
                        bits[r / 64] |= 1 << (r % 64);
                    }
                }
            }
        }
        let mb: Vec<_> = bools
            .iter()
            .map(|(bits, valid)| CSiftVexprMaskIn {
                bits: bits.as_ptr(),
                valid: valid.as_ptr(),
            })
            .collect();
        let mut batch: CStoreBatch = FromZeros::new_zeroed();
        batch.n = chunk.len() as u16;
        batch.col = vecs.as_ptr();
        batch.masks = mb.as_ptr().cast();
        let mut selected = [0u64; VEC_WORDS];
        unsafe {
            c_try(|| {
                crate::host::sift_agg_vexpr_filter(
                    ctx.cast(),
                    prog.cast(),
                    (&raw const batch).cast(),
                    selected.as_mut_ptr(),
                )
            })
        }
        .map_err(fail)?;
        for (r, &row) in chunk.iter().enumerate() {
            if selected[r / 64] & (1 << (r % 64)) != 0 {
                ids.extend(heap_value(row, table.p3.cast(), id_att, err)?);
            }
        }
    }
    Ok(ids)
}
pub fn run_agg_filter(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let indexoid = fc_oid(fcinfo, 0, err)?;
    let where_s = fc_string(fcinfo, 1, err)?;
    let (p_val, p_null, _) = fc_arg(fcinfo, 2, err)?;
    let cs = CString::new(where_s).unwrap_or_default();
    let in_buf = pg_palloc_aligned(10_632, 8, true, err)?;
    let prog_buf = pg_palloc_aligned(41_616, 8, true, err)?;
    let mut qa = SiftTestPgArgs {
        p0: cs.as_ptr().cast_mut().cast(),
        p1: in_buf,
        p2: prog_buf,
        u0: u64::from(indexoid),
        u1: p_val,
        b0: p_null,
        n0: 9,
        ..Default::default()
    };
    pg_op(14, &mut qa, err)?;
    if !qa.b1 {
        return Ok((0, true));
    }
    let id_att = qa.n1;
    let _estate_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut()) };
    let mut ea = SiftTestPgArgs {
        n0: 2,
        ..Default::default()
    };
    pg_op(13, &mut ea, err)?;
    let (estate, _old_cx) = (ea.p0, ea.p1);
    let mut keys = [0i16; 32];
    let mut ca = SiftTestPgArgs {
        n0: 3,
        ..Default::default()
    };
    pg_op(9, &mut ca, err)?;
    let tcx = ca.p0;
    let mut la = SiftTestPgArgs {
        p0: tcx,
        p1: estate,
        p2: keys.as_mut_ptr().cast(),
        u0: u64::from(indexoid),
        n0: 7,
        ..Default::default()
    };
    pg_op(14, &mut la, err)?;
    let ids = filter_ids(
        unsafe { &*in_buf.cast() },
        prog_buf,
        tcx.cast(),
        &la,
        id_att,
        err,
    )?;
    pg_op(
        9,
        &mut SiftTestPgArgs {
            p0: tcx,
            n0: 4,
            ..Default::default()
        },
        err,
    )?;
    drop(_estate_mcxt);
    pg_op(
        13,
        &mut SiftTestPgArgs {
            p0: estate,
            n0: 3,
            ..Default::default()
        },
        err,
    )?;
    Ok((make_i64_array(&ids, err)?, false))
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_test_f64_order(value: f64) -> i64 {
    sift_agg_exec::topn::tourn::f64_order_i64(value)
}
pub fn run_agg_card(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let sql = fc_string(fcinfo, 0, err)?;
    if let Ok(mut g) = CARD_RESULT.lock() {
        *g = CardResult::default();
    }
    pg_op(
        14,
        &mut SiftTestPgArgs {
            n0: 0,
            ..Default::default()
        },
        err,
    )?;
    let _ = spi_run_lines(&format!("EXPLAIN (COSTS OFF) {sql}"), 16, err)?;
    pg_op(
        14,
        &mut SiftTestPgArgs {
            n0: 1,
            ..Default::default()
        },
        err,
    )?;
    let r = CARD_RESULT.lock().map(|g| *g).unwrap_or_default();
    let vals = [
        r.npreds as u64,
        r.nrest as u64,
        u64::from(r.replaced),
        r.pg_rows.to_bits(),
        r.rows.to_bits(),
        r.calls as u64,
    ];
    let nulls = [false; 6];
    Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false))
}
