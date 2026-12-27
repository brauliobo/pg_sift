//! Rust port of ordered-scan, scan_prepare, view_datum, sort, col_keys,
//! lead_range, amcanreturn, returned_tuple, and frontier walk/partition functions
//! previously in `f2_agg_pg_f2as_ord.c`, `_sink.c`, and `_scan.c`.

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

use crate::leaf::pg_req::{
    SiftF2AsPgReq, cbs_ext, f2_attr_info, f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_palloc_in,
    f2_type_oid, ptr_off_mut, rd_off, sift_f2as_attr_info, sift_f2as_fetch_attr,
    sift_f2as_invalidate, sift_f2as_invariant, sift_f2as_key_numeric, sift_f2as_key_plan,
    sift_f2as_key_set, sift_f2as_key_union, sift_f2as_key_value, sift_f2as_numeric_exception,
    sift_f2as_pg_phase, sift_f2as_rel_key_spec, sift_f2as_row_bound, sift_f2as_scan_append,
    sift_f2as_scan_preds, sift_f2as_slot_create, sift_f2as_sort_begin, sift_f2as_text_datum,
    sift_f2as_time_window, sift_f2as_tuple_desc, sift_f2as_tuple_entry, sift_f2as_tuple_finalize,
    sift_f2as_type_oid, wr_off,
};
use crate::source::pred::{CColView, sift_f2_net_lane_preds};
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_table::col_am::preds::sift_col_preds_keep;
use sift_pg_table::col_am::preds_core::CColKeys;

use crate::consts::{
    BTEQUAL, BTGREATER, BTGREATEREQUAL, BTLESS, BTLESSEQUAL, INT8LESS_OP, SIFT_COL_SHAPE_PREDS,
    SIFT_KEY_PLAN_EMPTY, SIFT_KEY_PLAN_FULL, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_GT, SIFT_KEY_PRED_LE,
    SIFT_KEY_PRED_LT, SIFT_ROW_BOUNDS_MAX, SK_ISNULL, SK_ROW_END, SK_ROW_HEADER, SK_SEARCHARRAY,
    SK_SEARCHNOTNULL, SK_SEARCHNULL,
};
use sift_pg_agg_plan::plan::consts::{SIFT_KEY_COLS_MAX, UUID_LEN};

use crate::common::{bms_is_member, pfree};
pub use crate::proj::ord_frontier::*;
use crate::proj::ordered_tuples::f2_amcanreturn_err;
pub use crate::proj::ordered_tuples::*;
pub use crate::scan::zones::CSiftF2KeyRange;

#[inline]
fn xtime_pair(a: u32, b: u32) -> bool {
    matches!(
        (a, b),
        (1082, 1114 | 1184) | (1114, 1082 | 1184) | (1184, 1082 | 1114)
    )
}

#[inline]
unsafe fn f2as_row_bound_err(
    r_rel: *const c_void,
    f_rel: *const sift_pg_table::types::CSiftF2Store,
    desc: *mut c_void,
    rk: *const c_void,
    rb: *mut c_void,
    lead: *mut c_void,
    lead_val: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let op: u16 = unsafe { rd_off(rk, 6) };
    if op < BTLESS || op > BTGREATER || op == BTEQUAL {
        return false;
    }
    let sub: *const u8 = unsafe { rd_off::<usize>(rk, 64) as *const u8 };
    let nkey: c_int = unsafe { rd_off(f_rel, 48) };
    let key_cols: *const c_int = unsafe { crate::leaf::pg_req::ptr_off(f_rel, 32).cast() };
    let first: *const c_int = unsafe { rd_off(r_rel, 704) };
    let mut n = 0usize;
    let mut m = sub;
    loop {
        let mflags: c_int = unsafe { rd_off(m, 0) };
        let mattno: i16 = unsafe { rd_off(m, 4) };
        let t: u32 = unsafe { rd_off(m, 8) };
        let marg: u64 = unsafe { rd_off(m, 64) };
        let rtok = matches!(t, 21 | 23 | 20 | 1082 | 1114 | 1184);
        if (n as c_int) >= nkey
            || unsafe { *first.add(mattno as usize) != *key_cols.add(n) }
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
        let mut cv = [0u8; 48];
        let mut kr = SiftF2AsPgReq::default()
            .u(0, t)
            .u64v(0, marg)
            .p(0, cv.as_mut_ptr());
        if unsafe { sift_f2as_key_value(&mut kr, err) } != SiftStatus::Ok {
            return false;
        }
        let iv: i64 = unsafe { rd_off(cv.as_ptr(), 0) };
        // SiftRowBound: op(0), n(4), vals[8](8, stride 40)
        unsafe {
            ptr::write_bytes(rb.cast::<u8>().add(8 + n * 40), 0, 40);
            wr_off(rb, 8 + n * 40, iv);
        }
        if n == 0 {
            unsafe { ptr::copy_nonoverlapping(cv.as_ptr(), lead_val.cast::<u8>(), 48) };
        }
        n += 1;
        if (mflags & SK_ROW_END) != 0 {
            break;
        }
        m = unsafe { m.add(72) };
    }
    unsafe {
        ptr::write_bytes(lead.cast::<u8>(), 0, 32);
        wr_off(lead, 0, *key_cols);
        wr_off(
            lead,
            4,
            if op == BTLESS || op == BTLESSEQUAL {
                SIFT_COL_CMP_LE
            } else {
                SIFT_COL_CMP_GE
            },
        );
        wr_off(lead, 8, 1);
        wr_off(lead, 16, lead_val);
        let kop = match op {
            BTLESS => SIFT_KEY_PRED_LT as i32,
            BTLESSEQUAL => SIFT_KEY_PRED_LE as i32,
            BTGREATEREQUAL => SIFT_KEY_PRED_GE as i32,
            _ => SIFT_KEY_PRED_GT as i32,
        };
        wr_off(rb, 0, kop);
        wr_off(rb, 4, n as c_int);
    }
    true
}

pub(crate) unsafe fn f2_scan_prepare_err(
    scan: *mut sift_abi::HostF2Scan,
    s: *mut c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let idx_rel: *mut c_void = rd_off(scan, 8);
        let mut ck = MaybeUninit::<CColKeys>::zeroed();
        sift_r3_pg_scan_col_keys(idx_rel.cast(), ck.as_mut_ptr().cast(), err);
        if crate::common::err_failed(err) {
            return;
        }
        let ck = ck.assume_init();
        let all: *mut u8 = rd_off(scan, 32);
        let nall: c_int = rd_off(scan, 24);
        let mut plain_buf = [0u8; 32 * 72];
        let plain = if nall <= 32 {
            plain_buf.as_mut_ptr()
        } else {
            f2_palloc_in(ptr::null_mut(), nall as usize * 72, false, err).cast::<u8>()
        };
        if crate::common::err_failed(err) {
            return;
        }
        let mut rows: [*const c_void; SIFT_KEY_COLS_MAX] = [ptr::null(); SIFT_KEY_COLS_MAX];
        let mut nrows = 0usize;
        let mut byval_ok = true;
        let itupdesc: *mut c_void = rd_off(s, 2048);
        let mut tdr = SiftF2AsPgReq::default().i(1, 0).p(0, itupdesc);
        let natts_td = if !itupdesc.is_null() {
            let _ = sift_f2as_attr_info(&mut tdr, err);
            tdr.i32s[5]
        } else {
            0
        };
        for k in 0..nall.max(0) as usize {
            let sk = all.add(k * 72);
            let flags: c_int = rd_off(sk, 0);
            if (flags & SK_ROW_HEADER) != 0 && nrows < SIFT_KEY_COLS_MAX {
                rows[nrows] = sk.cast();
                nrows += 1;
                byval_ok = false;
            } else {
                ptr::copy_nonoverlapping(sk, plain.add((k - nrows) * 72), 72);
                if (flags & SK_SEARCHARRAY) != 0 {
                    byval_ok = false;
                } else if (flags & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL)) == 0 {
                    let attno: i16 = rd_off(sk, 4);
                    let sub: u32 = rd_off(sk, 8);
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
        let scx: *mut sift_abi::HostMemCtx = rd_off(s, 128);
        let n_ext: c_int = rd_off(s, 4032);
        let old = f2_mcxt_switch(scx);

        wr_off(s, 5449, byval_ok);
        wr_off(scan, 32, plain);
        wr_off(scan, 24, nall - nrows as c_int);

        let pred_cap =
            ((nall.max(0) as usize) * (1 + SIFT_COL_SHAPE_PREDS) + (n_ext.max(0) as usize)).max(1);
        let preds = f2_palloc_in(scx, pred_cap * 32, false, err);
        if crate::common::err_failed(err) {
            {
                wr_off(scan, 32, all);
                wr_off(scan, 24, nall);
                let _ = f2_mcxt_switch(old);
            }
            return;
        }

        wr_off(s, 152, preds);
        wr_off(s, 168, nall - nrows as c_int);

        let mut spr = SiftF2AsPgReq::default()
            .p(0, scan)
            .p(1, (&raw const ck).cast_mut())
            .p(2, preds);
        let st = sift_f2as_scan_preds(&mut spr, err);

        wr_off(s, 2040, spr.b[0]);
        wr_off(scan, 32, all);
        wr_off(scan, 24, nall);
        if plain != plain_buf.as_mut_ptr() {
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
            let np0: c_int = rd_off(s, 168);
            let kept = sift_col_preds_keep(preds.cast(), np0);
            let nl = sift_f2_net_lane_preds(ck.defs, preds.cast(), kept);
            let mut aer = SiftF2AsPgReq::default().i(1, nl).p(0, s);
            if sift_f2as_scan_append(&mut aer, err) != SiftStatus::Ok {
                let _ = f2_mcxt_switch(old);
                return;
            }
            wr_off(s, 168, aer.i32s[2]);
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
        for i in 0..nrows {
            let nrowcmp: c_int = rd_off(s, 5408);
            if !possible || (nrowcmp as usize) >= SIFT_ROW_BOUNDS_MAX {
                break;
            }
            let lv = f2_palloc_in(scx, 48, false, err);
            let np: c_int = rd_off(s, 168);
            if f2as_row_bound_err(
                r_rel,
                f_rel.cast(),
                itupdesc,
                rows[i],
                ptr_off_mut(s, 4096 + (nrowcmp as usize) * 328),
                ptr_off_mut(preds, (np as usize) * 32),
                lv,
                err,
            ) {
                wr_off(s, 168, np + 1);
                wr_off(s, 5408, nrowcmp + 1);
            }
        }
        if possible {
            let np: c_int = rd_off(s, 168);
            let mut kr = SiftF2AsPgReq::default()
                .i(1, np)
                .p(0, idx_rel)
                .p(1, f_rel)
                .p(2, preds)
                .p(3, ptr_off_mut(s, 176));
            let mut tr = SiftF2AsPgReq::default()
                .i(1, np)
                .p(0, f_rel)
                .p(1, preds)
                .p(2, ptr_off_mut(s, 2000));
            if sift_f2as_key_set(&mut kr, err) != SiftStatus::Ok
                || sift_f2as_time_window(&mut tr, err) != SiftStatus::Ok
            {
                let _ = f2_mcxt_switch(old);
                return;
            }
            possible = kr.b[0] && tr.b[0];
            if possible {
                let schema: *const CSiftColSchema = rd_off(r_rel, 8);
                let mut kpr = SiftF2AsPgReq::default()
                    .i(1, np)
                    .p(0, f_rel)
                    .p(1, (*schema).cols)
                    .p(2, preds)
                    .p(3, ptr_off_mut(s, 176))
                    .p(4, ptr_off_mut(s, 2576));
                let _ = sift_f2as_key_plan(&mut kpr, err);
            }
            let nrowcmp: c_int = rd_off(s, 5408);
            let mut kspec = [0u8; 512];
            for i in 0..nrowcmp.max(0) as usize {
                let mut ksr = SiftF2AsPgReq::default()
                    .p(0, f_rel)
                    .p(1, kspec.as_mut_ptr());
                if sift_f2as_rel_key_spec(&mut ksr, err) != SiftStatus::Ok || !ksr.b[0] {
                    break;
                }
                let rb = ptr_off_mut(s, 4096 + i * 328);
                let mut rbr = SiftF2AsPgReq::default()
                    .u(0, (rd_off::<c_int>(rb, 0)) as u32)
                    .i(1, rd_off(rb, 4))
                    .p(0, kspec.as_mut_ptr())
                    .p(1, ptr_off_mut(s, 2576))
                    .p(2, ptr_off_mut(rb, 8));
                let _ = sift_f2as_row_bound(&mut rbr, err);
            }
            let kp_state: c_int = rd_off(s, 2576);
            possible = possible && kp_state != SIFT_KEY_PLAN_EMPTY;
        }
        let uk: *const c_void = rd_off(s, 1992);
        if possible && !uk.is_null() {
            let ukn: c_int = rd_off(uk, 0);
            for i in 0..ukn.max(0) as usize {
                let lo: i64 = rd_off(uk, 8 + i * 16);
                let hi: i64 = rd_off(uk, 8 + i * 16 + 8);
                if hi - 1 != lo {
                    let mut ur = SiftF2AsPgReq::default()
                        .p(0, f_rel)
                        .p(1, uk.cast_mut())
                        .p(2, ptr_off_mut(s, 176))
                        .p(3, scx);
                    let _ = sift_f2as_key_union(&mut ur, err);
                    wr_off(s, 2576, SIFT_KEY_PLAN_FULL);
                    break;
                }
            }
        }
        wr_off(s, 2040, possible);
        let router: *const c_void = rd_off(s, 4008);
        if possible && router.is_null() {
            let mut rtr = SiftF2AsPgReq::sub(6).i(1, rd_off(s, 168)).ptrs((
                idx_rel,
                rd_off::<*mut c_void>(scan, 16),
                preds,
                scx,
            ));
            let _ = f2_op_err(12, &mut rtr, err);
            wr_off(s, 4008, rtr.p[4]);
        }
        let want_itup: bool = rd_off(scan, 48);
        if want_itup {
            let natts: c_int = rd_off(r_rel, 132);
            let project: bool = rd_off(s, 2072);
            let want: *const c_void = rd_off(s, 2064);
            let first: *const c_int = rd_off(r_rel, 704);
            for a in 1..=natts {
                if (!project || bms_is_member(a, want.cast()))
                    && f2_amcanreturn_err(idx_rel.cast(), a, err)
                {
                    let nr: c_int = rd_off(s, 2076);

                    wr_off(s, 2080 + (nr as usize) * 4, a);
                    wr_off(s, 2208 + (nr as usize) * 4, *first.add(a as usize));
                    wr_off(s, 2076, nr + 1);
                }
            }
        }
        {
            wr_off(s, 2043, ck.recheck);
            wr_off(s, 2041, true);
            let _ = f2_mcxt_switch(old);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_prepare(scan: *mut sift_abi::HostF2Scan, s: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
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
    err: *mut SiftErrBuf,
) -> bool {
    let c = unsafe { &*cv };
    let ru = r as usize;
    let cd = unsafe { &*d };
    if unsafe { *c.isnull.add(ru) } {
        if !c.tag.is_null() && unsafe { *c.tag.add(ru) } != 0 {
            if cd.r#type != SIFT_COLT_NUMERIC {
                let mut er = SiftF2AsPgReq::default();
                er.p[0] = c"sift_col: a value overflowed the index and cannot be returned from it"
                    .as_ptr()
                    .cast_mut()
                    .cast();
                let _ = unsafe { sift_f2as_invariant(&mut er, err) };
                return false;
            }
            let mut req = SiftF2AsPgReq::default().i(1, r).p(0, cv.cast_mut());
            if unsafe { sift_f2as_numeric_exception(&mut req, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *value = req.u64s[0] as usize };
            return true;
        }
        return false;
    }
    unsafe {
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
                    .i(1, *c.slen.add(ru) as c_int);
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
                ptr::copy_nonoverlapping((*c.s.add(ru)).cast::<u8>(), dst.cast::<u8>(), UUID_LEN);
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
                        ptr::copy_nonoverlapping((*c.s.add(ru)).cast::<u8>(), dst.cast::<u8>(), sl);
                    }
                    *value = dst as usize;
                }
            }
            _ => *value = (*c.f.add(ru)).to_bits() as usize,
        }
    }
    true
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
    let att_len: i16 = unsafe { rd_off(att, 72) };
    let att_byval: bool = unsafe {
        rd_off(
            att,
            sift_pg_table::pg_leaf::dispatch::pg_off::get(
                sift_pg_table::pg_leaf::dispatch::pg_off::ATT_BYVAL,
            ),
        )
    };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            ok = f2_view_datum_err(d, cv, r, value, att_byval, att_len, eb);
            crate::common::err_status(eb)
        });
    }
    ok
}

pub(crate) unsafe fn f2_sort_tupdesc_err(
    s: *const c_void,
    os: *const c_void,
    fwd: bool,
    att: *mut i16,
    op: *mut u32,
    coll: *mut u32,
    nulls_first: *mut bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nkey: c_int = if os.is_null() { 0 } else { rd_off(os, 64) };
        let nret: c_int = rd_off(s, 2076);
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
        let itupdesc: *mut c_void = rd_off(s, 2048);
        for j in 0..nret.max(0) as usize {
            let ra: c_int = rd_off(s, 2080 + j * 4);
            let mut ar = SiftF2AsPgReq::default().i(1, ra - 1).p(0, itupdesc);
            if sift_f2as_attr_info(&mut ar, err) != SiftStatus::Ok {
                return ptr::null_mut();
            }
            ir.i32s[1] = (j + 2) as c_int;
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
            let a_no = (nret + 2 + k as c_int) as i16;
            *att.add(k) = a_no;
            ir.i32s[1] = i32::from(a_no);
            ir.p[1] = c"key".as_ptr().cast_mut().cast();
            ir.u32s[0] = INT8OID;
            ir.i32s[2] = -1;
            ir.i32s[3] = 0;
            if sift_f2as_tuple_entry(&mut ir, err) != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let desc_k: bool = rd_off(os, 83 + k);
            let nf_k: bool = rd_off(os, 80 + k);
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
    err: *mut SiftErrBuf,
) -> Option<(*mut c_void, *mut c_void, *mut c_void)> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nkey: c_int = if os.is_null() { 0 } else { rd_off(os, 64) };
        let (mut att, mut op, mut coll, mut nf) = ([0i16; 9], [0u32; 9], [0u32; 9], [false; 9]);
        let td = f2_sort_tupdesc_err(
            s,
            os,
            fwd,
            att.as_mut_ptr(),
            op.as_mut_ptr(),
            coll.as_mut_ptr(),
            nf.as_mut_ptr(),
            err,
        );
        if crate::common::err_failed(err) {
            return None;
        }
        let mut sr1 = SiftF2AsPgReq::default().b(0, false).p(0, td);
        let mut sr2 = SiftF2AsPgReq::default().b(0, true).p(0, td);
        let _ = sift_f2as_slot_create(&mut sr1, err);
        let _ = sift_f2as_slot_create(&mut sr2, err);
        let wm = cbs_ext().u64s[0] as c_int;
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

pub(crate) unsafe fn f2_sort_begin_err(s: *mut c_void, os: *const c_void, err: *mut SiftErrBuf) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let scx: *mut sift_abi::HostMemCtx = rd_off(s, 128);
        let old = f2_mcxt_switch(scx);
        let fwd = if os.is_null() { true } else { rd_off(os, 668) };
        sift_f2as_pg_phase(8);
        let rowcx = f2_mcxt_create(2, scx, c"sift f2 returned row", err);
        if let Some((put, get, sort)) =
            f2_sort_alloc_state(s, os, fwd, if os.is_null() { 1 } else { 2 }, err)
        {
            wr_off(s, 2336, rowcx);
            wr_off(s, 2360, put);
            wr_off(s, 2368, get);
            wr_off(s, 2352, sort);
        }
        let _ = f2_mcxt_switch(old);
    }
}

pub unsafe fn sift_f2_sort_begin(s: *mut c_void, os: *const c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            f2_sort_begin_err(s, os, eb);
            crate::common::err_status(eb)
        });
    }
}
