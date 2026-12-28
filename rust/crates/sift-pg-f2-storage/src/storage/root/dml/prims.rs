use core::ffi::{c_int, c_void};
#[cfg(feature = "testing")]
use sift_pg_base::pg::frame::global as pg_global;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::probe_write::{PendDelRecC, ProbeDeadHitC};

use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::compact::runner::vac::maint_api::sift_maint_step_spent;
use crate::f2::storage::root::dml::heap_probe::DeadBatchFn;

pub(super) unsafe fn sift_f2s3_hp_vm_contains(vm_ptr: *const c_void, blk: u32) -> bool {
    unsafe {
        let ds = &*vm_ptr.cast::<crate::f2::storage::compact::vacuum_vm::CVmDirtySet>();
        ds.all_dirty
            || blk >= ds.nheap_blocks
            || (*ds.blocks.add((blk / 64) as usize) & (1u64 << (blk % 64))) != 0
    }
}

pub(super) fn sift_f2s3_wr_step_spent(budget: u64) -> bool {
    sift_maint_step_spent(budget)
}

pub(super) unsafe fn sift_f2s3_wr_part_heads_try(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    l0_out: &mut u32,
    pd_out: &mut u32,
    slab_rows_out: &mut u64,
    want_rows: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(false);
            crate::f2::manifest::mf::rt_tail::part_tail_read_inner(rel, &*e.cast(), &mut tv)?;
            *l0_out = tv.l0_head;
            *pd_out = if want_rows {
                sift_abi::pg::INVALID_BLOCK_NUMBER
            } else {
                tv.pd_head
            };
            let mut rows = 0u64;
            if want_rows && tv.l0_head != sift_abi::pg::INVALID_BLOCK_NUMBER {
                crate::f2::storage::l0::ops::slab::sift_r3_l0_slab_rows(
                    rel,
                    (*e).part_id,
                    tv.l0_head,
                    &mut rows,
                )?;
            }
            *slab_rows_out = rows;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_wr_settle_entry_try(
    rel: *mut HostRel,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    e: *const CSiftPartitionEntry,
    action: c_int,
    changed_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let changed = if action == 0 {
                let mut ok = false;
                crate::f2::storage::l0::ops::slab_flush::sift_r3_l0_slab_flush_at(
                    rel,
                    (*e).part_id,
                    (*e).key_lo.as_ptr(),
                    spec,
                    sift_abi::pg::INVALID_BLOCK_NUMBER,
                    &mut ok,
                )?;
                ok
            } else if action == 1 {
                let mut n = 0;
                {
                    crate::f2::storage::l0::del::sift_r3_del_bulk_try(
                        crate::storage::l0::del::delete::SiftR3DelBulkRangeArgs {
                            rel,
                            part_id: (*e).part_id,
                            key_lo: (*e).key_lo.as_ptr(),
                            key_hi: core::ptr::null(),
                            recs_in: core::ptr::null(),
                            n_in: 0,
                            fold: true,
                            spec,
                            out_resolved: &mut n,
                        },
                    )
                }?;
                n > 0
            } else {
                let mut total = 0;
                crate::f2::storage::l0::delvec::dv_delta_exports::sift_r3_dv_consolidate(
                    rel,
                    (*e).part_id,
                    (*e).key_lo.as_ptr(),
                    &mut total,
                )?;
                total > 0
            };
            *changed_out = changed;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_wr_apply_del_bulk_try(
    rel: *mut HostRel,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    stats: *mut c_void,
    e: *const CSiftPartitionEntry,
    recs: *const PendDelRecC,
    nrecs: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = 0;
        let st = crate::guard::run_ffi(err, || {
            crate::f2::storage::l0::del::sift_r3_del_bulk_try(
                crate::storage::l0::del::delete::SiftR3DelBulkRangeArgs {
                    rel,
                    part_id: (*e).part_id,
                    key_lo: (*e).key_lo.as_ptr(),
                    key_hi: core::ptr::null(),
                    recs_in: recs.cast(),
                    n_in: nrecs,
                    fold: false,
                    spec,
                    out_resolved: &mut r,
                },
            )
        });
        if st == SiftStatus::Ok && !stats.is_null() {
            let st_p =
                stats.cast::<crate::storage::root::dml::write_host::CIndexBulkDeleteResult>();
            (*st_p).tuples_removed += f64::from(r);
            (*st_p).num_index_tuples -= f64::from(r);
        }
        st
    }
}

pub(super) struct SiftF2s3WrProbeIndexPartsTryArgs<'a0> {
    pub(super) rel: *mut HostRel,
    pub(super) heap: *mut HostRel,
    pub(super) stats: *mut c_void,
    pub(super) callback: *const c_void,
    pub(super) callback_state: *mut c_void,
    pub(super) validate: bool,
    pub(super) probe_all: bool,
    pub(super) err: &'a0 mut SiftErrBuf,
}
pub(super) unsafe fn sift_f2s3_wr_probe_index_parts_try(
    SiftF2s3WrProbeIndexPartsTryArgs {
        rel,
        heap,
        stats,
        callback,
        callback_state,
        validate,
        probe_all,
        err,
    }: SiftF2s3WrProbeIndexPartsTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::storage::root::dml::write_host::wr_probe_index_parts_rs(
                rel,
                heap,
                stats,
                callback,
                callback_state,
                validate,
                probe_all,
            )
        })
    }
}

pub(super) use crate::storage::root::dml::write_host::wr_ambulkdelete_rs as sift_f2s3_wr_ambulkdelete_try;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_test_stats_sql_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    which: c_int,
    reset: bool,
) -> usize {
    unsafe {
        pg_global::call_out(0usize, |out, eb| {
            crate::guard::run_ffi(eb, || {
                use crate::f2::storage::root::maint::sql::{F2eField, emit_fields};
                let mut a = [0i64; 8];
                let n = if which == 0 {
                    crate::storage::root::dml::heap_probe::sift_f2s3_probe_stats_rs(
                        reset,
                        a.as_mut_ptr().cast(),
                    );
                    8
                } else {
                    crate::storage::root::dml::write::sift_f2s3_vac_stats_rs(
                        reset,
                        a.as_mut_ptr().cast(),
                    );
                    7
                };
                let mut fs = [F2eField::default(); 8];
                for i in 0..n {
                    fs[i] = F2eField::i64(a[i]);
                }
                *out = emit_fields(fcinfo, core::ptr::null_mut(), &fs[..n])?;
                Ok(())
            })
        })
    }
}

unsafe extern "C" {
    pub(super) fn sift_f2s3_hp_begin_try(
        heap: *mut HostRel,
        skip_visible: bool,
        sift_table_out: *mut bool,
        oldest_out: *mut u32,
        vm_ptr_out: *mut *mut c_void,
        vm_heap_blocks_out: *mut u32,
        vm_nheap_blocks_out: *mut u32,
        ordered_out: *mut *mut c_void,
        max_entries_out: *mut usize,
        max_packed_out: *mut usize,
        hit_max_out: *mut usize,
        vm_pages_start_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_hp_end(
        vm_ptr: *mut c_void,
        ordered: *mut c_void,
        vm_pages_start: u64,
        heap_pages: u64,
        batches: u64,
        freed_extra: usize,
        vm_pages_out: *mut u64,
    );
    pub(super) fn sift_f2s3_hp_tuplesort_put_try(
        ordered: *mut c_void,
        val: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_tuplesort_perform"]
    pub(super) fn sift_f2s3_hp_tuplesort_sort_try(
        ordered: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_hp_tuplesort_reset_try(
        ordered: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_hp_tuplesort_next_try(
        ordered: *mut c_void,
        has_out: *mut bool,
        val_out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_hp_vm_check_try(
        heap: *mut HostRel,
        blk: u32,
        vm_buf_inout: *mut c_int,
        visible_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_hp_release_buf(buf: c_int);
    pub(super) fn sift_f2s3_hp_ended_try(
        heap: *mut HostRel,
        tid: u64,
        xmin_out: *mut u32,
        cmin_out: *mut u32,
        del_out: *mut PendDelRecC,
        ended_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_hp_row_gone_try(
        heap: *mut HostRel,
        oldest: u32,
        tid: u64,
        rec_out: *mut PendDelRecC,
        gone_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_hp_build_gate_21_try(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s3_hp_apply_batch_try(
        apply: DeadBatchFn,
        arg: *mut c_void,
        hits: *const ProbeDeadHitC,
        nhits: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_wr_aminsert_try(
        index: *mut HostRel,
        values: *mut c_void,
        isnull: *mut bool,
        heap_tid: *mut c_void,
        heap: *mut HostRel,
        check_unique: c_int,
        index_unchanged: bool,
        index_info: *mut c_void,
        ret_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_wr_overlay_rows(part_rows: u64) -> u64;
    pub(super) fn sift_f2s3_wr_amvacuumcleanup_try(
        info: *mut c_void,
        stats: *mut c_void,
        res_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
