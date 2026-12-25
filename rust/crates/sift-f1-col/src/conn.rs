#![forbid(unsafe_code)]

//! Connected parent-child journal operations (`sift_f1_journal_ops`, `src/col/f1/conn/*`).

use std::collections::{BTreeMap, HashSet};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_col_api::{
    ColJournalOps, ConnGen, ConnKeys, ConnStamp, ConnTags, ConnWhy, JournalSnapshot,
};
use sift_f1_store::tomb::{
    SIFT_TOMB_COMPLETE, SIFT_TOMB_FIXED, SIFT_TOMB_HDR_SIZE, SIFT_TOMB_KEPT, SiftTomb,
    SiftTombKind, TombLog, sift_tomb_tag,
};
use sift_f1_store::wire::{
    SIFT_WBUF_HEADER_SIZE, SiftPageType, SiftWbufHeader, align8, check_f1_page, page_data_mut,
    page_payload,
};
use sift_host::{BlockNo, Host, RelHandle, SiftError, SiftPageValidator, XlogGuard, set_page_used};

/// Format 1 implementation of [`ColJournalOps`] backed by `TombLog` (`KEYCHG`/`KEYADD`).
#[derive(Clone, Debug)]
pub struct F1JournalOps {
    pub log: TombLog,
    pub insert_horizon: u32,
    pub aborted_xids: HashSet<u32>,
    pub max_age_xids: u32,
}

impl F1JournalOps {
    pub fn new(log: TombLog, insert_horizon: u32) -> Self {
        Self {
            log,
            insert_horizon,
            aborted_xids: HashSet::new(),
            max_age_xids: u32::MAX / 2,
        }
    }

    /// Enables journal lineage and optional tag attribute on `TombLog` and persists the updated
    /// `SiftTombHdr` to `hdr_blk` via `XlogGuard` (`sift_conn_enable`).
    pub fn enable_journal<H: Host>(
        &mut self,
        host: &H,
        rel: RelHandle,
        lineage: u64,
        tag_att: u32,
    ) -> Result<(), SiftError> {
        let mut raw = [0u8; SIFT_RS_BLCKSZ];
        host.read_page(rel, self.log.hdr_blk.as_u32(), &mut raw)?;
        let _ = check_f1_page(
            self.log.hdr_blk,
            &raw,
            SiftPageType::WbufHeader,
            self.log.generation,
        )?;
        let wh = SiftWbufHeader::decode(page_payload(&raw)?)?;

        self.log.hdr.has_keys = true;
        self.log.hdr.keys.lineage = lineage;
        self.log.hdr.keys.flags = tag_att << sift_f1_store::tomb::SIFT_TOMB_KEYS_TAGATT_SHIFT;
        self.log.hdr.chan.flags |= SIFT_TOMB_COMPLETE | SIFT_TOMB_FIXED;

        let mut hbytes = Vec::with_capacity(align8(SIFT_WBUF_HEADER_SIZE) + SIFT_TOMB_HDR_SIZE);
        wh.encode(&mut hbytes);
        hbytes.resize(align8(SIFT_WBUF_HEADER_SIZE), 0);
        self.log.hdr.encode(&mut hbytes);
        page_data_mut(&mut raw)[..hbytes.len()].copy_from_slice(&hbytes);
        set_page_used(&mut raw, hbytes.len() as u16)?;

        let mut tx = XlogGuard::start(host, rel)?;
        let _s = tx.register_full_page(self.log.hdr_blk, &raw)?;
        let _proof = tx.commit(&SiftPageValidator)?;
        Ok(())
    }

    /// Appends a `KEYCHG` or `KEYADD` record to the underlying tombstone log (`sift_conn_record`).
    #[allow(clippy::too_many_arguments)]
    pub fn record_key_event<H: Host, A>(
        &mut self,
        host: &H,
        rel: RelHandle,
        key: i64,
        xid: u32,
        cid: u32,
        is_add: bool,
        kept: bool,
        scope_tag: u16,
        alloc_block: A,
    ) -> Result<Vec<BlockNo>, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        let mut flags = if kept { SIFT_TOMB_KEPT } else { 0 };
        if scope_tag != 0 {
            flags |= (scope_tag & sift_f1_store::tomb::SIFT_TOMB_TAG_MAX)
                << sift_f1_store::tomb::SIFT_TOMB_TAG_SHIFT;
        }
        let rec = SiftTomb {
            key: sift_f1_store::tomb::SIFT_TOMB_KEYS_KEY,
            xid,
            cid,
            succ: key as u64,
            kind: if is_add {
                SiftTombKind::KeyAdd as u16
            } else {
                SiftTombKind::KeyChg as u16
            },
            flags,
            seq: 0,
        };
        if is_add {
            self.insert_horizon = self.insert_horizon.wrapping_add(1);
        }
        self.log.append(host, rel, &[rec], alloc_block)
    }

    fn collect_changed(
        &self,
        stamp: ConnStamp,
        snap: JournalSnapshot,
        cap: usize,
        include_adds: bool,
        drop_kept_only: bool,
        mut tags: Option<&mut ConnTags>,
    ) -> Result<ConnKeys, ConnWhy> {
        let why = self.vouches(stamp, snap);
        if !why.is_ok() {
            return Err(why);
        }

        // Map key -> (all_kept, last_was_add).
        let mut map: BTreeMap<i64, (bool, bool)> = BTreeMap::new();
        let mut nkept = 0u64;

        for ent in self.log.entries() {
            let is_add = match ent.tomb_kind() {
                Some(SiftTombKind::KeyChg) => false,
                Some(SiftTombKind::KeyAdd) if include_adds => true,
                _ => continue,
            };
            if ent.xid < stamp.xmin || self.aborted_xids.contains(&ent.xid) {
                continue;
            }
            let tag = sift_tomb_tag(ent.flags);
            if let Some(t) = tags.as_deref_mut() {
                if tag == 0 {
                    t.saw_untagged = true;
                } else if !t.matches_tag(tag) {
                    continue;
                }
            }
            let key = ent.succ as i64;
            let is_kept = !is_add && (ent.flags & SIFT_TOMB_KEPT) != 0;
            if is_kept {
                nkept += 1;
            }
            let entry = map.entry(key).or_insert((true, false));
            entry.0 &= is_kept;
            entry.1 = is_add;
            if map.len() > cap {
                return Err(ConnWhy::Overflow);
            }
        }

        let mut out = ConnKeys {
            nkept,
            ..ConnKeys::default()
        };
        for (k, (all_kept, last_add)) in map {
            if drop_kept_only && all_kept {
                continue;
            }
            out.keys.push(k);
            out.kept.push(all_kept);
            out.added.push(last_add);
        }
        Ok(out)
    }
}

impl ColJournalOps for F1JournalOps {
    fn current_gen(&self) -> Option<ConnGen> {
        if !self.log.hdr.has_keys || self.log.hdr.keys.lineage == 0 {
            return None;
        }
        Some(ConnGen {
            lineage: self.log.hdr.keys.lineage,
            records: self.log.hdr.nentries,
            trim: self.log.hdr.keys.trim,
        })
    }

    fn insert_horizon(&self) -> u32 {
        self.insert_horizon
    }

    fn vouches(&self, stamp: ConnStamp, snap: JournalSnapshot) -> ConnWhy {
        if !self.log.hdr.has_keys || self.log.hdr.keys.lineage == 0 {
            return ConnWhy::NoJournal;
        }
        let complete_mask = SIFT_TOMB_COMPLETE | SIFT_TOMB_FIXED;
        if (self.log.hdr.chan.flags & complete_mask) != complete_mask {
            return ConnWhy::NotComplete;
        }
        if !snap.mvcc || snap.serializable {
            return ConnWhy::Snapshot;
        }
        if stamp.lineage == 0 || stamp.lineage != self.log.hdr.keys.lineage {
            return ConnWhy::Lineage;
        }
        if self.log.hdr.keys.trim > stamp.xmin {
            return ConnWhy::Trimmed;
        }
        if snap.xmin < stamp.xmin {
            return ConnWhy::Older;
        }
        if snap.xmin.saturating_sub(stamp.xmin) > self.max_age_xids {
            return ConnWhy::Aged;
        }
        ConnWhy::Ok
    }

    fn take_stamp(&self, snap: JournalSnapshot) -> Result<(ConnStamp, ConnGen), ConnWhy> {
        let Some(cgen) = self.current_gen() else {
            return Err(ConnWhy::NoJournal);
        };
        let mut stamp = ConnStamp {
            lineage: cgen.lineage,
            xmin: snap.xmin,
            reserved: 0,
        };
        stamp.set_horizon(self.insert_horizon);
        let why = self.vouches(stamp, snap);
        if !why.is_ok() {
            return Err(why);
        }
        Ok((stamp, cgen))
    }

    fn changed(
        &self,
        stamp: ConnStamp,
        snap: JournalSnapshot,
        cap: usize,
        include_adds: bool,
        tags: Option<&mut ConnTags>,
    ) -> Result<ConnKeys, ConnWhy> {
        self.collect_changed(stamp, snap, cap, include_adds, false, tags)
    }

    fn moved(
        &self,
        stamp: ConnStamp,
        snap: JournalSnapshot,
        cap: usize,
    ) -> Result<ConnKeys, ConnWhy> {
        self.collect_changed(stamp, snap, cap, false, true, None)
    }
}

/// Evaluates whether a child segment's derived `found` flags are stale enough to warrant rewrite
/// (`sift_conn_stale` in `col/f1/conn/conn.h`).
pub fn is_conn_segment_stale(
    journal: &F1JournalOps,
    stamp: ConnStamp,
    snap: JournalSnapshot,
    parent_rows: u64,
    refresh_pct: u32,
) -> bool {
    if stamp.lineage == 0 {
        return true;
    }
    let threshold = ((parent_rows as f64) * (f64::from(refresh_pct) / 100.0)).ceil() as usize;
    match journal.moved(stamp, snap, threshold.max(1)) {
        Ok(keys) => keys.len() >= threshold.max(1),
        Err(ConnWhy::NoJournal | ConnWhy::NotComplete | ConnWhy::Snapshot) => false,
        Err(_) => true,
    }
}

/// Fills derived `SIFT_COLD_FOUND` flags for a batch of foreign keys against `parent_keys`.
pub fn conn_fill_found(fk_vals: &[Option<i64>], parent_keys: &HashSet<i64>) -> (Vec<bool>, bool) {
    let mut found = Vec::with_capacity(fk_vals.len());
    let mut all_clean = true;
    for &fk in fk_vals {
        match fk {
            None => found.push(false),
            Some(k) => {
                let hit = parent_keys.contains(&k);
                if !hit {
                    all_clean = false;
                }
                found.push(hit);
            }
        }
    }
    (found, all_clean)
}
