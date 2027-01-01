//! Writes the slab of a partition as a part, and keeps what the manifest knows of the keys and times of a slab.

use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::rows::batch::Pick;
use sift_f2_l0::staged::PartRange;
use sift_f2_manifest::{BoundBytes, SiftPartitionEntry, l0_bounds_contains};
use sift_host::SiftError;
use sift_pg_base::pg::{HeldHeavyLock, LockMode, PartLock};
use sift_pg_table::rows::new_rows;

use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::manifest::mf::rt_read::lock_part_inner;
use crate::f2::manifest::mf::rt_tail::widen_l0_bounds;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::granule::part::write_abi::SIFT_CELL_INT;
use crate::f2::storage::l0::ops::hot::{lock_range, route};
use crate::f2::storage::l0::ops::pg::heads::{part_of_key, part_tail};
use crate::f2::storage::l0::ops::pg::l0::{after_slab_flush, note_slab_flush, pace_pay, slab_flush_prepare};
use crate::f2::storage::l0::ops::pg::l0_hot_flush::flush_dir;
use crate::f2::storage::l0::ops::shard_dir::walk::SlabKind;
use crate::f2::storage::l0::ops::slab::{read_slab, slab_publish};
use crate::f2::storage::l0::ops::stage::flush_rows::ScratchTopCx;
use crate::f2::storage::l0::ops::{
    CL0Bounds, SIFT_BOUND_BYTES, SIFT_BOUND_TID_MAX, SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_TIME1,
    SIFT_L0B_NONEMPTY, SIZEOF_SIFT_CELL, cell_i, cell_isnull, cell_tag, sift_f2_spec_key_sig, sift_r3_l0_bound_set_tid,
    spec_kinds, spec_ncols, spec_nsort, spec_time_cols,
};

pub unsafe fn sift_l0_bounds_set_keys(b: &mut CL0Bounds, key_sig: u32, lo: *const u8, hi: *const u8) {
    unsafe {
        b.flags |= SIFT_L0B_HAS_KEYS;
        b.key_sig = key_sig;
        sift_pg_base::guard::copy_opt(lo, b.key_lo.as_mut_ptr(), SIFT_BOUND_BYTES);
        sift_pg_base::guard::copy_opt(hi, b.key_hi.as_mut_ptr(), SIFT_BOUND_BYTES);
        sift_r3_l0_bound_set_tid(b.key_lo.as_mut_ptr(), 0);
        sift_r3_l0_bound_set_tid(b.key_hi.as_mut_ptr(), SIFT_BOUND_TID_MAX);
    }
}
pub unsafe fn sift_l0_bounds_empty_known(spec: *const sift_pg_base::abi::CSiftPartSpec) -> CL0Bounds {
    let mut b = CL0Bounds::ZERO;
    if spec.is_null() {
        return b;
    }
    if spec_nsort(spec) > 0 {
        b.flags |= SIFT_L0B_HAS_KEYS;
        b.key_sig = unsafe { sift_f2_spec_key_sig(spec) };
    }
    let tc = spec_time_cols(spec);
    for (s, bit) in [(0usize, SIFT_L0B_HAS_TIME0), (1usize, SIFT_L0B_HAS_TIME1)] {
        if tc[s] > 0 {
            b.flags |= bit;
            b.time_min[s] = i64::MAX;
            b.time_max[s] = i64::MIN;
        }
    }
    b
}
pub unsafe fn sift_l0_bounds_from_cells(
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    key: *const u8,
    cells: *const u8,
) -> CL0Bounds {
    unsafe {
        let mut b = CL0Bounds::ZERO;
        if spec.is_null() || cells.is_null() {
            return b;
        }
        b.flags = SIFT_L0B_NONEMPTY;
        if spec_nsort(spec) > 0 && !key.is_null() {
            sift_l0_bounds_set_keys(&mut b, sift_f2_spec_key_sig(spec), key, key);
        }
        let nc = spec_ncols(&*spec);
        let kinds = spec_kinds(&*spec);
        let tc = spec_time_cols(spec);
        for (s, bit) in [(0usize, SIFT_L0B_HAS_TIME0), (1usize, SIFT_L0B_HAS_TIME1)] {
            let c = tc[s] - 1;
            if c < 0 || c >= nc || *kinds.add(c as usize) != (SIFT_CELL_INT as i32) {
                continue;
            }
            let cell = cells.add((c as usize) * SIZEOF_SIFT_CELL);
            if cell_tag(cell) != 0 {
                continue;
            }
            b.flags |= bit;
            if cell_isnull(cell) {
                b.time_min[s] = i64::MAX;
                b.time_max[s] = i64::MIN;
            } else {
                let v = cell_i(cell);
                b.time_min[s] = v;
                b.time_max[s] = v;
            }
        }
        b
    }
}

/// Whether a flush of the slab of the partition would start now.
pub(crate) fn slab_is_free(rel: &HostRel, entry: &SiftPartitionEntry) -> Result<bool, SiftError> {
    Ok(part_tail(rel, entry)?.l0_head == INVALID_BLOCK_NUMBER
        || PartLock::Flush.of(rel, entry.part_id).try_hold(LockMode::EXCLUSIVE)?.is_some())
}

/// Writes the chain at `head` as a part. The caller holds the partition. A maintenance step that had written `started`
/// bytes at its start does so only when it has room for the part. Returns whether it did.
pub(crate) fn flush_cold(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    spec: &CSiftPartSpec,
    head: u32,
    started: Option<u64>,
) -> Result<bool, SiftError> {
    // SAFETY: the relation is open and `spec` that of its parts.
    unsafe {
        let _scratch = ScratchTopCx::enter(sift_r3_mcxt_current(), c"sift l0 slab flush".as_ptr())?;
        let mut rows = new_rows(spec)?;
        let read = read_slab(rel, part_id, head, spec, ptr::null_mut(), &Pick::default(), Some(&mut rows))?;
        slab_publish(rel, part_id, key_lo, spec, &mut rows, read.gone, &read.pages, started)
    }
}

/// The partition that has the key, held against changes and other flushes, with the block of its slab. `None` when it
/// has no slab, or another one than the first that was seen there, which is `expected` when that is a block.
fn lock_to_flush(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    mut expected: u32,
) -> Result<Option<(SiftPartitionEntry, HeldHeavyLock, HeldHeavyLock, u32)>, SiftError> {
    loop {
        let mut locked = part_id;
        let (entry, change) = lock_part_inner(rel, &mut locked, key_lo)?;
        let head = part_tail(rel, &entry)?.l0_head;
        if head == INVALID_BLOCK_NUMBER || (expected != INVALID_BLOCK_NUMBER && head != expected) {
            return Ok(None);
        }
        if let Some(flush) = PartLock::Flush.of(rel, locked).try_hold(LockMode::EXCLUSIVE)? {
            return Ok(Some((entry, change, flush, head)));
        }
        expected = head;
        drop(change);
        drop(PartLock::Flush.of(rel, locked).hold(LockMode::EXCLUSIVE)?);
    }
}

/// Writes the slab of the partition with this key as a part, unless it is no longer the one at `expected`, which can be
/// the invalid block for any. `spec` is the layout that the rows of the slab were written with. Returns whether it did.
pub(crate) fn flush_slab(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    spec: &CSiftPartSpec,
    expected: u32,
) -> Result<bool, SiftError> {
    let (must_wait, started) = slab_flush_prepare(rel, part_id)?;
    if must_wait {
        return Ok(false);
    }
    let Some((mut entry, change, flush, head)) = lock_to_flush(rel, part_id, key_lo, expected)? else {
        return Ok(false);
    };
    let (part_id, key_lo, mut change) = (entry.part_id, entry.key_lo, Some(change));
    let kind = SlabKind::of(rel, part_id as u32, head)?;
    let flushed = if kind.directory {
        flush_dir(rel, part_id, &key_lo, spec, head, started, &mut change)?
    } else {
        flush_cold(rel, part_id, &key_lo, spec, head, started)?
    };
    if flushed {
        note_slab_flush(kind.refs);
        entry = part_of_key(rel, &key_lo)?;
    }
    drop(change);
    drop(flush);
    pace_pay()?;
    if flushed {
        after_slab_flush(rel, &entry)?;
    }
    Ok(flushed)
}

/// Makes the manifest say that the slab at `dir` can have what is in `bounds`. Returns whether the partition still has
/// this slab.
pub(crate) fn widen_bounds(rel: &HostRel, range: &PartRange, dir: u32, bounds: &CL0Bounds) -> Result<bool, SiftError> {
    if let Some(entry) = route(rel, range)? {
        let tail = part_tail(rel, &entry)?;
        if tail.l0_head == dir && l0_bounds_contains(&tail.l0_bounds, bounds) {
            return Ok(true);
        }
    }
    let Some((_lock, entry)) = lock_range(rel, range)? else {
        return Ok(false);
    };
    let mut tail = part_tail(rel, &entry)?;
    let same = tail.l0_head == dir;
    if same {
        widen_l0_bounds(rel, &entry, &mut tail, bounds)?;
    }
    Ok(same)
}
