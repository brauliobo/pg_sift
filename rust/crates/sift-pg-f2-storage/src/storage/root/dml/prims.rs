use crate::f2::storage::l0::ops::shard_dir::walk::slab_rows;
use crate::f2::storage::l0::ops::slab_flush::flush_slab;
use core::ffi::c_int;
#[cfg(feature = "testing")]
use sift_pg_base::pg::frame::global as pg_global;

use sift_abi::HostRel;
use sift_f2_part::probe_write::PendDelRecC;
use sift_host::SiftError;

use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use sift_pg_sys::pg::Tuplesortstate;
pub(super) fn sift_f2s3_hp_vm_contains(ds: &crate::f2::storage::compact::vacuum_vm::CVmDirtySet, blk: u32) -> bool {
    ds.all_dirty
        || blk >= ds.nheap_blocks
        || unsafe {
            let words = sift_pg_base::guard::opt_slice(ds.blocks, ds.nheap_blocks.div_ceil(64) as usize);
            (words[(blk / 64) as usize] & (1u64 << (blk % 64))) != 0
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
pub fn test_stats_sql(fcinfo: &sift_abi::HostCallInfo, which: c_int, reset: bool) -> Result<u64, SiftError> {
    use crate::f2::storage::root::maint::sql::{F2eField, emit_fields};
    let datum = if which == 0 {
        let fields = super::heap_probe::sift_f2s3_probe_stats_rs(reset).map(F2eField::i64);
        emit_fields(fcinfo, false, &fields)?
    } else {
        let fields = super::write::sift_f2s3_vac_stats_rs(reset).map(F2eField::i64);
        emit_fields(fcinfo, false, &fields)?
    };
    Ok(datum as u64)
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s3_test_stats_sql_rs(fcinfo: &sift_abi::HostCallInfo, which: c_int, reset: bool) -> usize {
    pg_global::result_out(0usize, |out| {
        *out = test_stats_sql(fcinfo, which, reset)? as usize;
        Ok(())
    })
}
pub(super) use crate::buf_page_pg::write::{
    sift_f2s3_hp_begin_try, sift_f2s3_hp_build_gate_21_try, sift_f2s3_hp_end, sift_f2s3_hp_ended_try,
    sift_f2s3_hp_row_gone_try, sift_f2s3_hp_tuplesort_next_try, sift_f2s3_hp_tuplesort_put_try,
    sift_f2s3_hp_vm_check_try, sift_f2s3_wr_aminsert_try, sift_f2s3_wr_amvacuumcleanup_try, sift_f2s3_wr_overlay_rows,
};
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
unsafe extern "C" {
    fn tuplesort_reset(state: *mut Tuplesortstate);
}
sift_pg_base::pg_try_status_fns! {
    pub(super) sift_f2s3_hp_tuplesort_reset_try(ordered: *mut Tuplesortstate) => tuplesort_reset(ordered);
    pub(super) sift_f2s3_hp_tuplesort_sort_try(ordered: *mut Tuplesortstate) => sift_pg_sys::pg::tuplesort_performsort(ordered);
}
