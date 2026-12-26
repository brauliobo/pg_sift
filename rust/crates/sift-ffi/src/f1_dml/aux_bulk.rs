//! Pure Rust Format 1 verify, key_order, inspection SQL functions, wbuf batch,
//! and path stats (zero legacy `OP_F1_VERIFY_KO` / `OP_F1_SQL_INSPECT` / `OP_F1_CSEG_IO`).

use crate::abi::consts::{
    ACCESS_SHARE_LOCK, MAX_BLOCK_NUMBER, NO_LOCK, PG_NOTICE, SHARE_LOCK,
    SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_MAINT_LOCK_BLKNO,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CString;

use sift_abi::col::{SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLTAG_JNULL};
use sift_abi::pg::INVALID_OID;
use sift_host::SiftError;

use crate::f1_dml::aux_promote::{dir_seg_metas_vec, seg_page_rs};
use crate::f1_dml::c_prims::{
    MemoryContextSwitchTo, col_off, dir_off, emit_pg_msg, f1_buf, f1_stor_a, f1_stor_b, f1_stor_b2,
    f1_tup, f1_xact, mcxt_create_default, mcxt_create_small, mcxt_delete, ptr_at, rd_at, rel_off,
};
use crate::f1_dml::core_ops::{refresh_full_rs, refresh_rs, wbuf_page_rs};
use crate::f1_dml::core_orch::tbl_rel_impl;
use crate::f1_dml::gcache::{
    sift_rs_f1_pwb_finish_page, sift_rs_f1_pwb_merge, sift_rs_f1_pwb_needs_page,
    sift_rs_f1_pwb_retain,
};
use crate::f1_dml::leaf::{
    BLCKSZ, CSiftTblKeyState, CSiftTblMaintain, CSiftTblSeg, SIFT_SEG_IMMUTABLE,
    SIFT_SEG_WBUF_OPEN, SIFT_TBL_KEY_DECAY_PCT, SIFT_TBL_KEY_MAX, SIFT_TBL_OPT_KEY_ORDER,
    SIFT_TBL_SEG_TOMB, SIFT_TBL_SEG_WBUF,
};
use crate::f1_dml::seg_layout::{layout_of_rs, schema_of_rs, seg_is_unfrozen};
use crate::f1_dml::vac_exec::maintain_rs;
use crate::r3_core_ffi::errctx_extlock::{sift_errctx_pop, sift_errctx_push_diagnostic};
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_col_leaf_stats_init;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::tbl_mvcc::sift_rs_f1_tbl_key_ooo_pct;
use crate::r3_f1_ct_ffi::tbl_wbuf::sift_rs_f1_tbl_path_zones_key;
use crate::r3_tbl2_ffi::tbl_leaf::{
    OP_CHECK_REQ, Q_REL_NAME, Q_REL_OID, Q_UTIL_LIST_LEN, Q_UTIL_LIST_NTH_PTR, list_free, syscat,
    syscat_ptr, tbl_call, tbl_q, tbl_q_cstr,
};
use crate::r3_tbl2_ffi::tbl_opts_leaf::f1_opt_str_rs;
use crate::r3_tbl2_ffi::{
    R3_ERR_DATATYPE_MISMATCH, R3_ERR_DUPLICATE_COLUMN, R3_ERR_INVALID_PARAM,
    R3_ERR_PROGRAM_LIMIT_EXCEEDED, R3_ERR_UNDEFINED_COLUMN, cstr_str, pg_alloc_in, raise_pg_err,
    tbl_pg_val, tbl_pg_void,
};

use crate::abi::consts::{SIFT_CHECK_WHOLE, SIFT_PAGE_DATA_OFFSET};
pub(crate) use crate::f1_dml::aux_promote::{
    aux_io_impl, bulk_begin_rs, bulk_copy_rs, bulk_finish_rs, bulk_tuple_rs, maint_op_impl,
    scan_wbuf_page_rows, wbuf_batch_rs,
};

const ACL_MAINTAIN: u64 = 1 << 14;
const ACLCHECK_OK: u64 = 0;

thread_local! {
    static PLS_CACHE: RefCell<HashMap<usize, (u64, Vec<u8>)>> = RefCell::new(HashMap::new());
}

pub(crate) fn pls_cache_drop(st: *mut c_void) {
    PLS_CACHE.with(|m| {
        m.borrow_mut().remove(&(st as usize));
    });
}

#[inline]
fn st_opts(st: *const c_void) -> *const crate::r3_tbl2_ffi::tbl_opts_leaf::SiftTblOptsRs {
    unsafe { rd_at(st, rel_off::OPTS) }
}

/* ---- Verify ---- */

struct TblVerifyRs {
    rel: *mut c_void,
    segs: Vec<CSiftSegEntry>,
    cur_seg: CSiftSegEntry,
    live: i64,
}

unsafe extern "C" fn tv_step_dir_cb(arg: *mut c_void) {
    let tv = unsafe { &mut *arg.cast::<TblVerifyRs>() };
    let rel = tv.rel;
    unsafe {
        tbl_pg_void(rel, || {
            let st = tbl_rel_impl(rel)?;
            refresh_rs(rel, st)?;
            let dir: *const c_void = rd_at(st, rel_off::DIR);
            let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
            let segs: *const CSiftSegEntry = ptr_at(dir.cast_mut(), dir_off::SEGS).cast();
            tv.segs.clear();
            for i in 0..nsegs {
                let s = *segs.add(i);
                if s.kind == SIFT_SEG_IMMUTABLE {
                    tv.segs.push(s);
                }
            }
            Ok(())
        });
    }
}

unsafe extern "C" fn tv_step_seg_cb(arg: *mut c_void) {
    let tv = unsafe { &mut *arg.cast::<TblVerifyRs>() };
    let rel = tv.rel;
    unsafe {
        tbl_pg_void(rel, || {
            let _ = f1_xact(
                0,
                &[rel],
                &[u64::from(SIFT_MAINT_LOCK_BLKNO)],
                i64::from(SHARE_LOCK),
            )?;
            let res = (|| -> Result<i64, SiftError> {
                let seg_p: *mut c_void = (&raw mut tv.cur_seg).cast();
                let s = f1_stor_b(10, &[rel, seg_p, ptr::null_mut()], &[], 0)?.u[0] as usize
                    as *mut c_void;
                let v = f1_stor_b(14, &[s], &[], 0)?.u[0] as i64;
                let _ = f1_stor_b(11, &[s], &[], 0)?;
                Ok(v)
            })();
            let _ = f1_xact(
                1,
                &[rel],
                &[u64::from(SIFT_MAINT_LOCK_BLKNO)],
                i64::from(SHARE_LOCK),
            );
            tv.live += res?;
            Ok(())
        });
    }
}

pub(crate) fn tbl_verify_run_rs(ck: *mut c_void, rel: *mut c_void) -> Result<i64, SiftError> {
    let mut tv = TblVerifyRs {
        rel,
        segs: Vec::new(),
        cur_seg: CSiftSegEntry::default(),
        live: 0,
    };
    let ts = f1_xact(17, &[], &[], 0)?.u[0] as usize as *mut c_void;
    let sn = f1_xact(18, &[ts], &[], 0)?.u[0] as usize as *mut c_void;
    let mut errctx = [0u8; 200];
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
    unsafe { sift_errctx_push_diagnostic(errctx.as_mut_ptr().cast(), relid) };
    let res: Result<(), SiftError> = (|| {
        let ok = f1_stor_a(
            29,
            &[ck, tv_step_dir_cb as *mut c_void, (&raw mut tv).cast()],
            &[SIFT_CHECK_WHOLE],
            0,
        )?
        .u[0]
            != 0;
        if ok {
            let n = tv.segs.len();
            for i in 0..n {
                tv.cur_seg = tv.segs[i];
                let _ = f1_stor_a(
                    30,
                    &[errctx.as_mut_ptr().cast()],
                    &[tv.cur_seg.generation],
                    0,
                )?;
                let _ = f1_stor_a(
                    29,
                    &[ck, tv_step_seg_cb as *mut c_void, (&raw mut tv).cast()],
                    &[tv.cur_seg.generation],
                    0,
                )?;
            }
        }
        Ok(())
    })();
    unsafe { sift_errctx_pop(errctx.as_mut_ptr().cast()) };
    let _ = f1_xact(19, &[sn], &[], 0);
    res?;
    Ok(tv.live)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_check(ck: *mut c_void, rel: *mut c_void) {
    unsafe {
        tbl_pg_void(rel, || {
            let _ = tbl_verify_run_rs(ck, rel)?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_verify_rs(relid: u32) -> i64 {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let r = syscat_ptr(34, &[], &[u64::from(relid)], 0)?;
            let res = tbl_verify_run_rs(ptr::null_mut(), r);
            let _ = syscat(41, &[r], &[], i64::from(ACCESS_SHARE_LOCK), 0);
            res
        })
    }
}

/* ---- Key Order ---- */

fn split_key_order_names(spec: *const c_char) -> Result<(*mut c_void, usize), SiftError> {
    let sp_s = unsafe { cstr_str(spec) };
    let parsed = f1_tup(42, &[spec.cast_mut().cast()], &[], 0, 0)?;
    let names = parsed.p[0];
    if parsed.u[0] == 0 || names.is_null() {
        return Err(raise_pg_err(
            R3_ERR_INVALID_PARAM,
            &format!("key_order is a list of column names: \"{sp_s}\""),
            None,
            Some("For example 'tenant_id, created_at'."),
        ));
    }
    let len = tbl_q(Q_UTIL_LIST_LEN, names, ptr::null(), 0) as usize;
    Ok((names, len))
}

pub(crate) fn key_order_check_rs(
    rel: *mut c_void,
    spec: *const c_char,
) -> Result<*mut c_char, SiftError> {
    let sp_s = unsafe { cstr_str(spec) };
    let (names, n) = split_key_order_names(spec)?;
    if n == 0 {
        return Err(raise_pg_err(
            R3_ERR_INVALID_PARAM,
            &format!("key_order is a list of column names: \"{sp_s}\""),
            None,
            Some("For example 'tenant_id, created_at'."),
        ));
    }
    let key_max =
        crate::table_core::am::col_opts::opt_limit(c"tbl_key_order_cols", SIFT_TBL_KEY_MAX as i64)
            as usize;
    if n > key_max {
        return Err(raise_pg_err(
            R3_ERR_PROGRAM_LIMIT_EXCEEDED,
            &format!("key_order has more than {key_max} columns"),
            None,
            Some(&format!(
                "Only the leading columns decide the units that hold a key: list at most {key_max}."
            )),
        ));
    }
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
    let desc = f1_tup(19, &[rel], &[], 0, 0)?.u[0] as usize as *mut c_void;
    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
    let mut seen: Vec<i16> = Vec::with_capacity(n);
    let mut out = String::new();
    for i in 0..n {
        let nm_p =
            tbl_q(Q_UTIL_LIST_NTH_PTR, names, ptr::null(), i as i64) as usize as *const c_char;
        let nm = unsafe { cstr_str(nm_p) };
        let att = syscat(16, &[nm_p.cast_mut().cast()], &[u64::from(relid)], 0, 0)? as i16;
        if att <= 0 {
            return Err(raise_pg_err(
                R3_ERR_UNDEFINED_COLUMN,
                &format!("column \"{nm}\" of table \"{rname}\" does not exist"),
                None,
                None,
            ));
        }
        if seen.contains(&att) {
            return Err(raise_pg_err(
                R3_ERR_DUPLICATE_COLUMN,
                &format!("column \"{nm}\" is listed twice in key_order"),
                None,
                None,
            ));
        }
        seen.push(att);
        let typid = f1_tup(13, &[desc], &[], i64::from(att), 0)?.u[2] as u32;
        let lt_opr = f1_tup(43, &[], &[u64::from(typid)], 0, 0)?.u[0] as u32;
        if lt_opr == INVALID_OID {
            return Err(raise_pg_err(
                R3_ERR_DATATYPE_MISMATCH,
                &format!(
                    "column \"{nm}\" has a type with no btree order and cannot be in key_order"
                ),
                None,
                None,
            ));
        }
        let q = f1_tup(44, &[nm_p.cast_mut().cast()], &[], 0, 0)?.u[0] as usize as *const c_char;
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(unsafe { cstr_str(q) });
    }
    let cs = CString::new(out).unwrap_or_default();
    let buf = pg_alloc_in(ptr::null_mut(), cs.as_bytes_with_nul().len(), false)?.cast::<u8>();
    unsafe {
        ptr::copy_nonoverlapping(cs.as_ptr().cast::<u8>(), buf, cs.as_bytes_with_nul().len());
    }
    Ok(buf.cast())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_key_order_check(
    rel: *mut c_void,
    spec: *const c_char,
) -> *mut c_char {
    unsafe { tbl_pg_val(rel, || key_order_check_rs(rel, spec)) }
}

pub(crate) fn key_order_rs(
    rel: *mut c_void,
    st: *const c_void,
    att_out: &mut [i16; SIFT_TBL_KEY_MAX],
) -> Result<usize, SiftError> {
    let spec = f1_opt_str_rs(st_opts(st), SIFT_TBL_OPT_KEY_ORDER);
    if spec.is_null() || unsafe { *spec == 0 } {
        return Ok(0);
    }
    let (names, len) = split_key_order_names(spec)?;
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
    let mut n = 0usize;
    for i in 0..len {
        let nm_p = tbl_q(Q_UTIL_LIST_NTH_PTR, names, ptr::null(), i as i64) as usize as *mut c_void;
        let an = syscat(16, &[nm_p], &[u64::from(relid)], 0, 0)? as i16;
        if an > 0 && n < SIFT_TBL_KEY_MAX {
            att_out[n] = an;
            n += 1;
        }
    }
    Ok(n)
}

pub(crate) fn key_state_rs(
    rel: *mut c_void,
    st: *mut c_void,
    ks: &mut CSiftTblKeyState,
) -> Result<(), SiftError> {
    *ks = CSiftTblKeyState::default();
    let mut att = [0i16; SIFT_TBL_KEY_MAX];
    if key_order_rs(rel, st, &mut att)? == 0 {
        return Ok(());
    }
    refresh_rs(rel, st)?;
    let l = layout_of_rs(rel, st)?;
    let schema = unsafe { (*l).schema };
    let lhash: u64 = unsafe { rd_at(schema, col_off::SCHEMA_HASH) };
    let leaf_col = unsafe { *(*l).leaf.add(att[0] as usize) };
    let cols_base: *const u8 = unsafe { rd_at(schema, col_off::SCHEMA_COLS) };
    let def_p = unsafe { cols_base.add((leaf_col as usize) * col_off::DEF_SIZE) };
    let def_store: u8 = unsafe { rd_at(def_p.cast(), col_off::DEF_STORE) };
    let def_kind: u8 = unsafe { rd_at(def_p.cast(), col_off::DEF_KIND) };
    let def_lane: u8 = unsafe { rd_at(def_p.cast(), col_off::DEF_LANE) };

    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let nsegs = unsafe { rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize };
    let cx = mcxt_create_default(ptr::null_mut())?;
    let old = unsafe { MemoryContextSwitchTo(cx) };
    let mut segs: Vec<*mut c_void> = Vec::with_capacity(nsegs);
    let mut pt = 0.0f64;
    let res: Result<(), SiftError> = (|| {
        let dir_segs: *const CSiftSegEntry =
            unsafe { ptr_at(dir.cast_mut(), dir_off::SEGS).cast() };
        for i in 0..nsegs {
            let e = unsafe { &*dir_segs.add(i) };
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let sc = schema_of_rs(rel, st, dir, i)?;
            if unsafe { rd_at::<u64>(sc, col_off::SCHEMA_HASH) } != lhash {
                continue;
            }
            let s = f1_stor_b(
                10,
                &[rel, (e as *const CSiftSegEntry).cast_mut().cast(), cx],
                &[],
                0,
            )?
            .u[0] as usize as *mut c_void;
            ks.units += i64::from(unsafe { rd_at::<u32>(s, col_off::SEG_NSB) });
            ks.rows += f1_stor_b(42, &[s], &[], 0)?.u[0] as i64;
            segs.push(s);
        }
        if def_store == SIFT_COLS_INT
            && def_kind == SIFT_COLK_SCALAR
            && def_lane == 0
            && ks.units > 0
            && !segs.is_empty()
        {
            let zp = f1_stor_b2(
                63,
                &[segs.as_mut_ptr().cast()],
                &[ks.units as u64],
                segs.len() as i64,
                i64::from(leaf_col),
            )?;
            if zp.u[0] != 0 {
                ks.known = true;
                pt = f64::from_bits(zp.u[1]);
            }
        }
        Ok(())
    })();
    for s in segs {
        let _ = f1_stor_b(11, &[s], &[], 0);
    }
    unsafe { MemoryContextSwitchTo(old) };
    let _ = mcxt_delete(cx);
    res?;
    if ks.known {
        ks.units_per_key = pt;
        ks.out_of_order_pct = sift_rs_f1_tbl_key_ooo_pct(ks.units, pt);
    }
    Ok(())
}

pub(crate) fn key_order_notice_rs(rel: *mut c_void, spec: *const c_char) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let mut ks = CSiftTblKeyState::default();
    key_state_rs(rel, st, &mut ks)?;
    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
    let sp = unsafe { cstr_str(spec) };
    let first = sp.split(',').next().unwrap_or(sp);
    let mb = (f1_buf(5, &[rel], &[], 0)?.u[0] as f64) * (BLCKSZ as f64) / (1024.0 * 1024.0);
    let msg = format!("sift_table \"{rname}\" is sorted by ({sp}) when VACUUM FULL rewrites it");
    let detail = if !ks.known {
        "Its present order is measured for an integer, date or timestamp first column once the table has column groups.".to_owned()
    } else {
        format!(
            "{:.0}% of its {} rows are out of that order: an equality on {first} reads {:.1} of its {} units, 1 when it is sorted; the rewrite writes {:.1} MB.",
            ks.out_of_order_pct, ks.rows, ks.units_per_key, ks.units, mb
        )
    };
    emit_pg_msg(
        i64::from(PG_NOTICE),
        &msg,
        Some(&detail),
        Some("VACUUM FULL sorts the table; the TIDs change and its indexes are rebuilt."),
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_key_order_notice(rel: *mut c_void, spec: *const c_char) {
    unsafe { tbl_pg_void(rel, || key_order_notice_rs(rel, spec)) };
}

pub(crate) fn key_order_vacuum_rs(rel: *mut c_void, st: *mut c_void) -> Result<(), SiftError> {
    let spec = f1_opt_str_rs(st_opts(st), SIFT_TBL_OPT_KEY_ORDER);
    if spec.is_null() || unsafe { *spec == 0 } {
        return Ok(());
    }
    let mut ks = CSiftTblKeyState::default();
    key_state_rs(rel, st, &mut ks)?;
    if !ks.known || ks.out_of_order_pct < SIFT_TBL_KEY_DECAY_PCT {
        return Ok(());
    }
    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
    let sp = unsafe { cstr_str(spec) };
    let mb = (f1_buf(5, &[rel], &[], 0)?.u[0] as f64) * (BLCKSZ as f64) / (1024.0 * 1024.0);
    emit_pg_msg(
        i64::from(PG_NOTICE),
        &format!(
            "sift_table \"{rname}\": {:.0}% of its rows are out of its key_order ({sp})",
            ks.out_of_order_pct
        ),
        Some(&format!(
            "An equality on the first column reads {:.1} of its {} units, 1 when it is sorted.",
            ks.units_per_key, ks.units
        )),
        Some(&format!(
            "VACUUM FULL sorts the table again: it rewrites {mb:.1} MB and the indexes (new TIDs)."
        )),
    )
}

/* ---- Inspection SQL functions ---- */

#[inline]
fn text_datum(s: &str) -> Result<usize, SiftError> {
    let cs = CString::new(s).unwrap_or_default();
    Ok(f1_tup(41, &[cs.as_ptr().cast_mut().cast()], &[], 0, 0)?.u[0] as usize)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_segments_rs(fcinfo: *mut c_void, relid: u32) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let oid = syscat(18, &[], &[u64::from(relid)], 0, 0)?;
            let rel = syscat_ptr(36, &[], &[oid], i64::from(ACCESS_SHARE_LOCK))?;
            let res: Result<(), SiftError> = (|| {
                let _ = f1_stor_a(33, &[], &[oid], 0)?;
                let st = tbl_rel_impl(rel)?;
                let ts = f1_xact(17, &[], &[], 0)?.u[0] as usize as *mut c_void;
                let sn = f1_xact(18, &[ts], &[], 0)?.u[0] as usize as *mut c_void;
                let inner: Result<(), SiftError> = (|| {
                    let _ = f1_tup(38, &[fcinfo], &[], 0, 0)?;
                    refresh_rs(rel, st)?;
                    let dir: *const c_void = rd_at(st, rel_off::DIR);
                    let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
                    let segs: *const CSiftSegEntry = ptr_at(dir.cast_mut(), dir_off::SEGS).cast();
                    for i in 0..nsegs {
                        let e = *segs.add(i);
                        let mut v = [0usize; 12];
                        let mut nl = [false; 12];
                        v[0] = e.generation as usize;
                        if e.kind == SIFT_SEG_IMMUTABLE {
                            let s = f1_stor_b(
                                10,
                                &[rel, (&raw const e).cast_mut().cast(), ptr::null_mut()],
                                &[],
                                0,
                            )?
                            .u[0] as usize as *mut c_void;
                            let step: Result<(), SiftError> = (|| {
                                let unf = seg_is_unfrozen(
                                    u32::from(e.kind),
                                    u32::from(e.flags),
                                    u32::from(e.format),
                                    e.reserved,
                                );
                                v[1] = text_datum("columns")?;
                                v[2] = e.ndocs as usize;
                                v[3] = e.bytes as usize;
                                v[4] = e.sb_lo as usize;
                                v[5] = e.sb_hi as usize;
                                v[6] = rd_at::<u32>(s, col_off::SEG_NSB) as usize;
                                let live = f1_stor_b(42, &[s], &[], 0)?.u[0];
                                v[7] = e.ndocs.saturating_sub(live) as usize;
                                v[8] = usize::from(e.format);
                                v[9] = usize::from(unf);
                                if unf {
                                    let vr = f1_stor_b(44, &[s], &[], 0)?;
                                    v[10] = vr.u[0] as usize;
                                    v[11] = vr.u[1] as usize;
                                }
                                nl[10] = !unf;
                                nl[11] = !unf;
                                Ok(())
                            })();
                            let _ = f1_stor_b(11, &[s], &[], 0);
                            step?;
                        } else {
                            let kind_str = if (u32::from(e.flags) & SIFT_TBL_SEG_TOMB) != 0 {
                                "tombstones"
                            } else if u32::from(e.kind) == SIFT_SEG_WBUF_OPEN {
                                "buffer"
                            } else {
                                "sealed buffer"
                            };
                            v[1] = text_datum(kind_str)?;
                            nl[2..12].fill(true);
                            if (u32::from(e.flags) & SIFT_TBL_SEG_WBUF) != 0 {
                                let mut seg = CSiftTblSeg {
                                    gen_id: e.generation,
                                    hdr: e.header_blk,
                                    ..Default::default()
                                };
                                let _ = f1_stor_a(19, &[rel, (&raw mut seg).cast()], &[], 0)?;
                                v[3] = (seg.npages as usize) * BLCKSZ;
                                v[4] = e.sb_lo as usize;
                                v[5] = e.sb_hi as usize;
                                nl[3] = false;
                                nl[4] = false;
                                nl[5] = false;
                                v[8] = usize::from(e.format);
                                nl[8] = e.format == 0;
                            }
                        }
                        let _ = f1_tup(
                            39,
                            &[fcinfo, v.as_mut_ptr().cast(), nl.as_mut_ptr().cast()],
                            &[],
                            0,
                            0,
                        )?;
                    }
                    Ok(())
                })();
                let _ = f1_xact(19, &[sn], &[], 0);
                inner
            })();
            let _ = syscat(41, &[rel], &[], i64::from(ACCESS_SHARE_LOCK), 0);
            res
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_layouts_rs(fcinfo: *mut c_void, relid: u32) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let oid = syscat(18, &[], &[u64::from(relid)], 0, 0)?;
            let rel = syscat_ptr(36, &[], &[oid], i64::from(ACCESS_SHARE_LOCK))?;
            let res: Result<(), SiftError> = (|| {
                let _ = f1_stor_a(33, &[], &[oid], 0)?;
                let _ = f1_tup(38, &[fcinfo], &[], 0, 0)?;
                let st = tbl_rel_impl(rel)?;
                let mut att = [0i16; SIFT_TBL_KEY_MAX];
                let kd = key_order_rs(rel, st, &mut att)? > 0;
                let ord = f1_opt_str_rs(st_opts(st), SIFT_TBL_OPT_KEY_ORDER);
                let mut ks = CSiftTblKeyState::default();
                key_state_rs(rel, st, &mut ks)?;
                let nblks = f1_buf(5, &[rel], &[], 0)?.u[0];
                let mut v = [0usize; 8];
                let mut nl = [false, false, false, false, true, true, true, true];
                v[0] = text_datum("table")?;
                v[1] = text_datum("primary")?;
                v[2] = text_datum(if kd { cstr_str(ord) } else { "load order" })?;
                v[3] = (nblks as usize) * BLCKSZ;
                if ks.known {
                    nl[4] = false;
                    nl[5] = false;
                    nl[6] = false;
                    v[4] = ks.rows as usize;
                    v[5] = ks.units as usize;
                    v[6] = ks.units_per_key.to_bits() as usize;
                    if ks.out_of_order_pct >= SIFT_TBL_KEY_DECAY_PCT {
                        nl[7] = false;
                        let mb = (nblks as f64) * (BLCKSZ as f64) / (1024.0 * 1024.0);
                        v[7] = text_datum(&format!(
                            "VACUUM FULL sorts the table again: it rewrites {mb:.1} MB and the indexes (new TIDs); {:.0}% of the rows are out of order",
                            ks.out_of_order_pct
                        ))?;
                    }
                }
                let _ = f1_tup(
                    39,
                    &[fcinfo, v.as_mut_ptr().cast(), nl.as_mut_ptr().cast()],
                    &[],
                    0,
                    0,
                )?;
                Ok(())
            })();
            let _ = syscat(41, &[rel], &[], i64::from(ACCESS_SHARE_LOCK), 0);
            res
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_space_rs(fcinfo: *mut c_void, relid: u32) -> usize {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let oid = syscat(18, &[], &[u64::from(relid)], 0, 0)?;
            let rel = syscat_ptr(36, &[], &[oid], i64::from(ACCESS_SHARE_LOCK))?;
            let res: Result<usize, SiftError> = (|| {
                let _ = f1_stor_a(33, &[], &[oid], 0)?;
                let st = tbl_rel_impl(rel)?;
                refresh_full_rs(rel, st)?;
                let nblks = f1_buf(5, &[rel], &[], 0)?.u[0];
                let mut fs = [0u64; 5]; // SiftFreeStats (40 bytes): records@8, blocks@16, reusable@24
                if nblks > 0 {
                    let _ = f1_stor_a(17, &[rel, fs.as_mut_ptr().cast()], &[], 0)?;
                }
                let dir: *const c_void = rd_at(st, rel_off::DIR);
                let hw: u32 = rd_at(dir, dir_off::META_HIGH_WATER);
                let next_vb: u64 = rd_at(dir, dir_off::META_NEXT_VB);
                let vals: [i64; 6] = [
                    nblks as i64,
                    i64::from(hw),
                    fs[2] as i64,
                    fs[3] as i64,
                    fs[1] as i64,
                    i64::from(MAX_BLOCK_NUMBER) - (next_vb as i64),
                ];
                let out = f1_tup(32, &[fcinfo, vals.as_ptr().cast_mut().cast()], &[], 6, 0)?;
                Ok(out.u[0] as usize)
            })();
            let _ = syscat(41, &[rel], &[], i64::from(ACCESS_SHARE_LOCK), 0);
            res
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_maintain_rs(fcinfo: *mut c_void, relid: u32) -> usize {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let mut r = CSiftTblMaintain::default();
            let _ = f1_xact(
                35,
                &[c"sift.table_maintain()".as_ptr().cast_mut().cast()],
                &[],
                0,
            )?;
            if f1_xact(
                6,
                &[],
                &[u64::from(relid)],
                i64::from(SHARE_UPDATE_EXCLUSIVE_LOCK),
            )?
            .u[0]
                != 0
            {
                let rel = syscat_ptr(38, &[], &[u64::from(relid)], i64::from(NO_LOCK))?;
                if rel.is_null() {
                    let _ = f1_xact(37, &[], &[u64::from(relid)], 0)?;
                }
                let mres: Result<(), SiftError> = (|| {
                    let _ = tbl_call(OP_CHECK_REQ, &[rel], &[], &[2])?;
                    if f1_xact(36, &[], &[u64::from(relid), ACL_MAINTAIN], 0)?.u[0] != ACLCHECK_OK {
                        let rk = syscat(1, &[], &[u64::from(relid)], 0, 0)?;
                        let rname = tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0);
                        let _ = tbl_call(
                            OP_CHECK_REQ,
                            &[rname.cast_mut().cast()],
                            &[u64::from(relid), rk],
                            &[4, 1],
                        )?;
                    }
                    maintain_rs(rel, false, true, &mut r)
                })();
                let _ = syscat(41, &[rel], &[], i64::from(NO_LOCK), 0);
                mres?;
            } else {
                r.busy = true;
            }
            let v: [usize; 6] = [
                usize::from(r.busy),
                r.dead_rows as usize,
                r.promoted as usize,
                r.merged as usize,
                r.blocks_before as usize,
                r.blocks_after as usize,
            ];
            let nl = [false; 6];
            let out = f1_tup(
                40,
                &[
                    fcinfo,
                    v.as_ptr().cast_mut().cast(),
                    nl.as_ptr().cast_mut().cast(),
                ],
                &[],
                0,
                0,
            )?;
            Ok(out.u[0] as usize)
        })
    }
}

/* ---- Write-buffer batch & path stats ---- */

pub(crate) fn path_stats_rs(
    rel: *mut c_void,
    st: *mut c_void,
    ls: *mut c_void,
    wovf: *mut bool,
    wjnull: *mut bool,
) -> Result<(), SiftError> {
    let l = layout_of_rs(rel, st)?;
    let schema = unsafe { (*l).schema };
    let nc = unsafe { rd_at::<c_int>(schema, col_off::SCHEMA_NCOLS).max(0) as usize };
    unsafe {
        ptr::write_bytes(wovf, 0, nc);
        ptr::write_bytes(wjnull, 0, nc);
    }
    if unsafe { (*l).shred.is_null() } {
        for i in 0..nc {
            let p = unsafe { ls.cast::<u8>().add(i * col_off::LEAF_STATS_SIZE) };
            unsafe { sift_col_leaf_stats_init(p.cast()) };
        }
        return Ok(());
    }
    refresh_rs(rel, st)?;
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let metas = dir_seg_metas_vec(dir);
    let gs: Vec<u64> = metas.iter().map(|m| m.gen_id).collect();
    let im: Vec<u8> = metas
        .iter()
        .map(|m| u8::from(m.kind == SIFT_SEG_IMMUTABLE))
        .collect();
    let key =
        unsafe { sift_rs_f1_tbl_path_zones_key(gs.as_ptr(), im.as_ptr(), metas.len() as c_int) };

    let total_bytes = nc * col_off::LEAF_STATS_SIZE;
    let cached = PLS_CACHE.with(|m| {
        let map = m.borrow();
        map.get(&(st as usize)).and_then(|(k, buf)| {
            if *k == key && buf.len() == total_bytes {
                Some(buf.clone())
            } else {
                None
            }
        })
    });
    if let Some(buf) = cached {
        unsafe { ptr::copy_nonoverlapping(buf.as_ptr(), ls.cast::<u8>(), total_bytes) };
    } else {
        let mut buf = vec![0u8; total_bytes];
        for i in 0..nc {
            let p = unsafe { buf.as_mut_ptr().add(i * col_off::LEAF_STATS_SIZE) };
            unsafe { sift_col_leaf_stats_init(p.cast()) };
        }
        let lcols: *const u8 = unsafe { rd_at(schema, col_off::SCHEMA_COLS) };
        let dir_segs: *const CSiftSegEntry =
            unsafe { ptr_at(dir.cast_mut(), dir_off::SEGS).cast() };
        for i in 0..metas.len() {
            if metas[i].kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let tmp = mcxt_create_small(ptr::null_mut(), c"sift_table path stats")?;
            let step: Result<(), SiftError> = (|| {
                let e = unsafe { dir_segs.add(i) };
                let s = f1_stor_b(10, &[rel, e.cast_mut().cast(), tmp], &[], 0)?.u[0] as usize
                    as *mut c_void;
                let sres: Result<(), SiftError> = (|| {
                    let s_sc: *const c_void = unsafe { rd_at(s, col_off::SEG_SCHEMA) };
                    let s_nc =
                        unsafe { rd_at::<c_int>(s_sc, col_off::SCHEMA_NCOLS).max(0) as usize };
                    let s_cols: *const u8 = unsafe { rd_at(s_sc, col_off::SCHEMA_COLS) };
                    for k in 0..nc {
                        let d = unsafe { lcols.add(k * col_off::DEF_SIZE) };
                        let d_att: i16 = unsafe { rd_at(d.cast(), col_off::DEF_ATTNO) };
                        let d_path: *const c_char = unsafe { rd_at(d.cast(), col_off::DEF_PATH) };
                        if d_att <= 0 || d_path.is_null() || unsafe { *d_path == 0 } {
                            continue;
                        }
                        let d_kind: u8 = unsafe { rd_at(d.cast(), col_off::DEF_KIND) };
                        let d_store: u8 = unsafe { rd_at(d.cast(), col_off::DEF_STORE) };
                        let d_type: u8 = unsafe { rd_at(d.cast(), col_off::DEF_TYPE) };
                        let d_ps = unsafe { cstr_str(d_path) };
                        for j in 0..s_nc {
                            let ed = unsafe { s_cols.add(j * col_off::DEF_SIZE) };
                            let e_att: i16 = unsafe { rd_at(ed.cast(), col_off::DEF_ATTNO) };
                            let e_kind: u8 = unsafe { rd_at(ed.cast(), col_off::DEF_KIND) };
                            let e_store: u8 = unsafe { rd_at(ed.cast(), col_off::DEF_STORE) };
                            let e_type: u8 = unsafe { rd_at(ed.cast(), col_off::DEF_TYPE) };
                            let e_path: *const c_char =
                                unsafe { rd_at(ed.cast(), col_off::DEF_PATH) };
                            if e_att == d_att
                                && e_kind == d_kind
                                && e_store == d_store
                                && e_type == d_type
                                && !e_path.is_null()
                                && unsafe { cstr_str(e_path) } == d_ps
                            {
                                let acc =
                                    unsafe { buf.as_mut_ptr().add(k * col_off::LEAF_STATS_SIZE) };
                                let _ = f1_stor_b(62, &[s, acc.cast()], &[], j as i64)?;
                                break;
                            }
                        }
                    }
                    Ok(())
                })();
                let _ = f1_stor_b(11, &[s], &[], 0);
                sres
            })();
            let _ = mcxt_delete(tmp);
            step?;
        }
        unsafe { ptr::copy_nonoverlapping(buf.as_ptr(), ls.cast::<u8>(), total_bytes) };
        PLS_CACHE.with(|m| {
            m.borrow_mut().insert(st as usize, (key, buf));
        });
    }

    let nwbuf = unsafe { rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize };
    let wbuf: *mut CSiftTblSeg = unsafe { rd_at(st, rel_off::WBUF) };
    let rcx = mcxt_create_small(ptr::null_mut(), c"sift_table path ovf")?;
    let mut copy = [0u8; BLCKSZ];
    let mut povf = vec![false; nc.max(1)];
    let mut pjnull = vec![false; nc.max(1)];
    let mut live = Vec::with_capacity(nwbuf);
    let cols_base: *const u8 = unsafe { rd_at(schema, col_off::SCHEMA_COLS) };
    let res: Result<(), SiftError> = (|| {
        for i in 0..nwbuf {
            let mut seg = unsafe { *wbuf.add(i) };
            live.push(seg.gen_id);
            seg.npages = 0;
            let _ = wbuf_page_rs(rel, &mut seg, 0)?;
            for p in 0..seg.npages {
                if !seg_page_rs(rel, &mut seg, p, copy.as_mut_ptr())? {
                    continue;
                }
                let nr: u16 = unsafe { rd_at(copy.as_ptr().cast(), SIFT_PAGE_DATA_OFFSET + 4) };
                if !sift_rs_f1_pwb_needs_page(st, seg.gen_id, p, nr, nc as c_int) {
                    continue;
                }
                povf.fill(false);
                pjnull.fill(false);
                scan_wbuf_page_rows(
                    rel,
                    l,
                    &copy,
                    rcx,
                    seg.gen_id,
                    (seg.vbase + u64::from(p)) as u32,
                    |row| {
                        let vals_p: *const u8 = unsafe { rd_at(row, col_off::ROW_VAL) };
                        let elem_p: *const *const u8 = unsafe { rd_at(row, col_off::ROW_ELEM) };
                        for c in 0..nc {
                            let cd = unsafe { cols_base.add(c * col_off::DEF_SIZE) };
                            let attno: i16 = unsafe { rd_at(cd.cast(), col_off::DEF_ATTNO) };
                            let path: *const c_char =
                                unsafe { rd_at(cd.cast(), col_off::DEF_PATH) };
                            if attno == 0 || path.is_null() || unsafe { *path == 0 } {
                                continue;
                            }
                            let parent: i16 = unsafe { rd_at(cd.cast(), col_off::DEF_PARENT) };
                            if parent < 0 {
                                let v = unsafe { vals_p.add(c * col_off::VAL_SIZE) };
                                let ovf: bool = unsafe { rd_at(v.cast(), col_off::VAL_OVERFLOW) };
                                let isnull: bool = unsafe { rd_at(v.cast(), col_off::VAL_ISNULL) };
                                let tag: u8 = unsafe { rd_at(v.cast(), col_off::VAL_TAG) };
                                povf[c] |= ovf;
                                pjnull[c] |= isnull && !ovf && tag == SIFT_COLTAG_JNULL;
                            } else {
                                let pv =
                                    unsafe { vals_p.add((parent as usize) * col_off::VAL_SIZE) };
                                let p_null: bool = unsafe { rd_at(pv.cast(), col_off::VAL_ISNULL) };
                                let cnt = if p_null {
                                    0
                                } else {
                                    unsafe { rd_at::<u64>(pv.cast(), col_off::VAL_V) }
                                };
                                let arr = unsafe { *elem_p.add(c) };
                                for j in 0..cnt as usize {
                                    let ev = unsafe { arr.add(j * col_off::VAL_SIZE) };
                                    let ovf: bool =
                                        unsafe { rd_at(ev.cast(), col_off::VAL_OVERFLOW) };
                                    let isnull: bool =
                                        unsafe { rd_at(ev.cast(), col_off::VAL_ISNULL) };
                                    let tag: u8 = unsafe { rd_at(ev.cast(), col_off::VAL_TAG) };
                                    povf[c] |= ovf;
                                    pjnull[c] |= isnull && !ovf && tag == SIFT_COLTAG_JNULL;
                                }
                            }
                        }
                        Ok(())
                    },
                )?;
                unsafe {
                    sift_rs_f1_pwb_finish_page(
                        st,
                        seg.gen_id,
                        p,
                        nr,
                        povf.as_ptr(),
                        pjnull.as_ptr(),
                        nc as c_int,
                    );
                }
            }
            unsafe { sift_rs_f1_pwb_merge(st, seg.gen_id, wovf, wjnull, nc as c_int) };
        }
        unsafe {
            sift_rs_f1_pwb_retain(
                st,
                if live.is_empty() {
                    ptr::null()
                } else {
                    live.as_ptr()
                },
                live.len() as c_int,
            );
        }
        Ok(())
    })();
    let _ = mcxt_delete(rcx);
    let _ = (
        size_of::<CSiftSegEntry>(),
        list_free as unsafe extern "C" fn(*mut c_void),
    );
    res
}
