use crate::abi::consts::{
    ACCESS_SHARE_LOCK, MAX_BLOCK_NUMBER, NO_LOCK, PG_NOTICE, SHARE_LOCK,
    SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_MAINT_LOCK_BLKNO,
};
use crate::abi::consts::{SIFT_CHECK_WHOLE, SIFT_PAGE_DATA_OFFSET};
use crate::abi::consts_shared::ACL_MAINTAIN;
pub(crate) use crate::dml::aux_promote::{
    aux_io_impl, bulk_begin_rs, bulk_copy_rs, bulk_finish_rs, bulk_tuple_rs, maint_op_impl,
    scan_wbuf_page_rows, wbuf_batch_rs,
};
use crate::dml::aux_promote::{dir_seg_metas_vec, seg_page_rs};
use crate::dml::c_prims::{
    MemoryContextSwitchTo, col_off, dir_off, emit_pg_msg, mcxt_create_default, mcxt_create_small,
    mcxt_delete, ptr_at, rd_at, rel_off,
};
use crate::dml::core::{refresh_full_rs, refresh_rs, wbuf_page_rs};
use crate::dml::core_orch::tbl_rel_impl;
use crate::dml::gcache::{
    sift_rs_f1_pwb_finish_page, sift_rs_f1_pwb_merge, sift_rs_f1_pwb_needs_page,
    sift_rs_f1_pwb_retain,
};
use crate::dml::leaf::{
    BLCKSZ, CSiftTblKeyState, CSiftTblMaintain, CSiftTblSeg, SIFT_SEG_IMMUTABLE,
    SIFT_SEG_WBUF_OPEN, SIFT_TBL_KEY_DECAY_PCT, SIFT_TBL_KEY_MAX, SIFT_TBL_OPT_KEY_ORDER,
    SIFT_TBL_SEG_TOMB, SIFT_TBL_SEG_WBUF,
};
use crate::dml::mvcc::sift_rs_f1_tbl_key_ooo_pct;
use crate::dml::seg_layout::{layout_of_rs, schema_of_rs, seg_is_unfrozen};
use crate::dml::vac_exec::maintain_rs;
use crate::dml::wbuf::sift_rs_f1_tbl_path_zones_key;
use crate::host::{sift_errctx_pop, sift_errctx_push_diagnostic};
use crate::seg::zone_prune::sift_col_leaf_stats_init;
use crate::store::types::CSiftSegEntry;
use crate::table::am::opts::f1_opt_str_rs;
use crate::table::common::{
    TABLE_ERR_DATATYPE_MISMATCH, TABLE_ERR_DUPLICATE_COLUMN, TABLE_ERR_INVALID_PARAM,
    TABLE_ERR_PROGRAM_LIMIT_EXCEEDED, TABLE_ERR_UNDEFINED_COLUMN, cstr_str, pg_alloc_in,
    raise_pg_err, tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf::{
    Q_REL_NAME, Q_REL_OID, Q_UTIL_LIST_LEN, Q_UTIL_LIST_NTH_PTR, list_free, tbl_q, tbl_q_cstr,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLTAG_JNULL};
use sift_abi::pg::INVALID_OID;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CString;
const ACLCHECK_OK: u64 = 0;
sift_pg_base::pg_backend_local! {
    static PLS_CACHE: RefCell<HashMap<usize, (u64, Vec<u8>)>> = RefCell::new(HashMap::new());
}
pub(crate) fn pls_cache_drop(st: *mut c_void) {
    PLS_CACHE.with(|m| {
        m.borrow_mut().remove(&(st as usize));
    });
}
#[inline]
fn st_opts(st: *const sift_abi::HostTableState) -> *const crate::table::am::opts::SiftTblOptsRs {
    unsafe { rd_at(st, rel_off::OPTS) }
}
/* ---- Verify ---- */
struct TblVerifyRs {
    rel: *mut sift_abi::HostRel,
    segs: Vec<CSiftSegEntry>,
    cur_seg: CSiftSegEntry,
    live: i64,
}
unsafe extern "C" fn tv_step_dir_cb(arg: *mut c_void) {
    unsafe {
        let tv = &mut *arg.cast::<TblVerifyRs>();
        let rel = tv.rel;
        tbl_pg_void(rel, || {
            let st = tbl_rel_impl(rel)?;
            refresh_rs(rel, st.cast())?;
            let dir: *const c_void = rd_at(st, rel_off::DIR);
            let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
            let segs: *const CSiftSegEntry = ptr_at(dir.cast_mut(), dir_off::SEGS).cast();
            tv.segs.clear();
            tv.segs.extend(
                opt_slice(segs, nsegs)
                    .iter()
                    .filter(|s| s.kind == SIFT_SEG_IMMUTABLE)
                    .copied(),
            );
            Ok(())
        });
    }
}
unsafe extern "C" fn tv_step_seg_cb(arg: *mut c_void) {
    unsafe {
        let tv = &mut *arg.cast::<TblVerifyRs>();
        let rel = tv.rel;
        tbl_pg_void(rel, || {
            crate::table::f2::pg::lock_page(rel, SIFT_MAINT_LOCK_BLKNO, SHARE_LOCK)?;
            let res = (|| -> Result<i64, SiftError> {
                let seg_p: *mut c_void = (&raw mut tv.cur_seg).cast();
                let s = crate::dml::stor_direct::cseg_open(rel.cast(), seg_p, ptr::null_mut())?;
                let v = crate::dml::stor_direct::cseg_verify(s)? as i64;
                crate::dml::stor_direct::cseg_close(s)?;
                Ok(v)
            })();
            let _ = crate::table::f2::pg::unlock_page(rel, SIFT_MAINT_LOCK_BLKNO, SHARE_LOCK);
            tv.live += res?;
            Ok(())
        });
    }
}
pub(crate) fn tbl_verify_run_rs(
    ck: *mut c_void,
    rel: *mut sift_abi::HostRel,
) -> Result<i64, SiftError> {
    unsafe {
        let mut tv = TblVerifyRs {
            rel,
            segs: Vec::new(),
            cur_seg: CSiftSegEntry::default(),
            live: 0,
        };
        let ts = crate::table::f2::pg::transaction_snapshot()?;
        let sn = crate::table::f2::pg::register_snapshot(ts.cast())?;
        let mut errctx = [0u64; 25];
        let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
        sift_errctx_push_diagnostic(errctx.as_mut_ptr().cast(), relid);
        let res: Result<(), SiftError> = (|| {
            let ok = crate::dml::stor_direct::check_step(
                ck,
                tv_step_dir_cb as *mut c_void,
                (&raw mut tv).cast(),
                SIFT_CHECK_WHOLE,
            )? != 0;
            if ok {
                let n = tv.segs.len();
                for i in 0..n {
                    tv.cur_seg = tv.segs[i];
                    crate::table::f2::pg::err_segment(
                        errctx.as_mut_ptr().cast(),
                        tv.cur_seg.generation,
                    )?;
                    crate::dml::stor_direct::check_step(
                        ck,
                        tv_step_seg_cb as *mut c_void,
                        (&raw mut tv).cast(),
                        tv.cur_seg.generation,
                    )?;
                }
            }
            Ok(())
        })();
        sift_errctx_pop(errctx.as_mut_ptr().cast());
        let _ = crate::table::f2::pg::unregister_snapshot(sn.cast());
        res?;
        Ok(tv.live)
    }
}
pub unsafe extern "C" fn sift_tbl_f1_check(ck: *mut c_void, rel: *mut sift_abi::HostRel) {
    unsafe {
        tbl_pg_void(rel, || {
            let _ = tbl_verify_run_rs(ck, rel)?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_table_verify_rs(relid: u32) -> i64 {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let r = crate::table::f2::pg::open_verifiable(relid)?;
            let res = tbl_verify_run_rs(ptr::null_mut(), r.cast());
            let _ = crate::table::f2::pg::close_table(r.cast(), ACCESS_SHARE_LOCK);
            res
        })
    }
}
/* ---- Key Order ---- */
fn split_key_order_names(spec: *const c_char) -> Result<(*mut c_void, usize), SiftError> {
    let sp_s = unsafe { cstr_str(spec) };
    let parsed = crate::table::f2::pg::split_names(spec.cast_mut().cast())?;
    let names = parsed.names;
    if !parsed.ok || names.is_null() {
        return Err(raise_pg_err(
            TABLE_ERR_INVALID_PARAM,
            &format!("key_order is a list of column names: \"{sp_s}\""),
            None,
            Some("For example 'tenant_id, created_at'."),
        ));
    }
    let len = tbl_q(Q_UTIL_LIST_LEN, names, ptr::null(), 0) as usize;
    Ok((names, len))
}
pub fn key_order_check_rs(
    rel: *mut sift_abi::HostRel,
    spec: *const c_char,
) -> Result<*mut c_char, SiftError> {
    unsafe {
        let sp_s = cstr_str(spec);
        let (names, n) = split_key_order_names(spec)?;
        if n == 0 {
            return Err(raise_pg_err(
                TABLE_ERR_INVALID_PARAM,
                &format!("key_order is a list of column names: \"{sp_s}\""),
                None,
                Some("For example 'tenant_id, created_at'."),
            ));
        }
        let key_max =
            crate::table::am::col_opts::opt_limit(c"tbl_key_order_cols", SIFT_TBL_KEY_MAX as i64)
                as usize;
        if n > key_max {
            return Err(raise_pg_err(
                TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
                &format!("key_order has more than {key_max} columns"),
                None,
                Some(&format!(
                    "Only the leading columns decide the units that hold a key: list at most {key_max}."
                )),
            ));
        }
        let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
        let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
        let rname = cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0));
        let mut seen: Vec<i16> = Vec::with_capacity(n);
        let mut out = String::new();
        for i in 0..n {
            let nm_p = tbl_q(Q_UTIL_LIST_NTH_PTR, names, ptr::null(), i as i64) as *const c_char;
            let nm = cstr_str(nm_p);
            let att = crate::table::f2::pg::attnum(nm_p.cast_mut().cast(), relid)?;
            if att <= 0 {
                return Err(raise_pg_err(
                    TABLE_ERR_UNDEFINED_COLUMN,
                    &format!("column \"{nm}\" of table \"{rname}\" does not exist"),
                    None,
                    None,
                ));
            }
            if seen.contains(&att) {
                return Err(raise_pg_err(
                    TABLE_ERR_DUPLICATE_COLUMN,
                    &format!("column \"{nm}\" is listed twice in key_order"),
                    None,
                    None,
                ));
            }
            seen.push(att);
            let typid = crate::table::f2::leaf_fast::tuple_attr(i64::from(att), desc)?.typid as u32;
            let lt_opr = crate::table::f2::pg::less_operator(typid)?;
            if lt_opr == INVALID_OID {
                return Err(raise_pg_err(
                    TABLE_ERR_DATATYPE_MISMATCH,
                    &format!(
                        "column \"{nm}\" has a type with no btree order and cannot be in key_order"
                    ),
                    None,
                    None,
                ));
            }
            let q = crate::table::f2::pg::quote_name(nm_p.cast_mut().cast())? as *const c_char;
            if !out.is_empty() {
                out.push_str(", ");
            }
            out.push_str(cstr_str(q));
        }
        let cs = CString::new(out).unwrap_or_default();
        let buf = pg_alloc_in(ptr::null_mut(), cs.as_bytes_with_nul().len(), false)?.cast::<u8>();
        ptr::copy_nonoverlapping(cs.as_ptr().cast::<u8>(), buf, cs.as_bytes_with_nul().len());
        Ok(buf.cast())
    }
}
pub(crate) fn key_order_rs(
    rel: *mut sift_abi::HostRel,
    st: *const sift_abi::HostTableState,
    att_out: &mut [i16; SIFT_TBL_KEY_MAX],
) -> Result<usize, SiftError> {
    let spec = f1_opt_str_rs(st_opts(st), SIFT_TBL_OPT_KEY_ORDER);
    if spec.is_null() || unsafe { *spec == 0 } {
        return Ok(0);
    }
    let (names, len) = split_key_order_names(spec)?;
    let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
    let mut n = 0usize;
    for i in 0..len {
        let nm_p = tbl_q(Q_UTIL_LIST_NTH_PTR, names, ptr::null(), i as i64) as *mut c_void;
        let an = crate::table::f2::pg::attnum(nm_p, relid)?;
        if an > 0 && n < SIFT_TBL_KEY_MAX {
            att_out[n] = an;
            n += 1;
        }
    }
    Ok(n)
}
pub(crate) fn key_state_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    ks: &mut CSiftTblKeyState,
) -> Result<(), SiftError> {
    unsafe {
        *ks = CSiftTblKeyState::default();
        let mut att = [0i16; SIFT_TBL_KEY_MAX];
        if key_order_rs(rel, st, &mut att)? == 0 {
            return Ok(());
        }
        refresh_rs(rel, st)?;
        let l = layout_of_rs(rel, st)?;
        let schema = (*l).schema;
        let lhash: u64 = rd_at(schema, col_off::SCHEMA_HASH);
        let leaf_col = *(*l).leaf.add(att[0] as usize);
        let cols_base: *const u8 = rd_at(schema, col_off::SCHEMA_COLS);
        let def_p = cols_base.add((leaf_col as usize) * col_off::DEF_SIZE);
        let def_store: u8 = rd_at(def_p, col_off::DEF_STORE);
        let def_kind: u8 = rd_at(def_p, col_off::DEF_KIND);
        let def_lane: u8 = rd_at(def_p, col_off::DEF_LANE);
        let dir: *const c_void = rd_at(st, rel_off::DIR);
        let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
        let cx = mcxt_create_default(ptr::null_mut())?;
        let old = MemoryContextSwitchTo(cx);
        let mut segs: Vec<*mut sift_pg_col::host::types::SiftColSegmentC> =
            Vec::with_capacity(nsegs);
        let mut pt = 0.0f64;
        let res: Result<(), SiftError> = (|| {
            let dir_segs: *const CSiftSegEntry = ptr_at(dir.cast_mut(), dir_off::SEGS).cast();
            for (i, e) in opt_slice(dir_segs, nsegs).iter().enumerate() {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let sc = schema_of_rs(rel, st, dir, i)?;
                if rd_at::<u64>(sc, col_off::SCHEMA_HASH) != lhash {
                    continue;
                }
                let s = crate::dml::stor_direct::cseg_open(
                    rel.cast(),
                    (e as *const CSiftSegEntry).cast_mut().cast(),
                    cx,
                )?;
                ks.units += i64::from(rd_at::<u32>(s, col_off::SEG_NSB));
                ks.rows += crate::dml::stor_direct::cseg_live_rows(s)? as i64;
                segs.push(s);
            }
            if def_store == SIFT_COLS_INT
                && def_kind == SIFT_COLK_SCALAR
                && def_lane == 0
                && ks.units > 0
                && !segs.is_empty()
            {
                let zp = crate::dml::stor_direct::zone_point(
                    segs.len() as i64,
                    i64::from(leaf_col),
                    segs.as_mut_ptr().cast(),
                    ks.units as u64,
                )?;
                if zp.found != 0 {
                    ks.known = true;
                    pt = f64::from_bits(zp.bits);
                }
            }
            Ok(())
        })();
        for s in segs {
            let _ = crate::dml::stor_direct::cseg_close(s);
        }
        MemoryContextSwitchTo(old);
        let _ = mcxt_delete(cx);
        res?;
        if ks.known {
            ks.units_per_key = pt;
            ks.out_of_order_pct = sift_rs_f1_tbl_key_ooo_pct(ks.units, pt);
        }
        Ok(())
    }
}
pub fn key_order_notice_rs(
    rel: *mut sift_abi::HostRel,
    spec: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let st = tbl_rel_impl(rel)?;
        let mut ks = CSiftTblKeyState::default();
        key_state_rs(rel, st.cast(), &mut ks)?;
        let rname = cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0));
        let sp = cstr_str(spec);
        let first = sp.split(',').next().unwrap_or(sp);
        let mb = (crate::table::f2::pg::blocks(rel)? as f64) * (BLCKSZ as f64) / (1024.0 * 1024.0);
        let msg =
            format!("sift_table \"{rname}\" is sorted by ({sp}) when VACUUM FULL rewrites it");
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
}
pub(crate) fn key_order_vacuum_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
) -> Result<(), SiftError> {
    unsafe {
        let spec = f1_opt_str_rs(st_opts(st), SIFT_TBL_OPT_KEY_ORDER);
        if spec.is_null() || { *spec == 0 } {
            return Ok(());
        }
        let mut ks = CSiftTblKeyState::default();
        key_state_rs(rel, st, &mut ks)?;
        if !ks.known || ks.out_of_order_pct < SIFT_TBL_KEY_DECAY_PCT {
            return Ok(());
        }
        let rname = cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0));
        let sp = cstr_str(spec);
        let mb = (crate::table::f2::pg::blocks(rel)? as f64) * (BLCKSZ as f64) / (1024.0 * 1024.0);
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
}
/* ---- Inspection SQL functions ---- */
#[inline]
fn text_datum(s: &str) -> Result<usize, SiftError> {
    let cs = CString::new(s).unwrap_or_default();
    Ok(crate::table::f2::pg::text_datum(
        cs.as_ptr().cast_mut().cast(),
    )?)
}
pub unsafe extern "C" fn sift_table_segments_rs(fcinfo: *mut sift_abi::HostCallInfo, relid: u32) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let oid = u64::from(crate::table::f2::pg::require_relation(relid)?);
            let rel = crate::table::f2::pg::open_table(oid as u32, ACCESS_SHARE_LOCK)?;
            let res: Result<(), SiftError> = (|| {
                crate::table::f2::pg::check_inspect(oid as u32)?;
                let st = tbl_rel_impl(rel)?;
                let ts = crate::table::f2::pg::transaction_snapshot()?;
                let sn = crate::table::f2::pg::register_snapshot(ts.cast())?;
                let inner: Result<(), SiftError> = (|| {
                    crate::table::f2::pg::init_srf(fcinfo)?;
                    refresh_rs(rel, st.cast())?;
                    let dir: *const c_void = rd_at(st, rel_off::DIR);
                    let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
                    let segs: *const CSiftSegEntry = ptr_at(dir.cast_mut(), dir_off::SEGS).cast();
                    for &e in opt_slice(segs, nsegs) {
                        let mut v = [0usize; 12];
                        let mut nl = [false; 12];
                        v[0] = e.generation as usize;
                        if e.kind == SIFT_SEG_IMMUTABLE {
                            let s = crate::dml::stor_direct::cseg_open(
                                rel.cast(),
                                (&raw const e).cast_mut().cast(),
                                ptr::null_mut(),
                            )?;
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
                                let live = crate::dml::stor_direct::cseg_live_rows(s)?;
                                v[7] = e.ndocs.saturating_sub(live) as usize;
                                v[8] = usize::from(e.format);
                                v[9] = usize::from(unf);
                                if unf {
                                    let vr = crate::dml::stor_direct::version_range(s)?;
                                    v[10] = vr.low as usize;
                                    v[11] = vr.high as usize;
                                }
                                nl[10] = !unf;
                                nl[11] = !unf;
                                Ok(())
                            })();
                            let _ = crate::dml::stor_direct::cseg_close(s);
                            step?;
                        } else {
                            let kind_str = if (u32::from(e.flags) & SIFT_TBL_SEG_TOMB as u32) != 0 {
                                "tombstones"
                            } else if u32::from(e.kind) == SIFT_SEG_WBUF_OPEN as u32 {
                                "buffer"
                            } else {
                                "sealed buffer"
                            };
                            v[1] = text_datum(kind_str)?;
                            nl[2..12].fill(true);
                            if (u32::from(e.flags) & SIFT_TBL_SEG_WBUF as u32) != 0 {
                                let mut seg = CSiftTblSeg {
                                    gen_id: e.generation,
                                    hdr: e.header_blk,
                                    ..Default::default()
                                };
                                crate::dml::stor_direct::reset_segment(
                                    rel.cast(),
                                    (&raw mut seg).cast(),
                                )?;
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
                        crate::table::f2::pg::put_values(
                            fcinfo,
                            v.as_mut_ptr().cast(),
                            nl.as_mut_ptr().cast(),
                        )?;
                    }
                    Ok(())
                })();
                let _ = crate::table::f2::pg::unregister_snapshot(sn.cast());
                inner
            })();
            let _ = crate::table::f2::pg::close_table(rel, ACCESS_SHARE_LOCK);
            res
        });
    }
}
pub unsafe extern "C" fn sift_table_layouts_rs(fcinfo: *mut sift_abi::HostCallInfo, relid: u32) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let oid = u64::from(crate::table::f2::pg::require_relation(relid)?);
            let rel = crate::table::f2::pg::open_table(oid as u32, ACCESS_SHARE_LOCK)?;
            let res: Result<(), SiftError> = (|| {
                crate::table::f2::pg::check_inspect(oid as u32)?;
                crate::table::f2::pg::init_srf(fcinfo)?;
                let st = tbl_rel_impl(rel)?;
                let mut att = [0i16; SIFT_TBL_KEY_MAX];
                let kd = key_order_rs(rel, st.cast(), &mut att)? > 0;
                let ord = f1_opt_str_rs(st_opts(st.cast()), SIFT_TBL_OPT_KEY_ORDER);
                let mut ks = CSiftTblKeyState::default();
                key_state_rs(rel, st.cast(), &mut ks)?;
                let nblks = crate::table::f2::pg::blocks(rel)? as u64;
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
                crate::table::f2::pg::put_values(
                    fcinfo,
                    v.as_mut_ptr().cast(),
                    nl.as_mut_ptr().cast(),
                )?;
                Ok(())
            })();
            let _ = crate::table::f2::pg::close_table(rel, ACCESS_SHARE_LOCK);
            res
        });
    }
}
pub unsafe extern "C" fn sift_table_space_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
) -> usize {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let oid = u64::from(crate::table::f2::pg::require_relation(relid)?);
            let rel = crate::table::f2::pg::open_table(oid as u32, ACCESS_SHARE_LOCK)?;
            let res: Result<usize, SiftError> = (|| {
                crate::table::f2::pg::check_inspect(oid as u32)?;
                let st = tbl_rel_impl(rel)?;
                refresh_full_rs(rel, st.cast())?;
                let nblks = crate::table::f2::pg::blocks(rel)? as u64;
                let mut fs = [0u64; 5]; // SiftFreeStats (40 bytes): records@8, blocks@16, reusable@24
                if nblks > 0 {
                    crate::table::f2::pg::free_stats(rel, fs.as_mut_ptr().cast())?;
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
                let out = crate::table::f2::tuple::integer_row(
                    6,
                    fcinfo.cast(),
                    vals.as_ptr().cast_mut().cast(),
                )?;
                Ok(out as usize)
            })();
            let _ = crate::table::f2::pg::close_table(rel, ACCESS_SHARE_LOCK);
            res
        })
    }
}
pub unsafe extern "C" fn sift_table_maintain_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
) -> usize {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let mut r = CSiftTblMaintain::default();
            crate::table::f2::pg::check_write(c"sift.table_maintain()".as_ptr().cast_mut().cast())?;
            if crate::table::f2::pg::try_lock_relation(relid, SHARE_UPDATE_EXCLUSIVE_LOCK)? {
                let rel = crate::table::f2::pg::try_open_table(relid, NO_LOCK)?;
                if rel.is_null() {
                    crate::table::f2::pg::missing_relation(relid)?;
                }
                let mres: Result<(), SiftError> = (|| {
                    crate::table::f2::pg::require_table(rel)?;
                    if (crate::table::f2::pg::check_acl(relid, ACL_MAINTAIN as u32)? as u64)
                        != ACLCHECK_OK
                    {
                        let rk = u64::from(crate::table::f2::pg::rel_kind(relid)?);
                        let rname = tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0);
                        crate::table::f2::pg::acl_error(
                            rname.cast_mut().cast(),
                            relid,
                            rk as i8,
                            1,
                        )?;
                    }
                    maintain_rs(rel, false, true, &mut r)
                })();
                let _ = crate::table::f2::pg::close_table(rel, NO_LOCK);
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
            let out = crate::table::f2::pg::result_row(
                fcinfo,
                v.as_ptr().cast_mut().cast(),
                nl.as_ptr().cast_mut().cast(),
            )?;
            Ok(out)
        })
    }
}
/* ---- Write-buffer batch & path stats ---- */
pub(crate) fn path_stats_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    ls: *mut c_void,
    wovf: *mut bool,
    wjnull: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let l = layout_of_rs(rel, st)?;
        let schema = (*l).schema;
        let nc = rd_at::<c_int>(schema, col_off::SCHEMA_NCOLS).max(0) as usize;
        ptr::write_bytes(wovf, 0, nc);
        ptr::write_bytes(wjnull, 0, nc);
        if (*l).shred.is_null() {
            for i in 0..nc {
                let p = ls.cast::<u8>().add(i * col_off::LEAF_STATS_SIZE);
                sift_col_leaf_stats_init(p.cast());
            }
            return Ok(());
        }
        refresh_rs(rel, st)?;
        let dir: *const c_void = rd_at(st, rel_off::DIR);
        let metas = dir_seg_metas_vec(dir);
        let gs: Vec<u64> = metas.iter().map(|m| m.gen_id).collect();
        let im: Vec<u8> = metas
            .iter()
            .map(|m| u8::from(m.kind == SIFT_SEG_IMMUTABLE))
            .collect();
        let key = sift_rs_f1_tbl_path_zones_key(gs.as_ptr(), im.as_ptr(), metas.len() as c_int);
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
            ptr::copy_nonoverlapping(buf.as_ptr(), ls.cast::<u8>(), total_bytes);
        } else {
            let mut buf = vec![0u8; total_bytes];
            for i in 0..nc {
                let p = buf.as_mut_ptr().add(i * col_off::LEAF_STATS_SIZE);
                sift_col_leaf_stats_init(p.cast());
            }
            let lcols: *const u8 = rd_at(schema, col_off::SCHEMA_COLS);
            let dir_segs: *const CSiftSegEntry = ptr_at(dir.cast_mut(), dir_off::SEGS).cast();
            for i in 0..metas.len() {
                if metas[i].kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let tmp = mcxt_create_small(ptr::null_mut(), c"sift_table path stats")?;
                let step: Result<(), SiftError> = (|| {
                    let e = dir_segs.add(i);
                    let s =
                        crate::dml::stor_direct::cseg_open(rel.cast(), e.cast_mut().cast(), tmp)?;
                    let sres: Result<(), SiftError> = (|| {
                        let s_sc: *const c_void = rd_at(s, col_off::SEG_SCHEMA);
                        let s_nc = rd_at::<c_int>(s_sc, col_off::SCHEMA_NCOLS).max(0) as usize;
                        let s_cols: *const u8 = rd_at(s_sc, col_off::SCHEMA_COLS);
                        for k in 0..nc {
                            let d = lcols.add(k * col_off::DEF_SIZE);
                            let d_att: i16 = rd_at(d, col_off::DEF_ATTNO);
                            let d_path: *const c_char = rd_at(d, col_off::DEF_PATH);
                            if d_att <= 0 || d_path.is_null() || { *d_path == 0 } {
                                continue;
                            }
                            let d_kind: u8 = rd_at(d, col_off::DEF_KIND);
                            let d_store: u8 = rd_at(d, col_off::DEF_STORE);
                            let d_type: u8 = rd_at(d, col_off::DEF_TYPE);
                            let d_ps = cstr_str(d_path);
                            for j in 0..s_nc {
                                let ed = s_cols.add(j * col_off::DEF_SIZE);
                                let e_att: i16 = rd_at(ed, col_off::DEF_ATTNO);
                                let e_kind: u8 = rd_at(ed, col_off::DEF_KIND);
                                let e_store: u8 = rd_at(ed, col_off::DEF_STORE);
                                let e_type: u8 = rd_at(ed, col_off::DEF_TYPE);
                                let e_path: *const c_char = rd_at(ed, col_off::DEF_PATH);
                                if e_att == d_att
                                    && e_kind == d_kind
                                    && e_store == d_store
                                    && e_type == d_type
                                    && !e_path.is_null()
                                    && cstr_str(e_path) == d_ps
                                {
                                    let acc = buf.as_mut_ptr().add(k * col_off::LEAF_STATS_SIZE);
                                    crate::dml::stor_direct::cseg_leaf_stats(
                                        j as i64,
                                        s,
                                        acc.cast(),
                                    )?;
                                    break;
                                }
                            }
                        }
                        Ok(())
                    })();
                    let _ = crate::dml::stor_direct::cseg_close(s);
                    sres
                })();
                let _ = mcxt_delete(tmp);
                step?;
            }
            ptr::copy_nonoverlapping(buf.as_ptr(), ls.cast::<u8>(), total_bytes);
            PLS_CACHE.with(|m| {
                m.borrow_mut().insert(st as usize, (key, buf));
            });
        }
        let nwbuf = rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize;
        let wbuf: *mut CSiftTblSeg = rd_at(st, rel_off::WBUF);
        let rcx = mcxt_create_small(ptr::null_mut(), c"sift_table path ovf")?;
        let mut copy = [0u8; BLCKSZ];
        let mut povf = vec![false; nc.max(1)];
        let mut pjnull = vec![false; nc.max(1)];
        let mut live = Vec::with_capacity(nwbuf);
        let cols_base: *const u8 = rd_at(schema, col_off::SCHEMA_COLS);
        let res: Result<(), SiftError> = (|| {
            for i in 0..nwbuf {
                let mut seg = *wbuf.add(i);
                live.push(seg.gen_id);
                seg.npages = 0;
                let _ = wbuf_page_rs(rel, &mut seg, 0)?;
                for p in 0..seg.npages {
                    if !seg_page_rs(rel, &mut seg, p, copy.as_mut_ptr())? {
                        continue;
                    }
                    let nr: u16 = rd_at(copy.as_ptr(), SIFT_PAGE_DATA_OFFSET + 4);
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
                            let vals_p: *const u8 = rd_at(row, col_off::ROW_VAL);
                            let elem_p: *const *const u8 = rd_at(row, col_off::ROW_ELEM);
                            for c in 0..nc {
                                let cd = cols_base.add(c * col_off::DEF_SIZE);
                                let attno: i16 = rd_at(cd, col_off::DEF_ATTNO);
                                let path: *const c_char = rd_at(cd, col_off::DEF_PATH);
                                if attno == 0 || path.is_null() || { *path == 0 } {
                                    continue;
                                }
                                let parent: i16 = rd_at(cd, col_off::DEF_PARENT);
                                if parent < 0 {
                                    let v = vals_p.add(c * col_off::VAL_SIZE);
                                    let ovf: bool = rd_at(v, col_off::VAL_OVERFLOW);
                                    let isnull: bool = rd_at(v, col_off::VAL_ISNULL);
                                    let tag: u8 = rd_at(v, col_off::VAL_TAG);
                                    povf[c] |= ovf;
                                    pjnull[c] |= isnull && !ovf && tag == SIFT_COLTAG_JNULL;
                                } else {
                                    let pv = vals_p.add((parent as usize) * col_off::VAL_SIZE);
                                    let p_null: bool = rd_at(pv, col_off::VAL_ISNULL);
                                    let cnt = if p_null {
                                        0
                                    } else {
                                        rd_at::<u64>(pv, col_off::VAL_V)
                                    };
                                    let arr = *elem_p.add(c);
                                    for j in 0..cnt as usize {
                                        let ev = arr.add(j * col_off::VAL_SIZE);
                                        let ovf: bool = rd_at(ev, col_off::VAL_OVERFLOW);
                                        let isnull: bool = rd_at(ev, col_off::VAL_ISNULL);
                                        let tag: u8 = rd_at(ev, col_off::VAL_TAG);
                                        povf[c] |= ovf;
                                        pjnull[c] |= isnull && !ovf && tag == SIFT_COLTAG_JNULL;
                                    }
                                }
                            }
                            Ok(())
                        },
                    )?;
                    sift_rs_f1_pwb_finish_page(
                        st,
                        seg.gen_id,
                        p,
                        nr,
                        opt_slice(povf.as_ptr(), (nc as c_int).max(0) as usize),
                        opt_slice(pjnull.as_ptr(), (nc as c_int).max(0) as usize),
                        nc as c_int,
                    );
                }
                sift_rs_f1_pwb_merge(
                    st,
                    seg.gen_id,
                    opt_slice_mut(wovf, (nc as c_int).max(0) as usize),
                    opt_slice_mut(wjnull, (nc as c_int).max(0) as usize),
                    nc as c_int,
                );
            }
            sift_rs_f1_pwb_retain(
                st,
                opt_slice(
                    if live.is_empty() {
                        ptr::null()
                    } else {
                        live.as_ptr()
                    },
                    (live.len() as c_int).max(0) as usize,
                ),
            );
            Ok(())
        })();
        let _ = mcxt_delete(rcx);
        let _ = (
            size_of::<CSiftSegEntry>(),
            list_free as unsafe extern "C" fn(*mut sift_abi::PgList),
        );
        res
    }
}
