#![forbid(unsafe_code)]

//! Row fetch, tuple claim, `DELETE`, `UPDATE` (HOT & non-HOT), and `LOCK`
//! methods on [`F1TableRel`] (`src/table/f1/am.c`).

use sift_abi::SIFT_RS_BLCKSZ;
use sift_col_api::{ColRow, ColValue};
use sift_f1_store::tomb::{SIFT_TOMB_HOT, SiftTomb, SiftTombKind};
use sift_f1_store::wire::{SiftKey, SiftPageType, check_f1_page, sift_key_block, sift_key_offset};
use sift_host::{BlockNo, Host, SiftError};

use crate::am::{
    F1TableRel, LockWaitPolicy, MOVED_PARTITIONS_TID, TmFailureData, TmResult, TuUpdateIndexes,
};
use crate::gscan::group_fetch_row;
use crate::mvcc::{
    DelState, F1DelInfo, F1RowVer, F1Snapshot, F1TblVers, F1XidOracle, del_state, is_visible,
};
use crate::options::F1OptId;
use crate::wbuf::{
    SIFT_TBL_MAX_OFF, decode_row_values, encode_row_values, read_page_rec, read_rec_payload,
    wbuf_page_at,
};

impl F1TableRel {
    /// Fetches a row version by `tid` from either `DLTA` write buffers or immutable column groups.
    pub fn fetch_row<H: Host>(
        &mut self,
        host: &H,
        tid: SiftKey,
        lazy: bool,
    ) -> Result<Option<F1RowVer>, SiftError> {
        let vb = sift_key_block(tid);
        let off = sift_key_offset(tid);
        if !(1..=SIFT_TBL_MAX_OFF).contains(&off) {
            return Ok(None);
        }
        for retry in 0..2 {
            for seg in &mut self.wbufs {
                if u64::from(vb) < seg.vbase || u64::from(vb) >= seg.vbase + u64::from(seg.vcap) {
                    continue;
                }
                let idx = (u64::from(vb) - seg.vbase) as usize;
                let Some(blk) = wbuf_page_at(host, self.rel, seg, idx)? else {
                    return Ok(None);
                };
                let mut raw = [0u8; SIFT_RS_BLCKSZ];
                host.read_page(self.rel, blk.as_u32(), &mut raw)?;
                let _ = check_f1_page(blk, &raw, SiftPageType::WbufData, seg.generation)?;
                let Some(rec) = read_page_rec(&raw, seg.generation, off)? else {
                    return Ok(None);
                };
                let payload = if lazy {
                    None
                } else {
                    Some(read_rec_payload(host, self.rel, seg.generation, &rec)?)
                };
                return Ok(Some(F1RowVer {
                    key: tid,
                    in_wbuf: true,
                    xmin: rec.xmin,
                    cmin: rec.cmin,
                    flags: rec.flags,
                    token: rec.token,
                    payload,
                }));
            }
            if retry == 0 {
                self.refresh(host)?;
            }
        }
        let Some(dir) = self.dir.clone() else {
            return Ok(None);
        };
        let vers = F1TblVers::build(host, self.rel, &dir)?;
        group_fetch_row(
            host,
            self.rel,
            &self.schema,
            &dir,
            Some(&vers),
            &mut self.fetch_cache,
            tid,
            lazy,
        )
    }

    /// Evaluates claim/locking eligibility for `DELETE`, `UPDATE`, `LOCK` (`tomb_claim`).
    #[allow(clippy::too_many_arguments)]
    fn tomb_claim<H: Host, O: F1XidOracle>(
        &mut self,
        host: &H,
        tid: SiftKey,
        cur_xid: u32,
        cid: u32,
        wait: bool,
        policy: LockWaitPolicy,
        locking: bool,
        oracle: &O,
    ) -> Result<(TmResult, TmFailureData, F1DelInfo, Option<F1RowVer>), SiftError> {
        self.refresh(host)?;
        self.sync_tomb(host)?;
        let mut tmfd = TmFailureData {
            ctid: tid,
            ..TmFailureData::default()
        };
        let Some(rv) = self.fetch_row(host, tid, true)? else {
            return Ok((TmResult::Deleted, tmfd, F1DelInfo::default(), None));
        };
        let del = del_state(oracle, self.tomb.as_ref(), tid, Some(cur_xid));
        tmfd.xmax = del.xid;
        tmfd.cmax = del.cid;
        if del.state == DelState::None && del.lock_xid == 0 {
            return Ok((TmResult::Ok, tmfd, del, Some(rv)));
        }
        match del.state {
            DelState::Self_ => {
                if del.cid >= cid || locking {
                    return Ok((TmResult::SelfModified, tmfd, del, None));
                }
                return Err(SiftError::Invariant {
                    msg: "attempted to modify a tuple deleted by an earlier command".to_owned(),
                });
            }
            DelState::Deleted => return Ok((TmResult::Deleted, tmfd, del, None)),
            DelState::Updated => {
                tmfd.ctid = del.succ;
                return Ok((TmResult::Updated, tmfd, del, None));
            }
            DelState::InProgress => {
                tmfd.xmax = del.xid;
            }
            DelState::None => {
                tmfd.xmax = del.lock_xid;
            }
        }
        if locking && policy == LockWaitPolicy::Skip {
            return Ok((TmResult::WouldBlock, tmfd, del, None));
        }
        if locking && policy == LockWaitPolicy::Error {
            return Err(SiftError::Serialization {
                msg: "could not obtain lock on row in sift_table".to_owned(),
            });
        }
        if !wait {
            return Ok((TmResult::BeingModified, tmfd, del, None));
        }
        Ok((TmResult::BeingModified, tmfd, del, None))
    }

    /// Deletes the tuple at `tid` (`tbl_tuple_delete`).
    #[allow(clippy::too_many_arguments)]
    pub fn delete<H: Host, O: F1XidOracle, A>(
        &mut self,
        host: &H,
        tid: SiftKey,
        xid: u32,
        cid: u32,
        crosscheck: Option<&F1Snapshot>,
        changing_partition: bool,
        oracle: &O,
        alloc_block: A,
    ) -> Result<(TmResult, TmFailureData), SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        let (res, tmfd, _, rv_opt) = self.tomb_claim(
            host,
            tid,
            xid,
            cid,
            false,
            LockWaitPolicy::Block,
            false,
            oracle,
        )?;
        if res != TmResult::Ok {
            return Ok((res, tmfd));
        }
        let Some(rv) = rv_opt else {
            return Ok((TmResult::Deleted, tmfd));
        };
        if let Some(cc) = crosscheck
            && !is_visible(cc, oracle, self.tomb.as_ref(), &rv)
        {
            return Ok((TmResult::Updated, tmfd));
        }
        let entry = SiftTomb {
            key: tid,
            xid,
            cid,
            succ: if changing_partition {
                MOVED_PARTITIONS_TID
            } else {
                0
            },
            kind: if changing_partition {
                SiftTombKind::Update as u16
            } else {
                SiftTombKind::Delete as u16
            },
            flags: 0,
            seq: 0,
        };
        self.append_tomb(host, entry, alloc_block)?;
        Ok((TmResult::Ok, tmfd))
    }

    /// Updates the tuple at `otid` to `new_vals` (`tbl_tuple_update`).
    ///
    /// When `options.get_bool(HotUpdate)` is true, `indexed_cols` is non-empty, and all
    /// `indexed_cols` have equal values in old & new rows, emits a `SIFT_TOMB_HOT` update
    /// tombstone and returns `TuUpdateIndexes::None`.
    #[allow(clippy::too_many_arguments)]
    pub fn update<H: Host, O: F1XidOracle, A>(
        &mut self,
        host: &H,
        otid: SiftKey,
        new_vals: &[ColValue],
        xid: u32,
        cid: u32,
        crosscheck: Option<&F1Snapshot>,
        indexed_cols: &[usize],
        oracle: &O,
        alloc_block: A,
    ) -> Result<(TmResult, TmFailureData, Option<SiftKey>, TuUpdateIndexes), SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        let (res, tmfd, _, rv_opt) = self.tomb_claim(
            host,
            otid,
            xid,
            cid,
            false,
            LockWaitPolicy::Block,
            false,
            oracle,
        )?;
        if res != TmResult::Ok {
            return Ok((res, tmfd, None, TuUpdateIndexes::All));
        }
        let Some(rv) = rv_opt else {
            return Ok((TmResult::Deleted, tmfd, None, TuUpdateIndexes::All));
        };
        if let Some(cc) = crosscheck
            && !is_visible(cc, oracle, self.tomb.as_ref(), &rv)
        {
            return Ok((TmResult::Updated, tmfd, None, TuUpdateIndexes::All));
        }

        let hot = if self.options.get_bool(F1OptId::HotUpdate) && !indexed_cols.is_empty() {
            if let Some(full) = self.fetch_row(host, otid, false)?
                && let Some(old_pay) = full.payload
                && let Ok(old_vals) = decode_row_values(&old_pay)
            {
                indexed_cols
                    .iter()
                    .all(|&c| old_vals.get(c) == new_vals.get(c))
            } else {
                false
            }
        } else {
            false
        };

        let payload = encode_row_values(new_vals);
        let update_tomb = SiftTomb {
            key: otid,
            xid,
            cid,
            succ: 0,
            kind: SiftTombKind::Update as u16,
            flags: if hot { SIFT_TOMB_HOT } else { 0 },
            seq: 0,
        };
        let new_tid =
            self.append_raw(host, &payload, xid, cid, 0, Some(update_tomb), alloc_block)?;
        let idx_action = if hot {
            TuUpdateIndexes::None
        } else {
            TuUpdateIndexes::All
        };
        Ok((TmResult::Ok, tmfd, Some(new_tid), idx_action))
    }

    /// Locks the tuple at `tid` (`tbl_tuple_lock`), optionally following committed updates
    /// when `find_last_version` is true (`TUPLE_LOCK_FLAG_FIND_LAST_VERSION`).
    #[allow(clippy::too_many_arguments)]
    pub fn lock_tuple<H: Host, O: F1XidOracle, A>(
        &mut self,
        host: &H,
        mut tid: SiftKey,
        xid: u32,
        cid: u32,
        policy: LockWaitPolicy,
        find_last_version: bool,
        oracle: &O,
        mut alloc_block: A,
    ) -> Result<(TmResult, TmFailureData, Option<ColRow>), SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        let mut traversed = false;
        loop {
            let (res, mut tmfd, del, _) =
                self.tomb_claim(host, tid, xid, cid, false, policy, true, oracle)?;
            tmfd.traversed = traversed;
            if res == TmResult::Updated && find_last_version {
                if tmfd.ctid == MOVED_PARTITIONS_TID {
                    return Err(SiftError::Serialization {
                        msg: "tuple to be locked was moved to another partition".to_owned(),
                    });
                }
                tid = tmfd.ctid;
                traversed = true;
                continue;
            }
            if res != TmResult::Ok {
                return Ok((res, tmfd, None));
            }
            if !del.self_locked {
                let lock_tomb = SiftTomb {
                    key: tid,
                    xid,
                    cid,
                    succ: 0,
                    kind: SiftTombKind::Lock as u16,
                    flags: 0,
                    seq: 0,
                };
                self.append_tomb(host, lock_tomb, &mut alloc_block)?;
            }
            let row = if let Some(full) = self.fetch_row(host, tid, false)?
                && let Some(p) = full.payload
            {
                Some(ColRow::new(tid, decode_row_values(&p)?))
            } else {
                None
            };
            tmfd.ctid = tid;
            return Ok((TmResult::Ok, tmfd, row));
        }
    }
}
