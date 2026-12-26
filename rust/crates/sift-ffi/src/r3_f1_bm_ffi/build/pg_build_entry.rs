//! `sift_cpg_bld_op` driver entrypoint (`src/host_pg/f1_leaf_a1.c` op 2).

use core::ffi::c_int;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::scope_decl::sift_rs_scope_resolve;
use crate::r3_col_ffi::scope_journal::sift_rs_scope_start;
use crate::r3_f1_bm_ffi::build::choices::sift_rs_col_choices_say;
use crate::r3_f1_bm_ffi::build::pg_build_ops::{
    SIFT_JOURNAL_DEFER, SIFT_JOURNAL_EMPTY, SIFT_JOURNAL_PLAIN, SIFT_TEST_PHASE_COL_TAIL,
    build_env_info, pg_rel_nblocks, pg_test_phase_wait,
};
use crate::r3_f1_bm_ffi::build::pg_build_run::serial_build;
use crate::r3_f1_bm_ffi::build::pg_choices_par::{r3_peak_begin, sift_colp_build_impl};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::conn::conn_driver::{sift_rs_conn_auto, sift_rs_conn_lifecycle};
use crate::r3_f1_bm_ffi::conn::pg_conn_cpg::conn_build_impl;
use crate::r3_f1_bm_ffi::keycols::cube::{
    sift_rs_col_auto_arrlen, sift_rs_col_auto_cube, sift_rs_col_auto_paths, sift_rs_col_auto_rows,
};
use crate::r3_f1_bm_ffi::keycols::point_auto::{sift_rs_col_auto_gorder, sift_rs_col_auto_point};
use crate::r3_f1_bm_ffi::keycols::report::sift_rs_col_auto_keys_report;
use crate::r3_f1_bm_ffi::keycols::sift_rs_col_auto_keys;
use crate::r3_f1_bm_ffi::pg_req_a::{ERRCODE_FEATURE_NOT_SUPPORTED, SiftF1APgReq};
use crate::r3_f1_bm_ffi::root::a3_ops::{pg_error, rel_meta_info};
use crate::r3_f1_bm_ffi::root::rowkey::{row_key_prepare_impl, sift_col_track_on};
use crate::r3_f1_bm_ffi::root::tomblog::sift_rs_col_log_create;
use crate::r3_f1_bm_ffi::scope::floor_sample::{
    sift_rs_scope_floor_after_build, sift_rs_scope_precheck,
};
use crate::r3_f1_bm_ffi::track::track::{sift_rs_col_track_check, sift_rs_col_track_install};
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use crate::r3_f1_ws_ffi::wbuf::arena::ops::sift_rs_cwbuf_arena_forget;
use crate::r3_f1_ws_ffi::wbuf::batches::cache::sift_cwbuf_batches_forget;
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_cwbuf_lookup_forget;
use crate::r3_f1_ws_ffi::wbuf::pending::{sift_cwbuf_discard, sift_rs_cwbuf_pending};
use crate::r3_tbl2_ffi::col_am_conn::sift_rs_conn_route_check_parents;

pub(crate) unsafe extern "C" fn sift_cpg_bld_op(
    op: i32,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let c = unsafe { &mut *c };
        match op {
            0 => {
                let (heap, index, info) = (c.p[0], c.p[1], c.p[2]);
                let im = unsafe { rel_meta_info(index)? };
                let mut rh = SiftF1APgReq::sub(2).i(1, 5).p(0, heap);
                unsafe { call1_infallible(2, &mut rh) };
                #[cfg(feature = "testing")]
                {
                    c.i[1] = rh.i64s[0];
                }
                let mut buffered = 0u32;
                let mut pend = false;
                let mut eb2 = SiftErrBuf::zeroed();
                check_host_st(
                    unsafe { sift_rs_cwbuf_pending(&mut buffered, &mut pend, &mut eb2) },
                    &eb2,
                )?;
                c.b[0] = pend && buffered == im.oid;
                unsafe {
                    sift_cwbuf_discard(im.oid);
                    check_host_st(sift_rs_cwbuf_arena_forget(im.oid, &mut eb2), &eb2)?;
                    sift_cwbuf_batches_forget(index);
                    sift_cwbuf_lookup_forget(index);
                }
                if !rh.b[0] {
                    return unsafe {
                        pg_error(
                            ERRCODE_FEATURE_NOT_SUPPORTED,
                            "sift_col indexes require a heap table",
                            None,
                            Some(
                                "Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.",
                            ),
                        )
                    };
                }
                let mut rll = SiftF1APgReq::sub(0).i(1, 1).i(2, 6).p(0, index);
                unsafe { call1(2, &mut rll)? };
                let mut rii = SiftF1APgReq::sub(2).i(1, 3).p(0, info);
                unsafe { call1_infallible(2, &mut rii) };
                let is_conc = rii.b[0];
                unsafe {
                    check_host_st(sift_rs_conn_auto(heap, index, &mut eb2), &eb2)?;
                    check_host_st(
                        sift_rs_conn_route_check_parents(heap, index, 1, &mut eb2),
                        &eb2,
                    )?;
                    check_host_st(sift_rs_conn_lifecycle(0, heap, index, &mut eb2), &eb2)?;
                    check_host_st(
                        sift_rs_scope_resolve(
                            heap,
                            index,
                            false,
                            if is_conc {
                                SIFT_JOURNAL_DEFER
                            } else {
                                SIFT_JOURNAL_PLAIN
                            },
                            &mut eb2,
                        ),
                        &eb2,
                    )?;
                    check_host_st(sift_rs_scope_precheck(heap, index, &mut eb2), &eb2)?;
                }
                #[cfg(feature = "testing")]
                {
                    crate::r3_f1_bm_ffi::build::sift_test_col_merge_slices
                        .store(0, Ordering::Relaxed);
                    unsafe { r3_peak_begin() };
                }
                let mut chosen = false;
                unsafe {
                    check_host_st(sift_rs_col_auto_arrlen(index, &mut eb2), &eb2)?;
                    check_host_st(
                        sift_rs_col_auto_paths(heap, index, ptr::null(), &mut eb2),
                        &eb2,
                    )?;
                    check_host_st(sift_rs_col_auto_cube(heap, index, &mut eb2), &eb2)?;
                    check_host_st(sift_rs_col_auto_rows(heap, index, &mut eb2), &eb2)?;
                    check_host_st(
                        sift_rs_col_auto_keys(heap, index, &mut chosen, &mut eb2),
                        &eb2,
                    )?;
                    check_host_st(sift_rs_col_auto_gorder(heap, index, true, &mut eb2), &eb2)?;
                    row_key_prepare_impl(heap, index)?;
                    check_host_st(sift_rs_col_track_check(heap, index, &mut eb2), &eb2)?;
                    check_host_st(sift_rs_col_auto_point(heap, index, &mut eb2), &eb2)?;
                }
                let mut rsp = SiftF1APgReq::sub(0).i(1, 0).i(2, 3).p(0, index);
                unsafe { call1(2, &mut rsp)? };
                let scoped = !is_conc && !rsp.p[3].is_null();
                if scoped {
                    check_host_st(unsafe { sift_rs_scope_start(index, true, &mut eb2) }, &eb2)?;
                    let mut rps = SiftF1APgReq::sub(1).i(1, 4).b(3, true);
                    unsafe { call1(2, &mut rps)? };
                }
                if unsafe { pg_rel_nblocks(heap)? } == 0 {
                    let mut rzw = SiftF1APgReq::sub(2).i(1, 3).p(0, info).b(2, true);
                    unsafe { call1_infallible(2, &mut rzw) };
                }
                let mut rii2 = SiftF1APgReq::sub(2).i(1, 3).p(0, info);
                unsafe { call1_infallible(2, &mut rii2) };
                let env = unsafe { build_env_info() };
                c.b[1] = chosen;
                c.b[2] = scoped;
                c.b[3] = is_conc;
                c.u[0] = u64::from(env.journal_empty);
                c.i[0] = i64::from(rii2.i32s[2]);
            }
            1 => {
                c.p[3] = unsafe { sift_colp_build_impl(c.p[0], c.p[1], c.p[2])? };
            }
            2 => {
                c.p[4] = unsafe { serial_build(c.p[0], c.p[1], c.p[2], c.p[3].cast())? };
            }
            3 => {
                let (heap, index) = (c.p[0], c.p[1]);
                let mut eb2 = SiftErrBuf::zeroed();
                if c.b[0] {
                    let mut rpop = SiftF1APgReq::sub(1).i(1, 4);
                    unsafe { call1(2, &mut rpop)? };
                }
                unsafe { pg_test_phase_wait(SIFT_TEST_PHASE_COL_TAIL)? };
                let mut rsp = SiftF1APgReq::sub(0).i(1, 0).i(2, 3).p(0, index);
                unsafe { call1(2, &mut rsp)? };
                let has_scopes = !rsp.p[3].is_null();
                if c.b[1] && has_scopes {
                    check_host_st(
                        unsafe {
                            sift_rs_scope_resolve(heap, index, true, SIFT_JOURNAL_EMPTY, &mut eb2)
                        },
                        &eb2,
                    )?;
                }
                if unsafe { sift_col_track_on(index) } {
                    check_host_st(unsafe { sift_rs_col_log_create(index, &mut eb2) }, &eb2)?;
                    check_host_st(
                        unsafe { sift_rs_col_track_install(heap, index, c.b[1], &mut eb2) },
                        &eb2,
                    )?;
                    unsafe { conn_build_impl(heap, index)? };
                } else {
                    let mut rrec = SiftF1APgReq::sub(0).i(1, 1).i(2, 7).p(0, index);
                    unsafe { call1(2, &mut rrec)? };
                }
                check_host_st(
                    unsafe { sift_rs_conn_lifecycle(1, heap, index, &mut eb2) },
                    &eb2,
                )?;
                check_host_st(
                    unsafe { sift_rs_scope_start(index, c.b[1], &mut eb2) },
                    &eb2,
                )?;
                if has_scopes {
                    check_host_st(
                        unsafe { sift_rs_scope_floor_after_build(index, &mut eb2) },
                        &eb2,
                    )?;
                }
                if c.b[2] {
                    check_host_st(
                        unsafe { sift_rs_col_auto_keys_report(index, &mut eb2) },
                        &eb2,
                    )?;
                }
                check_host_st(
                    unsafe {
                        sift_rs_col_choices_say(heap, index, c.i[0] as c_int, true, &mut eb2)
                    },
                    &eb2,
                )?;
                #[cfg(feature = "testing")]
                {
                    let mut rh = SiftF1APgReq::sub(2).i(1, 5).p(0, heap);
                    unsafe { call1_infallible(2, &mut rh) };
                    crate::r3_f1_bm_ffi::build::sift_test_col_build_table_buffers
                        .store((rh.i64s[0] - c.i[1]) as i32, Ordering::Relaxed);
                }
            }
            _ => {}
        }
        Ok(())
    })();
    status_from_res(res, eb)
}
