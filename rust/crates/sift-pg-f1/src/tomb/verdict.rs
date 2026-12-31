use crate::common::invariant_err;
use crate::guard::opt_slice;
use crate::tomb::runtime::{CSiftTombLog, CSiftTombMemo, spilled_range_inner, tomb_corrupt};
use crate::tomb::tomb::CSiftTomb;
use crate::tomb::tomb::as_tomb_slice;
use crate::xact::{self, SnapshotType, XidStatus};
use core::ffi::c_int;
use sift_abi::pg::INVALID_XID;
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_maint::tomb::{
    SIFT_TOMB_MEMO, VERDICT_DELETES, VERDICT_KEEPS, XID_ABORTED, XID_COMMITTED, XID_OPEN, XID_UNKNOWN,
    classify_mvcc_verdict, has_deleted_in, mark_deleted_blocks, mark_deleted_offsets,
};
use sift_maint::tomb_alg::tomb_range_span;
/// What an MVCC snapshot makes of a deletion, also when the commit log no longer holds its transaction.
pub(crate) fn tomb_verdict(snap: &HostSnap, e: &CSiftTomb) -> Result<c_int, SiftError> {
    let command = xact::command(snap);
    if xact::is_own(e.xid) {
        return Ok(classify_mvcc_verdict(true, e.cid, command, false, false, false));
    }
    if xact::is_running_in(snap, e.xid)? {
        return Ok(VERDICT_KEEPS);
    }
    let committed = xact::logged_commit(e.xid)?;
    Ok(classify_mvcc_verdict(false, e.cid, command, false, committed == Some(true), committed.is_some()))
}
/// Whether a deletion hides its row from a snapshot. A dirty snapshot also learns who is deleting it.
pub(crate) fn tomb_deletes(snap: &HostSnap, e: &CSiftTomb) -> Result<bool, SiftError> {
    match xact::kind(snap) {
        SnapshotType::SNAPSHOT_ANY => Ok(false),
        SnapshotType::SNAPSHOT_MVCC => Ok(match xact::status_for(snap, e.xid)? {
            XidStatus::Own => e.cid < xact::command(snap),
            status => status == XidStatus::Committed,
        }),
        SnapshotType::SNAPSHOT_SELF => Ok(xact::is_own(e.xid) || xact::did_commit(e.xid)?),
        SnapshotType::SNAPSHOT_DIRTY => {
            if xact::is_own(e.xid) || xact::did_commit(e.xid)? {
                return Ok(true);
            }
            if xact::in_progress(e.xid)? {
                xact::report_deleter(snap, e.xid);
            }
            Ok(false)
        }
        SnapshotType::SNAPSHOT_NON_VACUUMABLE => Ok(xact::did_commit(e.xid)? && xact::removable_for(snap, e.xid)?),
        SnapshotType(other) => Err(invariant_err(format!("unsupported snapshot type {other}"))),
    }
}
/// The verdicts on a run of tombstones, most of which have the same few transactions.
struct VerdictRun<'a> {
    snap: &'a HostSnap,
    memo: Option<&'a mut CSiftTombMemo>,
    mvcc: bool,
    own: bool,
    last: (u32, c_int),
    failed: Option<SiftError>,
}
impl<'a> VerdictRun<'a> {
    fn new(snap: &'a HostSnap, memo: Option<&'a mut CSiftTombMemo>) -> Self {
        let last = (INVALID_XID, VERDICT_KEEPS);
        Self { snap, memo, mvcc: xact::is_mvcc(snap), own: xact::has_own(), last, failed: None }
    }
    /// The verdict; a failure keeps the row until `finish` returns it.
    fn next(&mut self, e: &CSiftTomb) -> c_int {
        if self.failed.is_some() {
            return VERDICT_KEEPS;
        }
        self.verdict(e).unwrap_or_else(|error| {
            self.failed = Some(error);
            VERDICT_KEEPS
        })
    }
    fn verdict(&mut self, e: &CSiftTomb) -> Result<c_int, SiftError> {
        if e.xid == self.last.0 && e.xid != INVALID_XID {
            return Ok(self.last.1);
        }
        if !self.mvcc {
            return Ok(if tomb_deletes(self.snap, e)? { VERDICT_DELETES } else { VERDICT_KEEPS });
        }
        let Some(memo) = self.memo.as_deref_mut().filter(|_| !(self.own && xact::is_own(e.xid))) else {
            return tomb_verdict(self.snap, e);
        };
        let verdict = match memo.xid.iter().position(|&xid| xid == e.xid) {
            Some(i) => c_int::from(memo.verdict[i]),
            None => {
                let verdict = tomb_verdict(self.snap, e)?;
                let slot = memo.ring as usize % SIFT_TOMB_MEMO;
                memo.ring = memo.ring.wrapping_add(1);
                (memo.xid[slot], memo.verdict[slot]) = (e.xid, verdict as u8);
                verdict
            }
        };
        self.last = (e.xid, verdict);
        Ok(verdict)
    }
    fn finish(self) -> Result<(), SiftError> {
        self.failed.map_or(Ok(()), Err)
    }
}
pub(crate) fn xid_state(xid: u32) -> Result<c_int, SiftError> {
    let logged = || -> Result<Option<c_int>, SiftError> {
        Ok(match xact::logged_commit(xid)? {
            Some(true) => Some(XID_COMMITTED),
            None => Some(XID_UNKNOWN),
            Some(false) => None,
        })
    };
    if let Some(state) = logged()? {
        return Ok(state);
    }
    if xact::in_progress(xid)? {
        return Ok(XID_OPEN);
    }
    Ok(logged()?.unwrap_or(XID_ABORTED))
}
fn collect_range_slices(log: &mut CSiftTombLog, lo: u64, hi: u64) -> Result<[&[CSiftTomb]; 3], SiftError> {
    unsafe {
        let (sp, ns) = spilled_range_inner(log, lo, hi)?;
        let (m_all, r_all, s_sl) = (
            opt_slice(log.ents, log.nents as usize),
            opt_slice(log.recent, log.nrecent as usize),
            opt_slice(sp, ns as usize),
        );
        let (mf, mc) = tomb_range_span(as_tomb_slice(m_all), lo, hi);
        let (rf, rc) = tomb_range_span(as_tomb_slice(r_all), lo, hi);
        Ok([&m_all[mf..mf + mc], &r_all[rf..rf + rc], s_sl])
    }
}
fn block_keys(first: u32, nblocks: u32) -> (u64, u64) {
    let end = u64::from(first) + u64::from(nblocks);
    (u64::from(first) << 16, end.saturating_mul(65536).saturating_sub(1))
}
impl CSiftTombLog {
    /// Whether some rows of the blocks are deleted for the snapshot; `mask` gets the blocks that have such rows.
    pub(crate) fn deleted_blocks(
        &mut self,
        snap: &HostSnap,
        (first, nblocks): (u32, u32),
        mut mask: Option<&mut [u64]>,
        memo: Option<&mut CSiftTombMemo>,
    ) -> Result<bool, SiftError> {
        let (lo, hi) = block_keys(first, nblocks);
        let (mut run, mut any) = (VerdictRun::new(snap, memo), false);
        for slice in collect_range_slices(self, lo, hi)? {
            any |= mark_deleted_blocks(as_tomb_slice(slice), first, mask.as_deref_mut(), |e| run.next(&e.0));
            if run.failed.is_some() || (any && mask.is_none()) {
                break;
            }
        }
        run.finish()?;
        Ok(any)
    }
    /// Whether some rows of the blocks in `pages` are deleted for the snapshot.
    pub(crate) fn deleted_in(
        &mut self,
        snap: &HostSnap,
        (first, nblocks): (u32, u32),
        pages: &[u64],
        memo: Option<&mut CSiftTombMemo>,
    ) -> Result<bool, SiftError> {
        let (lo, hi) = block_keys(first, nblocks);
        let mut run = VerdictRun::new(snap, memo);
        let hit = collect_range_slices(self, lo, hi)?
            .iter()
            .any(|slice| has_deleted_in(as_tomb_slice(slice), first, pages, |e| run.next(&e.0)));
        run.finish()?;
        Ok(hit)
    }
    /// Marks the deleted rows of a block. `false` when it has more tombstones than `budget` or an unknown one.
    pub(crate) fn deleted_offsets(
        &mut self,
        rel: &HostRel,
        snap: &HostSnap,
        block: u32,
        budget: u32,
        mask: &mut [u64],
        memo: Option<&mut CSiftTombMemo>,
    ) -> Result<bool, SiftError> {
        let (lo, hi) = block_keys(block, 1);
        let slices = collect_range_slices(self, lo, hi)?;
        if slices.iter().map(|slice| slice.len()).sum::<usize>() > budget as usize {
            return Ok(false);
        }
        let (mut run, mut known) = (VerdictRun::new(snap, memo), true);
        for slice in slices {
            let marked = mark_deleted_offsets(as_tomb_slice(slice), mask, |e| run.next(&e.0));
            if run.failed.is_some() {
                break;
            }
            known = marked.map_err(|(off, blk)| {
                let detail = format!("The log names the heap offset {off} of block {blk}.");
                tomb_corrupt(core::ptr::from_ref(rel).cast_mut(), &detail)
            })?;
            if !known {
                break;
            }
        }
        run.finish()?;
        Ok(known)
    }
}
