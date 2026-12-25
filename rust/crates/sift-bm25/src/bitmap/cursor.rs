//! Composable group cursors (`Tids`, `Grouped`, `And`, `Or`, `AndNot`).

use sift_abi::bytes::u32_at;
use sift_host::SiftError;

use crate::bitmap::check::{blob_kind, decode_group_payload, decode_keylist};
use crate::bitmap::chunk::{grp_and2, grp_andnot, grp_count, grp_or2, grp_tids};
use crate::bitmap::{
    SIFT_BLOB_GROUPED, SIFT_BLOB_LIST, SIFT_F_POFF64, SIFT_GROUP_PAGES, SiftGrp, SiftTid,
    gallop_tid, gallop32, grouped_table_bytes, pages_empty, tid_blk, tid_gid, tid_off, w_for,
};

// ---- Composable Bitmap Cursors ----

#[derive(Clone, Debug)]
enum CursorKind {
    Tids {
        tids: Vec<SiftTid>,
        pos: usize,
        w: usize,
    },
    Grouped {
        keys: Vec<u32>,
        poffs: Vec<u64>,
        bases: Vec<u32>,
        payload: Vec<u8>,
        idx: usize,
    },
    And {
        kids: Vec<BitmapCursor>,
    },
    Or {
        kids: Vec<BitmapCursor>,
    },
    AndNot {
        lhs: Box<BitmapCursor>,
        rhs: Box<BitmapCursor>,
    },
}

/// Safe composable cursor over `LIST`, `GROUPED`, inline TID slices, or boolean
/// `AND`/`OR`/`ANDNOT` combinations.
#[derive(Clone, Debug)]
pub struct BitmapCursor {
    kind: CursorKind,
    cur: Option<SiftGrp>,
    exhausted: bool,
}

impl BitmapCursor {
    pub fn from_tids(tids: Vec<SiftTid>) -> Self {
        let maxoff = tids.iter().map(|&t| tid_off(t)).max().unwrap_or(1);
        Self {
            kind: CursorKind::Tids {
                tids,
                pos: 0,
                w: w_for(maxoff),
            },
            cur: None,
            exhausted: false,
        }
    }

    pub fn from_blob(blob: &[u8]) -> Result<Self, SiftError> {
        if blob.len() < 3 {
            return Err(SiftError::CorruptData {
                msg: "blob header too short".to_owned(),
                detail: String::new(),
            });
        }
        match blob_kind(blob) {
            SIFT_BLOB_LIST => {
                let tids = decode_keylist(blob)?;
                Ok(Self::from_tids(tids))
            }
            SIFT_BLOB_GROUPED => {
                if blob.len() < 12 {
                    return Err(SiftError::CorruptData {
                        msg: "GROUPED header overruns blob".to_owned(),
                        detail: String::new(),
                    });
                }
                let p64 = ((blob[0] >> 4) & SIFT_F_POFF64) != 0;
                let n = u32::from_le_bytes([blob[4], blob[5], blob[6], blob[7]]);
                let ng = u32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]);
                let tables = grouped_table_bytes(ng, p64);
                if tables > blob.len() || ng > n {
                    return Err(SiftError::CorruptData {
                        msg: "GROUPED tables overrun blob".to_owned(),
                        detail: String::new(),
                    });
                }
                let layout = crate::bitmap::GroupedTableLayout::new(ng, p64);
                let keys: Vec<u32> = (0..ng as usize)
                    .map(|g| u32_at(blob, layout.key_off + 4 * g))
                    .collect();
                let bases: Vec<u32> = (0..=ng as usize)
                    .map(|g| u32_at(blob, layout.base_off + 4 * g))
                    .collect();
                let poffs: Vec<u64> = (0..=ng as usize)
                    .map(|g| layout.read_poff(blob, g))
                    .collect();
                let plen = *poffs.last().unwrap_or(&0) as usize;
                if tables + plen > blob.len() {
                    return Err(SiftError::CorruptData {
                        msg: "GROUPED payload overruns blob".to_owned(),
                        detail: String::new(),
                    });
                }
                Ok(Self {
                    kind: CursorKind::Grouped {
                        keys,
                        poffs,
                        bases,
                        payload: blob[tables..tables + plen].to_vec(),
                        idx: 0,
                    },
                    cur: None,
                    exhausted: false,
                })
            }
            _ => Err(SiftError::CorruptData {
                msg: "unknown blob kind".to_owned(),
                detail: String::new(),
            }),
        }
    }

    pub fn and(kids: Vec<BitmapCursor>) -> Self {
        Self {
            kind: CursorKind::And { kids },
            cur: None,
            exhausted: false,
        }
    }

    pub fn or(kids: Vec<BitmapCursor>) -> Self {
        Self {
            kind: CursorKind::Or { kids },
            cur: None,
            exhausted: false,
        }
    }

    pub fn andnot(lhs: BitmapCursor, rhs: BitmapCursor) -> Self {
        Self {
            kind: CursorKind::AndNot {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            cur: None,
            exhausted: false,
        }
    }

    pub fn rewind(&mut self) {
        self.cur = None;
        self.exhausted = false;
        match &mut self.kind {
            CursorKind::Tids { pos, .. } => *pos = 0,
            CursorKind::Grouped { idx, .. } => *idx = 0,
            CursorKind::And { kids } | CursorKind::Or { kids } => {
                for k in kids {
                    k.rewind();
                }
            }
            CursorKind::AndNot { lhs, rhs } => {
                lhs.rewind();
                rhs.rewind();
            }
        }
    }

    pub fn current(&self) -> Option<&SiftGrp> {
        self.cur.as_ref()
    }

    pub fn next_group(&mut self) -> Result<Option<&SiftGrp>, SiftError> {
        let target = match &self.cur {
            Some(g) => match g.gid.checked_add(1) {
                Some(t) => t,
                None => {
                    self.exhausted = true;
                    self.cur = None;
                    return Ok(None);
                }
            },
            None => 0,
        };
        self.seek(target)
    }

    pub fn seek_eq(&mut self, gid: u32) -> Result<Option<&SiftGrp>, SiftError> {
        let found = self.seek(gid)?.is_some_and(|g| g.gid == gid);
        Ok(if found { self.cur.as_ref() } else { None })
    }

    pub fn seek(&mut self, target: u32) -> Result<Option<&SiftGrp>, SiftError> {
        if self.exhausted {
            return Ok(None);
        }
        if let Some(ref g) = self.cur
            && g.gid >= target
        {
            return Ok(self.cur.as_ref());
        }
        let next_grp = match &mut self.kind {
            CursorKind::Tids { tids, pos, w } => {
                let mut i = gallop_tid(tids, *pos, target);
                if i >= tids.len() {
                    None
                } else {
                    let base = i as u32;
                    let gid = tid_gid(tids[i]);
                    let mut pages = [0u64; 4];
                    let mut off = Vec::new();
                    let mut last_pg = u32::MAX;
                    let mut row_start = 0usize;
                    while i < tids.len() && tid_gid(tids[i]) == gid {
                        let pg = tid_blk(tids[i]) & ((SIFT_GROUP_PAGES as u32) - 1);
                        let o = (tid_off(tids[i]) - 1) as usize;
                        if pg != last_pg {
                            row_start = off.len();
                            off.resize(row_start + *w, 0);
                            last_pg = pg;
                            pages[(pg >> 6) as usize] |= 1u64 << (pg & 63);
                        }
                        off[row_start + (o >> 3)] |= 1u8 << (o & 7);
                        i += 1;
                    }
                    *pos = i;
                    Some(SiftGrp {
                        gid,
                        w: *w,
                        base,
                        n: (i as u32) - base,
                        pages,
                        off,
                    })
                }
            }
            CursorKind::Grouped {
                keys,
                poffs,
                bases,
                payload,
                idx,
            } => {
                let start = if self.cur.is_some() { *idx + 1 } else { *idx };
                let gi = gallop32(keys, start, u64::from(target) << 8);
                if gi >= keys.len() {
                    *idx = keys.len();
                    None
                } else {
                    *idx = gi;
                    let key = keys[gi];
                    let gid = key >> 8;
                    let ctype = (key & 0xFF) as u8;
                    let base = bases[gi];
                    let n = bases[gi + 1] - base;
                    let lo = poffs[gi] as usize;
                    let hi = poffs[gi + 1] as usize;
                    Some(decode_group_payload(gid, ctype, base, n, &payload[lo..hi])?)
                }
            }
            CursorKind::And { kids } => {
                if kids.is_empty() {
                    None
                } else {
                    let mut t = target;
                    loop {
                        let Some(g0) = kids[0].seek(t)? else {
                            break None;
                        };
                        t = g0.gid;
                        let mut aligned = true;
                        for kid in &mut kids[1..] {
                            let Some(gk) = kid.seek(t)? else {
                                aligned = false;
                                t = u32::MAX;
                                break;
                            };
                            if gk.gid > t {
                                t = gk.gid;
                                aligned = false;
                                break;
                            }
                        }
                        if !aligned {
                            if t == u32::MAX && kids.iter().any(|k| k.exhausted) {
                                break None;
                            }
                            continue;
                        }
                        let mut acc = kids[0].cur.clone().unwrap_or_default();
                        for kid in &kids[1..] {
                            if let Some(ref gk) = kid.cur {
                                acc = grp_and2(&acc, gk, None);
                            }
                            if pages_empty(&acc.pages) {
                                break;
                            }
                        }
                        if !pages_empty(&acc.pages) {
                            break Some(acc);
                        }
                        match t.checked_add(1) {
                            Some(next_t) => t = next_t,
                            None => break None,
                        }
                    }
                }
            }
            CursorKind::Or { kids } => {
                let mut min_gid = u32::MAX;
                let mut any = false;
                for kid in kids.iter_mut() {
                    if let Some(g) = kid.seek(target)?
                        && (!any || g.gid < min_gid)
                    {
                        min_gid = g.gid;
                        any = true;
                    }
                }
                if !any {
                    None
                } else {
                    let mut acc: Option<SiftGrp> = None;
                    for kid in kids.iter() {
                        if let Some(ref g) = kid.cur
                            && g.gid == min_gid
                        {
                            acc = Some(match acc {
                                None => g.clone(),
                                Some(prev) => grp_or2(&prev, g),
                            });
                        }
                    }
                    acc
                }
            }
            CursorKind::AndNot { lhs, rhs } => {
                let mut t = target;
                loop {
                    let Some(ga) = lhs.seek(t)? else {
                        break None;
                    };
                    let gid = ga.gid;
                    let ga_owned = ga.clone();
                    if let Some(gb) = rhs.seek(gid)?
                        && gb.gid == gid
                    {
                        let res = grp_andnot(&ga_owned, gb);
                        if !pages_empty(&res.pages) {
                            break Some(res);
                        }
                        match gid.checked_add(1) {
                            Some(nt) => t = nt,
                            None => break None,
                        }
                    } else {
                        break Some(ga_owned);
                    }
                }
            }
        };
        match next_grp {
            Some(g) => {
                self.cur = Some(g);
                Ok(self.cur.as_ref())
            }
            None => {
                self.cur = None;
                self.exhausted = true;
                Ok(None)
            }
        }
    }

    pub fn collect_tids(&mut self) -> Result<Vec<SiftTid>, SiftError> {
        let mut out = Vec::new();
        while let Some(g) = self.next_group()? {
            grp_tids(g, None, &mut out);
        }
        Ok(out)
    }

    pub fn count(&mut self) -> Result<u64, SiftError> {
        let mut total = 0u64;
        while let Some(g) = self.next_group()? {
            total += grp_count(g);
        }
        Ok(total)
    }
}
