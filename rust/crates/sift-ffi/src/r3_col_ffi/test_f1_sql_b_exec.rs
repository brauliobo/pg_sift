//! Rust orchestration for `SIFT_TESTING` Format 1 scope, tomblog, connection, and
//! write-buffer SQL tests (demolished from `col_f1_op_b_test.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_scope_plan::legs::scope_preagg_kept;

use crate::flip1_bm25::SiftSegEntry;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, cpg_call, sift_cpg_arg_bool, sift_cpg_arg_i32, sift_cpg_arg_i64,
    sift_cpg_arg_i64_array, sift_cpg_arg_oid, sift_cpg_arg_tid, sift_cpg_arg_xid,
    sift_cpg_cstr_to_text, sift_cpg_cur_cid, sift_cpg_cur_xid, sift_cpg_dir_read,
    sift_cpg_ereport_msg, sift_cpg_f8_datum, sift_cpg_get_attnum, sift_cpg_index_close,
    sift_cpg_lock_page, sift_cpg_mcxt_current, sift_cpg_nargs, sift_cpg_rel_close,
    sift_cpg_rel_indrelid, sift_cpg_rel_must_exist, sift_cpg_rel_name, sift_cpg_result_row,
    sift_cpg_srf_init, sift_cpg_srf_put, sift_cpg_table_close, sift_cpg_table_open,
    sift_cpg_tomb_append, sift_cpg_tomb_find_seg, sift_cpg_unlock_page, sift_cpg_xact_snap,
    sift_cpg_xid_state,
};
use crate::r3_col_ffi::scope_decl::sift_rs_scope_legs_find;
use crate::r3_col_ffi::scope_journal::{
    sift_rs_scope_changed, sift_rs_scope_take, sift_rs_scope_vouch,
};
use crate::r3_col_ffi::scope_stale::{
    sift_rs_scope_refresh_balance, sift_rs_scope_stale_begin, sift_rs_scope_stale_end,
};
use crate::r3_col_ffi::test_f1_sql_a::{
    ACCESS_SHARE, ROW_EXCL, f1t_cstr, f1t_open_col, f1t_text_datum,
};
use crate::r3_core_ffi::reads::{sift_col_marks_paid, sift_cwbuf_decoded};
use crate::r3_f1_bm_ffi::conn::conn_driver::{sift_rs_conn_enable, sift_rs_conn_inserted_rows};
use crate::r3_f1_bm_ffi::conn::{
    SiftConnGenC, SiftConnKeysC, sift_conn_keys_free, sift_conn_why_name, sift_rs_conn_changed,
    sift_rs_conn_gen, sift_rs_conn_take,
};
use crate::r3_f1_bm_ffi::maint::fold::{sift_rs_col_fold_due, sift_rs_col_fold_marks};
use crate::r3_f1_bm_ffi::maint::merge_driver::sift_rs_maint_wbuf_read_due_idx;
use crate::r3_f1_bm_ffi::root::test_scope_sql::{
    SiftConnStampC, SiftScopeLegC, sift_rs_test_changed_emit, sift_rs_test_scope_expand_emit,
    sift_rs_test_scope_legs_emit, sift_rs_test_scope_stamps_emit, sift_rs_test_take_or_gen_tuple,
};
use crate::r3_f1_bm_ffi::root::tomblog::{
    sift_rs_col_log, sift_rs_col_log_cache_stats, sift_rs_col_log_create,
};
use crate::r3_f1_bm_ffi::scope::fill::{sift_rs_scope_fill_begin_rel, sift_rs_scope_fill_end};
use crate::r3_f1_bm_ffi::scope::fill_expand::sift_rs_scope_fill_expand;
use crate::r3_f1_ws_ffi::wbuf::SiftWbufSetStatsC;
use crate::r3_f1_ws_ffi::wbuf::arena::{sift_rs_cwbuf_arena_gc, sift_rs_wbuf_arena_test_slots};
use crate::r3_f1_ws_ffi::wbuf::batches::sift_cwbuf_last_set;
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_rs_cwbuf_summary;
use crate::r3_f1_ws_ffi::wbuf::pending::sift_rs_cwbuf_seal;

const NO_LOCK: c_int = 0;
const ACCESS_SHARE_I: c_int = 1;
const ROW_EXCL_I: c_int = 3;
const SHARE_UPDATE_EXCL_I: c_int = 4;
const SHARE_LOCK_I: c_int = 5;
const EXCL_LOCK_I: c_int = 7;
const ACCESS_EXCL_I: c_int = 8;
const SIFT_MAINT_LOCK_BLKNO: u32 = 0;
const SIFT_SCOPE_JOURNALS: usize = 3;
const SIFT_CONN_OK: c_int = 0;
const SIFT_TOMB_DELETE: u8 = 1;
const SIFT_SEG_WBUF_OPEN: u8 = 2;
const PG_ERROR: c_int = 21;

unsafe extern "C" {
    fn sift_cpg_f1t_b_leaf(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_cpg_f1t_pred_text_cb(
        rel: u32,
        pred_p: *mut c_void,
        isnull: *mut bool,
        out: *mut usize,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_scope_paid(index: *mut c_void, meta: *const c_void, ord: c_int) -> u64;
    fn sift_scope_paid_flush(index: *mut c_void);
}

fn cstr_ptr_datum(s: *const c_char) -> Result<usize, SiftError> {
    let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
    let mut d = 0usize;
    host_try(|eb| unsafe {
        sift_cpg_cstr_to_text(bytes.as_ptr().cast(), bytes.len() as c_int, &mut d, eb)
    })?;
    Ok(d)
}

fn read_stamps_arg(fcinfo: *mut c_void, more: c_int) -> [SiftConnStampC; SIFT_SCOPE_JOURNALS] {
    let mut st = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
    let xmin = unsafe { sift_cpg_arg_xid(fcinfo, 3) };
    for (j, slot) in st.iter_mut().enumerate() {
        let arg = if j == 0 { 2 } else { more + (j as c_int) - 1 };
        slot.lineage = unsafe { sift_cpg_arg_i64(fcinfo, arg) } as u64;
        slot.xmin = xmin;
    }
    st
}

fn open_heap_of(idx: *mut c_void, lock: c_int) -> Result<*mut c_void, SiftError> {
    let hoid = unsafe { sift_cpg_rel_indrelid(idx) };
    let mut heap = ptr::null_mut();
    host_try(|eb| unsafe { sift_cpg_table_open(hoid, lock, &mut heap, eb) })?;
    Ok(heap)
}

fn dir_read_all(
    rel: *mut c_void,
) -> Result<(*mut c_void, *mut SiftSegEntry, c_int, u64, *mut c_void), SiftError> {
    let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
        (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
    host_try(|eb| unsafe {
        sift_cpg_dir_read(
            rel, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
        )
    })?;
    Ok((snap, segs, nsegs, ver, meta))
}

fn result_row(fcinfo: *mut c_void, vals: &[usize], nulls: &[bool]) -> Result<usize, SiftError> {
    let mut out = 0usize;
    host_try(|eb| unsafe {
        sift_cpg_result_row(fcinfo, vals.as_ptr(), nulls.as_ptr(), &mut out, eb)
    })?;
    Ok(out)
}

/// Dispatches `f1t_scope_exec` (`id = 80..=99`, `w = id - 80`).
pub(super) fn dispatch_scope_test(
    w: i32,
    fcinfo: *mut c_void,
    isnull: &mut bool,
) -> Result<usize, SiftError> {
    match w {
        0 => {
            let mut c = CpgCall::default();
            c.p[0] = fcinfo;
            cpg_call(sift_cpg_f1t_b_leaf, 1, &mut c)?;
            Ok(c.u[0] as usize)
        }
        1 => {
            let mut oid = 0u32;
            host_try(|eb| unsafe {
                sift_cpg_rel_must_exist(sift_cpg_arg_oid(fcinfo, 0), &mut oid, eb)
            })?;
            let mut rel = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_table_open(oid, ACCESS_SHARE_I, &mut rel, eb) })?;
            let m = unsafe { sift_cpg_get_attnum(oid, f1t_cstr(fcinfo, 2)?) };
            let k = unsafe { sift_cpg_get_attnum(oid, f1t_cstr(fcinfo, 3)?) };
            let mut rsi = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
            let (mut vals, mut nul, mut n) = (ptr::null_mut(), ptr::null_mut(), 0);
            host_try(|eb| unsafe {
                sift_cpg_arg_i64_array(fcinfo, 4, &mut vals, &mut nul, &mut n, eb)
            })?;
            let nu = n.max(0) as usize;
            let mut fk = vec![0i64; nu.max(1)];
            let mut nulls = vec![0u64; nu / 64 + 1];
            for i in 0..nu {
                if unsafe { *nul.add(i) } {
                    nulls[i / 64] |= 1u64 << (i % 64);
                } else {
                    fk[i] = unsafe { *vals.add(i) } as i64;
                }
            }
            let mut f = ptr::null_mut();
            let btree = unsafe { sift_cpg_arg_oid(fcinfo, 1) };
            let mcxt = unsafe { sift_cpg_mcxt_current() };
            host_try(|eb| unsafe {
                sift_rs_scope_fill_begin_rel(mcxt, rel, btree, m, k, nu as u64, &mut f, eb)
            })?;
            let (mut row, mut kv, mut cap, mut entries) =
                (ptr::null_mut(), ptr::null_mut(), 0u32, 0u32);
            let res = (|| -> Result<(), SiftError> {
                host_try(|eb| unsafe {
                    sift_rs_scope_fill_expand(
                        f,
                        0,
                        fk.as_ptr(),
                        nulls.as_ptr(),
                        nu as u32,
                        &mut row,
                        &mut kv,
                        &mut cap,
                        &mut entries,
                        eb,
                    )
                })?;
                host_try(|eb| unsafe { sift_rs_test_scope_expand_emit(rsi, row, kv, entries, eb) })
            })();
            let er = host_try(|eb| unsafe { sift_rs_scope_fill_end(f, eb) });
            unsafe { sift_cpg_table_close(rel, NO_LOCK) };
            res.and(er)?;
            Ok(0)
        }
        2 => {
            let mut c = CpgCall::default();
            c.p[0] = fcinfo;
            c.b[0] = unsafe { sift_cpg_nargs(fcinfo) == 2 && sift_cpg_arg_bool(fcinfo, 1) };
            cpg_call(sift_cpg_f1t_b_leaf, 2, &mut c)?;
            Ok(0)
        }
        3..=5 => {
            let mut c = CpgCall::default();
            c.p[0] = fcinfo;
            c.i[0] = i64::from(w);
            cpg_call(sift_cpg_f1t_b_leaf, 3, &mut c)?;
            Ok(c.u[0] as usize)
        }
        6 | 7 => {
            let mut c = CpgCall::default();
            c.p[0] = fcinfo;
            c.i[0] = i64::from(w);
            cpg_call(sift_cpg_f1t_b_leaf, 4, &mut c)?;
            *isnull = c.b[0];
            Ok(c.u[0] as usize)
        }
        8 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
            let mut rsi = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
            let mut legs = [SiftScopeLegC {
                rel: 0,
                member: 0,
                key: 0,
                btree: 0,
                _pad0: 0,
                pred: ptr::null_mut(),
                via_rel: 0,
                via_join: 0,
                via_member: 0,
                via_btree: 0,
                _pad1: 0,
                via_pred: ptr::null_mut(),
            }; 2];
            let mut n = 0;
            let res = (|| -> Result<(), SiftError> {
                host_try(|eb| unsafe {
                    sift_rs_scope_legs_find(
                        idx,
                        sift_cpg_arg_i32(fcinfo, 1),
                        legs.as_mut_ptr().cast(),
                        &mut n,
                        eb,
                    )
                })?;
                host_try(|eb| unsafe {
                    sift_rs_test_scope_legs_emit(
                        rsi,
                        legs.as_ptr(),
                        n,
                        sift_cpg_f1t_pred_text_cb,
                        eb,
                    )
                })
            })();
            unsafe { sift_cpg_index_close(idx, NO_LOCK) };
            res?;
            Ok(0)
        }
        9 => {
            let v = scope_preagg_kept(unsafe { sift_cpg_arg_i64(fcinfo, 0) } as u64, unsafe {
                sift_cpg_arg_i64(fcinfo, 1)
            }
                as u64);
            Ok(unsafe { sift_cpg_f8_datum(v) })
        }
        10 | 14 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
            let ord = unsafe { sift_cpg_arg_i32(fcinfo, 1) };
            let mut snap = ptr::null_mut();
            let mut st = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
            let mut why = 0;
            let res = (|| -> Result<usize, SiftError> {
                host_try(|eb| unsafe { sift_cpg_xact_snap(&mut snap, eb) })?;
                host_try(|eb| unsafe {
                    sift_rs_scope_take(idx, ord, snap, st.as_mut_ptr().cast(), &mut why, eb)
                })?;
                if w == 10 {
                    let mut out = 0usize;
                    host_try(|eb| unsafe {
                        sift_rs_test_take_or_gen_tuple(
                            fcinfo,
                            0,
                            st[0].lineage as i64,
                            0,
                            st[0].xmin,
                            0.0,
                            false,
                            why,
                            &mut out,
                            eb,
                        )
                    })?;
                    Ok(out)
                } else {
                    let nj = if why == SIFT_CONN_OK {
                        let mut nc = CpgCall::default();
                        nc.p[0] = idx;
                        nc.i[0] = i64::from(ord);
                        cpg_call(sift_cpg_f1t_b_leaf, 6, &mut nc)?;
                        nc.i[1] as c_int
                    } else {
                        1
                    };
                    let mut rsi = ptr::null_mut();
                    host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
                    host_try(|eb| unsafe {
                        sift_rs_test_scope_stamps_emit(rsi, why, nj, st.as_ptr(), eb)
                    })?;
                    Ok(0)
                }
            })();
            unsafe { sift_cpg_index_close(idx, NO_LOCK) };
            res
        }
        12 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
            let st = read_stamps_arg(fcinfo, 5);
            let mut keys = SiftConnKeysC::default();
            let mut rsi = ptr::null_mut();
            let res = (|| -> Result<(), SiftError> {
                host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
                let mut snap = ptr::null_mut();
                host_try(|eb| unsafe {
                    crate::r3_col_ffi::pg_prim::sift_cpg_active_snap(&mut snap, eb)
                })?;
                let mut why = 0;
                host_try(|eb| unsafe {
                    sift_rs_scope_changed(
                        idx,
                        sift_cpg_arg_i32(fcinfo, 1),
                        st.as_ptr().cast(),
                        snap,
                        sift_cpg_arg_i32(fcinfo, 4) as u32,
                        ptr::null(),
                        0,
                        ptr::null_mut(),
                        (&raw mut keys).cast(),
                        &mut why,
                        eb,
                    )
                })?;
                host_try(|eb| unsafe { sift_rs_test_changed_emit(rsi, why, keys.keys, keys.n, eb) })
            })();
            unsafe {
                sift_conn_keys_free(&mut keys);
                sift_cpg_index_close(idx, NO_LOCK);
            }
            res?;
            Ok(0)
        }
        13 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
            let st = read_stamps_arg(fcinfo, 4);
            let mut snap = ptr::null_mut();
            let mut why = 0;
            let res = (|| -> Result<(), SiftError> {
                host_try(|eb| unsafe { sift_cpg_xact_snap(&mut snap, eb) })?;
                host_try(|eb| unsafe {
                    sift_rs_scope_vouch(
                        idx,
                        sift_cpg_arg_i32(fcinfo, 1),
                        st.as_ptr().cast(),
                        snap,
                        &mut why,
                        eb,
                    )
                })
            })();
            unsafe { sift_cpg_index_close(idx, NO_LOCK) };
            res?;
            cstr_ptr_datum(sift_conn_why_name(why))
        }
        15 => {
            let mut c = CpgCall::default();
            c.p[0] = fcinfo;
            cpg_call(sift_cpg_f1t_b_leaf, 7, &mut c)?;
            let tag = if c.b[0] { "error" } else { "ok" };
            let s = format!("{tag}, {} counted", c.i[0]);
            f1t_text_datum(&s)
        }
        17 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
            let res = (|| -> Result<usize, SiftError> {
                let (_, _, _, _, meta) = dir_read_all(idx)?;
                let p = unsafe { sift_scope_paid(idx, meta, sift_cpg_arg_i32(fcinfo, 1)) };
                Ok(p as usize)
            })();
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_I) };
            res
        }
        18 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
            let mut st = ptr::null_mut();
            let res = (|| -> Result<usize, SiftError> {
                let mcxt = unsafe { sift_cpg_mcxt_current() };
                host_try(|eb| unsafe { sift_rs_scope_stale_begin(idx, mcxt, &mut st, eb) })?;
                if st.is_null() {
                    host_try(|eb| unsafe {
                        sift_cpg_ereport_msg(
                            PG_ERROR,
                            c"the index has no scope".as_ptr(),
                            ptr::null(),
                            ptr::null(),
                            eb,
                        )
                    })?;
                }
                let (mut paid, mut half) = (0u64, 0.0f64);
                let br = host_try(|eb| unsafe {
                    sift_rs_scope_refresh_balance(st, &mut paid, &mut half, eb)
                });
                let er = host_try(|eb| unsafe { sift_rs_scope_stale_end(st, eb) });
                br.and(er)?;
                let mut out = 0usize;
                host_try(|eb| unsafe {
                    sift_rs_test_take_or_gen_tuple(
                        fcinfo,
                        1,
                        paid as i64,
                        0,
                        0,
                        half,
                        false,
                        0,
                        &mut out,
                        eb,
                    )
                })?;
                Ok(out)
            })();
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_I) };
            res
        }
        19 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
            unsafe {
                sift_scope_paid_flush(idx);
                sift_cpg_index_close(idx, ACCESS_SHARE_I);
            }
            Ok(0)
        }
        _ => Ok(0),
    }
}

/// Dispatches `f1t_tomb_conn_exec` (`id = 100..=119`, `w = id - 100`).
pub(super) fn dispatch_tomb_conn_test(w: i32, fcinfo: *mut c_void) -> Result<usize, SiftError> {
    match w {
        0 => {
            let idx = f1t_open_col(
                unsafe { sift_cpg_arg_oid(fcinfo, 0) },
                i64::from(SHARE_UPDATE_EXCL_I),
                0,
            )?;
            let r = host_try(|eb| unsafe { sift_rs_col_log_create(idx, eb) });
            unsafe { sift_cpg_index_close(idx, NO_LOCK) };
            r?;
            Ok(0)
        }
        1 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ROW_EXCL, 0)?;
            let mut rem = 0u64;
            let r = host_try(|eb| unsafe { sift_rs_col_fold_marks(idx, &mut rem, eb) });
            unsafe { sift_cpg_index_close(idx, ROW_EXCL_I) };
            r?;
            Ok(rem as usize)
        }
        2 => {
            let idx = f1t_open_col(
                unsafe { sift_cpg_arg_oid(fcinfo, 0) },
                i64::from(ACCESS_EXCL_I),
                0,
            )?;
            let mut c = CpgCall::default();
            c.p[0] = fcinfo;
            c.p[1] = idx;
            let r = cpg_call(sift_cpg_f1t_b_leaf, 8, &mut c);
            unsafe { sift_cpg_index_close(idx, ACCESS_EXCL_I) };
            r?;
            Ok(usize::from(c.b[0]))
        }
        3 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let r = (|| -> Result<usize, SiftError> {
                let mut log = ptr::null_mut();
                host_try(|eb| unsafe { sift_rs_col_log(idx, true, &mut log, eb) })?;
                let (_, _, _, _, meta) = dir_read_all(idx)?;
                if log.is_null() {
                    return Ok(0);
                }
                let seg_gen = unsafe { *(log as *const u64) };
                Ok(unsafe { sift_col_marks_paid(idx, meta, seg_gen) } as usize)
            })();
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_I) };
            r
        }
        4 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let mut due = false;
            let r = host_try(|eb| unsafe { sift_rs_col_fold_due(idx, &mut due, eb) });
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_I) };
            r?;
            Ok(usize::from(due))
        }
        5 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ROW_EXCL, 0)?;
            let r = (|| -> Result<(), SiftError> {
                let mut log = ptr::null_mut();
                host_try(|eb| unsafe { sift_rs_col_log(idx, true, &mut log, eb) })?;
                if log.is_null() {
                    let name = unsafe { CStr::from_ptr(sift_cpg_rel_name(idx)) }.to_string_lossy();
                    let msg = format!("index \"{name}\" has no tombstone log\0");
                    host_try(|eb| unsafe {
                        sift_cpg_ereport_msg(
                            PG_ERROR,
                            msg.as_ptr().cast(),
                            ptr::null(),
                            ptr::null(),
                            eb,
                        )
                    })?;
                }
                let (mut blk, mut off) = (0u32, 0u16);
                unsafe { sift_cpg_arg_tid(fcinfo, 1, &mut blk, &mut off) };
                let key = (u64::from(blk) << 16) | u64::from(off);
                let (mut xid, mut cid) = (0u32, 0u32);
                host_try(|eb| unsafe { sift_cpg_cur_xid(&mut xid, eb) })?;
                host_try(|eb| unsafe { sift_cpg_cur_cid(true, &mut cid, eb) })?;
                host_try(|eb| unsafe {
                    sift_cpg_tomb_append(idx, log, key, xid, cid, SIFT_TOMB_DELETE, 0, 0, eb)
                })
            })();
            unsafe { sift_cpg_index_close(idx, NO_LOCK) };
            r?;
            Ok(0)
        }
        6 | 7 | 10 | 11 | 13 => {
            let mut c = CpgCall::default();
            c.p[0] = fcinfo;
            c.i[0] = i64::from(w);
            cpg_call(sift_cpg_f1t_b_leaf, 9, &mut c)?;
            Ok(c.u[0] as usize)
        }
        8 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let r = (|| -> Result<usize, SiftError> {
                let (snap, _, _, _, _) = dir_read_all(idx)?;
                let e = unsafe { sift_cpg_tomb_find_seg(snap) };
                Ok(if e.is_null() {
                    0
                } else {
                    usize::from(unsafe { (*e).format })
                })
            })();
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_I) };
            r
        }
        9 => {
            let (mut ent, mut bytes) = (0i64, 0i64);
            unsafe { sift_rs_col_log_cache_stats(&mut ent, &mut bytes) };
            result_row(fcinfo, &[ent as usize, bytes as usize], &[false, false])
        }
        12 => {
            const NAMES: [&str; 4] = ["unknown", "committed", "open", "aborted"];
            let xid = unsafe { sift_cpg_arg_xid(fcinfo, 0) };
            let st = (unsafe { sift_cpg_xid_state(xid) } as usize).min(3);
            f1t_text_datum(NAMES[st])
        }
        14 => {
            let idx = f1t_open_col(
                unsafe { sift_cpg_arg_oid(fcinfo, 0) },
                i64::from(SHARE_UPDATE_EXCL_I),
                0,
            )?;
            let heap = open_heap_of(idx, SHARE_LOCK_I)?;
            let mut lin = 0u64;
            let r =
                host_try(|eb| unsafe { sift_rs_conn_enable(heap, idx, false, 0, &mut lin, eb) });
            unsafe {
                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(idx, NO_LOCK);
            }
            r?;
            Ok(lin as usize)
        }
        15 => {
            let mut c = CpgCall::default();
            c.p[0] = fcinfo;
            cpg_call(sift_cpg_f1t_b_leaf, 10, &mut c)?;
            Ok(0)
        }
        16 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let heap = open_heap_of(idx, ACCESS_SHARE_I)?;
            let r = (|| -> Result<usize, SiftError> {
                let mut snap = ptr::null_mut();
                host_try(|eb| unsafe { sift_cpg_xact_snap(&mut snap, eb) })?;
                let mut st = SiftConnStampC::default();
                let mut why = 0;
                host_try(|eb| unsafe {
                    sift_rs_conn_take(
                        heap,
                        idx,
                        snap,
                        (&raw mut st).cast(),
                        ptr::null_mut(),
                        &mut why,
                        eb,
                    )
                })?;
                let wd = cstr_ptr_datum(sift_conn_why_name(why))?;
                let bad = why != SIFT_CONN_OK;
                result_row(
                    fcinfo,
                    &[st.lineage as usize, st.xmin as usize, wd],
                    &[bad, bad, false],
                )
            })();
            unsafe {
                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(idx, NO_LOCK);
            }
            r
        }
        17 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let heap = open_heap_of(idx, ACCESS_SHARE_I)?;
            let mut keys = SiftConnKeysC::default();
            let r = (|| -> Result<(), SiftError> {
                let mut rsi = ptr::null_mut();
                host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
                let mut snap = ptr::null_mut();
                host_try(|eb| unsafe { sift_cpg_xact_snap(&mut snap, eb) })?;
                let st = SiftConnStampC {
                    lineage: unsafe { sift_cpg_arg_i64(fcinfo, 1) } as u64,
                    xmin: unsafe { sift_cpg_arg_xid(fcinfo, 2) },
                    _pad: 0,
                };
                let cap = unsafe { sift_cpg_arg_i32(fcinfo, 3) } as u32;
                let mut why = 0;
                host_try(|eb| unsafe {
                    sift_rs_conn_changed(
                        heap,
                        idx,
                        (&raw const st).cast(),
                        snap,
                        cap,
                        false,
                        0,
                        ptr::null_mut(),
                        &mut keys,
                        &mut why,
                        eb,
                    )
                })?;
                let wd = cstr_ptr_datum(sift_conn_why_name(why))?;
                if why != SIFT_CONN_OK || keys.n == 0 {
                    let v = [wd, 0];
                    let nl = [false, true];
                    host_try(|eb| unsafe { sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr(), eb) })?;
                }
                for i in 0..(keys.n as usize) {
                    let k = unsafe { *keys.keys.add(i) };
                    let v = [wd, k as usize];
                    let nl = [false, false];
                    host_try(|eb| unsafe { sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr(), eb) })?;
                }
                Ok(())
            })();
            unsafe {
                sift_conn_keys_free(&mut keys);
                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(idx, NO_LOCK);
            }
            r?;
            Ok(0)
        }
        18 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let mut g = SiftConnGenC::default();
            let mut has = false;
            let r = host_try(|eb| unsafe { sift_rs_conn_gen(idx, &mut g, &mut has, eb) });
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_I) };
            r?;
            result_row(
                fcinfo,
                &[g.lineage as usize, g.records as usize, g.trim as usize],
                &[false, false, !has || g.trim == 0],
            )
        }
        19 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let heap = open_heap_of(idx, ACCESS_SHARE_I)?;
            let st = SiftConnStampC {
                lineage: unsafe { sift_cpg_arg_i64(fcinfo, 1) } as u64,
                xmin: unsafe { sift_cpg_arg_xid(fcinfo, 2) },
                _pad: 0,
            };
            let mut rows = 0u64;
            let r = host_try(|eb| unsafe {
                sift_rs_conn_inserted_rows(idx, (&raw const st).cast(), &mut rows, eb)
            });
            unsafe {
                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(idx, NO_LOCK);
            }
            r?;
            Ok(usize::from(rows > 0))
        }
        _ => Ok(0),
    }
}

/// Dispatches `f1t_wbuf_misc_exec` (`id = 129..=140`, `k = id - 129`).
pub(super) fn dispatch_wbuf_misc_test(k: i32, fcinfo: *mut c_void) -> Result<usize, SiftError> {
    match k {
        0 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let r = dir_read_all(idx).map(|(_, _, _, ver, _)| ver as usize);
            unsafe { sift_cpg_rel_close(idx, ACCESS_SHARE_I) };
            r
        }
        1 | 3 | 6 => {
            let mut c = CpgCall::default();
            c.p[0] = fcinfo;
            c.i[0] = i64::from(k);
            cpg_call(sift_cpg_f1t_b_leaf, 11, &mut c)?;
            Ok(c.u[0] as usize)
        }
        2 => {
            let mut st = SiftWbufSetStatsC::default();
            unsafe { sift_cwbuf_last_set(&mut st) };
            result_row(
                fcinfo,
                &[
                    st.rows as usize,
                    st.allocated as usize,
                    st.consumed as usize,
                    st.recbytes as usize,
                    usize::from(st.kept != 0),
                    st.batches as usize,
                ],
                &[false; 6],
            )
        }
        5 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ROW_EXCL, 0)?;
            let mut seg_gen = 0u64;
            let r = host_try(|eb| unsafe {
                sift_rs_cwbuf_seal(idx, sift_cpg_arg_bool(fcinfo, 1), &mut seg_gen, eb)
            });
            unsafe { sift_cpg_rel_close(idx, ROW_EXCL_I) };
            r?;
            Ok(seg_gen as usize)
        }
        8 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let r = (|| -> Result<usize, SiftError> {
                let (_, segs, nsegs, _, meta) = dir_read_all(idx)?;
                let mut v = [0usize; 3];
                for i in 0..(nsegs.max(0) as usize) {
                    let e = unsafe { &*segs.add(i) };
                    if e.kind == SIFT_SEG_WBUF_OPEN {
                        let (mut nr, mut np) = (0u64, 0u64);
                        host_try(|eb| unsafe {
                            sift_rs_cwbuf_summary(
                                idx,
                                (e as *const SiftSegEntry).cast(),
                                &mut nr,
                                &mut np,
                                eb,
                            )
                        })?;
                        v[0] = unsafe { sift_cwbuf_decoded(idx, meta, e.seg_gen) } as usize;
                        v[1] = nr as usize;
                    }
                }
                let mut due = false;
                host_try(|eb| unsafe { sift_rs_maint_wbuf_read_due_idx(idx, &mut due, eb) })?;
                v[2] = usize::from(due);
                result_row(fcinfo, &v, &[false; 3])
            })();
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_I) };
            r
        }
        9 => {
            host_try(|eb| unsafe {
                sift_rs_wbuf_arena_test_slots(sift_cpg_arg_i32(fcinfo, 0), eb)
            })?;
            Ok(0)
        }
        10 => {
            host_try(|eb| unsafe { sift_rs_cwbuf_arena_gc(eb) })?;
            Ok(0)
        }
        11 => {
            let idx = f1t_open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let r = dir_read_all(idx).map(|(_, segs, nsegs, _, _)| {
                let mut fmt = 0usize;
                for i in 0..(nsegs.max(0) as usize) {
                    let e = unsafe { &*segs.add(i) };
                    if e.kind == SIFT_SEG_WBUF_OPEN {
                        fmt = usize::from(e.format);
                    }
                }
                fmt
            });
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_I) };
            r
        }
        _ => Ok(0),
    }
}

/// Runs `sift_test_col_wbuf_prepare` (`id = 121`) via leaf op 12.
pub(super) fn dispatch_wbuf_prepare(fcinfo: *mut c_void) -> Result<usize, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = fcinfo;
    cpg_call(sift_cpg_f1t_b_leaf, 12, &mut c)?;
    Ok(c.u[0] as usize)
}

/// Acquires/releases maint lock around `sift_rs_test_wbuf_delete` (`id = 133`).
pub(super) fn lock_maint_for_wbuf_del(index: *mut c_void) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_cpg_lock_page(index, SIFT_MAINT_LOCK_BLKNO, EXCL_LOCK_I, eb) })
}

pub(super) fn unlock_maint_after_wbuf_del(
    index: *mut c_void,
    removed: i64,
) -> Result<(), SiftError> {
    if removed > 0 {
        let mut c = CpgCall::default();
        c.p[0] = index;
        cpg_call(sift_cpg_f1t_b_leaf, 13, &mut c)?;
    }
    unsafe { sift_cpg_unlock_page(index, SIFT_MAINT_LOCK_BLKNO, EXCL_LOCK_I) };
    Ok(())
}
