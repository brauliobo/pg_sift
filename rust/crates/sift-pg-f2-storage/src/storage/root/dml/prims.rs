use crate::f2::storage::l0::ops::shard_dir::walk::slab_rows;
use crate::f2::storage::l0::ops::slab_flush::flush_slab;
use core::ffi::c_int;
#[cfg(feature = "testing")]
use sift_pg_base::pg::frame::global as pg_global;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::probe_write::PendDelRecC;
use sift_host::SiftError;

use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use sift_abi::handles::SiftVmDirtySet;
use sift_pg_sys::pg::{IndexBulkDeleteResult, IndexVacuumInfo, Tuplesortstate};
pub(super) fn sift_f2s3_hp_vm_contains(
    ds: &crate::f2::storage::compact::vacuum_vm::CVmDirtySet,
    blk: u32,
) -> bool {
    unsafe {
        ds.all_dirty || blk >= ds.nheap_blocks || (*ds.blocks.add((blk / 64) as usize) & (1u64 << (blk % 64))) != 0
    }
}
pub(super) fn sift_f2s3_wr_step_spent(budget: u64) -> bool {
    (crate::host::bindings().maint.sift_maint_step_spent)(budget)
}
pub(super) fn sift_f2s3_wr_part_heads_try(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    want_rows: bool,
) -> Result<(u32, u32, u64), SiftError> {
    unsafe {
        let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(false);
        crate::f2::manifest::mf::rt_tail::part_tail_read_inner(rel, &*core::ptr::from_ref(e).cast(), &mut tv)?;
        let l0 = tv.l0_head;
        let pd = if want_rows { sift_abi::pg::INVALID_BLOCK_NUMBER } else { tv.pd_head };
        let mut rows = 0u64;
        if want_rows && tv.l0_head != sift_abi::pg::INVALID_BLOCK_NUMBER {
            rows = slab_rows(rel, e.part_id as u32, tv.l0_head)?;
        }
        Ok((l0, pd, rows))
    }
}
pub(super) fn sift_f2s3_wr_settle_entry_try(
    rel: &HostRel,
    spec: &sift_pg_base::abi::CSiftPartSpec,
    e: &CSiftPartitionEntry,
    action: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        if action == 0 {
            let key_lo = &*(&raw const e.key_lo).cast();
            flush_slab(rel, e.part_id, key_lo, spec, sift_abi::pg::INVALID_BLOCK_NUMBER)
        } else if action == 1 {
            let n = crate::storage::l0::del::bulk_orch::del_bulk_range_orch(
                rel,
                e.part_id,
                &e.key_lo,
                None,
                &[],
                true,
                Some(spec),
            )?;
            Ok(n > 0)
        } else {
            let total = crate::storage::l0::delvec::sift_r3_dv_consolidate_try(rel, e.part_id, &e.key_lo)?;
            Ok(total > 0)
        }
    }
}
pub(super) fn sift_f2s3_wr_apply_del_bulk_try(
    rel: &HostRel,
    spec: &sift_pg_base::abi::CSiftPartSpec,
    stats: super::write_host::VacCounts<'_>,
    e: &CSiftPartitionEntry,
    recs: &[PendDelRecC],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let r = crate::storage::l0::del::bulk_orch::del_bulk_range_orch(
            rel,
            e.part_id,
            &e.key_lo,
            None,
            sift_pg_base::guard::opt_slice(recs.as_ptr().cast(), recs.len()),
            false,
            Some(spec),
        )?;
        stats.remove(r);
        Ok(())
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
                if which == 0 {
                    let fields = super::heap_probe::sift_f2s3_probe_stats_rs(reset).map(F2eField::i64);
                    *out = emit_fields(&*fcinfo, false, &fields)?;
                } else {
                    let fields = super::write::sift_f2s3_vac_stats_rs(reset).map(F2eField::i64);
                    *out = emit_fields(&*fcinfo, false, &fields)?;
                }
                Ok(())
            })
        })
    }
}
sift_pg_base::pg_extern! {
    pub(super) fn sift_f2s3_hp_end(vm_ptr: *mut SiftVmDirtySet, ordered: *mut Tuplesortstate, vm_pages_start: u64, heap_pages: u64, batches: u64, freed_extra: usize, vm_pages_out: *mut u64);
    pub(super) fn sift_f2s3_wr_overlay_rows(part_rows: u64) -> u64;
}
pub(super) struct PinnedBuf(c_int);
impl PinnedBuf {
    pub(super) const fn invalid() -> Self {
        Self(sift_abi::pg::INVALID_BUFFER)
    }
    pub(super) fn raw(&self) -> c_int {
        self.0
    }
    pub(super) fn raw_mut(&mut self) -> &mut c_int {
        &mut self.0
    }
    pub(super) fn set(&mut self, buf: c_int) {
        self.0 = buf;
    }
}
impl Drop for PinnedBuf {
    fn drop(&mut self) {
        if self.0 != sift_abi::pg::INVALID_BUFFER {
            unsafe { sift_pg_sys::pg::ReleaseBuffer(self.0) };
            self.0 = sift_abi::pg::INVALID_BUFFER;
        }
    }
}
sift_pg_base::pg_status! {
    pub(super) fn sift_f2s3_hp_begin_try(heap: *mut HostRel, skip_visible: bool, sift_table_out: *mut bool, oldest_out: *mut u32, vm_ptr_out: *mut *mut SiftVmDirtySet, vm_heap_blocks_out: *mut u32, vm_nheap_blocks_out: *mut u32, ordered_out: *mut *mut Tuplesortstate, max_entries_out: *mut usize, max_packed_out: *mut usize, hit_max_out: *mut usize, vm_pages_start_out: *mut u64);
    pub(super) fn sift_f2s3_hp_tuplesort_put_try(ordered: *mut Tuplesortstate, val: i64);
    #[link_name = "sift_pg_tuplesort_perform"]
    pub(super) fn sift_f2s3_hp_tuplesort_sort_try(ordered: *mut Tuplesortstate);
    pub(super) fn sift_f2s3_hp_tuplesort_next_try(ordered: *mut Tuplesortstate, has_out: *mut bool, val_out: *mut i64);
    pub(super) fn sift_f2s3_hp_vm_check_try(heap: *mut HostRel, blk: u32, vm_buf_inout: *mut c_int, visible_out: *mut bool);
    pub(super) fn sift_f2s3_hp_ended_try(heap: *mut HostRel, tid: u64, xmin_out: *mut u32, cmin_out: *mut u32, del_out: *mut PendDelRecC, ended_out: *mut bool);
    pub(super) fn sift_f2s3_hp_row_gone_try(heap: *mut HostRel, oldest: u32, tid: u64, rec_out: *mut PendDelRecC, gone_out: *mut bool);
    pub(super) fn sift_f2s3_hp_build_gate_21_try();

    pub(super) fn sift_f2s3_wr_aminsert_try(index: *mut HostRel, values: *mut u64, isnull: *mut bool, heap_tid: *mut sift_abi::ffi::CItemPointerData, heap: *mut HostRel, check_unique: c_int, index_unchanged: bool, index_info: *mut sift_abi::PgIndexInfo, ret_out: *mut bool);
    pub(super) fn sift_f2s3_wr_amvacuumcleanup_try(info: *mut IndexVacuumInfo, stats: *mut IndexBulkDeleteResult, res_out: *mut *mut IndexBulkDeleteResult);
}
unsafe extern "C" {
    fn tuplesort_reset(state: *mut Tuplesortstate);
}
sift_pg_base::pg_try_status_fns! {
    pub(super) sift_f2s3_hp_tuplesort_reset_try(ordered: *mut Tuplesortstate) => tuplesort_reset(ordered);
}
