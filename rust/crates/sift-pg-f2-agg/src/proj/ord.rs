use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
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
    SiftF2AsPgReq, cbs_ext, f2_attr_info, f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_palloc_in,
    f2_type_oid, sift_f2as_attr_info, sift_f2as_fetch_attr, sift_f2as_invalidate,
    sift_f2as_invariant, sift_f2as_key_numeric, sift_f2as_key_plan, sift_f2as_key_set,
    sift_f2as_key_union, sift_f2as_key_value, sift_f2as_numeric_exception, sift_f2as_pg_phase,
    sift_f2as_rel_key_spec, sift_f2as_row_bound, sift_f2as_scan_append, sift_f2as_scan_preds,
    sift_f2as_slot_create, sift_f2as_sort_begin, sift_f2as_text_datum, sift_f2as_time_window,
    sift_f2as_tuple_desc, sift_f2as_tuple_entry, sift_f2as_tuple_finalize, sift_f2as_type_oid,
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
    desc: *mut c_void,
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
        if (n as i32) >= nkey
            || unsafe { *first.add(mattno as usize) != i32::from((*f_rel).key_cols[n]) }
            || (mflags & SK_ISNULL) != 0
            || !rtok
        {
            return false;
        }
        let mut ar = SiftF2AsPgReq::default()
            .i(1, i32::from(mattno) - 1)
            .p(0, desc);
        if unsafe { sift_f2as_attr_info(&mut ar, err) } != SiftStatus::Ok {
            return false;
        }
        let mut br = SiftF2AsPgReq::default().i(1, 0).u(0, ar.u32s[0]);
        if unsafe { sift_f2as_type_oid(&mut br, err) } != SiftStatus::Ok {
            return false;
        }
        if xtime_pair(br.u32s[1], t) {
            return false;
        }
        let mut cv: sift_pg_col::host::types::CColValue = FromZeros::new_zeroed();
        let mut kr = SiftF2AsPgReq::default()
            .u(0, t)
            .u64v(0, marg)
            .p(0, &raw mut cv);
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
        bound.n = n as i32;
    }
    true
}
pub(crate) unsafe fn f2_scan_prepare_err(
    scan: *mut sift_abi::HostF2Scan,
    s: *mut c_void,
    err: &mut SiftErrBuf,
) {
    let state = s.cast::<ScanState>();
    let index_scan = scan.cast::<IndexScanPrefix>();
    unsafe {
        let idx_rel: *mut c_void = (*index_scan).index_rel;
        let mut ck: CColKeys = FromZeros::new_zeroed();
        sift_r3_pg_scan_col_keys(idx_rel.cast(), (&raw mut ck).cast(), err);
        if crate::common::err_failed(err) {
            return;
        }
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
        let itupdesc: *mut c_void = (*state).itupdesc;
        let mut tdr = SiftF2AsPgReq::default().i(1, 0).p(0, itupdesc);
        let natts_td = if !itupdesc.is_null() {
            let _ = sift_f2as_attr_info(&mut tdr, err);
            tdr.i32s[5]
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
                        let (_, ar) = f2_attr_info(itupdesc, i32::from(attno) - 1, err);
                        if !ar.b[0] || (sub != 0 && sub != ar.u32s[0]) {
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
        (*index_scan).nkeys = nall - nrows as i32;
        let pred_cap =
            ((nall.max(0) as usize) * (1 + SIFT_COL_SHAPE_PREDS) + (n_ext.max(0) as usize)).max(1);
        let preds = f2_palloc_in(scx, pred_cap * 32, false, err);
        if crate::common::err_failed(err) {
            {
                (*index_scan).keys = all;
                (*index_scan).nkeys = nall;
                let _ = f2_mcxt_switch(old);
            }
            return;
        }
        (*state).preds = preds.cast();
        (*state).npred = nall - nrows as i32;
        let mut spr = SiftF2AsPgReq::default()
            .p(0, scan)
            .p(1, (&raw const ck).cast_mut())
            .p(2, preds);
        let st = sift_f2as_scan_preds(&mut spr, err);
        (*state).possible = spr.b[0];
        (*index_scan).keys = all;
        (*index_scan).nkeys = nall;
        if plain != plain_buf.as_mut_ptr().cast::<u8>() {
            pfree(plain.cast());
        }
        if st != SiftStatus::Ok {
            let _ = f2_mcxt_switch(old);
            return;
        }
        let mut tir = SiftF2AsPgReq::default().p(0, idx_rel);
        let _ = sift_f2as_invalidate(&mut tir, err);
        let mut possible = spr.b[0];
        if possible {
            let np0: c_int = (*state).npred;
            let kept = sift_col_preds_keep(preds.cast(), np0);
            let nl = sift_f2_net_lane_preds(ck.defs, preds.cast(), kept);
            let mut aer = SiftF2AsPgReq::default().i(1, nl).p(0, s);
            if sift_f2as_scan_append(&mut aer, err) != SiftStatus::Ok {
                let _ = f2_mcxt_switch(old);
                return;
            }
            (*state).npred = aer.i32s[2];
        }
        let mut fr = SiftF2AsPgReq::sub(0).p(0, idx_rel);
        let mut cr = SiftF2AsPgReq::sub(1).p(0, idx_rel);
        if f2_op_err(3, &mut fr, err) != SiftStatus::Ok
            || f2_op_err(3, &mut cr, err) != SiftStatus::Ok
        {
            let _ = f2_mcxt_switch(old);
            return;
        }
        let f_rel = fr.p[1];
        let r_rel = cr.p[1];
        for &row in &rows[..nrows] {
            let nrowcmp: c_int = (*state).nrowcmp;
            if !possible || (nrowcmp as usize) >= SIFT_ROW_BOUNDS_MAX {
                break;
            }
            let lv = f2_palloc_in(scx, 48, false, err);
            let np: c_int = (*state).npred;
            if f2as_row_bound_err(F2asRowBoundErrArgs {
                r_rel,
                f_rel: f_rel.cast(),
                desc: itupdesc,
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
            let mut kr = SiftF2AsPgReq::default()
                .i(1, np)
                .p(0, idx_rel)
                .p(1, f_rel)
                .p(2, preds)
                .p(3, &raw mut (*state).keys);
            let mut tr = SiftF2AsPgReq::default()
                .i(1, np)
                .p(0, f_rel)
                .p(1, preds)
                .p(2, &raw mut (*state).time);
            if sift_f2as_key_set(&mut kr, err) != SiftStatus::Ok
                || sift_f2as_time_window(&mut tr, err) != SiftStatus::Ok
            {
                let _ = f2_mcxt_switch(old);
                return;
            }
            possible = kr.b[0] && tr.b[0];
            if possible {
                let schema: *const CSiftColSchema =
                    (*r_rel.cast::<CSiftColRelPrefix>()).schema.cast();
                let mut kpr = SiftF2AsPgReq::default()
                    .i(1, np)
                    .p(0, f_rel)
                    .p(1, (*schema).cols)
                    .p(2, preds)
                    .p(3, &raw mut (*state).keys)
                    .p(4, &raw mut (*state).keyplan);
                let _ = sift_f2as_key_plan(&mut kpr, err);
            }
            let nrowcmp: c_int = (*state).nrowcmp;
            let mut kspec = [0u8; 512];
            for i in 0..nrowcmp.max(0) as usize {
                let mut ksr = SiftF2AsPgReq::default()
                    .p(0, f_rel)
                    .p(1, kspec.as_mut_ptr());
                if sift_f2as_rel_key_spec(&mut ksr, err) != SiftStatus::Ok || !ksr.b[0] {
                    break;
                }
                let rb = &raw mut (*state).rowcmp[i];
                let mut rbr = SiftF2AsPgReq::default()
                    .u(0, (*rb).op)
                    .i(1, (*rb).n)
                    .p(0, kspec.as_mut_ptr())
                    .p(1, &raw mut (*state).keyplan)
                    .p(2, &raw mut (*rb).vals);
                let _ = sift_f2as_row_bound(&mut rbr, err);
            }
            let kp_state: c_int = (*state).keyplan.state;
            possible = possible && kp_state != SIFT_KEY_PLAN_EMPTY;
        }
        let uk: *const c_void = (*state).union_keys;
        if possible && !uk.is_null() {
            let ranges = uk.cast::<UnionRanges>();
            let ukn = (*ranges).n;
            for i in 0..ukn.max(0) as usize {
                let [lo, hi] = (*ranges).bounds.as_ptr().add(i).read();
                if hi - 1 != lo {
                    let mut ur = SiftF2AsPgReq::default()
                        .p(0, f_rel)
                        .p(1, uk.cast_mut())
                        .p(2, &raw mut (*state).keys)
                        .p(3, scx);
                    let _ = sift_f2as_key_union(&mut ur, err);
                    (*state).keyplan.state = SIFT_KEY_PLAN_FULL;
                    break;
                }
            }
        }
        (*state).possible = possible;
        let router: *const c_void = (*state).router;
        if possible && router.is_null() {
            let mut rtr = SiftF2AsPgReq::sub(6).i(1, (*state).npred).ptrs((
                idx_rel,
                (*index_scan).snapshot,
                preds,
                scx,
            ));
            let _ = f2_op_err(12, &mut rtr, err);
            (*state).router = rtr.p[4];
        }
        let want_itup: bool = (*index_scan).want_itup;
        if want_itup {
            let natts: c_int = (*r_rel.cast::<sift_pg_col::am::index_options::CSiftColRel>()).natts;
            let project: bool = (*state).project;
            let want: *const c_void = (*state).want;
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
        {
            (*state).recheck_all = ck.recheck;
            (*state).prepared = true;
            let _ = f2_mcxt_switch(old);
        }
    }
}
pub unsafe extern "C" fn sift_f2_scan_prepare(scan: *mut sift_abi::HostF2Scan, s: *mut c_void) {
    unsafe {
        pg_global::call(|eb| {
            f2_scan_prepare_err(scan, s, eb);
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
        let (c, ru, cd) = (&*cv, r as usize, &*d);
        if *c.isnull.add(ru) {
            if !c.tag.is_null() && *c.tag.add(ru) != 0 {
                if cd.r#type != SIFT_COLT_NUMERIC {
                    let mut er = SiftF2AsPgReq::default();
                    er.p[0] =
                        c"sift_col: a value overflowed the index and cannot be returned from it"
                            .as_ptr()
                            .cast_mut()
                            .cast();
                    let _ = sift_f2as_invariant(&mut er, err);
                    return false;
                }
                let mut req = SiftF2AsPgReq::default().i(1, r).p(0, cv.cast_mut());
                if sift_f2as_numeric_exception(&mut req, err) != SiftStatus::Ok {
                    return false;
                }
                *value = req.u64s[0] as usize;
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
                    let mut req = SiftF2AsPgReq::default()
                        .i(1, i32::from(cd.scale))
                        .i64v(0, *c.i.add(ru));
                    if sift_f2as_key_numeric(&mut req, err) != SiftStatus::Ok {
                        return false;
                    }
                    *value = req.u64s[0] as usize;
                }
                SIFT_COLT_TEXT => {
                    let mut req = SiftF2AsPgReq::default()
                        .p(0, (*c.s.add(ru)).cast_mut())
                        .i(1, *c.slen.add(ru) as i32);
                    if sift_f2as_text_datum(&mut req, err) != SiftStatus::Ok {
                        return false;
                    }
                    *value = req.u64s[0] as usize;
                }
                SIFT_COLT_UUID => {
                    let sl = *c.slen.add(ru) as usize;
                    if sl != UUID_LEN {
                        let mut er = SiftF2AsPgReq::default();
                        er.p[0] = c"sift_col: the uuid of a leaf holds invalid byte length"
                            .as_ptr()
                            .cast_mut()
                            .cast();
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
                        let mut req = SiftF2AsPgReq::default()
                            .i(1, i32::from(att_len))
                            .p(0, (&raw mut img));
                        if sift_f2as_fetch_attr(&mut req, err) != SiftStatus::Ok {
                            return false;
                        }
                        *value = req.u64s[1] as usize;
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
    att: *const c_void,
) -> bool {
    let mut ok = false;
    let att_len: i16 = unsafe { (*att.cast::<crate::source::store_schema::AttributePrefix>()).len };
    let att_byval = unsafe {
        use sift_pg_table::leaf::dispatch::pg_off;
        att.byte_add(pg_off::get(pg_off::ATT_BYVAL))
            .cast::<bool>()
            .read()
    };
    unsafe {
        pg_global::call(|eb| {
            ok = f2_view_datum_err(d, cv, r, value, att_byval, att_len, eb);
            crate::common::err_status(eb)
        });
    }
    ok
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
        let mut dr = SiftF2AsPgReq::default().i(1, nret + 1 + nkey);
        if sift_f2as_tuple_desc(&mut dr, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let td = dr.p[0];
        let mut ir = SiftF2AsPgReq::default()
            .p(0, td)
            .i(1, 1)
            .p(1, c"addr".as_ptr().cast_mut())
            .u(0, INT8OID)
            .i(2, -1)
            .i(3, 0);
        if sift_f2as_tuple_entry(&mut ir, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let itupdesc: *mut c_void = (*state).itupdesc;
        for j in 0..nret.max(0) as usize {
            let ra: c_int = (*state).ret_att[j];
            let mut ar = SiftF2AsPgReq::default().i(1, ra - 1).p(0, itupdesc);
            if sift_f2as_attr_info(&mut ar, err) != SiftStatus::Ok {
                return ptr::null_mut();
            }
            ir.i32s[1] = (j + 2) as i32;
            ir.p[1] = c"c".as_ptr().cast_mut().cast();
            ir.u32s[0] = ar.u32s[0];
            ir.i32s[2] = ar.i32s[2];
            ir.i32s[3] = ar.i32s[3];
            if sift_f2as_tuple_entry(&mut ir, err) != SiftStatus::Ok {
                return ptr::null_mut();
            }
        }
        let mut comm = 0u32;
        for k in 0..nkey.max(0) as usize {
            let a_no = (nret + 2 + k as i32) as i16;
            *att.add(k) = a_no;
            ir.i32s[1] = i32::from(a_no);
            ir.p[1] = c"key".as_ptr().cast_mut().cast();
            ir.u32s[0] = INT8OID;
            ir.i32s[2] = -1;
            ir.i32s[3] = 0;
            if sift_f2as_tuple_entry(&mut ir, err) != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let desc_k: bool = (*ordered).desc[k];
            let nf_k: bool = (*ordered).nulls_first[k];
            if desc_k == fwd && comm == 0 {
                let mut cr = SiftF2AsPgReq::default().i(1, 2).u(0, INT8LESS_OP);
                let _ = sift_f2as_type_oid(&mut cr, err);
                comm = cr.u32s[1];
            }
            *op.add(k) = if desc_k == fwd { comm } else { INT8LESS_OP };
            *coll.add(k) = 0;
            *nulls_first.add(k) = nf_k == fwd;
        }
        let nk = nkey.max(0) as usize;
        if !os.is_null() && !fwd && comm == 0 {
            let cr_oid = f2_type_oid(2, INT8LESS_OP, ptr::null_mut(), err);
            let mut cr = SiftF2AsPgReq::default();
            cr.u32s[1] = cr_oid;
            comm = cr.u32s[1];
        }
        *att.add(nk) = 1;
        *op.add(nk) = if !os.is_null() && !fwd {
            comm
        } else {
            INT8LESS_OP
        };
        *coll.add(nk) = 0;
        *nulls_first.add(nk) = false;
        let mut fr = SiftF2AsPgReq::default().p(0, td);
        let _ = sift_f2as_tuple_finalize(&mut fr, err);
        td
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
        let td = f2_sort_tupdesc_err(F2SortTupdescErrArgs {
            s,
            os,
            fwd,
            att: att.as_mut_ptr(),
            op: op.as_mut_ptr(),
            coll: coll.as_mut_ptr(),
            nulls_first: nf.as_mut_ptr(),
            err,
        });
        if crate::common::err_failed(err) {
            return None;
        }
        let mut sr1 = SiftF2AsPgReq::default().b(0, false).p(0, td);
        let mut sr2 = SiftF2AsPgReq::default().b(0, true).p(0, td);
        let _ = sift_f2as_slot_create(&mut sr1, err);
        let _ = sift_f2as_slot_create(&mut sr2, err);
        let wm = cbs_ext().u64s[0] as i32;
        let mem = if wm_div <= 1 {
            wm
        } else {
            (wm / wm_div).max(64)
        };
        let mut tr = SiftF2AsPgReq::default()
            .i(1, nkey + 1)
            .i(2, mem)
            .p(0, td)
            .p(1, att.as_mut_ptr())
            .p(2, op.as_mut_ptr())
            .p(3, coll.as_mut_ptr())
            .p(4, nf.as_mut_ptr());
        let _ = sift_f2as_sort_begin(&mut tr, err);
        Some((sr1.p[1], sr2.p[1], tr.p[5]))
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
        let _ = f2_mcxt_switch(old);
    }
}
