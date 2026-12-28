use sift_pg_base::pg::frame::global as pg_global;
#[repr(C)]
struct UnionRanges {
    n: i32,
    bounds: [[i64; 2]; 0],
}
use crate::common::{bms_is_member, pfree};
use crate::consts::{
    BTEQUAL, BTGREATER, BTGREATEREQUAL, BTLESS, BTLESSEQUAL, INT8LESS_OP, SIFT_COL_SHAPE_PREDS,
    SIFT_KEY_PLAN_EMPTY, SIFT_KEY_PLAN_FULL, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_GT, SIFT_KEY_PRED_LE,
    SIFT_KEY_PRED_LT, SIFT_ROW_BOUNDS_MAX, SK_ISNULL, SK_ROW_END, SK_ROW_HEADER, SK_SEARCHARRAY,
    SK_SEARCHNOTNULL, SK_SEARCHNULL,
};
use crate::leaf::pg_req::{
    cbs_ext, expr, f2_attr_info, f2_mcxt_create, f2_mcxt_switch, f2_palloc_in, f2_type_oid, scan,
    sift_f2as_attr_info, sift_f2as_fetch_attr, sift_f2as_invalidate, sift_f2as_invariant,
    sift_f2as_key_numeric, sift_f2as_key_plan, sift_f2as_key_set, sift_f2as_key_union,
    sift_f2as_key_value, sift_f2as_numeric_exception, sift_f2as_pg_phase, sift_f2as_rel_key_spec,
    sift_f2as_row_bound, sift_f2as_scan_append, sift_f2as_scan_preds, sift_f2as_slot_create,
    sift_f2as_sort_begin, sift_f2as_text_datum, sift_f2as_time_window, sift_f2as_tuple_desc,
    sift_f2as_tuple_entry, sift_f2as_tuple_finalize, sift_f2as_type_oid,
};
use crate::proj::ordered_tuples::f2_amcanreturn_err;
pub use crate::proj::ordered_tuples::*;
use crate::scan::batch::bridge::CSiftColRelPrefix;
use crate::scan::layout::{IndexScanPrefix, OrderedScan, ScanState};
pub use crate::scan::zones::CSiftF2KeyRange;
use crate::source::pred::{CColView, sift_f2_net_lane_preds};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_GE, SIFT_COL_CMP_LE, SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_FLOAT4,
    SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER,
    SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_UUID,
};
use sift_abi::handles::{F2Scan, FormDataPgAttribute};
use sift_abi::pg::INT8OID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_plan::plan::consts::{SIFT_KEY_COLS_MAX, UUID_LEN};
use sift_pg_f2_scope::scope::unnest::run::abi::CScanKeyData;
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_table::col_am::preds::sift_col_preds_keep;
use sift_pg_table::col_am::preds_core::CColKeys;
#[inline]
fn xtime_pair(a: u32, b: u32) -> bool {
    matches!(
        (a, b),
        (1082, 1114 | 1184) | (1114, 1082 | 1184) | (1184, 1082 | 1114)
    )
}
struct F2asRowBoundErrArgs<'a0, 'a1> {
    r_rel: *const c_void,
    f_rel: *const sift_pg_table::types::CSiftF2Rel,
    desc: *mut sift_abi::PgTupleDesc,
    rk: *const CScanKeyData,
    bound: &'a0 mut crate::scan::layout::RowBound,
    lead: *mut sift_pg_col::host::types::CColPred,
    lead_val: *mut sift_pg_col::host::types::CColValue,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn f2as_row_bound_err(
    F2asRowBoundErrArgs {
        r_rel,
        f_rel,
        desc,
        rk,
        bound,
        lead,
        lead_val,
        err,
    }: F2asRowBoundErrArgs<'_, '_>,
) -> bool {
    let op = unsafe { (*rk).sk_strategy as u16 };
    if op < BTLESS || op > BTGREATER || op == BTEQUAL {
        return false;
    }
    let sub = unsafe { (*rk).sk_argument as *const CScanKeyData };
    let nkey = unsafe { (*f_rel).nkey };
    let first: *const c_int = unsafe { (*r_rel.cast::<CSiftColRelPrefix>()).first };
    let mut n = 0usize;
    let mut m = sub;
    loop {
        let mflags: c_int = unsafe { (*m).sk_flags };
        let mattno: i16 = unsafe { (*m).sk_attno };
        let t: u32 = unsafe { (*m).sk_subtype };
        let marg: u64 = unsafe { (*m).sk_argument as u64 };
        let rtok = matches!(t, 21 | 23 | 20 | 1082 | 1114 | 1184);
        if (n as c_int) >= nkey
            || unsafe { *first.add(mattno as usize) != i32::from((*f_rel).key_cols[n]) }
            || (mflags & SK_ISNULL) != 0
            || !rtok
        {
            return false;
        }
        let mut ar = sift_pg_base::req!(expr::F2AsAttrInfo; index: i32::from(mattno) - 1, descriptor: desc.cast());
        if unsafe { sift_f2as_attr_info(&mut ar, err) } != SiftStatus::Ok {
            return false;
        }
        let mut br = sift_pg_base::req!(expr::F2AsTypeOid; kind: 0, oid: ar.type_id);
        if unsafe { sift_f2as_type_oid(&mut br, err) } != SiftStatus::Ok {
            return false;
        }
        if xtime_pair(br.result, t) {
            return false;
        }
        let mut cv: sift_pg_col::host::types::CColValue = unsafe { core::mem::zeroed() };
        let mut kr = expr::F2AsKeyValue {
            type_id: t,
            datum: marg,
            key: (&raw mut cv).cast(),
        };
        if unsafe { sift_f2as_key_value(&mut kr, err) } != SiftStatus::Ok {
            return false;
        }
        bound.vals[n] = sift_pg_f2_storage::storage::meta::key_enc::SiftKeyValC {
            isnull: false,
            i: cv.v_bits as i64,
            f: 0.0,
            p: ptr::null(),
            len: 0,
        };
        if n == 0 {
            unsafe { lead_val.write(cv) };
        }
        n += 1;
        if (mflags & SK_ROW_END) != 0 {
            break;
        }
        m = unsafe { m.add(1) };
    }
    unsafe {
        ptr::write_bytes(lead, 0, 1);
        (*lead).col = i32::from((*f_rel).key_cols[0]);
        (*lead).op = if op == BTLESS || op == BTLESSEQUAL {
            SIFT_COL_CMP_LE
        } else {
            SIFT_COL_CMP_GE
        } as i32;
        (*lead).nvals = 1;
        (*lead).vals = lead_val;
        let kop = match op {
            BTLESS => SIFT_KEY_PRED_LT as i32,
            BTLESSEQUAL => SIFT_KEY_PRED_LE as i32,
            BTGREATEREQUAL => SIFT_KEY_PRED_GE as i32,
            _ => SIFT_KEY_PRED_GT as i32,
        };
        bound.op = kop as u32;
        bound.n = n as c_int;
        true
    }
}
pub(crate) unsafe fn f2_scan_prepare_err(
    scan: *mut sift_abi::HostIndexScan,
    s: *mut c_void,
    err: &mut SiftErrBuf,
) {
    let state = s.cast::<ScanState>();
    let index_scan = scan.cast::<IndexScanPrefix>();
    unsafe {
        let idx_rel = (*index_scan).index_rel;
        let mut ck = MaybeUninit::<CColKeys>::zeroed();
        {
            sift_r3_pg_scan_col_keys(idx_rel.cast(), ck.as_mut_ptr().cast(), err)
        };
        if crate::common::err_failed(err) {
            return;
        }
        let ck = ck.assume_init();
        let all: *mut u8 = (*index_scan).keys;
        let nall: c_int = (*index_scan).nkeys;
        let mut plain_buf = [MaybeUninit::<CScanKeyData>::uninit(); 32];
        let plain = if nall <= 32 {
            plain_buf.as_mut_ptr().cast::<u8>()
        } else {
            f2_palloc_in(
                ptr::null_mut(),
                nall as usize * size_of::<CScanKeyData>(),
                false,
                err,
            )
            .cast::<u8>()
        };
        if crate::common::err_failed(err) {
            return;
        }
        let mut rows: [*const CScanKeyData; SIFT_KEY_COLS_MAX] = [ptr::null(); SIFT_KEY_COLS_MAX];
        let mut nrows = 0usize;
        let mut byval_ok = true;
        let itupdesc = (*state).itupdesc;
        let mut tdr = sift_pg_base::req!(expr::F2AsAttrInfo; index: 0, descriptor: itupdesc.cast());
        let natts_td = if !itupdesc.is_null() {
            let _ = { sift_f2as_attr_info(&mut tdr, err) };
            tdr.columns
        } else {
            0
        };
        for k in 0..nall.max(0) as usize {
            let sk = all.cast::<CScanKeyData>().add(k);
            let flags: c_int = (*sk).sk_flags;
            if (flags & SK_ROW_HEADER) != 0 && nrows < SIFT_KEY_COLS_MAX {
                rows[nrows] = sk;
                nrows += 1;
                byval_ok = false;
            } else {
                ptr::copy_nonoverlapping(sk, plain.cast::<CScanKeyData>().add(k - nrows), 1);
                if (flags & SK_SEARCHARRAY) != 0 {
                    byval_ok = false;
                } else if (flags & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL)) == 0 {
                    let attno: i16 = (*sk).sk_attno;
                    let sub: u32 = (*sk).sk_subtype;
                    if i32::from(attno) < 1 || i32::from(attno) > natts_td {
                        byval_ok = false;
                    } else {
                        let (_, ar) = { f2_attr_info(itupdesc.cast(), i32::from(attno) - 1, err) };
                        if !ar.by_value || (sub != 0 && sub != ar.type_id) {
                            byval_ok = false;
                        }
                    }
                }
            }
        }
        let scx: *mut sift_abi::HostMemCtx = (*state).cx;
        let n_ext: c_int = (*state).n_ext_preds;
        let old = f2_mcxt_switch(scx);
        (*state).rescan_keys_byval = byval_ok;
        (*index_scan).keys = plain;
        (*index_scan).nkeys = nall - nrows as c_int;
        let pred_cap =
            ((nall.max(0) as usize) * (1 + SIFT_COL_SHAPE_PREDS) + (n_ext.max(0) as usize)).max(1);
        let preds = { f2_palloc_in(scx, pred_cap * 32, false, err) };
        if crate::common::err_failed(err) {
            {
                (*index_scan).keys = all;
                (*index_scan).nkeys = nall;
                let _ = f2_mcxt_switch(old);
            }
            return;
        }
        (*state).preds = preds.cast();
        (*state).npred = nall - nrows as c_int;
        let mut spr = sift_pg_base::req!(expr::F2AsScanPreds; scan: scan.cast(), batch: (&raw const ck).cast_mut().cast(), predicates: preds.cast());
        let st = sift_f2as_scan_preds(&mut spr, err);
        (*state).possible = spr.matched;
        (*index_scan).keys = all;
        (*index_scan).nkeys = nall;
        if plain != plain_buf.as_mut_ptr().cast::<u8>() {
            pfree(plain.cast());
        }
        if st != SiftStatus::Ok {
            let _ = f2_mcxt_switch(old);
            return;
        }
        let mut tir = expr::F2AsInvalidate {
            relation: idx_rel.cast(),
        };
        let _ = sift_f2as_invalidate(&mut tir, err);
        let mut possible = spr.matched;
        if possible {
            let np0: c_int = (*state).npred;
            let kept = sift_col_preds_keep(preds.cast(), np0);
            let nl = sift_f2_net_lane_preds(ck.defs, preds.cast(), kept);
            let mut aer = sift_pg_base::req!(expr::F2AsScanAppend; count: nl, scan: s.cast());
            if sift_f2as_scan_append(&mut aer, err) != SiftStatus::Ok {
                let _ = f2_mcxt_switch(old);
                return;
            }
            (*state).npred = aer.result;
        }
        let mut fr_ptr1: *mut u8 = core::ptr::null_mut();
        let mut cr_ptr1: *mut u8 = core::ptr::null_mut();
        if { scan::sift_pg_f2scan_f2_rel(idx_rel.cast(), (&raw mut fr_ptr1).cast(), err) }
            != SiftStatus::Ok
            || {
                scan::sift_pg_f2scan_col_rel_private(
                    idx_rel.cast(),
                    (&raw mut cr_ptr1).cast(),
                    Default::default(),
                    Default::default(),
                    err,
                )
            } != SiftStatus::Ok
        {
            let _ = { f2_mcxt_switch(old) };
            return;
        }
        let f_rel = fr_ptr1;
        let r_rel = cr_ptr1;
        for &row in &rows[..nrows] {
            let nrowcmp: c_int = (*state).nrowcmp;
            if !possible || (nrowcmp as usize) >= SIFT_ROW_BOUNDS_MAX {
                break;
            }
            let lv = f2_palloc_in(scx, 48, false, err);
            let np: c_int = (*state).npred;
            if f2as_row_bound_err(F2asRowBoundErrArgs {
                r_rel: r_rel.cast(),
                f_rel: f_rel.cast(),
                desc: itupdesc.cast(),
                rk: row,
                bound: &mut (*state).rowcmp[nrowcmp as usize],
                lead: preds
                    .cast::<sift_pg_col::host::types::CColPred>()
                    .add(np as usize),
                lead_val: lv.cast(),
                err,
            }) {
                (*state).npred = np + 1;
                (*state).nrowcmp = nrowcmp + 1;
            }
        }
        if possible {
            let np: c_int = (*state).npred;
            let mut kr = expr::F2AsKeySet {
                count: np,
                relation: idx_rel.cast(),
                spec: f_rel.cast(),
                predicates: preds.cast(),
                keys: (&raw mut (*state).keys).cast(),
                ..Default::default()
            };
            let mut tr = expr::F2AsTimeWindow {
                count: np,
                spec: f_rel.cast(),
                predicates: preds.cast(),
                window: (&raw mut (*state).time).cast(),
                ..Default::default()
            };
            if sift_f2as_key_set(&mut kr, err) != SiftStatus::Ok
                || sift_f2as_time_window(&mut tr, err) != SiftStatus::Ok
            {
                let _ = { f2_mcxt_switch(old) };
                return;
            }
            possible = kr.valid && tr.valid;
            if possible {
                let schema: *const CSiftColSchema =
                    (*r_rel.cast::<CSiftColRelPrefix>()).schema.cast();
                let mut kpr = expr::F2AsKeyPlan {
                    count: np,
                    relation: f_rel.cast(),
                    spec: (*schema).cols.cast(),
                    predicates: preds.cast(),
                    keys: (&raw mut (*state).keys).cast(),
                    plan: (&raw mut (*state).keyplan).cast(),
                };
                let _ = sift_f2as_key_plan(&mut kpr, err);
            }
            let nrowcmp: c_int = (*state).nrowcmp;
            let mut kspec = [0u8; 512];
            for i in 0..nrowcmp.max(0) as usize {
                let mut ksr = sift_pg_base::req!(expr::F2AsRelKeySpec; relation: (f_rel).cast(), spec: (kspec.as_mut_ptr()).cast());
                if { sift_f2as_rel_key_spec(&mut ksr, err) } != SiftStatus::Ok || !ksr.valid {
                    break;
                }
                let rb = &raw mut (*state).rowcmp[i];
                let mut rbr = expr::F2AsRowBound {
                    operator: (*rb).op,
                    count: (*rb).n,
                    key: kspec.as_mut_ptr().cast(),
                    plan: (&raw mut (*state).keyplan).cast(),
                    value: (&raw mut (*rb).vals).cast(),
                };
                let _ = sift_f2as_row_bound(&mut rbr, err);
            }
            let kp_state: c_int = (*state).keyplan.state;
            possible = possible && kp_state != SIFT_KEY_PLAN_EMPTY;
        }
        let uk = (*state).union_keys;
        if possible && !uk.is_null() {
            let ranges = uk.cast::<UnionRanges>();
            let ukn = (*ranges).n;
            for i in 0..ukn.max(0) as usize {
                let [lo, hi] = (*ranges).bounds.as_ptr().add(i).read();
                if hi - 1 != lo {
                    let mut ur = expr::F2AsKeyUnion {
                        dest: f_rel.cast(),
                        left: uk.cast_mut().cast(),
                        right: (&raw mut (*state).keys).cast(),
                        spec: scx.cast(),
                    };
                    let _ = sift_f2as_key_union(&mut ur, err);
                    (*state).keyplan.state = SIFT_KEY_PLAN_FULL;
                    break;
                }
            }
        }
        (*state).possible = possible;
        let router = (*state).router;
        if possible && router.is_null() {
            let mut rtr_ptr4: *mut u8 = core::ptr::null_mut();
            let _ = scan::sift_pg_f2scan_f2_scope_member_router(
                idx_rel.cast(),
                (*index_scan).snapshot.cast(),
                preds.cast(),
                scx.cast(),
                (&raw mut rtr_ptr4).cast(),
                (*state).npred,
                err,
            );
            (*state).router = rtr_ptr4.cast();
        }
        let want_itup: bool = (*index_scan).want_itup;
        if want_itup {
            let natts: c_int = (*r_rel.cast::<sift_pg_col::am::index_options::CSiftColRel>()).natts;
            let project: bool = (*state).project;
            let want = (*state).want;
            let first: *const c_int = (*r_rel.cast::<CSiftColRelPrefix>()).first;
            for a in 1..=natts {
                if (!project || bms_is_member(a, want.cast()))
                    && f2_amcanreturn_err(idx_rel.cast(), a, err)
                {
                    let nr: c_int = (*state).nret;
                    (*state).ret_att[nr as usize] = a;
                    (*state).ret_leaf[nr as usize] = *first.add(a as usize);
                    (*state).nret = nr + 1;
                }
            }
        }
        (*state).recheck_all = ck.recheck;
        (*state).prepared = true;
        let _ = f2_mcxt_switch(old);
    }
}
pub unsafe extern "C" fn sift_f2_scan_prepare(scan: *mut sift_abi::HostIndexScan, s: *mut F2Scan) {
    unsafe {
        pg_global::call(|eb| {
            f2_scan_prepare_err(scan, s.cast(), eb);
            crate::common::err_status(eb)
        });
    }
}
pub(crate) unsafe fn f2_view_datum_err(
    d: *const CColDef,
    cv: *const CColView,
    r: c_int,
    value: *mut usize,
    att_byval: bool,
    att_len: i16,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let c = { &*cv };
        let ru = r as usize;
        let cd = { &*d };
        if *c.isnull.add(ru) {
            if !c.tag.is_null() && { *c.tag.add(ru) } != 0 {
                if cd.r#type != SIFT_COLT_NUMERIC {
                    let mut er = expr::F2AsInvariant {
                        ..Default::default()
                    };
                    er.message =
                        c"sift_col: a value overflowed the index and cannot be returned from it"
                            .as_ptr()
                            .cast_mut();
                    let _ = { sift_f2as_invariant(&mut er, err) };
                    return false;
                }
                let mut req = sift_pg_base::req!(expr::F2AsNumericException; row: r, view: (cv.cast_mut()).cast());
                if { sift_f2as_numeric_exception(&mut req, err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *value = req.datum as usize
                };
                return true;
            }
            return false;
        }
        {
            match cd.r#type {
                SIFT_COLT_INT2 => *value = (*c.i.add(ru) as u16) as usize,
                SIFT_COLT_INT4 | SIFT_COLT_DATE => *value = (*c.i.add(ru) as u32) as usize,
                SIFT_COLT_INT8 | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ => {
                    *value = *c.i.add(ru) as usize;
                }
                SIFT_COLT_BOOL => *value = usize::from(*c.i.add(ru) != 0),
                SIFT_COLT_FLOAT4 => *value = (*c.f.add(ru) as f32).to_bits() as usize,
                SIFT_COLT_NUMERIC => {
                    let mut req = sift_pg_base::req!(expr::F2AsKeyNumeric; scale: i32::from(cd.scale), key: *c.i.add(ru));
                    if sift_f2as_key_numeric(&mut req, err) != SiftStatus::Ok {
                        return false;
                    }
                    *value = req.datum as usize;
                }
                SIFT_COLT_TEXT => {
                    let mut req = sift_pg_base::req!(expr::F2AsTextDatum; data: ((*c.s.add(ru)).cast_mut()).cast(), length: *c.slen.add(ru) as c_int);
                    if sift_f2as_text_datum(&mut req, err) != SiftStatus::Ok {
                        return false;
                    }
                    *value = req.datum as usize;
                }
                SIFT_COLT_UUID => {
                    let sl = *c.slen.add(ru) as usize;
                    if sl != UUID_LEN {
                        let mut er = expr::F2AsInvariant {
                            ..Default::default()
                        };
                        er.message = c"sift_col: the uuid of a leaf holds invalid byte length"
                            .as_ptr()
                            .cast_mut();
                        let _ = sift_f2as_invariant(&mut er, err);
                        return false;
                    }
                    let dst = f2_palloc_in(ptr::null_mut(), UUID_LEN, false, err);
                    if crate::common::err_failed(err) {
                        return false;
                    }
                    ptr::copy_nonoverlapping(
                        (*c.s.add(ru)).cast::<u8>(),
                        dst.cast::<u8>(),
                        UUID_LEN,
                    );
                    *value = dst as usize;
                }
                SIFT_COLT_OTHER => {
                    if att_byval {
                        let mut img = 0i64;
                        ptr::copy_nonoverlapping(
                            (*c.s.add(ru)).cast::<u8>(),
                            (&raw mut img).cast::<u8>(),
                            (att_len as usize).min(8),
                        );
                        let mut req = sift_pg_base::req!(expr::F2AsFetchAttr; attribute: i32::from(att_len), tuple: (&raw mut img).cast());
                        if sift_f2as_fetch_attr(&mut req, err) != SiftStatus::Ok {
                            return false;
                        }
                        *value = req.datum as usize;
                    } else {
                        let sl = *c.slen.add(ru) as usize;
                        let dst = f2_palloc_in(ptr::null_mut(), sl, false, err);
                        if crate::common::err_failed(err) {
                            return false;
                        }
                        if sl > 0 {
                            ptr::copy_nonoverlapping(
                                (*c.s.add(ru)).cast::<u8>(),
                                dst.cast::<u8>(),
                                sl,
                            );
                        }
                        *value = dst as usize;
                    }
                }
                _ => *value = (*c.f.add(ru)).to_bits() as usize,
            }
        }
        true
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
        let att_len: i16 = (*att.cast::<crate::source::store_schema::AttributePrefix>()).len;
        let att_byval: bool = att
            .byte_add(sift_pg_base::sys::pg_layout().att_byval)
            .cast::<bool>()
            .read();
        {
            pg_global::call(|eb| {
                ok = f2_view_datum_err(d, cv, r, value, att_byval, att_len, eb);
                crate::common::err_status(eb)
            });
        }
        ok
    }
}
pub(crate) struct F2SortTupdescErrArgs<'a0> {
    pub(crate) s: *const c_void,
    pub(crate) os: *const c_void,
    pub(crate) fwd: bool,
    pub(crate) att: *mut i16,
    pub(crate) op: *mut u32,
    pub(crate) coll: *mut u32,
    pub(crate) nulls_first: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn f2_sort_tupdesc_err(
    F2SortTupdescErrArgs {
        s,
        os,
        fwd,
        att,
        op,
        coll,
        nulls_first,
        err,
    }: F2SortTupdescErrArgs<'_>,
) -> *mut c_void {
    let ordered = os.cast::<OrderedScan>();
    let state = s.cast::<ScanState>();
    unsafe {
        let nkey: c_int = if os.is_null() { 0 } else { (*ordered).nkey };
        let nret: c_int = (*state).nret;
        let mut dr = sift_pg_base::req!(expr::F2AsTupleDesc; columns: nret + 1 + nkey);
        if sift_f2as_tuple_desc(&mut dr, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let td = dr.descriptor;
        let mut ir = expr::F2AsTupleEntry {
            descriptor: (td).cast(),
            attribute: 1,
            name: (c"addr".as_ptr().cast_mut()).cast(),
            type_id: INT8OID,
            typmod: -1,
            dimensions: 0,
        };
        if { sift_f2as_tuple_entry(&mut ir, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let itupdesc = (*state).itupdesc;
        for j in 0..nret.max(0) as usize {
            let ra: c_int = (*state).ret_att[j];
            let mut ar =
                sift_pg_base::req!(expr::F2AsAttrInfo; index: ra - 1, descriptor: itupdesc.cast());
            if sift_f2as_attr_info(&mut ar, err) != SiftStatus::Ok {
                return ptr::null_mut();
            }
            ir.attribute = (j + 2) as c_int;
            ir.name = c"c".as_ptr().cast_mut().cast();
            ir.type_id = ar.type_id;
            ir.typmod = ar.typmod;
            ir.dimensions = ar.dimensions;
            if { sift_f2as_tuple_entry(&mut ir, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
        }
        let mut comm = 0u32;
        for k in 0..nkey.max(0) as usize {
            let a_no = (nret + 2 + k as c_int) as i16;
            {
                *att.add(k) = a_no
            };
            ir.attribute = i32::from(a_no);
            ir.name = c"key".as_ptr().cast_mut().cast();
            ir.type_id = INT8OID;
            ir.typmod = -1;
            ir.dimensions = 0;
            if { sift_f2as_tuple_entry(&mut ir, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let desc_k: bool = (*ordered).desc[k];
            let nf_k: bool = (*ordered).nulls_first[k];
            if desc_k == fwd && comm == 0 {
                let mut cr = sift_pg_base::req!(expr::F2AsTypeOid; kind: 2, oid: INT8LESS_OP);
                let _ = { sift_f2as_type_oid(&mut cr, err) };
                comm = cr.result;
            }
            {
                *op.add(k) = if desc_k == fwd { comm } else { INT8LESS_OP };
                *coll.add(k) = 0;
                *nulls_first.add(k) = nf_k == fwd;
            }
        }
        let nk = nkey.max(0) as usize;
        if !os.is_null() && !fwd && comm == 0 {
            let cr_oid = { f2_type_oid(2, INT8LESS_OP, ptr::null_mut(), err) };
            comm = cr_oid;
        }
        {
            *att.add(nk) = 1;
            *op.add(nk) = if !os.is_null() && !fwd {
                comm
            } else {
                INT8LESS_OP
            };
            *coll.add(nk) = 0;
            *nulls_first.add(nk) = false;
        }
        let mut fr = expr::F2AsTupleFinalize {
            descriptor: (td).cast(),
        };
        let _ = { sift_f2as_tuple_finalize(&mut fr, err) };
        td.cast()
    }
}
pub(crate) unsafe fn f2_sort_alloc_state(
    s: *const c_void,
    os: *const c_void,
    fwd: bool,
    wm_div: c_int,
    err: &mut SiftErrBuf,
) -> Option<(*mut c_void, *mut c_void, *mut c_void)> {
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        let nkey: c_int = if os.is_null() { 0 } else { (*ordered).nkey };
        let (mut att, mut op, mut coll, mut nf) = ([0i16; 9], [0u32; 9], [0u32; 9], [false; 9]);
        let td = {
            f2_sort_tupdesc_err(F2SortTupdescErrArgs {
                s,
                os,
                fwd,
                att: att.as_mut_ptr(),
                op: op.as_mut_ptr(),
                coll: coll.as_mut_ptr(),
                nulls_first: nf.as_mut_ptr(),
                err,
            })
        };
        if crate::common::err_failed(err) {
            return None;
        }
        let mut sr1 =
            sift_pg_base::req!(expr::F2AsSlotCreate; minimal: false, descriptor: (td).cast());
        let mut sr2 =
            sift_pg_base::req!(expr::F2AsSlotCreate; minimal: true, descriptor: (td).cast());
        let _ = { sift_f2as_slot_create(&mut sr1, err) };
        let _ = { sift_f2as_slot_create(&mut sr2, err) };
        let wm = { cbs_ext().work_mem } as c_int;
        let mem = if wm_div <= 1 {
            wm
        } else {
            (wm / wm_div).max(64)
        };
        let mut tr = sift_pg_base::req!(expr::F2AsSortBegin; keys: nkey + 1, work_mem: mem, descriptor: (td).cast(), attributes: (att.as_mut_ptr()).cast(), operators: (op.as_mut_ptr()).cast(), collations: (coll.as_mut_ptr()).cast(), nulls_first: (nf.as_mut_ptr()).cast());
        let _ = { sift_f2as_sort_begin(&mut tr, err) };
        Some((sr1.slot.cast(), sr2.slot.cast(), tr.sort.cast()))
    }
}
pub(crate) unsafe fn f2_sort_begin_err(s: *mut c_void, os: *const c_void, err: &mut SiftErrBuf) {
    let ordered = os.cast::<OrderedScan>();
    let state = s.cast::<ScanState>();
    unsafe {
        let scx: *mut sift_abi::HostMemCtx = (*state).cx;
        let old = f2_mcxt_switch(scx);
        let fwd = if os.is_null() { true } else { (*ordered).fwd };
        sift_f2as_pg_phase(8);
        let rowcx = f2_mcxt_create(2, scx, c"sift f2 returned row", err);
        if let Some((put, get, sort)) =
            f2_sort_alloc_state(s, os, fwd, if os.is_null() { 1 } else { 2 }, err)
        {
            (*state).rowcx = rowcx;
            (*state).put = put;
            (*state).get = get;
            (*state).sort = sort;
        }
        let _ = { f2_mcxt_switch(old) };
    }
}
