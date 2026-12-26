//! Split submodule of `scope_host_b`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use std::ffi::CString;
use std::format;

use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED, cm_op,
    cm_peek_format, cm_rel_info, sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_index_open,
    sift_cpg_pfree, sift_cpg_rel_name, sift_cpg_rel_oid, sift_cpg_table_close, sift_cpg_table_open,
    sift_r3_lock_conditional_oid_try, sift_r3_lock_rel_name_try, sift_r3_lock_unlock_oid_try,
    sift_r3_proj_quote_ident, sift_r3_raise_err_try,
};
use crate::r3_col_ffi::am_host_b::CSiftColRel;
use crate::r3_col_ffi::am_tramps::{sift_col_is_index, sift_col_options_row_key};
use crate::r3_col_ffi::ks_host::{ks_cat_act, sift_cm_ks_q_pub};
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_ereport_msg, sift_cpg_get_attname,
};
use crate::r3_col_ffi::scope_decl::sift_rs_scope_path_index;
use crate::r3_col_ffi::scope_host_a::{read_spec, sc_op};
use crate::r3_col_ffi::scope_make::sift_rs_scope_hop_journal;
use crate::r3_col_ffi::scope_tramps::sift_scope_fact_oid;
use crate::r3_f1_bm_ffi::conn::{SiftConnTagsC, sift_conn_keys_free, sift_conn_tags_add};
use crate::r3_tbl2_ffi::col_am_lock::sift_rs_col_drain_writers;
use crate::r3_tbl2_ffi::col_am_rel::sift_rs_col_build_rel;

use super::scope_host_b::{
    ACCESS_EXCLUSIVE_LOCK, NOTICE_ELEVEL, SHARE_ROW_EXCLUSIVE_LOCK, SIFT_SEG_SCOPE, cstr_lossy,
    jstmt_str, resolve_tagatt_rs, sc_attnames2, sc_fwd_8, sc_memo_op,
};
use sift_abi::format::SIFT_SEG_IMMUTABLE;

pub(crate) unsafe extern "C" fn sift_cpg_sj_op(
    op: i32,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let c = unsafe { &mut *c };
    match op {
        1 => {
            let idx = c.p[0];
            let sc_i = c.i[0];
            let mut sc = CpgCall::default().p(0, idx).i(0, -1);
            let st = unsafe { sc_op(1, &mut sc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let n = sc.i[1];
            c.i[0] = n;
            c.i[1] = 0;
            c.u[0] = 0;
            c.b[0] = false;
            for i in 0..n {
                sc.i[0] = i;
                let st = unsafe { sc_op(1, &mut sc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let sv = match unsafe { read_spec(sc.p[3], 0, eb) } {
                    Ok(v) => v,
                    Err(s) => return s,
                };
                if sv.has_joined {
                    c.b[0] = true;
                }
                if i == sc_i {
                    c.i[1] = if sv.has_joined { 3 } else { 1 };
                    c.u[0] = unsafe { sift_scope_fact_oid(idx) } as u64;
                }
            }
            SiftStatus::Ok
        }
        2 => unsafe { sc_memo_op(0, c.i[0], c, eb) },
        3 => unsafe { sc_memo_op(1, c.i[0], c, eb) },
        4 => match unsafe {
            crate::r3_col_ffi::pg_prim::table_open_st(c.u[0] as u32, c.i[0] as c_int, eb)
        } {
            Ok(r) => {
                c.p[0] = r;
                SiftStatus::Ok
            }
            Err(st) => st,
        },
        5 => {
            unsafe { sift_cpg_table_close(c.p[0], NO_LOCK) };
            SiftStatus::Ok
        }
        6 => {
            let mut r = ptr::null_mut();
            let st = unsafe { sift_cpg_index_open(c.u[0] as u32, c.i[0] as c_int, &mut r, eb) };
            if st == SiftStatus::Ok {
                c.p[0] = r;
            }
            st
        }
        7 => {
            unsafe { sift_cpg_index_close(c.p[0], NO_LOCK) };
            SiftStatus::Ok
        }
        8 => {
            let (heap, idx) = (c.p[0], c.p[1]);
            let mut sc = CpgCall::default().p(0, idx).i(0, c.i[0]);
            let st = unsafe { sc_op(1, &mut sc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let j = c.i[1] as c_int;
            let (mut rel, mut a, mut b, mut bt) = (ptr::null_mut(), 0i16, 0i16, 0u32);
            let st = unsafe {
                sift_rs_scope_path_index(
                    heap, idx, sc.p[3], j, &mut rel, &mut a, &mut b, &mut bt, eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut jrnl = 0u32;
            if bt != 0 {
                let st = unsafe { sift_rs_scope_hop_journal(rel, j, a, b, bt, &mut jrnl, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            c.p[2] = rel;
            c.u[0] = bt as u64;
            c.u[1] = jrnl as u64;
            c.i[2] = a as i64;
            c.i[3] = b as i64;
            SiftStatus::Ok
        }
        9 => {
            let mut sc = *c;
            sc.i[0] = 2;
            let st = unsafe { sc_op(8, &mut sc, eb) };
            if st == SiftStatus::Ok {
                c.i[0] = sc.i[1];
            }
            st
        }
        10 | 11 => {
            let mut sc = *c;
            sc.i[0] = 3;
            sc.b[0] = op == 11;
            let st = unsafe { sc_op(8, &mut sc, eb) };
            if st == SiftStatus::Ok {
                c.i[0] = sc.i[1];
            }
            st
        }
        12 => {
            unsafe { sift_conn_keys_free(c.p[0].cast()) };
            SiftStatus::Ok
        }
        13 => match unsafe { sc_fwd_8(4, c, eb) } {
            Ok(sc) => {
                c.p[3] = sc.p[3];
                c.u[2] = sc.u[2];
                SiftStatus::Ok
            }
            Err(st) => st,
        },
        14 => match unsafe { sc_fwd_8(5, c, eb) } {
            Ok(sc) => {
                c.p[4] = sc.p[4];
                c.u[1] = sc.u[1];
                SiftStatus::Ok
            }
            Err(st) => st,
        },
        15 => {
            unsafe { sift_conn_tags_add(c.p[0].cast(), c.p[1].cast(), c.u[0] as u32) };
            SiftStatus::Ok
        }
        16 => match unsafe { sc_fwd_8(6, c, eb) } {
            Ok(sc) => {
                c.p[2] = sc.p[2];
                SiftStatus::Ok
            }
            Err(st) => st,
        },
        17 => {
            let vt = c.p[0].cast::<SiftConnTagsC>();
            c.b[0] = !vt.is_null()
                && unsafe { (*vt).fill.is_none() && !(*vt).all && !(*vt).saw_untagged };
            SiftStatus::Ok
        }
        18 => {
            let mut sc = *c;
            sc.i[0] = 7;
            sc.i[1] = c.i[0];
            unsafe { sc_op(8, &mut sc, eb) }
        }
        19 => {
            let idx = c.p[0];
            if !unsafe { sift_col_is_index(idx) } {
                c.i[0] = 0;
                return SiftStatus::Ok;
            }
            let info = unsafe { cm_rel_info(idx) };
            let mut rel_p = info.p[3];
            if rel_p.is_null() {
                let st = unsafe { sift_rs_col_build_rel(idx, info.p[5].cast(), &mut rel_p, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let mut q = CpgCall::default().p(0, idx).p(2, rel_p);
                unsafe { crate::r3_col_ffi::am_host_a::cm_q(21, &mut q) };
            }
            let nscope = unsafe { (*(rel_p.cast::<CSiftColRel>())).nscope };
            c.i[0] = nscope as i64;
            if nscope == 0 {
                return SiftStatus::Ok;
            }
            let mut heap = ptr::null_mut();
            let st =
                unsafe { sift_cpg_table_open(info.u[1] as u32, ACCESS_SHARE_LOCK, &mut heap, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut sc = CpgCall::default().i(0, 8).b(0, false);
            let st = unsafe { sc_op(8, &mut sc, eb) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_table_close(heap, NO_LOCK) };
                return st;
            }
            c.p[1] = heap;
            c.p[2] = sc.p[1];
            SiftStatus::Ok
        }
        20 => {
            unsafe { sift_cpg_table_close(c.p[0], NO_LOCK) };
            let mut sc = CpgCall::default().i(0, 8).b(0, true).p(0, c.p[1]);
            unsafe { sc_op(8, &mut sc, eb) }
        }
        21 => {
            let idx = c.p[0];
            let nsc = c.i[0] as i32;
            let mask = c.u[0];
            let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                (ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut());
            let st = unsafe {
                sift_cpg_dir_read(
                    idx, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let seg_arr = segs.cast::<crate::flip1_bm25::SiftSegEntry>();
            let (mut paid, mut rows, mut entries, mut ecol, mut stored) =
                (0u64, 0u64, 0u64, 0.0f64, false);
            for i in 0..nsegs as usize {
                let s = unsafe { &*seg_arr.add(i) };
                if s.kind == SIFT_SEG_IMMUTABLE && (s.flags & SIFT_SEG_SCOPE) == 0 {
                    rows += s.ndocs;
                    stored = true;
                }
            }
            let mut run_st = SiftStatus::Ok;
            for i in 0..nsc {
                if ((mask >> i) & 1) != 0 {
                    let mut pc = CpgCall::default()
                        .i(0, 9)
                        .i(1, i as i64)
                        .b(1, true)
                        .p(0, idx)
                        .p(1, meta);
                    run_st = unsafe { sc_op(8, &mut pc, eb) };
                    if run_st != SiftStatus::Ok {
                        break;
                    }
                    paid += pc.u[0];
                }
                let mut kc = CpgCall::default().i(0, 9).i(1, i as i64).p(0, idx);
                run_st = unsafe { sc_op(8, &mut kc, eb) };
                if run_st != SiftStatus::Ok {
                    break;
                }
                let kept = kc.i[2] as f64;
                for j in 0..nsegs as usize {
                    let s = unsafe { &*seg_arr.add(j) };
                    if (s.flags & SIFT_SEG_SCOPE) != 0 && ((s.flags >> 8) & 0xff) as i32 == i {
                        entries += s.ndocs;
                        ecol += s.ndocs as f64 * kept;
                    }
                }
            }
            unsafe { sift_cpg_dir_free(snap) };
            if run_st == SiftStatus::Ok {
                c.u[1] = paid;
                c.u[2] = rows;
                c.u[3] = entries;
                c.d[0] = ecol;
                c.b[0] = stored;
            }
            run_st
        }
        22 => {
            let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                (ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut());
            let st = unsafe {
                sift_cpg_dir_read(
                    c.p[0], &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut fc = CpgCall::default()
                .i(0, 9)
                .i(1, c.i[0])
                .b(0, true)
                .p(0, meta)
                .p(1, c.p[1]);
            let st = unsafe { sc_op(8, &mut fc, eb) };
            unsafe { sift_cpg_dir_free(snap) };
            st
        }
        23 => match unsafe { resolve_tagatt_rs(c.u[0] as u32, c.p[0], c.p[1], eb) } {
            Ok(a) => {
                c.i[0] = a as i64;
                SiftStatus::Ok
            }
            Err(s) => s,
        },
        24 => {
            unsafe extern "C" {
                pub(super) static mut sift_catalog_memo_hits: u64;
            }
            unsafe { sift_catalog_memo_hits += 1 };
            SiftStatus::Ok
        }
        25 | 29 => {
            let mut q = CpgCall::default();
            unsafe { sift_cm_ks_q_pub(8, &mut q) };
            c.b[0] = if op == 25 { q.b[2] } else { q.b[3] };
            SiftStatus::Ok
        }
        26 => {
            let mut sc = CpgCall::default().i(0, 10).i(1, 0);
            unsafe { sc_op(8, &mut sc, eb) }
        }
        27 => {
            c.u[0] = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
            SiftStatus::Ok
        }
        28 => {
            let msg = CString::new(format!(
                "injected error before open {} of the journals",
                c.i[0]
            ))
            .unwrap();
            let hint = c"Raised by sift._test_scope_journals_open, which asks for it.";
            unsafe { sift_r3_raise_err_try(11, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb) }
        }
        30 => {
            let mut sc = CpgCall::default().i(0, 10).i(1, 2).p(0, c.p[0]);
            let st = unsafe { sc_op(8, &mut sc, eb) };
            if st == SiftStatus::Ok {
                c.d[0] = sc.d[0];
            }
            st
        }
        31 => {
            let rows = c.u[0] as f64;
            let entries = c.u[1] as f64;
            let ecol = c.d[0];
            c.d[1] = 1500.0 * rows + 680.0 * ecol + 600.0 * 7.0 * entries;
            SiftStatus::Ok
        }
        32 => {
            unsafe extern "C" {
                pub(super) static sift_col_scope_refresh_pct: c_int;
            }
            c.i[0] = i64::from(unsafe { sift_col_scope_refresh_pct });
            SiftStatus::Ok
        }
        _ => SiftStatus::Ok,
    }
}

pub(crate) unsafe extern "C" fn sift_cpg_sm_op(
    op: i32,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let c = unsafe { &mut *c };
    match op {
        1 => {
            let mut sc = CpgCall::default().i(0, 16).u(0, c.u[0]);
            let st = unsafe { cm_op(12, &mut sc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            c.b[0] = sc.b[0] && sc.b[3]; // indnatts==2 && indnkeyatts==2 && !unique && !pred && has relopts -> checked cleanly!
            SiftStatus::Ok
        }
        2 => unsafe { sc_memo_op(0, 2, c, eb) },
        3 => unsafe { sc_memo_op(1, 2, c, eb) },
        4 => {
            let mut sc = CpgCall::default().i(0, 0).u(0, c.u[0]);
            let st = unsafe { sc_op(9, &mut sc, eb) };
            if st == SiftStatus::Ok {
                c.p[0] = sc.p[0];
            }
            st
        }
        5 => {
            let rel = c.p[1];
            let relid = unsafe { sift_cpg_rel_oid(rel) };
            let (m, k) = match unsafe { sc_attnames2(relid, c.i[0] as i16, c.i[1] as i16, eb) } {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut oc = CpgCall::default().i(0, 1).u(0, relid as u64);
            let st = unsafe { sc_op(9, &mut oc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            if !oc.b[0] {
                let sv = match unsafe { read_spec(c.p[0], 0, eb) } {
                    Ok(v) => v,
                    Err(s) => return s,
                };
                let js = match unsafe { jstmt_str(rel, m, k, false, eb) } {
                    Ok(v) => v,
                    Err(s) => return s,
                };
                let kn = unsafe { cstr_lossy(sv.key_name) };
                let rname = unsafe { cstr_lossy(sift_cpg_rel_name(rel)) };
                let msg = CString::new(format!(
                    "scope \"{kn}\": \"{rname}\" has no sift_col index that journals its changes, and this role cannot make one: it does not own the table"
                ))
                .unwrap();
                let hint = CString::new(format!("The owner of the table makes it: {js}.")).unwrap();
                return unsafe {
                    sift_r3_raise_err_try(17, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb)
                };
            }
            let st = unsafe { sift_rs_col_drain_writers(relid, SHARE_ROW_EXCLUSIVE_LOCK, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut lc = CpgCall::default()
                .i(0, 5)
                .i(2, 1)
                .u(0, relid as u64)
                .i(1, SHARE_ROW_EXCLUSIVE_LOCK as i64);
            let st = unsafe { cm_op(12, &mut lc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            #[cfg(feature = "testing")]
            {
                let mut wc = CpgCall::default();
                wc.i[0] = 9;
                let st = unsafe { sc_op(9, &mut wc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            SiftStatus::Ok
        }
        6 => {
            let rel = c.p[1];
            let relid = unsafe { sift_cpg_rel_oid(rel) };
            let (m, k) = match unsafe { sc_attnames2(relid, c.i[0] as i16, c.i[1] as i16, eb) } {
                Ok(v) => v,
                Err(st) => return st,
            };
            let js_plain = match unsafe { jstmt_str(rel, m, k, false, eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let js_conc = match unsafe { jstmt_str(rel, m, k, true, eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let js_plain_c = CString::new(js_plain).unwrap();
            let mut nc = CpgCall::default()
                .i(0, 10)
                .p(1, rel)
                .p(2, m.cast())
                .p(3, k.cast());
            let st = unsafe { sc_op(9, &mut nc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let sv = match unsafe { read_spec(c.p[0], 0, eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let kn = unsafe { cstr_lossy(sv.key_name) };
            let rname = unsafe { cstr_lossy(sift_cpg_rel_name(rel)) };
            let name = unsafe { cstr_lossy(nc.p[5].cast()) };
            let ms = unsafe { cstr_lossy(m) };
            let ks = unsafe { cstr_lossy(k) };
            let (msg, det, hint) = if c.b[0] {
                (
                    format!(
                        "scope \"{kn}\": making the journal index \"{name}\" of \"{rname}\" ({ms}, {ks}) in the validation of this statement"
                    ),
                    format!(
                        "The writers of \"{rname}\" wait only until this transaction ends; the index is filled while they go on and is valid when the statement ends. The index goes with the last scope index that uses it."
                    ),
                    format!("To name it, place it or keep it, make it first: {js_conc}."),
                )
            } else {
                (
                    format!(
                        "scope \"{kn}\": making the journal index \"{name}\" of \"{rname}\" ({ms}, {ks})"
                    ),
                    format!(
                        "The writers of \"{rname}\" wait until the build of this index ends, as for CREATE INDEX on it, for as long as it takes to read the relation. The index goes with the last scope index that uses it."
                    ),
                    format!(
                        "To build it without blocking the writers, name it, place it or keep it, make it first: {js_conc}."
                    ),
                )
            };
            let (mc, dc, hc) = (
                CString::new(msg).unwrap(),
                CString::new(det).unwrap(),
                CString::new(hint).unwrap(),
            );
            let st = unsafe {
                sift_cpg_ereport_msg(NOTICE_ELEVEL, mc.as_ptr(), dc.as_ptr(), hc.as_ptr(), eb)
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut sc = CpgCall::default()
                .i(0, 2)
                .p(1, rel)
                .p(2, m.cast())
                .p(3, k.cast())
                .p(4, js_plain_c.as_ptr() as *mut c_void)
                .p(5, nc.p[5])
                .b(0, c.b[0]);
            let st = unsafe { sc_op(9, &mut sc, eb) };
            if st == SiftStatus::Ok {
                c.u[0] = sc.u[0];
            }
            st
        }
        7 => {
            let mut sc = CpgCall::default();
            sc.i[0] = 3;
            let st = unsafe { sc_op(9, &mut sc, eb) };
            if st == SiftStatus::Ok {
                c.p[0] = sc.p[0];
                c.u[0] = sc.u[0];
            }
            st
        }
        8 => {
            let idx = c.u[0] as u32;
            let mut gc = CpgCall::default().i(0, 7).u(0, idx as u64).b(0, true);
            let st = unsafe { sc_op(7, &mut gc, eb) };
            if st != SiftStatus::Ok || gc.u[1] == 0 {
                return st;
            }
            let heap = gc.u[1] as u32;
            let mut uc = CpgCall::default().i(0, 4).u(0, idx as u64);
            let st = unsafe { sc_op(9, &mut uc, eb) };
            if st != SiftStatus::Ok || uc.b[0] {
                return st;
            }
            let mut got = false;
            let st = unsafe {
                sift_r3_lock_conditional_oid_try(heap, ACCESS_EXCLUSIVE_LOCK, &mut got, eb)
            };
            if st != SiftStatus::Ok || !got {
                return st;
            }
            let st = unsafe { sc_op(7, &mut gc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = unsafe { sc_op(9, &mut uc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            if gc.u[1] as u32 != heap || uc.b[0] {
                return unsafe { sift_r3_lock_unlock_oid_try(heap, ACCESS_EXCLUSIVE_LOCK, eb) };
            }
            unsafe { ks_cat_act(0, idx, 0, 0, ptr::null(), eb) }
        }
        9 => {
            let mut gc = CpgCall::default().i(0, 7).u(0, c.u[0]).b(0, false);
            let st = unsafe { sc_op(7, &mut gc, eb) };
            if st == SiftStatus::Ok {
                c.u[1] = gc.u[1];
            }
            st
        }
        10 => {
            let mut sc = *c;
            sc.i[0] = 5;
            let st = unsafe { sc_op(9, &mut sc, eb) };
            if st == SiftStatus::Ok {
                c.u[2] = sc.u[2];
            }
            st
        }
        11 => {
            let mut sc = *c;
            sc.i[0] = 6;
            unsafe { sc_op(9, &mut sc, eb) }
        }
        12 => {
            let mut lc = CpgCall::default().i(0, 7).p(0, c.p[0]);
            let st = unsafe { cm_op(13, &mut lc, eb) };
            if st == SiftStatus::Ok {
                c.p[1] = lc.p[1];
                c.u[0] = lc.i[1] as u64;
            }
            st
        }
        13 => {
            let mut idx = ptr::null_mut();
            let st = unsafe { sift_cpg_index_open(c.u[0] as u32, ACCESS_SHARE_LOCK, &mut idx, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let info = unsafe { cm_rel_info(idx) };
            let mut ok = unsafe { sift_col_is_index(idx) }
                && info.b[2]
                && (info.b[1] || c.b[0])
                && unsafe {
                    core::ffi::CStr::from_ptr(sift_col_options_row_key(idx)).to_bytes() == b"ctid"
                }
                && unsafe { *(info.p[2].cast::<i16>()) } == c.i[0] as i16;
            if ok {
                let mut ic = CpgCall::default().i(0, 4).p(0, idx).i(1, c.i[1]);
                let st = unsafe { cm_op(17, &mut ic, eb) };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                    return st;
                }
                ok = ic.i[1] != 0;
            }
            let mut q = CpgCall::default();
            unsafe { sift_cm_ks_q_pub(8, &mut q) };
            if ok && !q.b[3] {
                let quar = unsafe {
                    crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(idx)
                };
                if quar {
                    ok = false;
                } else {
                    match unsafe { cm_peek_format(idx, eb) } {
                        Ok((st_k, maj, fl)) => {
                            ok = st_k == SIFT_FMT_KNOWN as u64
                                && maj == SIFT_FORMAT_MAJOR as u16
                                && (fl & u64::from(SIFT_META_QUARANTINED)) == 0;
                        }
                        Err(s) => {
                            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                            return s;
                        }
                    }
                }
            }
            if ok {
                let mut pc = CpgCall::default().i(0, 7).p(0, idx);
                if !c.b[1] {
                    let mut gc = CpgCall::default();
                    gc.u[0] = c.u[1];
                    let st = unsafe { sc_op(6, &mut gc, eb) };
                    if st != SiftStatus::Ok {
                        unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                        return st;
                    }
                    c.p[0] = gc.p[2];
                    c.b[1] = true;
                }
                pc.p[1] = c.p[0];
                let st = unsafe { sc_op(9, &mut pc, eb) };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                    return st;
                }
                ok = pc.b[0];
            }
            if !ok {
                unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
            }
            c.p[1] = if ok { idx } else { ptr::null_mut() };
            c.b[2] = ok;
            SiftStatus::Ok
        }
        14 => {
            let open_here = c.p[0].is_null();
            let mut idx = c.p[0];
            if open_here {
                let st =
                    unsafe { sift_cpg_index_open(c.u[0] as u32, ACCESS_SHARE_LOCK, &mut idx, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            let mut sc = CpgCall::default().i(0, 8).p(0, idx);
            let st = unsafe { sc_op(9, &mut sc, eb) };
            if open_here {
                unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
            }
            if st == SiftStatus::Ok {
                c.i[0] = sc.i[1];
            }
            st
        }
        15 => {
            unsafe { sift_cpg_index_close(c.p[0], ACCESS_SHARE_LOCK) };
            SiftStatus::Ok
        }
        16 => {
            let mut q = CpgCall::default();
            unsafe { sift_cm_ks_q_pub(8, &mut q) };
            c.b[0] = q.b[3];
            SiftStatus::Ok
        }
        17 => {
            if unsafe { crate::r3_col_ffi::am_tramps::sift_col_track_ctid(c.p[0]) } {
                return SiftStatus::Ok;
            }
            let users = match unsafe {
                crate::r3_col_ffi::scope_tramps::scope_users_vec(
                    unsafe { sift_cpg_rel_oid(c.p[0]) },
                    eb,
                )
            } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let Some(&user) = users.first() else {
                return SiftStatus::Ok;
            };
            let mut un = ptr::null_mut();
            let st = unsafe { sift_r3_lock_rel_name_try(user, &mut un, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut qun = ptr::null();
            let st = unsafe { sift_r3_proj_quote_ident(un, &mut qun, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let iname = unsafe { cstr_lossy(sift_cpg_rel_name(c.p[0])) };
            let uns = unsafe { cstr_lossy(un) };
            let quns = unsafe { cstr_lossy(qun) };
            let msg = CString::new(format!(
                "index \"{iname}\" is the journal of a scope of index \"{uns}\""
            ))
            .unwrap();
            let hint = CString::new(format!(
                "The journal keeps track_changes = 'ctid': a read of the scope index learns from it which pairs changed. DROP INDEX {quns} first to give the scope up."
            ))
            .unwrap();
            unsafe { sift_r3_raise_err_try(2, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb) }
        }
        _ => SiftStatus::Ok,
    }
}
