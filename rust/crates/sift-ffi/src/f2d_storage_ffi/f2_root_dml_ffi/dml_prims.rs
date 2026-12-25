//! Thin `F2rCall` opcode wrappers for `f2_root_dml_ffi` (`heap_probe` and `write`).

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::probe_write::{PendDelRecC, ProbeDeadHitC, ProbeEntryC};

use crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry;
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::sift_maint_step_spent;
use crate::f2d_storage_ffi::f2_root_dml_ffi::heap_probe::DeadBatchFn;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;

// ---- heap_probe ops (1..14) ----

pub(super) unsafe fn sift_f2s3_hp_begin_try(
    heap: *mut c_void,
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
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.b[0] = skip_visible;
    let st = unsafe { c.e(1, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *sift_table_out = c.b[1];
            *oldest_out = c.u[0] as u32;
            *vm_ptr_out = c.p[1];
            *vm_heap_blocks_out = c.u[1] as u32;
            *vm_nheap_blocks_out = c.u[2] as u32;
            *ordered_out = c.p[2];
            *max_entries_out = c.u[3] as usize;
            *max_packed_out = c.u[4] as usize;
            *hit_max_out = c.u[5] as usize;
            *vm_pages_start_out = c.i[0] as u64;
        }
    }
    st
}

pub(super) unsafe fn sift_f2s3_hp_end(
    vm_ptr: *mut c_void,
    ordered: *mut c_void,
    vm_pages_start: u64,
    heap_pages: u64,
    batches: u64,
    freed_extra: usize,
    vm_pages_out: *mut u64,
) {
    let mut c = F2rCall::new();
    c.p[0] = vm_ptr;
    c.p[1] = ordered;
    c.u[0] = vm_pages_start;
    c.u[1] = heap_pages;
    c.u[2] = batches;
    c.u[3] = freed_extra as u64;
    unsafe {
        c.e_void(2);
        *vm_pages_out = c.u[4];
    }
}

pub(super) unsafe fn sift_f2s3_hp_vm_contains(vm_ptr: *const c_void, blk: u32) -> bool {
    unsafe {
        let ds = &*vm_ptr.cast::<crate::r3_f2_pc_ffi::vacuum_vm::CVmDirtySet>();
        ds.all_dirty
            || blk >= ds.nheap_blocks
            || (*ds.blocks.add((blk / 64) as usize) & (1u64 << (blk % 64))) != 0
    }
}

pub(super) unsafe fn sift_f2s3_hp_tuplesort_put_try(
    ordered: *mut c_void,
    val: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.i[0] = 0;
    c.p[0] = ordered;
    c.i[1] = val;
    unsafe { c.e(4, err) }
}

pub(super) unsafe fn sift_f2s3_hp_tuplesort_sort_try(
    ordered: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.i[0] = 1;
    c.p[0] = ordered;
    unsafe { c.e(4, err) }
}

pub(super) unsafe fn sift_f2s3_hp_tuplesort_next_try(
    ordered: *mut c_void,
    has_out: *mut bool,
    val_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.i[0] = 2;
    c.p[0] = ordered;
    let st = unsafe { c.e(4, err) };
    unsafe {
        *has_out = c.b[0];
        *val_out = c.i[1];
    }
    st
}

pub(super) unsafe fn sift_f2s3_hp_tuplesort_reset_try(
    ordered: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.i[0] = 3;
    c.p[0] = ordered;
    unsafe { c.e(4, err) }
}

pub(super) unsafe fn sift_f2s3_hp_vm_check_try(
    heap: *mut c_void,
    blk: u32,
    vm_buf_inout: *mut c_int,
    visible_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.u[0] = u64::from(blk);
    c.i[0] = i64::from(unsafe { *vm_buf_inout });
    let st = unsafe { c.e(5, err) };
    unsafe {
        *vm_buf_inout = c.i[0] as c_int;
        *visible_out = c.b[0];
    }
    st
}

pub(super) unsafe fn sift_f2s3_hp_release_buf(buf: c_int) {
    let mut c = F2rCall::new();
    c.i[0] = i64::from(buf);
    unsafe { c.e_void(6) };
}

pub(super) unsafe fn sift_f2s3_hp_ended_try(
    heap: *mut c_void,
    tid: u64,
    xmin_out: *mut u32,
    cmin_out: *mut u32,
    del_out: *mut PendDelRecC,
    ended_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.u[0] = tid;
    c.p[1] = del_out.cast();
    let st = unsafe { c.e(7, err) };
    unsafe {
        *ended_out = c.b[0];
        if c.b[0] {
            *xmin_out = c.u[1] as u32;
            *cmin_out = c.u[2] as u32;
        }
    }
    st
}

pub(super) unsafe fn sift_f2s3_hp_row_gone_try(
    heap: *mut c_void,
    oldest: u32,
    tid: u64,
    rec_out: *mut PendDelRecC,
    gone_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.u[0] = u64::from(oldest);
    c.u[1] = tid;
    c.p[1] = rec_out.cast();
    let st = unsafe { c.e(8, err) };
    unsafe { *gone_out = c.b[0] };
    st
}

pub(super) unsafe fn sift_f2s3_hp_read_sorted_try(
    heap: *mut c_void,
    oldest: u32,
    entries: *const ProbeEntryC,
    n: c_int,
    boundary_in: c_int,
    next_block: u32,
    hit_max: usize,
    apply: DeadBatchFn,
    apply_arg: *mut c_void,
    boundary_out: *mut c_int,
    heap_pages_delta: *mut u64,
    tids_probed_delta: *mut u64,
    dead_found_delta: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.u[0] = u64::from(oldest);
    c.p[1] = entries.cast_mut().cast();
    c.i[0] = i64::from(n);
    c.i[1] = i64::from(boundary_in);
    c.u[1] = u64::from(next_block);
    c.u[2] = hit_max as u64;
    c.p[2] = apply as *mut c_void;
    c.p[3] = apply_arg;
    let st = unsafe { c.e(9, err) };
    unsafe {
        *boundary_out = c.i[2] as c_int;
        *heap_pages_delta = c.u[3];
        *tids_probed_delta = c.u[4];
        *dead_found_delta = c.u[5];
    }
    st
}

pub(super) unsafe fn sift_f2s3_hp_build_gate_21_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = F2rCall::new();
    unsafe { c.e(10, err) }
}

pub(super) unsafe fn sift_f2s3_hp_apply_batch_try(
    apply: DeadBatchFn,
    arg: *mut c_void,
    hits: *const ProbeDeadHitC,
    nhits: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = apply as *mut c_void;
    c.p[1] = arg;
    c.p[2] = hits.cast_mut().cast();
    c.i[0] = i64::from(nhits);
    unsafe { c.e(11, err) }
}

// ---- write ops (20..28) ----

pub(super) unsafe fn sift_f2s3_wr_aminsert_try(
    index: *mut c_void,
    values: *mut c_void,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut c_void,
    check_unique: c_int,
    index_unchanged: bool,
    index_info: *mut c_void,
    ret_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.p[1] = values;
    c.p[2] = isnull.cast();
    c.p[3] = heap_tid;
    c.p[4] = heap;
    c.i[0] = i64::from(check_unique);
    c.b[0] = index_unchanged;
    c.p[5] = index_info;
    let st = unsafe { c.e(20, err) };
    unsafe { *ret_out = c.b[1] };
    st
}

pub(super) unsafe fn sift_f2s3_wr_step_spent(budget: u64) -> bool {
    unsafe { sift_maint_step_spent(budget) }
}

pub(super) unsafe fn sift_f2s3_wr_overlay_rows(part_rows: u64) -> u64 {
    let mut c = F2rCall::new();
    c.u[0] = part_rows;
    unsafe { c.e_void(21) };
    c.u[1]
}

pub(super) unsafe fn sift_f2s3_wr_part_heads_try(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    l0_out: *mut u32,
    pd_out: *mut u32,
    slab_rows_out: *mut u64,
    want_rows: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut tv = crate::f2_fsm_manifest_ffi::CSiftPartTailView::none(false);
            crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner(rel, &*e.cast(), &mut tv)?;
            *l0_out = tv.l0_head;
            *pd_out = if want_rows {
                sift_abi::pg::INVALID_BLOCK_NUMBER
            } else {
                tv.pd_head
            };
            let mut rows = 0u64;
            if want_rows && tv.l0_head != sift_abi::pg::INVALID_BLOCK_NUMBER {
                crate::guard::host_try(|eb| {
                    crate::r3_f2_gp_ffi::l0_ffi::slab::sift_r3_l0_slab_rows(
                        rel,
                        (*e).part_id,
                        tv.l0_head,
                        &mut rows,
                        eb,
                    )
                })?;
            }
            *slab_rows_out = rows;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_wr_settle_entry_try(
    rel: *mut c_void,
    spec: *const c_void,
    e: *const CSiftPartitionEntry,
    action: c_int,
    changed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let changed = if action == 0 {
                let mut ok = false;
                crate::guard::host_try(|eb| {
                    crate::r3_f2_gp_ffi::l0_ffi::slab_flush::sift_r3_l0_slab_flush_at(
                        rel,
                        (*e).part_id,
                        (*e).key_lo.as_ptr(),
                        spec,
                        sift_abi::pg::INVALID_BLOCK_NUMBER,
                        &mut ok,
                        eb,
                    )
                })?;
                ok
            } else if action == 1 {
                let mut n = 0 as c_int;
                crate::guard::host_try(|eb| {
                    crate::r3_f2_gp_ffi::del_ops_ffi::sift_r3_del_bulk_try(
                        rel,
                        (*e).part_id,
                        (*e).key_lo.as_ptr(),
                        core::ptr::null(),
                        core::ptr::null(),
                        0,
                        true,
                        spec,
                        &mut n,
                        eb,
                    )
                })?;
                n > 0
            } else {
                let mut total = 0 as c_int;
                crate::guard::host_try(|eb| {
                    crate::r3_f2_gp_ffi::delvec_ffi::dv_delta_exports::sift_r3_dv_consolidate(
                        rel,
                        (*e).part_id,
                        (*e).key_lo.as_ptr(),
                        &mut total,
                        eb,
                    )
                })?;
                total > 0
            };
            *changed_out = changed;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_wr_apply_del_bulk_try(
    rel: *mut c_void,
    spec: *const c_void,
    stats: *mut c_void,
    e: *const CSiftPartitionEntry,
    recs: *const PendDelRecC,
    nrecs: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = 0 as c_int;
        let st = crate::r3_f2_gp_ffi::del_ops_ffi::sift_r3_del_bulk_try(
            rel,
            (*e).part_id,
            (*e).key_lo.as_ptr(),
            core::ptr::null(),
            recs.cast(),
            nrecs,
            false,
            spec,
            &mut r,
            err,
        );
        if st == SiftStatus::Ok && !stats.is_null() {
            let st_p = stats.cast::<super::write_host::CIndexBulkDeleteResult>();
            (*st_p).tuples_removed += f64::from(r);
            (*st_p).num_index_tuples -= f64::from(r);
        }
        st
    }
}

pub(super) unsafe fn sift_f2s3_wr_probe_index_parts_try(
    rel: *mut c_void,
    heap: *mut c_void,
    stats: *mut c_void,
    callback: *const c_void,
    callback_state: *mut c_void,
    validate: bool,
    probe_all: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::write_host::wr_probe_index_parts_rs(
            rel,
            heap,
            stats,
            callback,
            callback_state,
            validate,
            probe_all,
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_wr_ambulkdelete_try(
    info: *mut c_void,
    stats: *mut c_void,
    callback: *const c_void,
    callback_state: *mut c_void,
    res_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::write_host::wr_ambulkdelete_rs(info, stats, callback, callback_state, res_out, err)
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_test_stats_sql_rs(
    fcinfo: *mut c_void,
    which: c_int,
    reset: bool,
) -> usize {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), 0usize, |out, eb| {
            crate::guard::run_ffi(eb, || {
                use crate::f2d_storage_ffi::f2_root_maint_ffi::maint_sql::{F2eField, emit_fields};
                let mut a = [0i64; 8];
                let n = if which == 0 {
                    super::heap_probe::sift_f2s3_probe_stats_rs(reset, a.as_mut_ptr().cast());
                    8
                } else {
                    super::write::sift_f2s3_vac_stats_rs(reset, a.as_mut_ptr().cast());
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

pub(super) unsafe fn sift_f2s3_wr_amvacuumcleanup_try(
    info: *mut c_void,
    stats: *mut c_void,
    res_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = info;
    c.p[1] = stats;
    let st = unsafe { c.e(27, err) };
    unsafe { *res_out = c.p[2] };
    st
}
