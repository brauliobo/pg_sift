use sift_pg_base::pg::frame::global as pg_global;
#[repr(C)]
struct UnionRanges {
    n: i32,
    bounds: [[i64; 2]; 0],
}
use crate::common::call_eb;
use crate::common::{bms_is_member, pfree};
use crate::consts::{
    BTEQUAL, BTGREATER, BTGREATEREQUAL, BTLESS, BTLESSEQUAL, INT8LESS_OP, SIFT_COL_SHAPE_PREDS, SIFT_KEY_PLAN_EMPTY,
    SIFT_KEY_PLAN_FULL, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_GT, SIFT_KEY_PRED_LE, SIFT_KEY_PRED_LT, SIFT_ROW_BOUNDS_MAX,
    SK_ISNULL, SK_ROW_END, SK_ROW_HEADER, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL,
};
use crate::leaf::pg_req::{
    cbs_ext, expr, f2_mcxt_create, f2_palloc_in, f2_type_oid, scan, sift_f2as_fetch_attr, sift_f2as_invalidate,
    sift_f2as_invariant, sift_f2as_key_numeric, sift_f2as_key_plan, sift_f2as_key_set, sift_f2as_key_union,
    sift_f2as_key_value, sift_f2as_numeric_exception, sift_f2as_pg_phase, sift_f2as_rel_key_spec, sift_f2as_row_bound,
    sift_f2as_scan_append, sift_f2as_scan_preds, sift_f2as_slot_create, sift_f2as_sort_begin, sift_f2as_text_datum,
    sift_f2as_time_window, sift_f2as_tuple_desc, sift_f2as_tuple_entry, sift_f2as_tuple_finalize,
};
use crate::proj::ordered_tuples::f2_amcanreturn_err;
pub use crate::proj::ordered_tuples::*;
use crate::scan::batch::bridge::CSiftColRelPrefix;
use crate::scan::layout::{OrderedScan, ScanState};
pub use crate::scan::zones::CSiftF2KeyRange;
use crate::source::pred::{CColView, sift_f2_net_lane_preds};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_GE, SIFT_COL_CMP_LE, SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_FLOAT4, SIFT_COLT_INT2, SIFT_COLT_INT4,
    SIFT_COLT_INT8, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
    SIFT_COLT_UUID,
};
use sift_abi::handles::{F2Scan, FormDataPgAttribute};
use sift_abi::pg::INT8OID;
use sift_host::SiftError;
use sift_pg_agg_plan::plan::consts::{SIFT_KEY_COLS_MAX, UUID_LEN};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_sys::pg::IndexScanDescData;
use sift_pg_sys::pg::ScanKeyData;
use sift_pg_table::col_am::preds::sift_col_preds_keep;
#[inline]
fn xtime_pair(a: u32, b: u32) -> bool {
    matches!((a, b), (1082, 1114 | 1184) | (1114, 1082 | 1184) | (1184, 1082 | 1114))
}
unsafe fn f2as_row_bound_err(
    r_rel: *const CSiftColRelPrefix,
    f_rel: &sift_pg_table::types::CSiftF2Rel,
    desc: *mut sift_abi::PgTupleDesc,
    rk: &ScanKeyData,
    bound: &mut crate::scan::layout::RowBound,
    lead: &mut sift_pg_col::host::types::CColPred,
    lead_val: *mut sift_pg_col::host::types::CColValue,
) -> Result<bool, SiftError> {
    unsafe {
        let op = rk.sk_strategy;
        if op < BTLESS || op > BTGREATER || op == BTEQUAL {
            return Ok(false);
        }
        let sub = rk.sk_argument as *const ScanKeyData;
        let first: *const c_int = (&*r_rel).first;
        let mut n = 0usize;
        let mut m = sub;
        loop {
            let mr = &*m;
            let t = mr.sk_subtype;
            let rtok = matches!(t, 21 | 23 | 20 | 1082 | 1114 | 1184);
            let att = mr.sk_attno as usize;
            if n >= f_rel.nkey()
                || (opt_slice(first, att + 1)[att] != i32::from(f_rel.key_cols()[n]))
                || (mr.sk_flags & SK_ISNULL) != 0
                || !rtok
            {
                return Ok(false);
            }
            let ar = crate::scan::zones_dyn::attribute(desc.cast(), i32::from(mr.sk_attno) - 1)?;
            let base_oid = call_eb(|eb| f2_type_oid(0, ar.type_id, ptr::null_mut(), eb))?;
            if xtime_pair(base_oid, t) {
                return Ok(false);
            }
            let mut cv: sift_pg_col::host::types::CColValue = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut kr = expr::F2AsKeyValue { type_id: t, datum: mr.sk_argument as u64, key: (&raw mut cv).cast() };
            pg_try(|eb| sift_f2as_key_value(&mut kr, eb))?;
            bound.vals[n] = sift_pg_f2_storage::storage::meta::key_enc::SiftKeyValC {
                isnull: false,
                i: cv.v_bits as i64,
                f: 0.0,
                p: ptr::null(),
                len: 0,
            };
            if n == 0 {
                lead_val.write(cv);
            }
            n += 1;
            if (mr.sk_flags & SK_ROW_END) != 0 {
                break;
            }
            m = m.add(1);
        }
        *lead = sift_pg_base::zero::FromZeros::new_zeroed();
        lead.col = i32::from(f_rel.key_cols()[0]);
        lead.op = if op == BTLESS || op == BTLESSEQUAL { SIFT_COL_CMP_LE } else { SIFT_COL_CMP_GE } as i32;
        lead.nvals = 1;
        lead.vals = lead_val;
        bound.op = match op {
            BTLESS => SIFT_KEY_PRED_LT,
            BTLESSEQUAL => u32::from(SIFT_KEY_PRED_LE),
            BTGREATEREQUAL => u32::from(SIFT_KEY_PRED_GE),
            _ => u32::from(SIFT_KEY_PRED_GT),
        };
        bound.n = n as c_int;
        Ok(true)
    }
}
pub(crate) unsafe fn f2_scan_prepare_err(scan: &sift_abi::HostIndexScan, state: &ScanState) -> Result<(), SiftError> {
    unsafe {
        let index_scan = &mut *scan.as_ptr().cast::<IndexScanDescData>();
        let idx_rel = index_scan.indexRelation;
        let mut ck = sift_r3_pg_scan_col_keys(&*idx_rel.cast())?;
        let all = index_scan.keyData;
        let nall: c_int = index_scan.numberOfKeys;
        let mut plain_buf = [MaybeUninit::<ScanKeyData>::uninit(); 32];
        let plain = if nall <= 32 {
            plain_buf.as_mut_ptr().cast::<ScanKeyData>()
        } else {
            call_eb(|eb| f2_palloc_in(ptr::null_mut(), nall as usize * size_of::<ScanKeyData>(), false, eb))?
                .cast::<ScanKeyData>()
        };

        let mut rows: [*const ScanKeyData; SIFT_KEY_COLS_MAX] = [ptr::null(); SIFT_KEY_COLS_MAX];
        let mut nrows = 0usize;
        let mut byval_ok = true;
        let itupdesc = state.itupdesc.get();
        let natts_td =
            if !itupdesc.is_null() { crate::scan::zones_dyn::attribute(itupdesc.cast(), 0)?.columns } else { 0 };
        for (k, skr) in opt_slice(all.cast_const(), nall.max(0) as usize).iter().enumerate() {
            let sk = ptr::from_ref(skr);
            let flags = skr.sk_flags;
            if (flags & SK_ROW_HEADER) != 0 && nrows < SIFT_KEY_COLS_MAX {
                rows[nrows] = sk;
                nrows += 1;
                byval_ok = false;
            } else {
                sift_pg_base::guard::copy_opt(sk, plain.add(k - nrows), 1);
                if (flags & SK_SEARCHARRAY) != 0 {
                    byval_ok = false;
                } else if (flags & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL)) == 0 {
                    let attno = skr.sk_attno;
                    let sub = skr.sk_subtype;
                    if i32::from(attno) < 1 || i32::from(attno) > natts_td {
                        byval_ok = false;
                    } else {
                        let ar = crate::scan::zones_dyn::attribute(itupdesc.cast(), i32::from(attno) - 1)?;
                        if !ar.by_value || (sub != 0 && sub != ar.type_id) {
                            byval_ok = false;
                        }
                    }
                }
            }
        }
        let scx = state.cx.get();
        let n_ext = state.n_ext_preds.get();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scx);
        state.rescan_keys_byval.set(byval_ok);

        let pred_cap = ((nall.max(0) as usize) * (1 + SIFT_COL_SHAPE_PREDS) + (n_ext.max(0) as usize)).max(1);
        let preds = call_eb(|eb| f2_palloc_in(scx, pred_cap * 32, false, eb))?;
        state.preds.set(preds.cast());
        state.npred.set(nall - nrows as c_int);
        let mut spr = expr::F2AsScanPreds {
            scan: scan.as_ptr().cast(),
            batch: (&raw mut ck).cast(),
            predicates: preds.cast(),
            ..Default::default()
        };
        index_scan.keyData = plain;
        index_scan.numberOfKeys = nall - nrows as c_int;
        let matched = pg_try(|eb| sift_f2as_scan_preds(&mut spr, eb));
        state.possible.set(spr.matched);
        index_scan.keyData = all;
        index_scan.numberOfKeys = nall;
        if plain != plain_buf.as_mut_ptr().cast() {
            pfree(plain.cast());
        }
        matched?;
        let mut tir = expr::F2AsInvalidate { relation: idx_rel.cast() };
        pg_try(|eb| sift_f2as_invalidate(&mut tir, eb))?;
        let mut possible = spr.matched;
        if possible {
            let kept = sift_col_preds_keep(preds.cast(), state.npred.get());
            let nl = sift_f2_net_lane_preds(ck.defs, preds.cast(), kept);
            let mut aer = expr::F2AsScanAppend { count: nl, scan: state.raw(), ..Default::default() };
            pg_try(|eb| sift_f2as_scan_append(&mut aer, eb))?;
            state.npred.set(aer.result);
        }
        let mut fr_ptr1: *mut u8 = core::ptr::null_mut();
        let mut cr_ptr1: *mut u8 = core::ptr::null_mut();
        pg_try(|eb| scan::sift_pg_f2scan_f2_rel(idx_rel.cast(), (&raw mut fr_ptr1).cast(), eb))?;
        pg_try(|eb| {
            scan::sift_pg_f2scan_col_rel_private(
                idx_rel.cast(),
                (&raw mut cr_ptr1).cast(),
                Default::default(),
                Default::default(),
                eb,
            )
        })?;
        let f_rel = fr_ptr1;
        let r_rel = cr_ptr1;
        for &row in &rows[..nrows] {
            let nrowcmp = state.nrowcmp.get();
            if !possible || (nrowcmp as usize) >= SIFT_ROW_BOUNDS_MAX {
                break;
            }
            let lv = call_eb(|eb| f2_palloc_in(scx, 48, false, eb))?;
            let np = state.npred.get();
            if f2as_row_bound_err(
                r_rel.cast(),
                &*f_rel.cast(),
                itupdesc.cast(),
                &*row,
                &mut *state.rowcmp[nrowcmp as usize].as_ptr(),
                &mut *preds.cast::<sift_pg_col::host::types::CColPred>().add(np as usize),
                lv.cast(),
            )? {
                state.npred.set(np + 1);
                state.nrowcmp.set(nrowcmp + 1);
            }
        }
        if possible {
            let np = state.npred.get();
            let mut kr = expr::F2AsKeySet {
                count: np,
                relation: idx_rel.cast(),
                spec: f_rel.cast(),
                predicates: preds.cast(),
                keys: state.keys.as_ptr().cast(),
                ..Default::default()
            };
            let mut tr = expr::F2AsTimeWindow {
                count: np,
                spec: f_rel.cast(),
                predicates: preds.cast(),
                window: state.time.as_ptr().cast(),
                ..Default::default()
            };
            pg_try(|eb| sift_f2as_key_set(&mut kr, eb))?;
            pg_try(|eb| sift_f2as_time_window(&mut tr, eb))?;
            possible = kr.valid && tr.valid;
            if possible {
                let r_pref = &*r_rel.cast::<CSiftColRelPrefix>();
                let schema = &*r_pref.schema.cast::<CSiftColSchema>();
                let mut kpr = expr::F2AsKeyPlan {
                    count: np,
                    relation: f_rel.cast(),
                    spec: schema.cols_ptr().cast_mut().cast(),
                    predicates: preds.cast(),
                    keys: state.keys.as_ptr().cast(),
                    plan: state.keyplan.as_ptr().cast(),
                };
                pg_try(|eb| sift_f2as_key_plan(&mut kpr, eb))?;
            }
            let nrowcmp = state.nrowcmp.get();
            let mut kspec = [0u8; 512];
            for i in 0..nrowcmp.max(0) as usize {
                let mut ksr = expr::F2AsRelKeySpec {
                    relation: f_rel.cast(),
                    spec: kspec.as_mut_ptr().cast(),
                    ..Default::default()
                };
                pg_try(|eb| sift_f2as_rel_key_spec(&mut ksr, eb))?;
                if !ksr.valid {
                    break;
                }
                let rb = &mut *state.rowcmp[i].as_ptr();
                let mut rbr = expr::F2AsRowBound {
                    operator: rb.op,
                    count: rb.n,
                    key: kspec.as_mut_ptr().cast(),
                    plan: state.keyplan.as_ptr().cast(),
                    value: (&raw mut rb.vals).cast(),
                };
                pg_try(|eb| sift_f2as_row_bound(&mut rbr, eb))?;
            }
            possible = possible && (*state.keyplan.as_ptr()).state != SIFT_KEY_PLAN_EMPTY;
        }
        let uk = state.union_keys.get();
        if possible && !uk.is_null() {
            let ranges = &*uk.cast::<UnionRanges>();
            for &[lo, hi] in opt_slice(ranges.bounds.as_ptr(), ranges.n.max(0) as usize) {
                if hi - 1 != lo {
                    let mut ur = expr::F2AsKeyUnion {
                        dest: f_rel.cast(),
                        left: crate::common::host_arg(uk),
                        right: state.keys.as_ptr().cast(),
                        spec: scx.cast(),
                    };
                    pg_try(|eb| sift_f2as_key_union(&mut ur, eb))?;
                    (*state.keyplan.as_ptr()).state = SIFT_KEY_PLAN_FULL;
                    break;
                }
            }
        }
        state.possible.set(possible);
        if possible && state.router.get().is_null() {
            let mut rtr_ptr4: *mut u8 = core::ptr::null_mut();
            pg_try(|eb| {
                scan::sift_pg_f2scan_f2_scope_member_router(
                    idx_rel.cast(),
                    index_scan.xs_snapshot.cast(),
                    preds.cast(),
                    scx.cast(),
                    (&raw mut rtr_ptr4).cast(),
                    state.npred.get(),
                    eb,
                )
            })?;
            state.router.set(rtr_ptr4.cast());
        }
        if index_scan.xs_want_itup {
            let col_rel = &*r_rel.cast::<sift_pg_col::am::index_options::CSiftColRel>();
            let r_pref = &*r_rel.cast::<CSiftColRelPrefix>();
            let natts = col_rel.natts;
            let project = state.project.get();
            let want = state.want.get();
            let first_sl = opt_slice(r_pref.first, (natts.max(0) as usize) + 1);
            for a in 1..=natts {
                if (!project || bms_is_member(a, want.cast())) && f2_amcanreturn_err(&*idx_rel.cast(), a)? {
                    let nr = state.nret.get();
                    state.ret_att[nr as usize].set(a);
                    state.ret_leaf[nr as usize].set(first_sl[a as usize]);
                    state.nret.set(nr + 1);
                }
            }
        }
        state.recheck_all.set(ck.recheck);
        state.prepared.set(true);
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2_scan_prepare(scan: *mut sift_abi::HostIndexScan, s: *mut F2Scan) {
    unsafe {
        pg_global::result(|| f2_scan_prepare_err(&*scan, ScanState::of(s)));
    }
}
pub(crate) unsafe fn f2_view_datum_err(
    d: *const CColDef,
    cv: *const CColView,
    r: c_int,
    value: *mut usize,
    att_byval: bool,
    att_len: i16,
) -> Result<bool, SiftError> {
    unsafe {
        let c = &*cv;
        let ru = r as usize;
        let cd = &*d;
        if opt_slice(c.isnull, ru + 1)[ru] {
            if opt_slice(c.tag, ru + 1).get(ru).copied().unwrap_or(0) != 0 {
                if cd.r#type != SIFT_COLT_NUMERIC {
                    let mut er = expr::F2AsInvariant {
                        message: c"sift_col: a value overflowed the index and cannot be returned from it"
                            .as_ptr()
                            .cast_mut(),
                    };
                    pg_try(|eb| sift_f2as_invariant(&mut er, eb))?;
                    return Ok(false);
                }
                let mut req =
                    expr::F2AsNumericException { row: r, view: crate::common::host_arg(cv), ..Default::default() };
                pg_try(|eb| sift_f2as_numeric_exception(&mut req, eb))?;
                *value = req.datum as usize;
                return Ok(true);
            }
            return Ok(false);
        }
        match cd.r#type {
            SIFT_COLT_INT2 => *value = sift_abi::datum::from_i16(opt_slice(c.i, ru + 1)[ru] as i16),
            SIFT_COLT_INT4 | SIFT_COLT_DATE => {
                *value = sift_abi::datum::from_i32(opt_slice(c.i, ru + 1)[ru] as i32);
            }
            SIFT_COLT_INT8 | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ => {
                *value = opt_slice(c.i, ru + 1)[ru] as usize;
            }
            SIFT_COLT_BOOL => *value = usize::from(opt_slice(c.i, ru + 1)[ru] != 0),
            SIFT_COLT_FLOAT4 => *value = sift_pg_base::pg::float4::datum(opt_slice(c.f, ru + 1)[ru]),
            SIFT_COLT_NUMERIC => {
                let mut req = expr::F2AsKeyNumeric {
                    scale: i32::from(cd.scale),
                    key: opt_slice(c.i, ru + 1)[ru],
                    ..Default::default()
                };
                pg_try(|eb| sift_f2as_key_numeric(&mut req, eb))?;
                *value = req.datum as usize;
            }
            SIFT_COLT_TEXT => {
                let mut req = expr::F2AsTextDatum {
                    data: crate::common::host_arg(opt_slice(c.s, ru + 1)[ru]),
                    length: opt_slice(c.slen, ru + 1)[ru] as c_int,
                    ..Default::default()
                };
                pg_try(|eb| sift_f2as_text_datum(&mut req, eb))?;
                *value = req.datum as usize;
            }
            SIFT_COLT_UUID => {
                let sl = opt_slice(c.slen, ru + 1)[ru] as usize;
                if sl != UUID_LEN {
                    let mut er = expr::F2AsInvariant {
                        message: c"sift_col: the uuid of a leaf holds invalid byte length".as_ptr().cast_mut(),
                    };
                    pg_try(|eb| sift_f2as_invariant(&mut er, eb))?;
                    return Ok(false);
                }
                let dst = call_eb(|eb| f2_palloc_in(ptr::null_mut(), UUID_LEN, false, eb))?;

                sift_pg_base::guard::copy_opt(opt_slice(c.s, ru + 1)[ru].cast::<u8>(), dst.cast::<u8>(), UUID_LEN);
                *value = dst as usize;
            }
            SIFT_COLT_OTHER => {
                let s_ptr = opt_slice(c.s, ru + 1)[ru].cast::<u8>();
                if att_byval {
                    let mut img = 0i64;
                    sift_pg_base::guard::copy_opt(s_ptr, (&raw mut img).cast::<u8>(), (att_len as usize).min(8));
                    let mut req = expr::F2AsFetchAttr {
                        attribute: i32::from(att_len),
                        tuple: (&raw mut img).cast(),
                        ..Default::default()
                    };
                    pg_try(|eb| sift_f2as_fetch_attr(&mut req, eb))?;
                    *value = req.datum as usize;
                } else {
                    let sl = opt_slice(c.slen, ru + 1)[ru] as usize;
                    let dst = call_eb(|eb| f2_palloc_in(ptr::null_mut(), sl, false, eb))?;

                    if sl > 0 {
                        sift_pg_base::guard::copy_opt(s_ptr, dst.cast::<u8>(), sl);
                    }
                    *value = dst as usize;
                }
            }
            _ => *value = opt_slice(c.f, ru + 1)[ru].to_bits() as usize,
        }
        Ok(true)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_view_datum(
    d: *const CColDef,
    cv: *const CColView,
    r: c_int,
    value: *mut usize,
    att: *const FormDataPgAttribute,
) -> bool {
    unsafe {
        let mut ok = false;
        let att_pref = &*att.cast::<crate::source::store_schema::AttributePrefix>();
        let att_len: i16 = att_pref.len;
        let att_byval: bool = att.byte_add(sift_pg_base::sys::pg_layout().att_byval).cast::<bool>().read();

        pg_global::result(|| {
            ok = f2_view_datum_err(d, cv, r, value, att_byval, att_len)?;
            Ok(())
        });

        ok
    }
}
pub(crate) unsafe fn f2_sort_tupdesc_err(
    state: &ScanState,
    ordered: Option<&OrderedScan>,
    fwd: bool,
    att: &mut [i16],
    op: &mut [u32],
    coll: &mut [u32],
    nulls_first: &mut [bool],
) -> Result<*mut sift_abi::PgTupleDesc, SiftError> {
    unsafe {
        let nkey: c_int = ordered.map_or(0, |o| o.nkey);
        let nret: c_int = state.nret.get();
        let mut dr = expr::F2AsTupleDesc { columns: nret + 1 + nkey, ..Default::default() };
        pg_try(|eb| sift_f2as_tuple_desc(&mut dr, eb))?;
        let td = dr.descriptor;
        let mut ir = expr::F2AsTupleEntry {
            descriptor: td.cast(),
            attribute: 1,
            name: c"addr".as_ptr().cast_mut(),
            type_id: INT8OID,
            typmod: -1,
            dimensions: 0,
        };
        pg_try(|eb| sift_f2as_tuple_entry(&mut ir, eb))?;
        let itupdesc = state.itupdesc.get();
        for j in 0..nret.max(0) as usize {
            let ar = crate::scan::zones_dyn::attribute(itupdesc.cast(), state.ret_att[j].get() - 1)?;
            ir.attribute = (j + 2) as c_int;
            ir.name = c"c".as_ptr().cast_mut();
            ir.type_id = ar.type_id;
            ir.typmod = ar.typmod;
            ir.dimensions = ar.dimensions;
            pg_try(|eb| sift_f2as_tuple_entry(&mut ir, eb))?;
        }
        let nk = nkey.max(0) as usize;
        let att_sl = &mut att[..nk + 1];
        let op_sl = &mut op[..nk + 1];
        let coll_sl = &mut coll[..nk + 1];
        let nf_sl = &mut nulls_first[..nk + 1];
        let mut comm = 0u32;
        if let Some(ord) = ordered {
            for k in 0..nk {
                let a_no = (nret + 2 + k as c_int) as i16;
                att_sl[k] = a_no;
                ir.attribute = i32::from(a_no);
                ir.name = c"key".as_ptr().cast_mut();
                ir.type_id = INT8OID;
                ir.typmod = -1;
                ir.dimensions = 0;
                pg_try(|eb| sift_f2as_tuple_entry(&mut ir, eb))?;
                let desc_k = ord.desc[k];
                let nf_k = ord.nulls_first[k];
                if desc_k == fwd && comm == 0 {
                    comm = call_eb(|eb| f2_type_oid(2, INT8LESS_OP, ptr::null_mut(), eb))?;
                }
                op_sl[k] = if desc_k == fwd { comm } else { INT8LESS_OP };
                coll_sl[k] = 0;
                nf_sl[k] = nf_k == fwd;
            }
        }
        if ordered.is_some() && !fwd && comm == 0 {
            comm = call_eb(|eb| f2_type_oid(2, INT8LESS_OP, ptr::null_mut(), eb))?;
        }
        att_sl[nk] = 1;
        op_sl[nk] = if ordered.is_some() && !fwd { comm } else { INT8LESS_OP };
        coll_sl[nk] = 0;
        nf_sl[nk] = false;
        let mut fr = expr::F2AsTupleFinalize { descriptor: td.cast() };
        pg_try(|eb| sift_f2as_tuple_finalize(&mut fr, eb))?;
        Ok(td.cast())
    }
}
pub(crate) unsafe fn f2_sort_alloc_state(
    state: &ScanState,
    ordered: Option<&OrderedScan>,
    fwd: bool,
    wm_div: c_int,
) -> Result<(*mut c_void, *mut c_void, *mut c_void), SiftError> {
    unsafe {
        let nkey: c_int = ordered.map_or(0, |o| o.nkey);
        let (mut att, mut op, mut coll, mut nf) = ([0i16; 9], [0u32; 9], [0u32; 9], [false; 9]);
        let td = f2_sort_tupdesc_err(state, ordered, fwd, &mut att[..], &mut op[..], &mut coll[..], &mut nf[..])?;

        let mut sr1 = expr::F2AsSlotCreate { minimal: false, descriptor: td.cast(), ..Default::default() };
        let mut sr2 = expr::F2AsSlotCreate { minimal: true, descriptor: td.cast(), ..Default::default() };
        pg_try(|eb| sift_f2as_slot_create(&mut sr1, eb))?;
        pg_try(|eb| sift_f2as_slot_create(&mut sr2, eb))?;
        let wm = cbs_ext().work_mem as c_int;
        let mem = if wm_div <= 1 { wm } else { (wm / wm_div).max(64) };
        let mut tr = expr::F2AsSortBegin {
            keys: nkey + 1,
            work_mem: mem,
            descriptor: td.cast(),
            attributes: att.as_mut_ptr().cast(),
            operators: op.as_mut_ptr().cast(),
            collations: coll.as_mut_ptr().cast(),
            nulls_first: nf.as_mut_ptr().cast(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_sort_begin(&mut tr, eb))?;
        Ok((sr1.slot.cast(), sr2.slot.cast(), tr.sort.cast()))
    }
}
pub(crate) unsafe fn f2_sort_begin_err(state: &ScanState, os: *const OrderedScan) -> Result<(), SiftError> {
    unsafe {
        let scx = state.cx.get();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scx);
        let ordered = os.as_ref();
        let fwd = ordered.map_or(true, |o| o.fwd);
        sift_f2as_pg_phase(8);
        let rowcx = call_eb(|eb| f2_mcxt_create(2, scx, c"sift f2 returned row", eb))?;
        let (put, get, sort) = f2_sort_alloc_state(state, ordered, fwd, if ordered.is_none() { 1 } else { 2 })?;
        state.rowcx.set(rowcx);
        state.put.set(put);
        state.get.set(get);
        state.sort.set(sort);
        Ok(())
    }
}
