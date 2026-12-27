//! Rust orchestration for `SIFT_TESTING` Format 1 scope, tomblog, connection, and
//! write-buffer SQL tests (demolished from `col_f1_op_b_test.c`).
use crate::test::scope_ops;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::{HostCallInfo, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_scope_plan::legs::scope_preagg_kept;

use crate::host::f1::{
    sift_conn_keys_free, sift_conn_why_name, sift_cwbuf_last_set, sift_rs_col_fold_due,
    sift_rs_col_fold_marks, sift_rs_col_log, sift_rs_col_log_cache_stats, sift_rs_col_log_create,
    sift_rs_conn_changed, sift_rs_conn_enable, sift_rs_conn_gen, sift_rs_conn_inserted_rows,
    sift_rs_conn_take, sift_rs_cwbuf_arena_gc, sift_rs_cwbuf_seal, sift_rs_cwbuf_summary,
    sift_rs_maint_wbuf_read_due_idx, sift_rs_scope_fill_begin_rel, sift_rs_scope_fill_end,
    sift_rs_scope_fill_expand, sift_rs_test_changed_emit, sift_rs_test_scope_expand_emit,
    sift_rs_test_scope_legs_emit, sift_rs_test_scope_stamps_emit, sift_rs_test_take_or_gen_tuple,
    sift_rs_wbuf_arena_test_slots,
};
use crate::host::sys::{sift_col_marks_paid, sift_cwbuf_decoded};
use crate::host::types::agg::SiftSegEntry;
use crate::host::types::{SiftConnGenC, SiftWbufSetStatsC};
use crate::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_i32, sift_cpg_arg_i64, sift_cpg_arg_i64_array,
    sift_cpg_arg_oid, sift_cpg_arg_tid, sift_cpg_arg_xid, sift_cpg_cstr_to_text, sift_cpg_cur_cid,
    sift_cpg_cur_xid, sift_cpg_dir_read, sift_cpg_ereport_msg, sift_cpg_f8_datum,
    sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_lock_page, sift_cpg_mcxt_current,
    sift_cpg_nargs, sift_cpg_rel_close, sift_cpg_rel_indrelid, sift_cpg_rel_must_exist,
    sift_cpg_rel_name, sift_cpg_result_row, sift_cpg_srf_init, sift_cpg_srf_put,
    sift_cpg_table_close, sift_cpg_table_open, sift_cpg_tomb_append, sift_cpg_tomb_find_seg,
    sift_cpg_unlock_page, sift_cpg_xact_snap, sift_cpg_xid_state,
};
use crate::scope::decl::{SiftScopeLegC, sift_rs_scope_legs_find};
use crate::scope::journal::{
    SiftConnKeysC, SiftConnStampC, sift_rs_scope_changed, sift_rs_scope_take, sift_rs_scope_vouch,
};
use crate::scope::stale::{
    sift_rs_scope_refresh_balance, sift_rs_scope_stale_begin, sift_rs_scope_stale_end,
};

use crate::test::store_sql::{ACCESS_SHARE, ROW_EXCL, f1t_cstr, f1t_open_col, f1t_text_datum};

use crate::abi::consts::{ACCESS_SHARE_LOCK as ACCESS_SHARE_I, NO_LOCK};
const ROW_EXCL_I: c_int = 3;
const SHARE_UPDATE_EXCL_I: c_int = 4;
const SHARE_LOCK_I: c_int = 5;
const EXCL_LOCK_I: c_int = 7;
const ACCESS_EXCL_I: c_int = 8;
#[allow(unused_imports)]
use crate::abi::consts::PG_ERROR;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_SEG_WBUF_OPEN;
use crate::abi::consts::{SIFT_CONN_OK, SIFT_MAINT_LOCK_BLKNO};
use crate::common::SIFT_SCOPE_JOURNALS;
use crate::host::types::SIFT_TOMB_DELETE;

unsafe extern "C" {
    fn sift_cpg_f1t_pred_text_cb(
        rel: u32,
        pred_p: *mut c_void,
        isnull: *mut bool,
        out: *mut usize,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

fn cstr_ptr_datum(s: *const c_char) -> Result<usize, SiftError> {
    let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
    sift_pg_base::guard::host_out(0usize, |output, eb| unsafe {
        sift_cpg_cstr_to_text(bytes.as_ptr().cast(), bytes.len() as c_int, output, eb)
    })
}

fn read_stamps_arg(
    fcinfo: *mut HostCallInfo,
    more: c_int,
) -> [SiftConnStampC; SIFT_SCOPE_JOURNALS] {
    let mut st = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
    let xmin = unsafe { sift_cpg_arg_xid(fcinfo, 3) };
    for (j, slot) in st.iter_mut().enumerate() {
        let arg = if j == 0 { 2 } else { more + (j as c_int) - 1 };
        slot.lineage = unsafe { sift_cpg_arg_i64(fcinfo, arg) } as u64;
        slot.xmin = xmin;
    }
    st
}

fn open_heap_of(idx: *mut HostRel, lock: c_int) -> Result<*mut HostRel, SiftError> {
    let hoid = unsafe { sift_cpg_rel_indrelid(idx) };
    sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_cpg_table_open(hoid, lock, output, eb)
    })
}

fn dir_read_all(
    rel: *mut HostRel,
) -> Result<(*mut c_void, *mut SiftSegEntry, c_int, u64, *mut c_void), SiftError> {
    let (snap, segs, nsegs, ver, meta) = sift_pg_base::guard::host_out(
        (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut()),
        |(snap, segs, nsegs, ver, meta), eb| unsafe {
            sift_cpg_dir_read(rel, snap, segs, nsegs, ver, meta, eb)
        },
    )?;
    Ok((snap, segs, nsegs, ver, meta))
}

fn result_row(
    fcinfo: *mut HostCallInfo,
    vals: &[usize],
    nulls: &[bool],
) -> Result<usize, SiftError> {
    sift_pg_base::guard::host_out(0usize, |output, eb| unsafe {
        sift_cpg_result_row(fcinfo, vals.as_ptr(), nulls.as_ptr(), output, eb)
    })
}

/// Dispatches `f1t_scope_exec` (`id = 80..=99`, `w = id - 80`).
pub(super) fn dispatch_scope_test(
    w: i32,
    fcinfo: *mut HostCallInfo,
    isnull: &mut bool,
) -> Result<usize, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match w {
            0 => {
                let mut c_res: u64 = 0;
                scope_ops::sift_cm_scope_hash(fcinfo, &mut c_res)?;
                Ok(c_res as usize)
            }
            1 => {
                let oid = sift_pg_base::guard::host_out(0u32, |output, eb| {
                    sift_cpg_rel_must_exist(sift_cpg_arg_oid(fcinfo, 0), output, eb)
                })?;
                let rel = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_cpg_table_open(oid, ACCESS_SHARE_I, output, eb)
                })?;
                let m = sift_cpg_get_attnum(oid, f1t_cstr(fcinfo, 2)?);
                let k = sift_cpg_get_attnum(oid, f1t_cstr(fcinfo, 3)?);
                let rsi = crate::pg_prim::init_srf(fcinfo)?;

                let (vals, nul, n) = sift_pg_base::guard::host_out(
                    (ptr::null_mut(), ptr::null_mut(), 0),
                    |(vals, nul, n), eb| sift_cpg_arg_i64_array(fcinfo, 4, vals, nul, n, eb),
                )?;
                let nu = n.max(0) as usize;
                let mut fk = vec![0i64; nu.max(1)];
                let mut nulls = vec![0u64; nu / 64 + 1];
                for i in 0..nu {
                    if *nul.add(i) {
                        nulls[i / 64] |= 1u64 << (i % 64);
                    } else {
                        fk[i] = (*vals.add(i)) as i64;
                    }
                }
                let mut f = ptr::null_mut();
                let btree = sift_cpg_arg_oid(fcinfo, 1);
                let mcxt = sift_cpg_mcxt_current();
                sift_rs_scope_fill_begin_rel(mcxt, rel, btree, m, k, nu as u64, &mut f)?;
                let (mut row, mut kv, mut cap, mut entries) =
                    (ptr::null_mut(), ptr::null_mut(), 0u32, 0u32);
                let res = (|| -> Result<(), SiftError> {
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
                    )?;
                    sift_rs_test_scope_expand_emit(rsi, row, kv, entries)
                })();
                let er = sift_rs_scope_fill_end(f);
                sift_cpg_table_close(rel, NO_LOCK);
                res.and(er)?;
                Ok(0)
            }
            2 => {
                scope_ops::sift_cm_scope_rows(
                    fcinfo,
                    sift_cpg_nargs(fcinfo) == 2 && sift_cpg_arg_bool(fcinfo, 1),
                )?;
                Ok(0)
            }
            3..=5 => {
                let mut c_res: u64 = 0;
                scope_ops::sift_cm_scope_journals(i64::from(w), fcinfo, &mut c_res)?;
                Ok(c_res as usize)
            }
            6 | 7 => {
                let mut c_b0: bool = false;
                let mut c_u0: u64 = 0;
                scope_ops::sift_cm_scope_evaluate(fcinfo, i64::from(w), &mut c_b0, &mut c_u0)?;
                *isnull = c_b0;
                Ok(c_u0 as usize)
            }
            8 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 1)?;
                let rsi = crate::pg_prim::init_srf(fcinfo)?;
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
                    sift_rs_scope_legs_find(
                        idx.cast(),
                        sift_cpg_arg_i32(fcinfo, 1),
                        legs.as_mut_ptr(),
                        &mut n,
                    )?;

                    sift_rs_test_scope_legs_emit(rsi, legs.as_ptr(), n, sift_cpg_f1t_pred_text_cb)
                })();
                sift_cpg_index_close(idx.cast(), NO_LOCK);
                res?;
                Ok(0)
            }
            9 => {
                let v = scope_preagg_kept(
                    sift_cpg_arg_i64(fcinfo, 0) as u64,
                    sift_cpg_arg_i64(fcinfo, 1) as u64,
                );
                Ok(sift_cpg_f8_datum(v))
            }
            10 | 14 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 1)?;
                let ord = sift_cpg_arg_i32(fcinfo, 1);
                let mut snap = ptr::null_mut();
                let mut st = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
                let mut why = 0;
                let res = (|| -> Result<usize, SiftError> {
                    host_result!(sift_cpg_xact_snap(&mut snap))?;

                    sift_rs_scope_take(idx.cast(), ord, snap.cast(), st.as_mut_ptr(), &mut why)?;
                    if w == 10 {
                        let mut out = 0usize;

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
                        )?;
                        Ok(out)
                    } else {
                        let nj = if why == SIFT_CONN_OK {
                            scope_ops::journal_count(idx, i64::from(ord))?
                        } else {
                            1
                        };
                        let rsi = crate::pg_prim::init_srf(fcinfo)?;
                        sift_rs_test_scope_stamps_emit(rsi, why, nj, st.as_ptr())?;
                        Ok(0)
                    }
                })();
                sift_cpg_index_close(idx.cast(), NO_LOCK);
                res
            }
            12 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 1)?;
                let st = read_stamps_arg(fcinfo, 5);
                let mut keys = SiftConnKeysC::default();
                let mut rsi = ptr::null_mut();
                let res = (|| -> Result<(), SiftError> {
                    host_result!(sift_cpg_srf_init(fcinfo, &mut rsi))?;
                    let snap = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                        crate::pg_prim::sift_cpg_active_snap(output, eb)
                    })?;
                    let mut why = 0;

                    sift_rs_scope_changed(
                        idx.cast(),
                        sift_cpg_arg_i32(fcinfo, 1),
                        st.as_ptr(),
                        snap.cast(),
                        sift_cpg_arg_i32(fcinfo, 4) as u32,
                        ptr::null(),
                        0,
                        ptr::null_mut(),
                        (&raw mut keys),
                        &mut why,
                    )?;
                    sift_rs_test_changed_emit(rsi, why, keys.keys, keys.n)
                })();

                sift_conn_keys_free(&mut keys);
                sift_cpg_index_close(idx.cast(), NO_LOCK);

                res?;
                Ok(0)
            }
            13 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 1)?;
                let st = read_stamps_arg(fcinfo, 4);
                let mut snap = ptr::null_mut();
                let mut why = 0;
                let res = (|| -> Result<(), SiftError> {
                    host_result!(sift_cpg_xact_snap(&mut snap))?;

                    sift_rs_scope_vouch(
                        idx.cast(),
                        sift_cpg_arg_i32(fcinfo, 1),
                        st.as_ptr(),
                        snap.cast(),
                        &mut why,
                    )
                })();
                sift_cpg_index_close(idx.cast(), NO_LOCK);
                res?;
                cstr_ptr_datum(sift_conn_why_name(why))
            }
            15 => {
                let mut c_b0: bool = false;
                let mut c_i0: i64 = 0;
                scope_ops::sift_cm_scope_probe(fcinfo, &mut c_i0, &mut c_b0)?;
                let tag = if c_b0 { "error" } else { "ok" };
                let s = format!("{tag}, {} counted", c_i0);
                f1t_text_datum(&s)
            }
            17 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 1)?;
                let res = (|| -> Result<usize, SiftError> {
                    let (_, _, _, _, meta) = dir_read_all(idx.cast())?;
                    let p = crate::host::f1::sift_scope_paid(
                        idx,
                        meta.cast(),
                        sift_cpg_arg_i32(fcinfo, 1),
                    );
                    Ok(p as usize)
                })();
                sift_cpg_index_close(idx.cast(), ACCESS_SHARE_I);
                res
            }
            18 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 1)?;
                let mut st = ptr::null_mut();
                let res = (|| -> Result<usize, SiftError> {
                    let mcxt = sift_cpg_mcxt_current();
                    sift_rs_scope_stale_begin(idx.cast(), mcxt, &mut st)?;
                    if st.is_null() {
                        host_result!(sift_cpg_ereport_msg(
                            PG_ERROR,
                            c"the index has no scope".as_ptr(),
                            ptr::null(),
                            ptr::null()
                        ))?;
                    }
                    let (mut paid, mut half) = (0u64, 0.0f64);
                    let br = sift_rs_scope_refresh_balance(st, &mut paid, &mut half);
                    let er = sift_rs_scope_stale_end(st);
                    br.and(er)?;
                    let mut out = 0usize;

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
                    )?;
                    Ok(out)
                })();
                sift_cpg_index_close(idx.cast(), ACCESS_SHARE_I);
                res
            }
            19 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 1)?;

                crate::host::f1::sift_scope_paid_flush(idx);
                sift_cpg_index_close(idx.cast(), ACCESS_SHARE_I);

                Ok(0)
            }
            _ => Ok(0),
        }
    }
}

/// Dispatches `f1t_tomb_conn_exec` (`id = 100..=119`, `w = id - 100`).
pub(super) fn dispatch_tomb_conn_test(
    w: i32,
    fcinfo: *mut HostCallInfo,
) -> Result<usize, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match w {
            0 => {
                let idx = f1t_open_col(
                    sift_cpg_arg_oid(fcinfo, 0),
                    i64::from(SHARE_UPDATE_EXCL_I),
                    0,
                )?;
                let r = sift_rs_col_log_create(idx.cast());
                sift_cpg_index_close(idx.cast(), NO_LOCK);
                r?;
                Ok(0)
            }
            1 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ROW_EXCL, 0)?;
                let mut rem = 0u64;
                let r = sift_rs_col_fold_marks(idx.cast(), &mut rem);
                sift_cpg_index_close(idx.cast(), ROW_EXCL_I);
                r?;
                Ok(rem as usize)
            }
            2 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), i64::from(ACCESS_EXCL_I), 0)?;
                let mut c_res: bool = false;
                let r = scope_ops::sift_cm_scope_validate(idx, fcinfo, &mut c_res);
                sift_cpg_index_close(idx.cast(), ACCESS_EXCL_I);
                r?;
                Ok(usize::from(c_res))
            }
            3 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 0)?;
                let r = (|| -> Result<usize, SiftError> {
                    let mut log = ptr::null_mut();
                    sift_rs_col_log(idx.cast(), true, &mut log)?;
                    let (_, _, _, _, meta) = dir_read_all(idx.cast())?;
                    if log.is_null() {
                        return Ok(0);
                    }
                    let seg_gen =
                        crate::leaves::testing::sift_cm_test_tomb_info(log.cast()).generation;
                    Ok(sift_col_marks_paid(idx.cast(), meta, seg_gen) as usize)
                })();
                sift_cpg_index_close(idx.cast(), ACCESS_SHARE_I);
                r
            }
            4 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 0)?;
                let mut due = false;
                let r = sift_rs_col_fold_due(idx.cast(), &mut due);
                sift_cpg_index_close(idx.cast(), ACCESS_SHARE_I);
                r?;
                Ok(usize::from(due))
            }
            5 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ROW_EXCL, 0)?;
                let r = (|| -> Result<(), SiftError> {
                    let mut log = ptr::null_mut();
                    sift_rs_col_log(idx.cast(), true, &mut log)?;
                    if log.is_null() {
                        let name = CStr::from_ptr(sift_cpg_rel_name(idx.cast())).to_string_lossy();
                        let msg = format!("index \"{name}\" has no tombstone log\0");

                        host_result!(sift_cpg_ereport_msg(
                            PG_ERROR,
                            msg.as_ptr().cast(),
                            ptr::null(),
                            ptr::null()
                        ))?;
                    }
                    let (mut blk, mut off) = (0u32, 0u16);
                    sift_cpg_arg_tid(fcinfo, 1, &mut blk, &mut off);
                    let key = (u64::from(blk) << 16) | u64::from(off);
                    let (mut xid, mut cid) = (0u32, 0u32);
                    host_result!(sift_cpg_cur_xid(&mut xid))?;
                    host_result!(sift_cpg_cur_cid(true, &mut cid))?;

                    host_result!(sift_cpg_tomb_append(
                        idx.cast(),
                        log.cast(),
                        key,
                        xid,
                        cid,
                        SIFT_TOMB_DELETE as u8,
                        0,
                        0
                    ))
                })();
                sift_cpg_index_close(idx.cast(), NO_LOCK);
                r?;
                Ok(0)
            }
            6 | 7 | 10 | 11 | 13 => {
                let mut c_res: u64 = 0;
                scope_ops::sift_cm_scope_tomb(fcinfo, i64::from(w), &mut c_res)?;
                Ok(c_res as usize)
            }
            8 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 0)?;
                let r = (|| -> Result<usize, SiftError> {
                    let (snap, _, _, _, _) = dir_read_all(idx.cast())?;
                    let e = sift_cpg_tomb_find_seg(snap.cast());
                    Ok(if e.is_null() {
                        0
                    } else {
                        usize::from((*e).format)
                    })
                })();
                sift_cpg_index_close(idx.cast(), ACCESS_SHARE_I);
                r
            }
            9 => {
                let (mut ent, mut bytes) = (0i64, 0i64);
                sift_rs_col_log_cache_stats(&mut ent, &mut bytes);
                result_row(fcinfo, &[ent as usize, bytes as usize], &[false, false])
            }
            12 => {
                const STATUS_NAMES: [&str; 4] = ["unknown", "committed", "open", "aborted"];
                let xid = sift_cpg_arg_xid(fcinfo, 0);
                let st = (sift_cpg_xid_state(xid) as usize).min(3);
                f1t_text_datum(STATUS_NAMES[st])
            }
            14 => {
                let idx = f1t_open_col(
                    sift_cpg_arg_oid(fcinfo, 0),
                    i64::from(SHARE_UPDATE_EXCL_I),
                    0,
                )?;
                let heap = open_heap_of(idx.cast(), SHARE_LOCK_I)?;
                let mut lin = 0u64;
                let r = sift_rs_conn_enable(heap, idx.cast(), false, 0, &mut lin);

                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(idx.cast(), NO_LOCK);

                r?;
                Ok(lin as usize)
            }
            15 => {
                scope_ops::sift_cm_scope_connect(fcinfo)?;
                Ok(0)
            }
            16 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 0)?;
                let heap = open_heap_of(idx.cast(), ACCESS_SHARE_I)?;
                let r = (|| -> Result<usize, SiftError> {
                    let snap = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                        sift_cpg_xact_snap(output, eb)
                    })?;
                    let mut st = SiftConnStampC::default();
                    let mut why = 0;

                    sift_rs_conn_take(
                        heap,
                        idx.cast(),
                        snap.cast(),
                        (&raw mut st),
                        ptr::null_mut(),
                        &mut why,
                    )?;
                    let wd = cstr_ptr_datum(sift_conn_why_name(why))?;
                    let bad = why != SIFT_CONN_OK;
                    result_row(
                        fcinfo,
                        &[st.lineage as usize, st.xmin as usize, wd],
                        &[bad, bad, false],
                    )
                })();

                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(idx.cast(), NO_LOCK);

                r
            }
            17 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 0)?;
                let heap = open_heap_of(idx.cast(), ACCESS_SHARE_I)?;
                let mut keys = SiftConnKeysC::default();
                let r = (|| -> Result<(), SiftError> {
                    let rsi = crate::pg_prim::init_srf(fcinfo)?;
                    let snap = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                        sift_cpg_xact_snap(output, eb)
                    })?;
                    let st = SiftConnStampC {
                        lineage: sift_cpg_arg_i64(fcinfo, 1) as u64,
                        xmin: sift_cpg_arg_xid(fcinfo, 2),
                        reserved: 0,
                    };
                    let cap = sift_cpg_arg_i32(fcinfo, 3) as u32;
                    let mut why = 0;

                    sift_rs_conn_changed(
                        heap,
                        idx.cast(),
                        (&raw const st),
                        snap.cast(),
                        cap,
                        false,
                        0,
                        ptr::null_mut(),
                        &mut keys,
                        &mut why,
                    )?;
                    let wd = cstr_ptr_datum(sift_conn_why_name(why))?;
                    if why != SIFT_CONN_OK || keys.n == 0 {
                        let v = [wd, 0];
                        let nl = [false, true];
                        host_result!(sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr()))?;
                    }
                    for &k in sift_pg_base::guard::opt_slice(keys.keys, keys.n as usize) {
                        let v = [wd, k as usize];
                        let nl = [false, false];
                        host_result!(sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr()))?;
                    }
                    Ok(())
                })();

                sift_conn_keys_free(&mut keys);
                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(idx.cast(), NO_LOCK);

                r?;
                Ok(0)
            }
            18 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 0)?;
                let mut g = SiftConnGenC::default();
                let mut has = false;
                let r = sift_rs_conn_gen(idx.cast(), &mut g, &mut has);
                sift_cpg_index_close(idx.cast(), ACCESS_SHARE_I);
                r?;
                result_row(
                    fcinfo,
                    &[g.lineage as usize, g.records as usize, g.trim as usize],
                    &[false, false, !has || g.trim == 0],
                )
            }
            19 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 0)?;
                let heap = open_heap_of(idx.cast(), ACCESS_SHARE_I)?;
                let st = SiftConnStampC {
                    lineage: sift_cpg_arg_i64(fcinfo, 1) as u64,
                    xmin: sift_cpg_arg_xid(fcinfo, 2),
                    reserved: 0,
                };
                let mut rows = 0u64;
                let r = sift_rs_conn_inserted_rows(idx.cast(), (&raw const st), &mut rows);

                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(idx.cast(), NO_LOCK);

                r?;
                Ok(usize::from(rows > 0))
            }
            _ => Ok(0),
        }
    }
}

/// Dispatches `f1t_wbuf_misc_exec` (`id = 129..=140`, `k = id - 129`).
pub(super) fn dispatch_wbuf_misc_test(
    k: i32,
    fcinfo: *mut HostCallInfo,
) -> Result<usize, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match k {
            0 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 0)?;
                let r = dir_read_all(idx.cast()).map(|(_, _, _, ver, _)| ver as usize);
                sift_cpg_rel_close(idx.cast(), ACCESS_SHARE_I);
                r
            }
            1 | 3 | 6 => {
                let mut c_res: u64 = 0;
                scope_ops::sift_cm_scope_buffer(i64::from(k), fcinfo, &mut c_res)?;
                Ok(c_res as usize)
            }
            2 => {
                let mut st = SiftWbufSetStatsC::default();
                sift_cwbuf_last_set(&mut st);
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
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ROW_EXCL, 0)?;
                let mut seg_gen = 0u64;
                let r = sift_rs_cwbuf_seal(idx.cast(), sift_cpg_arg_bool(fcinfo, 1), &mut seg_gen);
                sift_cpg_rel_close(idx.cast(), ROW_EXCL_I);
                r?;
                Ok(seg_gen as usize)
            }
            8 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 0)?;
                let r = (|| -> Result<usize, SiftError> {
                    let (_, segs, nsegs, _, meta) = dir_read_all(idx.cast())?;
                    let mut v = [0usize; 3];
                    for e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
                        if e.kind == SIFT_SEG_WBUF_OPEN {
                            let (mut nr, mut np) = (0u64, 0u64);

                            sift_rs_cwbuf_summary(
                                idx.cast(),
                                (e as *const SiftSegEntry).cast(),
                                &mut nr,
                                &mut np,
                            )?;
                            v[0] = sift_cwbuf_decoded(idx.cast(), meta, e.seg_gen) as usize;
                            v[1] = nr as usize;
                        }
                    }
                    let mut due = false;
                    sift_rs_maint_wbuf_read_due_idx(idx.cast(), &mut due)?;
                    v[2] = usize::from(due);
                    result_row(fcinfo, &v, &[false; 3])
                })();
                sift_cpg_index_close(idx.cast(), ACCESS_SHARE_I);
                r
            }
            9 => {
                sift_rs_wbuf_arena_test_slots(sift_cpg_arg_i32(fcinfo, 0))?;
                Ok(0)
            }
            10 => {
                sift_rs_cwbuf_arena_gc()?;
                Ok(0)
            }
            11 => {
                let idx = f1t_open_col(sift_cpg_arg_oid(fcinfo, 0), ACCESS_SHARE, 0)?;
                let r = dir_read_all(idx.cast()).map(|(_, segs, nsegs, _, _)| {
                    let mut fmt = 0usize;
                    for e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
                        if e.kind == SIFT_SEG_WBUF_OPEN {
                            fmt = usize::from(e.format);
                        }
                    }
                    fmt
                });
                sift_cpg_index_close(idx.cast(), ACCESS_SHARE_I);
                r
            }
            _ => Ok(0),
        }
    }
}

/// Runs `sift_test_col_wbuf_prepare` (`id = 121`) via leaf op 12.
pub(super) fn dispatch_wbuf_prepare(fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    let mut c_res: u64 = 0;
    scope_ops::sift_cm_scope_prepare(fcinfo, &mut c_res)?;
    Ok(c_res as usize)
}

/// Acquires/releases maint lock around `sift_rs_test_wbuf_delete` (`id = 133`).
pub(super) fn lock_maint_for_wbuf_del(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_cpg_lock_page(
            index,
            SIFT_MAINT_LOCK_BLKNO,
            EXCL_LOCK_I
        ))
    }
}

pub(super) fn unlock_maint_after_wbuf_del(
    index: *mut HostRel,
    removed: i64,
) -> Result<(), SiftError> {
    if removed > 0 {
        scope_ops::sift_cm_scope_unlock(index.cast())?;
    }
    unsafe { sift_cpg_unlock_page(index, SIFT_MAINT_LOCK_BLKNO, EXCL_LOCK_I) };
    Ok(())
}
