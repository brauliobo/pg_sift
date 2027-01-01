use crate::abi::pg_req::ERRCODE_FEATURE_NOT_SUPPORTED;
use crate::build::choices::sift_rs_col_choices_say;
#[cfg(feature = "testing")]
use crate::build::pg::choices_par::peak_begin;
use crate::build::pg::ops::{
    SIFT_JOURNAL_DEFER, SIFT_JOURNAL_EMPTY, SIFT_JOURNAL_PLAIN, SIFT_TEST_PHASE_COL_TAIL, build_env_info,
    pg_rel_nblocks, pg_test_phase_wait,
};
use crate::col::scope::decl::sift_rs_scope_resolve;
use crate::col::scope::journal::sift_rs_scope_start;
use crate::common::check_host_st;
use crate::conn::driver::{sift_rs_conn_auto, sift_rs_conn_lifecycle};
use crate::conn::pg::cpg::conn_build_impl;
use crate::keycols::cube::{
    sift_rs_col_auto_arrlen, sift_rs_col_auto_cube, sift_rs_col_auto_paths, sift_rs_col_auto_rows,
};
use crate::keycols::point_auto::{sift_rs_col_auto_gorder, sift_rs_col_auto_point};
use crate::keycols::report::sift_rs_col_auto_keys_report;
use crate::keycols::sift_rs_col_auto_keys;
use crate::leaf::pg;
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
use core::ffi::c_int;

#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
#[derive(Default)]
pub(crate) struct F1IndexBuild {
    pub(crate) heap_only: bool,
    pub(crate) journal_empty: bool,
    pub(crate) parallel_workers: c_int,
    chosen: bool,
    scoped: bool,
    concurrent: bool,
    #[cfg(feature = "testing")]
    initial_buffers: i64,
}
impl F1IndexBuild {
    pub(crate) unsafe fn prepare(
        &mut self,
        heap: &HostRel,
        index: &HostRel,
        info: &sift_abi::PgIndexInfo,
    ) -> Result<(), SiftError> {
        let im = unsafe { rel_meta_info(index)? };
        let rh = unsafe { pg::get_heapam_table_am_routine(heap.as_ptr()) };
        #[cfg(feature = "testing")]
        {
            self.initial_buffers = rh.0;
        }
        let mut eb2 = SiftErrBuf::default();
        self.heap_only = sift_rs_cwbuf_pending()? == Some(im.oid);
        unsafe {
            sift_cwbuf_discard(im.oid);
            check_host_st(sift_rs_cwbuf_arena_forget(im.oid, &mut eb2), &eb2)?;
            sift_cwbuf_batches_forget({
                let _h: *const sift_abi::HostRel = index.as_ptr();
                _h.as_ref()
            });
            sift_cwbuf_lookup_forget({
                let _h: *const sift_abi::HostRel = index.as_ptr();
                _h.as_ref()
            });
        }
        if !rh.1 {
            return pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                "sift_col indexes require a heap table",
                None,
                Some("Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT."),
            );
        }
        unsafe { pg::list_lookup_format1(index.as_ptr().cast()) }?;
        let rii = unsafe { pg::ii_broken_hot_chain(info.as_ptr(), false, false) };
        let is_conc = rii.0;
        unsafe {
            sift_rs_conn_auto(heap, index)?;
            sift_rs_conn_route_check_parents(heap.as_ptr(), index.as_ptr(), 1)?;
            sift_rs_conn_lifecycle(heap, index, false)?;
            sift_rs_scope_resolve(heap, index, false, if is_conc { SIFT_JOURNAL_DEFER } else { SIFT_JOURNAL_PLAIN })?;
            sift_rs_scope_precheck(
                {
                    let _h: *const sift_abi::HostRel = heap.as_ptr();
                    _h.as_ref()
                },
                {
                    let _h: *const sift_abi::HostRel = index.as_ptr();
                    _h.as_ref()
                },
            )?;
        }
        #[cfg(feature = "testing")]
        {
            crate::build::SIFT_TEST_COL_MERGE_SLICES.store(0, Ordering::Relaxed);
            peak_begin();
        }
        let chosen;
        unsafe {
            sift_rs_col_auto_arrlen(index)?;
            sift_rs_col_auto_paths(heap, index, None)?;
            sift_rs_col_auto_cube(heap, index)?;
            sift_rs_col_auto_rows(heap, index)?;
            chosen = sift_rs_col_auto_keys(heap, index)?;
            sift_rs_col_auto_gorder(heap, index, true)?;
            row_key_prepare_impl(heap, index)?;
            sift_rs_col_track_check(
                {
                    let _h: *const sift_abi::HostRel = heap.as_ptr();
                    _h.as_ref()
                },
                {
                    let _h: *const sift_abi::HostRel = index.as_ptr();
                    _h.as_ref()
                },
            )?;
            sift_rs_col_auto_point(heap, index)?;
        }
        let rsp = unsafe { pg::scan_scope_specs(index.as_ptr()) }?;
        let scoped = !is_conc && !rsp.is_null();
        if scoped {
            unsafe { sift_rs_scope_start(index, true) }?;
            unsafe { pg::push_latest() }?;
        }
        if pg_rel_nblocks(heap)? == 0 {
            let _ = unsafe { pg::ii_broken_hot_chain(info.as_ptr(), true, false) };
        }
        let rii2 = unsafe { pg::ii_broken_hot_chain(info.as_ptr(), false, false) };
        let env = build_env_info();
        self.chosen = chosen;
        self.scoped = scoped;
        self.concurrent = is_conc;
        self.journal_empty = env.journal_empty;
        self.parallel_workers = rii2.2;
        Ok(())
    }
    pub(crate) unsafe fn finish(self, heap: &HostRel, index: &HostRel, choices: c_int) -> Result<(), SiftError> {
        let mut eb2 = SiftErrBuf::default();
        if self.scoped {
            unsafe { pg::pop_snapshot() }?;
        }
        pg_test_phase_wait(SIFT_TEST_PHASE_COL_TAIL)?;
        let rsp = unsafe { pg::scan_scope_specs(index.as_ptr()) }?;
        let has_scopes = !rsp.is_null();
        if self.concurrent && has_scopes {
            unsafe { sift_rs_scope_resolve(heap, index, true, SIFT_JOURNAL_EMPTY) }?;
        }
        if unsafe { sift_col_track_on(index.as_ptr()) } {
            unsafe {
                check_host_st(sift_rs_col_log_create(index, &mut eb2), &eb2)?;
                sift_rs_col_track_install(
                    {
                        let _h: *const sift_abi::HostRel = heap.as_ptr();
                        _h.as_ref()
                    },
                    {
                        let _h: *const sift_abi::HostRel = index.as_ptr();
                        _h.as_ref()
                    },
                    self.concurrent,
                )?;
                conn_build_impl(heap, index)?;
            }
        } else {
            unsafe {
                sift_pg_base::pg::pg_try_call(|| sift_pg_col::am::connection_api::sift_col_track_reconcile(index))
            }?;
        }
        sift_rs_conn_lifecycle(heap, index, true)?;
        unsafe { sift_rs_scope_start(index, self.concurrent) }?;
        if has_scopes {
            unsafe { sift_rs_scope_floor_after_build(&*index.as_ptr()) }?;
        }
        if self.chosen {
            unsafe { sift_rs_col_auto_keys_report(index) }?;
        }
        sift_rs_col_choices_say(Some(heap), index, choices)?;
        #[cfg(feature = "testing")]
        {
            let rh = unsafe { pg::get_heapam_table_am_routine(heap.as_ptr()) };
            crate::build::SIFT_TEST_COL_BUILD_TABLE_BUFFERS
                .store((rh.0 - self.initial_buffers) as i32, Ordering::Relaxed);
        }
        Ok(())
    }
}
