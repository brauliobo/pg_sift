use crate::f2::storage::l0::ops::shard_dir::walk::SlabKind;
use crate::storage::l0::ops::href::*;
use crate::storage::l0::ops::slab_flush::read_part_tail;
use sift_pg_base::pg::{LockMode, PartLock};
/// Adds references to the slab of a partition; `out` says whether they were, or why not. `stored` counts those that
/// are there, also when an error follows.
pub unsafe fn sift_r3_l0_href_append(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    refs: *const CL0HeapRef,
    n: u32,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    bounds: &CL0Bounds,
    flush_cold: bool,
    stored: &mut usize,
    out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if n > SIFT_L0_HEAPREF_MAX_PAGES * SIFT_L0_HEAPREF_CAP as u32 {
            *out = SIFT_L0_NO_ROOM;
            return Ok(());
        }
        let hot_ok = n <= SIFT_L0_HOT_MAX_REFS;
        let mut entry = [0u64; 24];
        let mut tv = [0u64; 36];
        let mut head = INVALID_BLOCK_NUMBER;
        let mut eb = SiftErrBuf::default();
        let lock = loop {
            sift_pg_base::host_result!(sift_host_check_interrupts())?;
            let mut hot = SIFT_L0_NOT_HOT;
            if hot_ok {
                let refs = opt_slice(refs.cast::<u8>(), n as usize * size_of::<CL0HeapRef>());
                let mut applied = 0;
                let written = hot_write(rel, part_id, (key_lo, key_hi), true, bounds, &[refs], &mut applied);
                *stored = applied * n as usize;
                hot = written?;
            }
            let mut res = 0;
            if sift_r3_l0h_hot_result(hot, &mut res) {
                *out = res;
                return Ok(());
            }
            let mut busy = false;
            sift_r3_l0_lock_busy(rel, part_id, &mut busy)?;
            if !lock_range_impl(rel, part_id, key_lo, key_hi, entry.as_mut_ptr().cast())? {
                *out = SIFT_L0_MOVED;
                return Ok(());
            }
            let lock = PartLock::Change.of(&*rel, part_id).adopt(LockMode::EXCLUSIVE);
            let mut cur_b = CL0Bounds::ZERO;
            let tail_view = tv.as_mut_ptr().cast();
            read_part_tail(rel, entry.as_ptr().cast(), &mut head, &mut cur_b, tail_view)?;
            if hot_ok {
                match sift_r3_l0_settle(rel, part_id, key_lo, entry.as_ptr().cast(), true, busy)? {
                    SIFT_L0_HOT => continue,
                    SIFT_L0_REFUSED => {
                        *out = SIFT_L0_NO_ROOM;
                        return Ok(());
                    }
                    _ => {}
                }
            }
            if head == INVALID_BLOCK_NUMBER || href_chain_takes(&*rel, part_id as u32, head, n)? {
                break lock;
            }
            if flush_cold && n < SIFT_L0_MICRO_MIN as u32 {
                let kind = SlabKind::of(&*rel, part_id as u32, head)?;
                if kind.refs && !kind.directory {
                    drop(lock);
                    sift_r3_l0h_note_cold_href_flush();
                    let mut fl = false;
                    sift_r3_l0_slab_flush_at(rel, part_id, key_lo, spec, head, &mut fl)?;
                    continue;
                }
            }
            *out = SIFT_L0_NO_ROOM;
            return Ok(());
        };
        let first = head == INVALID_BLOCK_NUMBER;
        let tail = sift_r3_l0h_append_chain_try(
            &*rel,
            entry.as_ptr().cast(),
            tv.as_mut_ptr().cast(),
            key_lo,
            head,
            refs,
            n,
            bounds,
            stored,
        )?;
        let mut watchdog = false;
        let rc = sift_r3_l0h_seal_if_full_try(&*rel, part_id, tail, &mut watchdog, &mut eb);
        drop(lock);
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        if first || watchdog {
            sift_r3_l0h_request_flush_try(rel, part_id, key_lo, watchdog)?;
        }
        *out = SIFT_L0_APPENDED;
        Ok(())
    }
}

pub use crate::storage::l0::ops::pg::href_append::sift_r3_l0h_append_deleting_try as sift_r3_l0_href_append_deleting;
