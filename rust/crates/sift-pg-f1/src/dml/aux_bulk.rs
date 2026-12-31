use crate::abi::F1SchemaView;
use crate::abi::consts::{
    ACCESS_SHARE_LOCK, MAX_BLOCK_NUMBER, NO_LOCK, PG_NOTICE, SHARE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_CHECK_WHOLE,
    SIFT_MAINT_LOCK_BLKNO,
};
use crate::abi::consts_shared::ACL_MAINTAIN;
use crate::dml::bulk::{scan_wbuf_page_rows, seg_page_rs};
use crate::dml::c_prims::{col_off, default_mcxt, dir_off, emit_pg_msg, rd_at, small_mcxt};
use crate::dml::core::{load_wbuf_rs, refresh, refresh_full};
use crate::dml::core_orch::{F1TblRel, tbl_rel};
use crate::dml::gcache::{
    sift_rs_f1_pwb_finish_page, sift_rs_f1_pwb_merge, sift_rs_f1_pwb_needs_page, sift_rs_f1_pwb_retain,
};
use crate::dml::leaf::{
    BLCKSZ, CSiftTblKeyState, CSiftTblMaintain, CSiftTblSeg, SIFT_SEG_IMMUTABLE, SIFT_SEG_WBUF_OPEN,
    SIFT_TBL_KEY_DECAY_PCT, SIFT_TBL_KEY_MAX, SIFT_TBL_OPT_KEY_ORDER, SIFT_TBL_SEG_TOMB, SIFT_TBL_SEG_WBUF,
};
use crate::dml::mvcc::sift_rs_f1_tbl_key_ooo_pct;
use crate::dml::seal::RowShredder;
use crate::dml::seg_layout::{layout_of_rs, schema_of_rs, seg_is_unfrozen};
use crate::dml::vac_exec::maintain_rs;
use crate::host::{sift_errctx_pop, sift_errctx_push_diagnostic};
use crate::seg::zone_prune::sift_col_leaf_stats_init;
use crate::store::pages::f1_pages;
use crate::store::types::CSiftSegEntry;
use crate::table::am::opts::f1_opt_str_rs;
use crate::table::common::{
    TABLE_ERR_DATATYPE_MISMATCH, TABLE_ERR_DUPLICATE_COLUMN, TABLE_ERR_INVALID_PARAM, TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
    TABLE_ERR_UNDEFINED_COLUMN, cstr_str, pg_alloc_in, raise_pg_err, tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf::{
    Q_REL_NAME, Q_REL_OID, Q_UTIL_LIST_LEN, Q_UTIL_LIST_NTH_PTR, list_free, tbl_q, tbl_q_cstr,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLTAG_JNULL};
use sift_abi::handles::SiftCheck;
use sift_abi::pg::INVALID_OID;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_col::host::types::{SiftColSchema, SiftColSegmentC, SiftColValueC};
use sift_table_f1::wbuf::{page_nrows, path_zones_key};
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
use crate::dml::core::st_opts;
/* ---- Verify ---- */
struct TblVerifyRs {
    rel: *mut sift_abi::HostRel,
    segs: Vec<CSiftSegEntry>,
    cur_seg: CSiftSegEntry,
    live: i64,
}
unsafe extern "C" fn tv_step_dir_cb(arg: *mut c_void) {
    let tv = unsafe { &mut *arg.cast::<TblVerifyRs>() };
    let rel = tv.rel;
    unsafe {
        tbl_pg_void(rel, || {
            let st = tbl_rel(&*rel)?;
            refresh(&*rel, st)?;
            tv.segs.clear();
            tv.segs.extend(st.dir_segs_copy().into_iter().filter(|s| s.kind == SIFT_SEG_IMMUTABLE));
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
                let s =
                    crate::dml::stor_direct::cseg_open(rel.cast(), (&raw const tv.cur_seg).cast(), ptr::null_mut())?;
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
pub(crate) fn tbl_verify_run_rs(ck: Option<&mut SiftCheck>, rel: &sift_abi::HostRel) -> Result<i64, SiftError> {
    let ck_ptr = ck.map_or(ptr::null_mut(), |c| ptr::from_mut(c).cast());
    let rel_ptr = rel.as_ptr();
    unsafe {
        let mut tv = TblVerifyRs { rel: rel_ptr, segs: Vec::new(), cur_seg: CSiftSegEntry::default(), live: 0 };
        let ts = crate::table::f2::pg::transaction_snapshot()?;
        let sn = crate::table::f2::pg::register_snapshot(ts.cast())?;
        let mut errctx = [0u64; 25];
        let relid = tbl_q(Q_REL_OID, rel_ptr.cast(), ptr::null(), 0) as u32;
        sift_errctx_push_diagnostic(errctx.as_mut_ptr().cast(), relid);
        let res: Result<(), SiftError> = (|| {
            let ok = crate::dml::stor_direct::check_step(
                ck_ptr,
                (tv_step_dir_cb as *mut u8).cast(),
                (&raw mut tv).cast(),
                SIFT_CHECK_WHOLE,
            )? != 0;
            if ok {
                let n = tv.segs.len();
                for i in 0..n {
                    tv.cur_seg = tv.segs[i];
                    crate::table::f2::pg::err_segment(errctx.as_mut_ptr().cast(), tv.cur_seg.generation)?;
                    crate::dml::stor_direct::check_step(
                        ck_ptr,
                        (tv_step_seg_cb as *mut u8).cast(),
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_check(ck: *mut SiftCheck, rel: *mut sift_abi::HostRel) {
    unsafe {
        tbl_pg_void(rel, || {
            let _ = tbl_verify_run_rs(ck.as_mut(), &*rel)?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_table_verify_rs(relid: u32) -> i64 {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let r = crate::table::f2::pg::open_verifiable(relid)?;
            let res = tbl_verify_run_rs(None, &*r.cast());
            let _ = crate::table::f2::pg::close_table(r.cast(), ACCESS_SHARE_LOCK);
            res
        })
    }
}
/* ---- Key Order ---- */
fn split_key_order_names(spec: &core::ffi::CStr) -> Result<(*mut c_void, usize), SiftError> {
    let sp_s = spec.to_string_lossy();
    let parsed = crate::table::f2::pg::split_names(spec.as_ptr().cast_mut())?;
    let names = parsed.names;
    if !parsed.ok || names.is_null() {
        return Err(raise_pg_err(
            TABLE_ERR_INVALID_PARAM,
            &format!("key_order is a list of column names: \"{sp_s}\""),
            None,
            Some("For example 'tenant_id, created_at'."),
        ));
    }
    let len = tbl_q(Q_UTIL_LIST_LEN, names.cast(), ptr::null(), 0) as usize;
    Ok((names.cast(), len))
}
pub fn key_order_check_rs(rel: &sift_abi::HostRel, spec: &core::ffi::CStr) -> Result<*mut c_char, SiftError> {
    let rel_ptr = rel.as_ptr();
    let sp_s = spec.to_string_lossy();
    let (names, n) = split_key_order_names(spec)?;
    if n == 0 {
        return Err(raise_pg_err(
            TABLE_ERR_INVALID_PARAM,
            &format!("key_order is a list of column names: \"{sp_s}\""),
            None,
            Some("For example 'tenant_id, created_at'."),
        ));
    }
    let key_max = crate::table::am::col_opts::opt_limit(c"tbl_key_order_cols", SIFT_TBL_KEY_MAX as i64) as usize;
    if n > key_max {
        return Err(raise_pg_err(
            TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
            &format!("key_order has more than {key_max} columns"),
            None,
            Some(&format!("Only the leading columns decide the units that hold a key: list at most {key_max}.")),
        ));
    }
    let relid = tbl_q(Q_REL_OID, rel_ptr.cast(), ptr::null(), 0) as u32;
    let desc = crate::table::f2::leaf_fast::relation_desc(rel_ptr.cast());
    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel_ptr.cast(), ptr::null(), 0)) };
    let mut seen: Vec<i16> = Vec::with_capacity(n);
    let mut out = String::new();
    for i in 0..n {
        let nm_p = tbl_q(Q_UTIL_LIST_NTH_PTR, names.cast(), ptr::null(), i as i64) as *const c_char;
        let nm = unsafe { cstr_str(nm_p) };
        let att = crate::table::f2::pg::attnum(nm_p.cast(), relid)?;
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
        let typid = crate::table::f2::leaf_fast::tuple_attr(i64::from(att), desc.cast())?.typid as u32;
        let lt_opr = crate::table::f2::pg::less_operator(typid)?;
        if lt_opr == INVALID_OID {
            return Err(raise_pg_err(
                TABLE_ERR_DATATYPE_MISMATCH,
                &format!("column \"{nm}\" has a type with no btree order and cannot be in key_order"),
                None,
                None,
            ));
        }
        let q = crate::table::f2::pg::quote_name(nm_p.cast_mut())? as *const c_char;
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(unsafe { cstr_str(q) });
    }
    let cs = CString::new(out).unwrap_or_default();
    let buf = pg_alloc_in(ptr::null_mut(), cs.as_bytes_with_nul().len(), false)?.cast::<u8>();
    unsafe {
        sift_pg_base::guard::copy_opt(cs.as_ptr().cast::<u8>(), buf, cs.as_bytes_with_nul().len());
    }
    Ok(buf.cast())
}
pub(crate) fn key_order_rs(
    rel: &sift_abi::HostRel,
    st: &F1TblRel,
    att_out: &mut [i16; SIFT_TBL_KEY_MAX],
) -> Result<usize, SiftError> {
    let spec = f1_opt_str_rs(st_opts(st), SIFT_TBL_OPT_KEY_ORDER);
    if spec.is_null() {
        return Ok(0);
    }
    let spec_cs = unsafe { core::ffi::CStr::from_ptr(spec) };
    if spec_cs.to_bytes().is_empty() {
        return Ok(0);
    }
    let (names, len) = split_key_order_names(spec_cs)?;
    let relid = tbl_q(Q_REL_OID, rel.as_ptr().cast(), ptr::null(), 0) as u32;
    let mut n = 0usize;
    for i in 0..len {
        let nm_p = tbl_q(Q_UTIL_LIST_NTH_PTR, names.cast(), ptr::null(), i as i64) as *mut u8;
        let an = crate::table::f2::pg::attnum(nm_p.cast(), relid)?;
        if an > 0 && n < SIFT_TBL_KEY_MAX {
            att_out[n] = an;
            n += 1;
        }
    }
    Ok(n)
}
pub(crate) fn key_state_rs(rel: &sift_abi::HostRel, st: &F1TblRel, ks: &mut CSiftTblKeyState) -> Result<(), SiftError> {
    let rel_ptr = rel.as_ptr();
    *ks = CSiftTblKeyState::default();
    let mut att = [0i16; SIFT_TBL_KEY_MAX];
    if key_order_rs(rel, st, &mut att)? == 0 {
        return Ok(());
    }
    refresh(rel, st)?;
    let l = layout_of_rs(rel, st)?;
    // SAFETY: `l` owns a live `SiftColSchema` and `leaf` array indexed by `att[0]`, and `st.dir` is live.
    let (lhash, leaf_col, def, dir) = unsafe {
        let schema = &*l.schema.cast::<SiftColSchema>();
        let leaf_col = *l.leaf.add(att[0] as usize);
        let def = F1SchemaView::from_ref(schema).cols()[leaf_col as usize];
        (schema.hash, leaf_col, def, &*st.dir.get())
    };
    let dir_segs = st.dir_segs_copy();
    let cx = default_mcxt()?;
    let cx_ptr = cx.mcxt().as_ptr();
    // SAFETY: `cx` is a fresh context dropped after `_old_mcxt`.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx_ptr) };
    let mut segs: Vec<*mut SiftColSegmentC> = Vec::with_capacity(dir_segs.len());
    let mut pt = 0.0f64;
    let res: Result<(), SiftError> = (|| {
        for (i, e) in dir_segs.iter().enumerate() {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            if schema_of_rs(rel, st, dir, i)?.hash != lhash {
                continue;
            }
            let s = crate::dml::stor_direct::cseg_open(rel_ptr.cast(), ptr::from_ref(e).cast(), cx_ptr)?;
            // SAFETY: `s` is an open `SiftColSegmentC`.
            ks.units += i64::from(unsafe { (*s).nsb });
            ks.rows += crate::dml::stor_direct::cseg_live_rows(s)? as i64;
            segs.push(s);
        }
        if def.store == SIFT_COLS_INT
            && def.kind == SIFT_COLK_SCALAR
            && def.lane == 0
            && ks.units > 0
            && !segs.is_empty()
        {
            // SAFETY: all entries in `segs` are open `SiftColSegmentC` pointers.
            let seg_refs: Vec<&SiftColSegmentC> = segs.iter().map(|&p| unsafe { &*p }).collect();
            let zp = crate::dml::stor_direct::zone_point(i64::from(leaf_col), &seg_refs, ks.units as u64)?;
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
    drop(_old_mcxt);
    drop(cx);
    res?;
    if ks.known {
        ks.units_per_key = pt;
        ks.out_of_order_pct = sift_rs_f1_tbl_key_ooo_pct(ks.units, pt);
    }
    Ok(())
}
pub fn key_order_notice_rs(rel: &sift_abi::HostRel, spec: &core::ffi::CStr) -> Result<(), SiftError> {
    let rel_ptr = rel.as_ptr();
    let st = tbl_rel(rel)?;
    let mut ks = CSiftTblKeyState::default();
    key_state_rs(rel, st, &mut ks)?;
    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel_ptr.cast(), ptr::null(), 0)) };
    let sp = spec.to_string_lossy();
    let first = sp.split(',').next().unwrap_or(&sp);
    let mb = (crate::table::f2::pg::blocks(rel_ptr)? as f64) * (BLCKSZ as f64) / (1024.0 * 1024.0);
    let msg = format!("sift_table \"{rname}\" is sorted by ({sp}) when VACUUM FULL rewrites it");
    let detail = if !ks.known {
        "Its present order is measured for an integer, date or timestamp first column once the table has column groups."
            .to_owned()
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
pub(crate) fn key_order_vacuum_rs(rel: &sift_abi::HostRel, st: &F1TblRel) -> Result<(), SiftError> {
    let rel_ptr = rel.as_ptr();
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
        let rname = cstr_str(tbl_q_cstr(Q_REL_NAME, rel_ptr.cast(), ptr::null(), 0));
        let sp = cstr_str(spec);
        let mb = (crate::table::f2::pg::blocks(rel_ptr)? as f64) * (BLCKSZ as f64) / (1024.0 * 1024.0);
        emit_pg_msg(
            i64::from(PG_NOTICE),
            &format!("sift_table \"{rname}\": {:.0}% of its rows are out of its key_order ({sp})", ks.out_of_order_pct),
            Some(&format!(
                "An equality on the first column reads {:.1} of its {} units, 1 when it is sorted.",
                ks.units_per_key, ks.units
            )),
            Some(&format!("VACUUM FULL sorts the table again: it rewrites {mb:.1} MB and the indexes (new TIDs).")),
        )
    }
}
/* ---- Inspection SQL functions ---- */
#[inline]
fn text_datum(s: &str) -> Result<usize, SiftError> {
    let cs = CString::new(s).unwrap_or_default();
    Ok(crate::table::f2::pg::text_datum(cs.as_ptr().cast())?)
}
pub unsafe extern "C" fn sift_table_segments_rs(fcinfo: *mut sift_abi::HostCallInfo, relid: u32) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let oid = u64::from(crate::table::f2::pg::require_relation(relid)?);
            let rel = crate::table::f2::pg::open_table(oid as u32, ACCESS_SHARE_LOCK)?;
            let res: Result<(), SiftError> = (|| {
                crate::table::f2::pg::check_inspect(oid as u32)?;
                let st = tbl_rel(&*rel)?;
                let ts = crate::table::f2::pg::transaction_snapshot()?;
                let sn = crate::table::f2::pg::register_snapshot(ts.cast())?;
                let inner: Result<(), SiftError> = (|| {
                    crate::table::f2::pg::init_srf(fcinfo)?;
                    refresh(&*rel, st)?;
                    for e in st.dir_segs_copy() {
                        let mut v = [0usize; 12];
                        let mut nl = [false; 12];
                        v[0] = e.generation as usize;
                        if e.kind == SIFT_SEG_IMMUTABLE {
                            let s =
                                crate::dml::stor_direct::cseg_open(rel.cast(), (&raw const e).cast(), ptr::null_mut())?;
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
                                    let vr = crate::dml::stor_direct::version_range(&mut *s)?;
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
                                let mut seg =
                                    CSiftTblSeg { gen_id: e.generation, hdr: e.header_blk, ..Default::default() };
                                load_wbuf_rs(&f1_pages(rel), &mut seg)?;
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
                        crate::table::f2::pg::put_values(fcinfo, v.as_mut_ptr().cast(), nl.as_mut_ptr().cast())?;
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
                let st = tbl_rel(&*rel)?;
                let mut att = [0i16; SIFT_TBL_KEY_MAX];
                let kd = key_order_rs(&*rel, st, &mut att)? > 0;
                let ord = f1_opt_str_rs(st_opts(st), SIFT_TBL_OPT_KEY_ORDER);
                let mut ks = CSiftTblKeyState::default();
                key_state_rs(&*rel, st, &mut ks)?;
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
                crate::table::f2::pg::put_values(fcinfo, v.as_mut_ptr().cast(), nl.as_mut_ptr().cast())?;
                Ok(())
            })();
            let _ = crate::table::f2::pg::close_table(rel, ACCESS_SHARE_LOCK);
            res
        });
    }
}
pub unsafe extern "C" fn sift_table_space_rs(fcinfo: *mut sift_abi::HostCallInfo, relid: u32) -> usize {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let oid = u64::from(crate::table::f2::pg::require_relation(relid)?);
            let rel = crate::table::f2::pg::open_table(oid as u32, ACCESS_SHARE_LOCK)?;
            let res: Result<usize, SiftError> = (|| {
                crate::table::f2::pg::check_inspect(oid as u32)?;
                let st = tbl_rel(&*rel)?;
                refresh_full(&*rel, st)?;
                let nblks = crate::table::f2::pg::blocks(rel)? as u64;
                let mut fs = [0u64; 5]; // SiftFreeStats (40 bytes): records@8, blocks@16, reusable@24
                if nblks > 0 {
                    crate::table::f2::pg::free_stats(rel, fs.as_mut_ptr().cast())?;
                }
                let dir: *const c_void = st.dir.get().cast();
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
                let out =
                    crate::table::f2::tuple::integer_row(6, fcinfo.cast(), vals.as_ptr().cast::<u8>().cast_mut())?;
                Ok(out as usize)
            })();
            let _ = crate::table::f2::pg::close_table(rel, ACCESS_SHARE_LOCK);
            res
        })
    }
}
pub unsafe extern "C" fn sift_table_maintain_rs(fcinfo: *mut sift_abi::HostCallInfo, relid: u32) -> usize {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let mut r = CSiftTblMaintain::default();
            crate::table::f2::pg::check_write(c"sift.table_maintain()".as_ptr().cast_mut())?;
            if crate::table::f2::pg::try_lock_relation(relid, SHARE_UPDATE_EXCLUSIVE_LOCK)? {
                let rel = crate::table::f2::pg::try_open_table(relid, NO_LOCK)?;
                if rel.is_null() {
                    crate::table::f2::pg::missing_relation(relid)?;
                }
                let mres: Result<(), SiftError> = (|| {
                    crate::table::f2::pg::require_table(rel)?;
                    if (crate::table::f2::pg::check_acl(relid, ACL_MAINTAIN as u32)? as u64) != ACLCHECK_OK {
                        let rk = u64::from(crate::table::f2::pg::rel_kind(relid)?);
                        let rname = tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0);
                        crate::table::f2::pg::acl_error(rname.cast(), relid, rk as i8, 1)?;
                    }
                    maintain_rs(&*rel, false, true, &mut r)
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
            let out =
                crate::table::f2::pg::result_row(fcinfo, v.as_ptr().cast::<u64>().cast_mut(), nl.as_ptr().cast_mut())?;
            Ok(out)
        })
    }
}
/* ---- Write-buffer batch & path stats ---- */
pub(crate) fn path_stats_rs(
    rel: &sift_abi::HostRel,
    st: &F1TblRel,
    ls_buf: &mut [u8],
    wovf: &mut [bool],
    wjnull: &mut [bool],
) -> Result<(), SiftError> {
    let rel_ptr = rel.as_ptr();
    let st_raw = st.as_host();
    let l = layout_of_rs(rel, st)?;
    // SAFETY: `l` owns a live `SiftColSchema`.
    let lcols = unsafe { F1SchemaView::from_ref(&*l.schema.cast::<SiftColSchema>()).cols() };
    let nc = lcols.len();
    wovf[..nc].fill(false);
    wjnull[..nc].fill(false);
    if l.shred.is_null() {
        for chunk in ls_buf[..nc * col_off::LEAF_STATS_SIZE].chunks_exact_mut(col_off::LEAF_STATS_SIZE) {
            // SAFETY: each chunk is `LEAF_STATS_SIZE` bytes for `SiftColLeafStats`.
            unsafe { sift_col_leaf_stats_init(chunk.as_mut_ptr().cast()) };
        }
        return Ok(());
    }
    refresh(rel, st)?;
    let segs = st.dir_segs_copy();
    let key = path_zones_key(segs.iter());
    let total_bytes = nc * col_off::LEAF_STATS_SIZE;
    let cached = PLS_CACHE.with(|m| {
        let map = m.borrow();
        map.get(&(st_raw as usize))
            .and_then(|(k, buf)| if *k == key && buf.len() == total_bytes { Some(buf.clone()) } else { None })
    });
    if let Some(buf) = cached {
        ls_buf[..total_bytes].copy_from_slice(&buf);
    } else {
        let mut buf = vec![0u8; total_bytes];
        for chunk in buf.chunks_exact_mut(col_off::LEAF_STATS_SIZE) {
            // SAFETY: each chunk is `LEAF_STATS_SIZE` bytes for `SiftColLeafStats`.
            unsafe { sift_col_leaf_stats_init(chunk.as_mut_ptr().cast()) };
        }
        for seg in segs.iter().filter(|seg| seg.kind == SIFT_SEG_IMMUTABLE) {
            let tmp = small_mcxt(c"sift_table path stats")?;
            let s = crate::dml::stor_direct::cseg_open(rel_ptr.cast(), ptr::from_ref(seg).cast(), tmp.mcxt().as_ptr())?;
            let sres: Result<(), SiftError> = (|| {
                // SAFETY: `s` is an open `SiftColSegmentC` with a live `SiftColSchema`.
                let s_cols = unsafe { F1SchemaView::from_ref(&*(*s).schema.cast::<SiftColSchema>()).cols() };
                for (k, d) in lcols.iter().enumerate() {
                    if d.attno <= 0 || d.path.is_null() {
                        continue;
                    }
                    // SAFETY: `d.path` is a non-null C string owned by the layout schema.
                    let d_ps = unsafe { cstr_str(d.path) };
                    if d_ps.is_empty() {
                        continue;
                    }
                    for (j, ed) in s_cols.iter().enumerate() {
                        // SAFETY: `ed.path` is null or a C string owned by the segment schema.
                        if ed.attno == d.attno
                            && ed.kind == d.kind
                            && ed.store == d.store
                            && ed.col_type == d.col_type
                            && !ed.path.is_null()
                            && unsafe { cstr_str(ed.path) } == d_ps
                        {
                            let acc = buf[k * col_off::LEAF_STATS_SIZE..].as_mut_ptr();
                            crate::dml::stor_direct::cseg_leaf_stats(j as i64, s, acc.cast())?;
                            break;
                        }
                    }
                }
                Ok(())
            })();
            let _ = crate::dml::stor_direct::cseg_close(s);
            sres?;
        }
        ls_buf[..total_bytes].copy_from_slice(&buf);
        PLS_CACHE.with(|m| {
            m.borrow_mut().insert(st_raw as usize, (key, buf));
        });
    }
    let wbufs = st.wbufs_copy();
    let rcx = small_mcxt(c"sift_table path ovf")?;
    // SAFETY: `rel` is open.
    let pages = unsafe { f1_pages(rel_ptr) };
    let mut rows = RowShredder::new(rel, l, rcx.mcxt())?;
    let mut copy = [0u8; BLCKSZ];
    let mut povf = vec![false; nc.max(1)];
    let mut pjnull = vec![false; nc.max(1)];
    let mut live = Vec::with_capacity(wbufs.len());
    for mut seg in wbufs {
        live.push(seg.gen_id);
        load_wbuf_rs(&pages, &mut seg)?;
        for p in 0..seg.npages {
            if !seg_page_rs(&pages, &mut seg, p, &mut copy)? {
                continue;
            }
            let nr = page_nrows(&copy);
            if !sift_rs_f1_pwb_needs_page(st_raw, seg.gen_id, p, nr, nc as c_int) {
                continue;
            }
            povf.fill(false);
            pjnull.fill(false);
            let vblock = (seg.vbase + u64::from(p)) as u32;
            scan_wbuf_page_rows(&mut rows, &pages, &copy, seg.gen_id, vblock, |row| {
                // SAFETY: `row.val` and `row.elem` hold `nc` entries matching `lcols`.
                let (vals, elems) = unsafe {
                    let vp: *const SiftColValueC = row.val.cast();
                    let ep: *const *const SiftColValueC = row.elem.cast();
                    (opt_slice(vp, nc), opt_slice(ep, nc))
                };
                for (c, cd) in lcols.iter().enumerate() {
                    // SAFETY: `cd.path` is null or a C string in the schema.
                    if cd.attno == 0 || cd.path.is_null() || unsafe { *cd.path == 0 } {
                        continue;
                    }
                    if cd.parent < 0 {
                        let v = &vals[c];
                        povf[c] |= v.overflow;
                        pjnull[c] |= v.isnull && !v.overflow && v.tag == SIFT_COLTAG_JNULL;
                    } else {
                        let pv = &vals[cd.parent as usize];
                        let cnt = if pv.isnull { 0 } else { pv.v };
                        // SAFETY: `elems[c]` holds `cnt` element values for this array column.
                        let arr = unsafe { opt_slice(elems[c], cnt) };
                        for ev in arr {
                            povf[c] |= ev.overflow;
                            pjnull[c] |= ev.isnull && !ev.overflow && ev.tag == SIFT_COLTAG_JNULL;
                        }
                    }
                }
                Ok(())
            })?;
            sift_rs_f1_pwb_finish_page(st_raw, seg.gen_id, p, nr, &povf[..nc], &pjnull[..nc], nc as c_int);
            sift_rs_f1_pwb_merge(st_raw, seg.gen_id, &mut wovf[..nc], &mut wjnull[..nc], nc as c_int);
        }
    }
    sift_rs_f1_pwb_retain(st_raw, &live);
    let _ = (size_of::<CSiftSegEntry>(), list_free as unsafe extern "C" fn(*mut sift_abi::PgList));
    Ok(())
}
