//! Follows the versions of single rows of Format 1: for index scans, index builds and the deletion of index entries.
use crate::dml::am_slot::slot_is_lazy_rs;
use crate::dml::core::{free_row_rs, slot_locate_rs, store_tuple_free_rs};
use crate::dml::leaf::{key_tid, tid_key};
use crate::dml::mvcc::{CSiftTblRowVer, Insert, insert_of};
use crate::dml::open_table::F1Table;
use crate::dml::scan::reader::{build_verdict, chain_dead};
use crate::table::f2::pg::predicate_lock;
use crate::tomb::tomb::SIFT_TOMB_UPDATE;
use crate::xact::{self, SnapshotType, XidStatus};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::xid::xid_follows;
use sift_abi::{HostSlot, HostSnap};
use sift_host::SiftError;
use sift_pg_sys::pg::{TM_IndexDelete, TM_IndexStatus};
use sift_table_f1::mvcc::DelState;
use sift_table_f1::scan_engine::{ChainEntry, run_build_chain, run_fetch_visible};
/// What an index build indexes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BuildRules<'s> {
    /// Nobody needs what a transaction before this one deleted.
    pub(crate) oldest: u32,
    /// Rows that others are inserting count as well.
    pub(crate) any_visible: bool,
    /// Only what this snapshot sees.
    pub(crate) mvcc: Option<&'s HostSnap>,
}
/// The entry that an index has for a row version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IndexedAs {
    /// The version is not part of a chain.
    Itself,
    /// The first version of its chain comes in the scan too.
    Earlier,
    Root(u64),
}
fn entry_key(entry: &TM_IndexDelete) -> u64 {
    let (block, offset) = (entry.tid.ip_blkid, entry.tid.ip_posid);
    (u64::from(block.bi_hi) << 32) | (u64::from(block.bi_lo) << 16) | u64::from(offset)
}
impl F1Table<'_> {
    /// Stores the version that the snapshot sees in the slot: whether there is one, and whether nobody needs any.
    pub(crate) fn fetch_visible(
        &mut self,
        tid: CItemPointerData,
        snap: &HostSnap,
        slot: &mut HostSlot,
        chain: bool,
        sync: bool,
    ) -> Result<(bool, bool), SiftError> {
        predicate_lock(self.rel(), ptr::from_ref(snap).cast_mut())?;
        let sync = sync && matches!(xact::kind(snap), SnapshotType::SNAPSHOT_DIRTY | SnapshotType::SNAPSHOT_SELF);
        run_fetch_visible(tid_key(tid), chain, |key, chain| {
            if sync {
                self.sync()?;
            }
            let (key, skipped_dead) = if chain { self.chain_skip(snap, key)? } else { (key, true) };
            let (found, dead) = self.fetch_version(key_tid(key), snap, slot)?;
            let next = if chain && !found { self.hot_next(key)?.filter(|&next| next != 0) } else { None };
            Ok((found, skipped_dead && dead, next))
        })
    }
    fn fetch_version(
        &mut self,
        tid: CItemPointerData,
        snap: &HostSnap,
        slot: &mut HostSlot,
    ) -> Result<(bool, bool), SiftError> {
        if self.deleted_by_self(snap, tid_key(tid))? {
            return Ok((false, false));
        }
        let Some(mut row) = self.find(tid)? else {
            return Ok((false, true));
        };
        if !self.sees(snap, &row)? {
            let rel = self.host();
            let dead = insert_of(snap, &row)? == Insert::Dead || self.deletion(row.key)?.removable(rel)?;
            free_row_rs(&mut row);
            return Ok((false, dead));
        }
        if row.tuple.is_null() && slot_is_lazy_rs(Some(slot)) && slot_locate_rs(slot, self.host(), self.f1_rel(), tid)?
        {
            return Ok((true, false));
        }
        self.read_tuple(tid, &mut row)?;
        // SAFETY: `row.tuple` is a palloc'd `HeapTuple` owned by `row` and freed by `store_tuple_free_rs`.
        unsafe { store_tuple_free_rs(slot, row.tuple.cast())? };
        Ok((true, false))
    }
    /// The last version of a row for a snapshot.
    pub(crate) fn latest_version(&mut self, snap: &HostSnap, mut key: u64) -> Result<u64, SiftError> {
        while self.exists(key)? {
            let mut next = 0;
            for tomb in self.log().find(key)?.iter().filter(|tomb| tomb.kind == SIFT_TOMB_UPDATE) {
                if matches!(xact::status_for(snap, tomb.xid)?, XidStatus::Own | XidStatus::Committed) {
                    next = tomb.succ;
                }
            }
            if next == 0 {
                break;
            }
            key = next;
        }
        Ok(key)
    }
    /// Marks the index entries whose rows nobody needs: how many entries to look at, and the last transaction that
    /// deleted one of them.
    pub(crate) fn mark_deletable(
        &mut self,
        entries: &mut [TM_IndexDelete],
        status: &mut [TM_IndexStatus],
        space_goal: Option<i32>,
    ) -> Result<(usize, u32), SiftError> {
        if space_goal.is_none() {
            sift_host::sort::sort_unstable_by_key(entries, entry_key);
        }
        let (mut count, mut horizon, mut freed) = (0, 0, 0);
        for (i, entry) in entries.iter().enumerate() {
            if space_goal.is_some_and(|goal| freed >= goal) {
                break;
            }
            if let Some(xid) = self.unneeded(entry_key(entry), space_goal.is_some())? {
                let status = &mut status[usize::from(entry.id as u16)];
                status.knowndeletable = true;
                if xid != 0 && (horizon == 0 || xid_follows(xid, horizon)) {
                    horizon = xid;
                }
                count = i + 1;
                freed += i32::from(status.freespace);
            }
        }
        Ok((count, horizon))
    }
    /// The last transaction that ended a version of the row, when nobody needs any; 0 for a row that is gone.
    fn unneeded(&mut self, key: u64, must_exist: bool) -> Result<Option<u32>, SiftError> {
        let del = self.deletion(key)?;
        let dead = chain_dead(self, del)?;
        let gone = dead.is_none() && !must_exist && del.state == DelState::None && !self.exists(key)?;
        Ok(if gone { Some(0) } else { dead })
    }
    pub(crate) fn indexed_as(&mut self, key: u64) -> Result<IndexedAs, SiftError> {
        if !self.log().has_hot() {
            return Ok(IndexedAs::Itself);
        }
        Ok(match self.log().hot_pred(key)? {
            Some(before) if self.exists(before)? => IndexedAs::Earlier,
            Some(before) => IndexedAs::Root(self.log().hot_root(before)?),
            None if self.hot_next(key)?.is_some() => IndexedAs::Root(key),
            None => IndexedAs::Itself,
        })
    }
    /// The version of a chain to index.
    pub(crate) fn chain_entry(
        &mut self,
        first: &CSiftTblRowVer,
        rules: BuildRules<'_>,
    ) -> Result<ChainEntry, SiftError> {
        run_build_chain(first.key, |key| {
            let mut row = if key == first.key { None } else { self.find(key_tid(key))? };
            let verdict = match row.as_ref().or((key == first.key).then_some(first)) {
                Some(row) => build_verdict(self, row, rules)?,
                None => 0,
            };
            row.iter_mut().for_each(free_row_rs);
            Ok((verdict, self.hot_next(key)?))
        })
    }
}
