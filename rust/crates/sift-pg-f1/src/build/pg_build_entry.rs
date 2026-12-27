//! `bld_op` driver entrypoint.

use crate::leaf::pg;
use core::ffi::c_int;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::abi::pg_req::ERRCODE_FEATURE_NOT_SUPPORTED;

use crate::build::choices::sift_rs_col_choices_say;
use crate::build::pg_build_ops::{
    SIFT_JOURNAL_DEFER, SIFT_JOURNAL_EMPTY, SIFT_JOURNAL_PLAIN, SIFT_TEST_PHASE_COL_TAIL,
    build_env_info, pg_rel_nblocks, pg_test_phase_wait,
};
use crate::build::pg_build_run::serial_build;
#[cfg(feature = "testing")]
use crate::build::pg_choices_par::r3_peak_begin;
use crate::build::pg_choices_par::sift_colp_build_impl;
use crate::col::pg_prim::CpgCall;
use crate::col::scope::decl::sift_rs_scope_resolve;
use crate::col::scope::journal::sift_rs_scope_start;
use crate::common::check_host_st;
use crate::conn::conn_driver::{sift_rs_conn_auto, sift_rs_conn_lifecycle};
use crate::conn::pg_conn_cpg::conn_build_impl;
use crate::keycols::cube::{
    sift_rs_col_auto_arrlen, sift_rs_col_auto_cube, sift_rs_col_auto_paths, sift_rs_col_auto_rows,
};
use crate::keycols::point_auto::{sift_rs_col_auto_gorder, sift_rs_col_auto_point};
use crate::keycols::report::sift_rs_col_auto_keys_report;
use crate::keycols::sift_rs_col_auto_keys;
use crate::root::pg_callbacks::{pg_error, rel_meta_info};
use crate::root::rowkey::{row_key_prepare_impl, sift_col_track_on};
use crate::root::tomblog::sift_rs_col_log_create;
use crate::scope::floor_sample::{sift_rs_scope_floor_after_build, sift_rs_scope_precheck};
use crate::table::col_am::conn::sift_rs_conn_route_check_parents;
use crate::track::track::{sift_rs_col_track_check, sift_rs_col_track_install};
use crate::wbuf::arena::ops::sift_rs_cwbuf_arena_forget;
use crate::wbuf::batches::cache::sift_cwbuf_batches_forget;
use crate::wbuf::lookup::sift_cwbuf_lookup_forget;
use crate::wbuf::pending::{sift_cwbuf_discard, sift_rs_cwbuf_pending};

pub(super) unsafe fn bld_op(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    match op {
        0 => {
            let (heap, index, info) = (c.p[0], c.p[1], c.p[2]);
            let im = unsafe { rel_meta_info(index)? };
            let rh = unsafe { pg::get_heapam_table_am_routine(heap) };
            #[cfg(feature = "testing")]
            {
                c.i[1] = rh.0;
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
            if !rh.1 {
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

            unsafe { pg::list_lookup_format1(index) }?;
            let rii = unsafe { pg::ii_broken_hot_chain(info, false, false) };
            let is_conc = rii.0;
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
                crate::build::sift_test_col_merge_slices.store(0, Ordering::Relaxed);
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
            let rsp = unsafe { pg::scan_scope_specs(index) }?;
            let scoped = !is_conc && !rsp.is_null();
            if scoped {
                check_host_st(unsafe { sift_rs_scope_start(index, true, &mut eb2) }, &eb2)?;

                unsafe { pg::push_latest() }?;
            }
            if unsafe { pg_rel_nblocks(heap)? } == 0 {
                let _ = unsafe { pg::ii_broken_hot_chain(info, true, false) };
            }
            let rii2 = unsafe { pg::ii_broken_hot_chain(info, false, false) };
            let env = unsafe { build_env_info() };
            c.b[1] = chosen;
            c.b[2] = scoped;
            c.b[3] = is_conc;
            c.u[0] = u64::from(env.journal_empty);
            c.i[0] = i64::from(rii2.2);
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
                unsafe { pg::pop_snapshot() }?;
            }
            unsafe { pg_test_phase_wait(SIFT_TEST_PHASE_COL_TAIL)? };
            let rsp = unsafe { pg::scan_scope_specs(index) }?;
            let has_scopes = !rsp.is_null();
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
                unsafe { pg::col_track_reconcile(index) }?;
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
                unsafe { sift_rs_col_choices_say(heap, index, c.i[0] as c_int, true, &mut eb2) },
                &eb2,
            )?;
            #[cfg(feature = "testing")]
            {
                let rh = unsafe { pg::get_heapam_table_am_routine(heap) };
                crate::build::sift_test_col_build_table_buffers
                    .store((rh.0 - c.i[1]) as i32, Ordering::Relaxed);
            }
        }
        _ => {}
    }
    Ok(())
}
