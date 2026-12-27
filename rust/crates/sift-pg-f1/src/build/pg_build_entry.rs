use crate::leaf::pg;
use core::ffi::c_int;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use core::ffi::c_void;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::abi::pg_req::ERRCODE_FEATURE_NOT_SUPPORTED;

use crate::build::choices::sift_rs_col_choices_say;
use crate::build::pg_build_ops::{
    SIFT_JOURNAL_DEFER, SIFT_JOURNAL_EMPTY, SIFT_JOURNAL_PLAIN, SIFT_TEST_PHASE_COL_TAIL,
    build_env_info, pg_rel_nblocks, pg_test_phase_wait,
};

#[cfg(feature = "testing")]
use crate::build::pg_choices_par::peak_begin;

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

#[derive(Default)]
pub(super) struct F1IndexBuild {
    pub(super) heap_only: bool,
    pub(super) journal_empty: bool,
    pub(super) parallel_workers: c_int,
    chosen: bool,
    scoped: bool,
    concurrent: bool,
    #[cfg(feature = "testing")]
    initial_buffers: i64,
}
impl F1IndexBuild {
    pub(super) unsafe fn prepare(
        &mut self,
        heap: *mut HostRel,
        index: *mut HostRel,
        info: *mut c_void,
    ) -> Result<(), SiftError> {
        let im = unsafe { rel_meta_info(index)? };
        let rh = unsafe { pg::get_heapam_table_am_routine(heap) };
        #[cfg(feature = "testing")]
        {
            self.initial_buffers = rh.0;
        }
        let mut buffered = 0u32;
        let mut pend = false;
        let mut eb2 = SiftErrBuf::zeroed();
        unsafe { sift_rs_cwbuf_pending(&mut buffered, &mut pend) }?;
        self.heap_only = pend && buffered == im.oid;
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

        unsafe { pg::list_lookup_format1(index.cast()) }?;
        let rii = unsafe { pg::ii_broken_hot_chain(info, false, false) };
        let is_conc = rii.0;
        unsafe {
            sift_rs_conn_auto(heap, index)?;
            check_host_st(
                sift_rs_conn_route_check_parents(heap, index, 1, &mut eb2),
                &eb2,
            )?;
            sift_rs_conn_lifecycle(0, heap, index)?;
            sift_rs_scope_resolve(
                heap,
                index,
                false,
                if is_conc {
                    SIFT_JOURNAL_DEFER
                } else {
                    SIFT_JOURNAL_PLAIN
                },
            )?;
            sift_rs_scope_precheck(heap, index)?;
        }
        #[cfg(feature = "testing")]
        {
            crate::build::sift_test_col_merge_slices.store(0, Ordering::Relaxed);
            unsafe { peak_begin() };
        }
        let mut chosen = false;
        unsafe {
            sift_rs_col_auto_arrlen(index)?;
            sift_rs_col_auto_paths(heap, index, ptr::null())?;
            sift_rs_col_auto_cube(heap, index)?;
            sift_rs_col_auto_rows(heap, index)?;
            sift_rs_col_auto_keys(heap, index, &mut chosen)?;
            check_host_st(sift_rs_col_auto_gorder(heap, index, true, &mut eb2), &eb2)?;
            row_key_prepare_impl(heap, index)?;
            check_host_st(sift_rs_col_track_check(heap, index, &mut eb2), &eb2)?;
            check_host_st(sift_rs_col_auto_point(heap, index, &mut eb2), &eb2)?;
        }
        let rsp = unsafe { pg::scan_scope_specs(index) }?;
        let scoped = !is_conc && !rsp.is_null();
        if scoped {
            unsafe { sift_rs_scope_start(index, true) }?;

            unsafe { pg::push_latest() }?;
        }
        if unsafe { pg_rel_nblocks(heap)? } == 0 {
            let _ = unsafe { pg::ii_broken_hot_chain(info, true, false) };
        }
        let rii2 = unsafe { pg::ii_broken_hot_chain(info, false, false) };
        let env = unsafe { build_env_info() };

        self.chosen = chosen;
        self.scoped = scoped;
        self.concurrent = is_conc;
        self.journal_empty = env.journal_empty;
        self.parallel_workers = rii2.2;
        Ok(())
    }
    pub(super) unsafe fn finish(
        self,
        heap: *mut HostRel,
        index: *mut HostRel,
        choices: c_int,
    ) -> Result<(), SiftError> {
        let mut eb2 = SiftErrBuf::zeroed();
        if self.scoped {
            unsafe { pg::pop_snapshot() }?;
        }
        unsafe { pg_test_phase_wait(SIFT_TEST_PHASE_COL_TAIL)? };
        let rsp = unsafe { pg::scan_scope_specs(index) }?;
        let has_scopes = !rsp.is_null();
        if self.concurrent && has_scopes {
            unsafe { sift_rs_scope_resolve(heap, index, true, SIFT_JOURNAL_EMPTY) }?;
        }
        if unsafe { sift_col_track_on(index) } {
            check_host_st(unsafe { sift_rs_col_log_create(index, &mut eb2) }, &eb2)?;
            check_host_st(
                unsafe { sift_rs_col_track_install(heap, index, self.concurrent, &mut eb2) },
                &eb2,
            )?;
            unsafe { conn_build_impl(heap, index)? };
        } else {
            unsafe { pg::col_track_reconcile(index.cast()) }?;
        }
        unsafe { sift_rs_conn_lifecycle(1, heap, index) }?;
        unsafe { sift_rs_scope_start(index, self.concurrent) }?;
        if has_scopes {
            unsafe { sift_rs_scope_floor_after_build(index) }?;
        }
        if self.chosen {
            check_host_st(
                unsafe { sift_rs_col_auto_keys_report(index, &mut eb2) },
                &eb2,
            )?;
        }
        unsafe { sift_rs_col_choices_say(heap, index, choices, true) }?;
        #[cfg(feature = "testing")]
        {
            let rh = unsafe { pg::get_heapam_table_am_routine(heap) };
            crate::build::sift_test_col_build_table_buffers
                .store((rh.0 - self.initial_buffers) as i32, Ordering::Relaxed);
        }

        Ok(())
    }
}
