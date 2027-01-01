use super::*;
use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::l0::ops::hot::{Sharing, hot_write, is_busy, settle};
use crate::f2::storage::l0::ops::pg::calls::{L0Event, note, request_slab_flush};
use crate::f2::storage::l0::ops::pg::fused::HeldPart;
use crate::f2::storage::l0::ops::pg::slab::{batch_rows, log_dropped_rows, slab_commit_batches};
use crate::f2::storage::l0::ops::slab_flush::flush_slab;
use crate::f2::storage::l0::ops::slab_flush_rows;
use crate::f2::storage::l0::rows::{slab_batches, write_l0_part};
use core::ptr;
use sift_f2_l0::l0_wire::l0_hot_result;
use sift_f2_l0::rows::Rows;
use sift_f2_l0::staged::PartRange;
use sift_pg_base::pg::check_interrupts;
use sift_pg_base::zero::FromZeros;

/// Writes the rows of a slab as a part, or gives one without a header when there are none. Returns `None` when
/// `admission` refuses it. `gone` says that the slab had rows which are not in `rows`.
///
/// # Safety
/// `rel` must be open, `spec` that of its parts and `rows` made for it.
pub(crate) unsafe fn slab_write_part(
    rel: &HostRel,
    part_id: u64,
    spec: &CSiftPartSpec,
    rows: &mut Rows,
    gone: bool,
    admission: Option<&CPartAdmission>,
) -> Result<Option<CPartDesc>, SiftError> {
    let host_rel = ptr::from_ref(rel).cast_mut();
    // SAFETY: the caller promises it.
    unsafe {
        let part = if rows.is_empty() {
            let mut accepted = true;
            if let Some(admission) = admission {
                accepted = sift_r3_part_admission_accept(&*host_rel, &*admission, 0)?;
            }
            accepted.then(|| CPartDesc { header_blk: INVALID_BLOCK_NUMBER, ..CPartDesc::new_zeroed() })
        } else {
            let part = write_l0_part(rel, part_id, spec, rows, false, admission)?;
            let written = part.header_blk != INVALID_BLOCK_NUMBER;
            if written && rows.len() >= SIFT_L0_TO_L1_DIRECT_ROWS as usize {
                note(L0Event::DirectL1);
            }
            written.then_some(part)
        };
        if part.is_some() && gone {
            log_dropped_rows(rel)?;
        }
        Ok(part)
    }
}
/// A slab that takes more batches, with the partition it belongs to held.
struct OpenSlab {
    part: HeldPart,
    chain: SlabChain,
}

enum Opened {
    Slab(Box<OpenSlab>),
    /// The partition became hot: its batches go to a shard.
    Hot,
    /// The rows of the slab at this block have to be written first.
    Full(u32),
    /// Not possible, for this reason.
    No(c_int),
}

/// Opens the slab of a partition for `count` batches. `shards` says whether they may go to a shard, `started` whether
/// some went there already.
fn open_slab(rel: &HostRel, range: &PartRange, count: usize, shards: bool, started: bool) -> Result<Opened, SiftError> {
    let busy = is_busy(rel, range.part_id)?;
    let Some(part) = HeldPart::lock(rel, range)? else {
        return Ok(Opened::No(SIFT_L0_MOVED));
    };
    if shards {
        match settle(rel, &part.entry, false, busy)? {
            Sharing::Hot => return Ok(Opened::Hot),
            Sharing::Refused => return Ok(Opened::No(SIFT_L0_NO_ROOM)),
            Sharing::Cold => {}
        }
    }
    let (part_id, head) = (range.part_id as u32, part.tail.l0_head);
    if head != INVALID_BLOCK_NUMBER && SlabKind::of(rel, part_id, head)?.directory {
        return Ok(if started { Opened::Full(head) } else { Opened::No(SIFT_L0_NO_ROOM) });
    }
    let chain = chain_to_append(rel, part_id, head)?;
    let (max_pages, _) = slab_limits();
    if !chain.live && slab_chain_has_room(chain.sealed, chain.pages, count as i32, max_pages) {
        return Ok(Opened::Slab(Box::new(OpenSlab { part, chain })));
    }
    Ok(if head == INVALID_BLOCK_NUMBER { Opened::No(SIFT_L0_NO_ROOM) } else { Opened::Full(head) })
}

/// Adds rows to the slab of a partition, and says whether all were, or why not. `stored` counts those from the first on
/// that are there, whatever the answer, and also when an error follows.
pub(crate) fn slab_append(
    rel: &HostRel,
    range: &PartRange,
    rows: &Rows,
    spec: &CSiftPartSpec,
    bounds: &CL0Bounds,
    stored: &mut usize,
) -> Result<c_int, SiftError> {
    let batches = slab_batches(rows)?.unwrap_or_default();
    if batches.is_empty() || batches.iter().any(|batch| batch.len() > SIFT_L0_SLAB_ROOM) {
        return Ok(SIFT_L0_NO_ROOM);
    }
    let shards = batches.iter().all(|batch| batch.len() <= SIFT_L0_GC_MAX_BYTES);
    let mut left = &batches[..];
    let mut slab = loop {
        check_interrupts()?;
        if shards {
            let recs: Vec<&[u8]> = left.iter().map(|batch| &**batch).collect();
            let mut applied = 0;
            let hot = hot_write(rel, range, false, Some(bounds), &recs, &mut applied);
            *stored += recs[..applied].iter().map(|batch| batch_rows(batch)).sum::<usize>();
            left = &left[applied..];
            if let Some(done) = l0_hot_result(hot?).filter(|_| left.is_empty() || *stored == 0) {
                return Ok(done);
            }
        }
        match open_slab(rel, range, left.len(), shards, left.len() < batches.len())? {
            Opened::Slab(slab) => break slab,
            Opened::Hot => {}
            Opened::Full(head) => drop(flush_slab(rel, range.part_id, &range.key_lo, spec, head)?),
            Opened::No(reason) => return Ok(reason),
        }
    };
    let is_first = slab.chain.tail == INVALID_BLOCK_NUMBER;
    let OpenSlab { part, chain } = &mut *slab;
    slab_commit_batches(rel, &part.entry, &mut part.tail, left, bounds, chain, stored)?;
    let overdue = slab_watchdog_due(chain.rows, chain.pages, chain.sealed, slab_flush_rows());
    drop(slab);
    if is_first || overdue {
        request_slab_flush(rel, range.part_id, &range.key_lo, overdue)?;
    }
    Ok(SIFT_L0_APPENDED)
}

pub(crate) use crate::f2::storage::l0::ops::pg::slab::slab_append_deleting;
