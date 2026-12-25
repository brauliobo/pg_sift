#![forbid(unsafe_code)]

//! Format 1 column group layout, forward/backward `F1GroupScan`, per-vblock fetch
//! cache, `SiftAgg` write-buffer batch feed, and net pre-aggregates (`SIFT_SEG_NET`).
//!
//! Mirrors `src/table/f1/gscan/{gscan.c, cache.c, row.c}` and `src/table/f1/{seg.c, feed.c, net.c}`.

use sift_abi::format::SIFT_OFFMASK_WORDS;
use std::collections::{BTreeMap, HashMap};

use sift_col_api::{ColDict, ColRow, ColSchema, ColStore, ColValue, f8_from_key};
use sift_f1_store::enc::{SIFT_COL_MAX_COLS, SIFT_TBL_REC_DEAD, parse_f1_chunk};
use sift_f1_store::live::{live1_bits, live1_dirty};
use sift_f1_store::seg::{F1SegmentReader, NET_MAGIC};
use sift_f1_store::store::{DirSnapshot, StreamReader};
use sift_f1_store::tomb::TombLog;
use sift_f1_store::wire::{
    SIFT_SB_PAGES, SIFT_SEG_DIRTY, SIFT_SEG_NET, SiftKey, SiftSegEntry, SiftSegKind, corrupt_index,
    sift_block_sb, sift_key_block, sift_key_make, sift_key_offset,
};
use sift_host::{Host, RelHandle, SiftError};

use crate::mvcc::{F1RowVer, F1Snapshot, F1TblVers, F1XidOracle, VerState, VerSum};
use crate::wbuf::{WbufSeg, decode_col_row, encode_row_values, read_rec_payload};

/// Validates that `schema` fits within Format 1 column segment limits (`sift_tbl_layout_check`).
pub fn check_table_layout(schema: &ColSchema) -> Result<(), SiftError> {
    if schema.ncols() > SIFT_COL_MAX_COLS {
        return Err(SiftError::limit(
            format!(
                "sift_table has {} columns (Format 1 max {SIFT_COL_MAX_COLS})",
                schema.ncols()
            ),
            "Keep at most 128 columns in a Format 1 sift_table or upgrade to Format 2.",
        ));
    }
    Ok(())
}

/// Decoded columnar unit held in memory for lazy attribute extraction or vblock caching.
#[derive(Clone, Debug)]
pub struct DecodedUnit {
    pub seg_gen: u64,
    pub unit_idx: usize,
    pub sb: u32,
    pub keys: Vec<SiftKey>,
    pub live_bm: Vec<u64>,
    pub live_positions: Vec<usize>,
    pub cols: Vec<Option<DecodedCol>>,
}

/// Decoded column slice for one unit (populated lazily per column).
#[derive(Clone, Debug)]
pub struct DecodedCol {
    pub store: ColStore,
    pub ints: Vec<i64>,
    pub strs: Option<(Vec<u32>, Vec<u8>)>,
    pub dict: Option<ColDict>,
    pub nulls: Option<Vec<u64>>,
    pub ovf: Option<Vec<u64>>,
}

impl DecodedCol {
    pub fn value_at(&self, ord: usize) -> ColValue {
        let is_null = self
            .nulls
            .as_ref()
            .is_some_and(|bm| ((bm[ord / 64] >> (ord % 64)) & 1) != 0);
        let is_ovf = self
            .ovf
            .as_ref()
            .is_some_and(|bm| ((bm[ord / 64] >> (ord % 64)) & 1) != 0);
        if is_ovf {
            return ColValue::overflow_with(0, None);
        }
        if is_null {
            return ColValue::null();
        }
        match self.store {
            ColStore::Int => ColValue::int(self.ints.get(ord).copied().unwrap_or(0)),
            ColStore::F4 | ColStore::F8 => {
                ColValue::float(f8_from_key(self.ints.get(ord).copied().unwrap_or(0)))
            }
            ColStore::Str => {
                if let Some(d) = &self.dict {
                    let code = self.ints.get(ord).copied().unwrap_or(0) as u32;
                    match d.get(code) {
                        Some(b) => ColValue::bytes(b),
                        None => ColValue::null(),
                    }
                } else if let Some((offs, bytes)) = &self.strs {
                    let lo = offs[ord] as usize;
                    let hi = offs[ord + 1] as usize;
                    ColValue::bytes(&bytes[lo..hi])
                } else {
                    ColValue::null()
                }
            }
            ColStore::Var => {
                if let Some((offs, bytes)) = &self.strs {
                    let lo = offs[ord] as usize;
                    let hi = offs[ord + 1] as usize;
                    ColValue::bytes(&bytes[lo..hi])
                } else {
                    ColValue::null()
                }
            }
        }
    }
}

/// Decodes a single column `col` of unit `unit_idx` in immutable segment `entry`.
pub fn decode_unit_col<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: SiftSegEntry,
    schema: &ColSchema,
    unit_idx: usize,
    col: usize,
) -> Result<DecodedCol, SiftError> {
    let mut reader = F1SegmentReader::open(host, rel, entry)?;
    let urec = reader.read_unit(unit_idx)?;
    let store = schema.cols[col].store;
    let Some(raw_ch) = &urec.chunks[col] else {
        let nrows = urec.keys.len();
        return Ok(DecodedCol {
            store,
            ints: Vec::new(),
            strs: None,
            dict: None,
            nulls: Some(vec![u64::MAX; nrows.div_ceil(64)]),
            ovf: None,
        });
    };
    let ch = parse_f1_chunk(raw_ch)?;
    match store {
        ColStore::Int | ColStore::F4 | ColStore::F8 => {
            let ints = ch.decode_i64(host)?;
            Ok(DecodedCol {
                store,
                ints,
                strs: None,
                dict: None,
                nulls: ch.nulls,
                ovf: ch.ovf,
            })
        }
        ColStore::Str => {
            let dict = reader.read_dict(host, col)?.map(|d| ColDict {
                id: (entry.generation << 16) | col as u64,
                offsets: d.offsets,
                bytes: d.bytes,
                sorted: d.sorted,
                row_counts: d.rows,
            });
            if dict.is_some() {
                let ints = ch.decode_i64(host)?;
                Ok(DecodedCol {
                    store,
                    ints,
                    strs: None,
                    dict,
                    nulls: ch.nulls,
                    ovf: ch.ovf,
                })
            } else {
                let strs = ch.decode_strs(host)?;
                Ok(DecodedCol {
                    store,
                    ints: Vec::new(),
                    strs: Some(strs),
                    dict: None,
                    nulls: ch.nulls,
                    ovf: ch.ovf,
                })
            }
        }
        ColStore::Var => {
            let strs = ch.decode_strs(host)?;
            Ok(DecodedCol {
                store,
                ints: Vec::new(),
                strs: Some(strs),
                dict: None,
                nulls: ch.nulls,
                ovf: ch.ovf,
            })
        }
    }
}

/// Per-vblock fetch cache for column groups (`SiftTblGroupCache` in `gscan/cache.c`).
#[derive(Clone, Debug, Default)]
pub struct F1GroupFetchCache {
    /// Cached decoded units keyed by `(seg_gen, unit_idx)`.
    units: HashMap<(u64, usize), DecodedUnit>,
    /// Cached segment lookup for superblock `sb -> (SiftSegEntry, unit_idx)`.
    sb_index: HashMap<u32, (SiftSegEntry, usize)>,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

impl F1GroupFetchCache {
    pub fn clear(&mut self) {
        self.units.clear();
        self.sb_index.clear();
    }

    fn locate_unit<H: Host>(
        &mut self,
        host: &H,
        rel: RelHandle,
        dir: &DirSnapshot,
        sb: u32,
    ) -> Result<Option<(SiftSegEntry, usize)>, SiftError> {
        if let Some(&hit) = self.sb_index.get(&sb) {
            return Ok(Some(hit));
        }
        for e in &dir.segs {
            if e.seg_kind() != Some(SiftSegKind::Immutable) || sb < e.sb_lo || sb > e.sb_hi {
                continue;
            }
            let reader = F1SegmentReader::open(host, rel, *e)?;
            if let Ok(u) = reader.sbdir.binary_search_by_key(&sb, |r| r.id) {
                self.sb_index.insert(sb, (*e, u));
                return Ok(Some((*e, u)));
            }
        }
        Ok(None)
    }

    fn ensure_unit<H: Host>(
        &mut self,
        host: &H,
        rel: RelHandle,
        entry: SiftSegEntry,
        schema: &ColSchema,
        unit_idx: usize,
    ) -> Result<&mut DecodedUnit, SiftError> {
        let key = (entry.generation, unit_idx);
        if self.units.contains_key(&key) {
            self.cache_hits += 1;
            return self
                .units
                .get_mut(&key)
                .ok_or_else(|| SiftError::Invariant {
                    msg: "missing cached unit".to_owned(),
                });
        }
        self.cache_misses += 1;
        let mut reader = F1SegmentReader::open(host, rel, entry)?;
        let sbref = reader.sbdir[unit_idx];
        let live_bm = live1_bits(host, rel, &reader.live, sbref.rank_base, sbref.nrows)?;
        let urec = reader.read_unit(unit_idx)?;
        let mut live_positions = Vec::new();
        for ord in 0..urec.keys.len() {
            if ((live_bm[ord / 64] >> (ord % 64)) & 1) != 0 {
                live_positions.push(ord);
            }
        }
        let du = DecodedUnit {
            seg_gen: entry.generation,
            unit_idx,
            sb: sbref.id,
            keys: urec.keys,
            live_bm,
            live_positions,
            cols: vec![None; schema.ncols()],
        };
        // Bound cache size to avoid unbounded growth during random point fetches.
        if self.units.len() >= 64 {
            self.units.clear();
        }
        self.units.insert(key, du);
        self.units
            .get_mut(&key)
            .ok_or_else(|| SiftError::Invariant {
                msg: "failed to retrieve inserted cached unit".to_owned(),
            })
    }
}

/// Fetches a row version from an immutable column group by `tid` (`sift_tbl_group_fetch`).
#[allow(clippy::too_many_arguments)]
pub fn group_fetch_row<H: Host>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    dir: &DirSnapshot,
    vers: Option<&F1TblVers>,
    cache: &mut F1GroupFetchCache,
    tid: SiftKey,
    lazy: bool,
) -> Result<Option<F1RowVer>, SiftError> {
    let vb = sift_key_block(tid);
    let off = sift_key_offset(tid);
    let sb = sift_block_sb(vb);
    let Some((entry, u)) = cache.locate_unit(host, rel, dir, sb)? else {
        return Ok(None);
    };
    let du = cache.ensure_unit(host, rel, entry, schema, u)?;
    let Ok(ord) = du.keys.binary_search(&tid) else {
        return Ok(None);
    };
    let is_live = ((du.live_bm[ord / 64] >> (ord % 64)) & 1) != 0;
    if !is_live {
        return Ok(None);
    }
    let (xmin, cmin) = vers.map_or((0, 0), |v| v.row_ver(vb, off));
    let payload = if lazy {
        None
    } else {
        let mut vals = Vec::with_capacity(schema.ncols());
        for c in 0..schema.ncols() {
            if du.cols[c].is_none() {
                du.cols[c] = Some(decode_unit_col(host, rel, entry, schema, u, c)?);
            }
            if let Some(dc) = &du.cols[c] {
                vals.push(dc.value_at(ord));
            }
        }
        Some(encode_row_values(&vals))
    };
    Ok(Some(F1RowVer {
        key: tid,
        in_wbuf: false,
        xmin,
        cmin,
        flags: 0,
        token: 0,
        payload,
    }))
}

/// Unit descriptor in [`F1GroupScan`] sorted by `(sb, seg_gen, unit_idx)`.
#[derive(Copy, Clone, Debug)]
struct GroupUnitRef {
    entry: SiftSegEntry,
    unit_idx: usize,
    sb: u32,
}

/// One live row handle yielded by [`F1GroupScan`] for lazy slot binding (`SiftTblBlockRow`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct F1GroupRowRef {
    pub tid: SiftKey,
    pub token: u32,
    pub pos: usize,
    pub xmin: u32,
    pub cmin: u32,
}

/// Forward/backward Format 1 column group scan (`SiftTblGroupScan` in `gscan/gscan.c`).
#[derive(Debug)]
pub struct F1GroupScan<'a, H: Host> {
    host: &'a H,
    rel: RelHandle,
    schema: ColSchema,
    units: Vec<GroupUnitRef>,
    vers: F1TblVers,
    tomb: Option<TombLog>,
    cur_unit_idx: Option<usize>,
    cur_unit: Option<DecodedUnit>,
    cur_vers: Option<(Vec<u32>, Vec<u32>, VerSum)>,
    cur_plain: bool,
    cur_pos: isize,
    token: u32,
}

impl<'a, H: Host> F1GroupScan<'a, H> {
    pub fn begin(
        host: &'a H,
        rel: RelHandle,
        schema: ColSchema,
        dir: &DirSnapshot,
        tomb: Option<TombLog>,
        sb_lo: u32,
        sb_hi: u32,
    ) -> Result<Self, SiftError> {
        let vers = F1TblVers::build(host, rel, dir)?;
        let mut units = Vec::new();
        for &e in &dir.segs {
            if e.seg_kind() != Some(SiftSegKind::Immutable) {
                continue;
            }
            if e.sb_hi < sb_lo || e.sb_lo >= sb_hi {
                continue;
            }
            let reader = F1SegmentReader::open(host, rel, e)?;
            for (u, r) in reader.sbdir.iter().enumerate() {
                if r.id >= sb_lo && r.id < sb_hi {
                    units.push(GroupUnitRef {
                        entry: e,
                        unit_idx: u,
                        sb: r.id,
                    });
                }
            }
        }
        units.sort_by_key(|u| (u.sb, u.entry.generation, u.unit_idx));
        Ok(Self {
            host,
            rel,
            schema,
            units,
            vers,
            tomb,
            cur_unit_idx: None,
            cur_unit: None,
            cur_vers: None,
            cur_plain: false,
            cur_pos: -1,
            token: 0,
        })
    }

    pub fn schema(&self) -> &ColSchema {
        &self.schema
    }

    pub fn current_token(&self) -> u32 {
        self.token
    }

    /// True if no tombstone and no unfrozen version concerns the current unit (`sift_tbl_gscan_plain`).
    pub fn is_plain(&self) -> bool {
        self.cur_plain
    }

    fn load_unit<O: F1XidOracle>(
        &mut self,
        idx: usize,
        snap: &F1Snapshot,
        oracle: &O,
    ) -> Result<bool, SiftError> {
        let uref = self.units[idx];
        self.token = self.token.wrapping_add(1).max(1);
        self.cur_unit_idx = Some(idx);

        let vstate = self.vers.sb_state(snap, oracle, uref.sb);
        if vstate == VerState::None {
            self.cur_unit = None;
            self.cur_vers = None;
            self.cur_plain = false;
            return Ok(false);
        }

        let mut reader = F1SegmentReader::open(self.host, self.rel, uref.entry)?;
        let sbref = reader.sbdir[uref.unit_idx];
        let live_bm = live1_bits(
            self.host,
            self.rel,
            &reader.live,
            sbref.rank_base,
            sbref.nrows,
        )?;
        let urec = reader.read_unit(uref.unit_idx)?;
        let mut live_positions = Vec::with_capacity(urec.keys.len());
        for ord in 0..urec.keys.len() {
            if ((live_bm[ord / 64] >> (ord % 64)) & 1) != 0 {
                live_positions.push(ord);
            }
        }
        let lo_key = sift_key_make(uref.sb * SIFT_SB_PAGES as u32, 0);
        let hi_key = sift_key_make((uref.sb + 1) * SIFT_SB_PAGES as u32, 0).saturating_sub(1);
        let has_tomb = self
            .tomb
            .as_ref()
            .is_some_and(|t| t.any_in_range(lo_key, hi_key));
        self.cur_plain = !has_tomb && vstate == VerState::All;
        self.cur_vers = self
            .vers
            .unit_vers(uref.entry.generation, uref.unit_idx)
            .map(|(xm, cm, s)| (xm.to_vec(), cm.to_vec(), s));
        self.cur_unit = Some(DecodedUnit {
            seg_gen: uref.entry.generation,
            unit_idx: uref.unit_idx,
            sb: uref.sb,
            keys: urec.keys,
            live_bm,
            live_positions,
            cols: vec![None; self.schema.ncols()],
        });
        Ok(true)
    }

    fn row_ref_at(&self, du: &DecodedUnit, live_idx: usize) -> F1GroupRowRef {
        let ord = du.live_positions[live_idx];
        let (xmin, cmin) = if self.cur_plain {
            (0, 0)
        } else if let Some((xm, cm, sum)) = &self.cur_vers {
            if sum.any { (xm[ord], cm[ord]) } else { (0, 0) }
        } else {
            (0, 0)
        };
        F1GroupRowRef {
            tid: du.keys[ord],
            token: self.token,
            pos: ord,
            xmin,
            cmin,
        }
    }

    /// Advances forward to the next live row (`sift_tbl_gscan_next`).
    pub fn next_row<O: F1XidOracle>(
        &mut self,
        snap: &F1Snapshot,
        oracle: &O,
    ) -> Result<Option<F1GroupRowRef>, SiftError> {
        loop {
            if let Some(du) = &self.cur_unit {
                let next_p = self.cur_pos + 1;
                if next_p >= 0 && (next_p as usize) < du.live_positions.len() {
                    let row_ref = self.row_ref_at(du, next_p as usize);
                    self.cur_pos = next_p;
                    return Ok(Some(row_ref));
                }
            }
            let next_u = match self.cur_unit_idx {
                None => 0,
                Some(i) => i + 1,
            };
            if next_u >= self.units.len() {
                return Ok(None);
            }
            let loaded = self.load_unit(next_u, snap, oracle)?;
            self.cur_pos = -1;
            if !loaded {
                continue;
            }
        }
    }

    /// Positions scan past the last unit so [`Self::prev_row`] starts from the end.
    pub fn seek_end(&mut self) {
        self.cur_unit_idx = Some(self.units.len());
        self.cur_unit = None;
        self.cur_pos = -1;
    }

    /// Steps backward to the previous live row (`sift_tbl_gscan_prev`).
    pub fn prev_row<O: F1XidOracle>(
        &mut self,
        snap: &F1Snapshot,
        oracle: &O,
    ) -> Result<Option<F1GroupRowRef>, SiftError> {
        loop {
            if let Some(du) = &self.cur_unit
                && self.cur_pos > 0
            {
                let p = (self.cur_pos - 1) as usize;
                if p < du.live_positions.len() {
                    let row_ref = self.row_ref_at(du, p);
                    self.cur_pos -= 1;
                    return Ok(Some(row_ref));
                }
                self.cur_pos -= 1;
            }
            let prev_u = match self.cur_unit_idx {
                None | Some(0) => return Ok(None),
                Some(i) => i - 1,
            };
            let loaded = self.load_unit(prev_u, snap, oracle)?;
            if !loaded {
                continue;
            }
            let len = self.cur_unit.as_ref().map_or(0, |u| u.live_positions.len());
            self.cur_pos = len as isize;
        }
    }

    /// Lazily decodes attributes `from..to` for row at unit ordinal `pos` (`sift_tbl_gscan_fill`).
    pub fn fill_attrs(
        &mut self,
        token: u32,
        pos: usize,
        from: usize,
        to: usize,
        out: &mut [ColValue],
    ) -> Result<bool, SiftError> {
        if token != self.token {
            return Ok(false);
        }
        let Some(u_idx) = self.cur_unit_idx else {
            return Ok(false);
        };
        let uref = self.units[u_idx];
        let Some(du) = self.cur_unit.as_mut() else {
            return Ok(false);
        };
        let end = to.min(self.schema.ncols());
        for (c, slot) in out.iter_mut().enumerate().take(end).skip(from) {
            if du.cols[c].is_none() {
                du.cols[c] = Some(decode_unit_col(
                    self.host,
                    self.rel,
                    uref.entry,
                    &self.schema,
                    uref.unit_idx,
                    c,
                )?);
            }
            if let Some(dc) = &du.cols[c] {
                *slot = dc.value_at(pos);
            }
        }
        Ok(true)
    }

    /// Reads all live rows on `vblock` whose offset bit is set in `offmask` (`sift_tbl_gscan_block`).
    pub fn block_rows<O: F1XidOracle>(
        &mut self,
        vblock: u32,
        offmask: Option<&[u64; SIFT_OFFMASK_WORDS]>,
        snap: &F1Snapshot,
        oracle: &O,
    ) -> Result<Vec<F1GroupRowRef>, SiftError> {
        let sb = sift_block_sb(vblock);
        let Some(idx) = self.units.iter().position(|u| u.sb == sb) else {
            return Ok(Vec::new());
        };
        if self.cur_unit_idx != Some(idx) && !self.load_unit(idx, snap, oracle)? {
            return Ok(Vec::new());
        }
        let Some(du) = &self.cur_unit else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for (live_i, &ord) in du.live_positions.iter().enumerate() {
            let k = du.keys[ord];
            if sift_key_block(k) != vblock {
                continue;
            }
            let off = sift_key_offset(k);
            if let Some(mask) = offmask {
                let bit = usize::from(off - 1);
                if ((mask[bit / 64] >> (bit % 64)) & 1) == 0 {
                    continue;
                }
            }
            out.push(self.row_ref_at(du, live_i));
        }
        Ok(out)
    }
}

/// Decoded live write-buffer row for `SiftAgg` feed (`table/f1/feed.c`).
#[derive(Clone, Debug)]
pub struct WbufFeedRow {
    pub tid: SiftKey,
    pub xmin: u32,
    pub cmin: u32,
    pub flags: u16,
    pub row: ColRow,
}

/// Collects all non-`DEAD` `DLTA` write-buffer rows belonging to superblock `sb`
/// (`sift_tbl_wbuf_batch` in `table/f1/feed.c`).
pub fn wbuf_batch_for_sb<H: Host>(
    host: &H,
    rel: RelHandle,
    wbufs: &mut [WbufSeg],
    sb: u32,
) -> Result<Vec<WbufFeedRow>, SiftError> {
    let vb_lo = u64::from(sb) * SIFT_SB_PAGES as u64;
    let vb_hi = vb_lo + SIFT_SB_PAGES as u64;
    let mut rows = Vec::new();

    for seg in wbufs.iter_mut() {
        let seg_hi = seg.vbase + u64::from(seg.vcap);
        if seg_hi <= vb_lo || seg.vbase >= vb_hi {
            continue;
        }
        let lo = (vb_lo.max(seg.vbase) - seg.vbase) as usize;
        let hi = (vb_hi.min(seg_hi) - seg.vbase) as usize;
        crate::maint::visit_wbuf_data_recs(host, rel, seg, lo..hi, true, |s, vb, off, rec| {
            if (rec.flags & SIFT_TBL_REC_DEAD) != 0 {
                return Ok(true);
            }
            let payload = read_rec_payload(host, rel, s.generation, rec)?;
            let tid = sift_key_make(vb, off);
            let col_row = decode_col_row(tid, &payload)?;
            rows.push(WbufFeedRow {
                tid,
                xmin: rec.xmin,
                cmin: rec.cmin,
                flags: rec.flags,
                row: col_row,
            });
            Ok(true)
        })?;
    }
    rows.sort_by_key(|r| r.tid);
    Ok(rows)
}

// ============================================================================
// Net Pre-Aggregates (`SIFT_SEG_NET`, `table/f1/net.c`)
// ============================================================================

/// Net-of-dead per-unit aggregate summary stored in a segment's `NET` trailer.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NetUnitSummary {
    pub unit_idx: u32,
    pub live_rows: u32,
    pub col_sums: Vec<i128>,
}

/// Encodes a `NET` payload from per-unit live summaries.
pub fn encode_net_payload(units: &[NetUnitSummary]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&NET_MAGIC.to_le_bytes());
    out.extend_from_slice(&(units.len() as u32).to_le_bytes());
    for u in units {
        out.extend_from_slice(&u.unit_idx.to_le_bytes());
        out.extend_from_slice(&u.live_rows.to_le_bytes());
        out.extend_from_slice(&(u.col_sums.len() as u32).to_le_bytes());
        for &s in &u.col_sums {
            out.extend_from_slice(&s.to_le_bytes());
        }
    }
    out
}

/// Decodes a `NET` payload produced by [`encode_net_payload`].
pub fn decode_net_payload(bytes: &[u8]) -> Result<Vec<NetUnitSummary>, SiftError> {
    let mut c = sift_f1_store::wire::WireCursor::new(bytes);
    let magic = c.read_u32()?;
    if magic != NET_MAGIC {
        return Err(corrupt_index(format!("invalid NET magic 0x{magic:08x}")));
    }
    let n = c.read_u32()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let unit_idx = c.read_u32()?;
        let live_rows = c.read_u32()?;
        let ncols = c.read_u32()? as usize;
        let mut col_sums = Vec::with_capacity(ncols);
        for _ in 0..ncols {
            let lo = c.read_u64()?;
            let hi = c.read_u64()?;
            col_sums.push((i128::from(hi as i64) << 64) | i128::from(lo));
        }
        out.push(NetUnitSummary {
            unit_idx,
            live_rows,
            col_sums,
        });
    }
    Ok(out)
}

/// Reads and decodes the `NET` trailer of an immutable segment if `SIFT_SEG_NET` is set.
pub fn read_seg_net<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
) -> Result<Option<Vec<NetUnitSummary>>, SiftError> {
    if (entry.flags & SIFT_SEG_NET) == 0 {
        return Ok(None);
    }
    let reader = F1SegmentReader::open(host, rel, *entry)?;
    let total = reader.hdr.dictroot_off;
    if total < 16 {
        return Err(corrupt_index("segment too small for NET trailer"));
    }
    let mut sr = StreamReader::new(host, rel, reader.hdr.extents, entry.generation);
    let trailer = sr.read_vec(total - 16, 16)?;
    let magic = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let len = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]) as usize;
    let off = u64::from_le_bytes(trailer[8..16].try_into().unwrap_or([0u8; 8]));
    if magic != NET_MAGIC {
        return Err(corrupt_index("NET trailer magic mismatch"));
    }
    let raw = sr.read_vec(off, len)?;
    Ok(Some(decode_net_payload(&raw)?))
}

/// Computes net-of-dead unit summaries for dirty units of `entry` (`sift_tbl_net_refresh`).
pub fn compute_seg_net<H: Host>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    entry: &SiftSegEntry,
) -> Result<Vec<NetUnitSummary>, SiftError> {
    if (entry.flags & SIFT_SEG_DIRTY) == 0 {
        return Ok(Vec::new());
    }
    let mut reader = F1SegmentReader::open(host, rel, *entry)?;
    let dirty_bm = live1_dirty(host, rel, &reader.live)?;
    let mut out = Vec::new();
    for u in 0..reader.sbdir.len() {
        let is_dirty = ((dirty_bm[u / 8] >> (u % 8)) & 1) != 0;
        if !is_dirty {
            continue;
        }
        let sbref = reader.sbdir[u];
        let live_bm = live1_bits(host, rel, &reader.live, sbref.rank_base, sbref.nrows)?;
        let live_rows: u32 = live_bm.iter().map(|w| w.count_ones()).sum();
        let urec = reader.read_unit(u)?;
        let mut col_sums = Vec::with_capacity(schema.ncols());
        for (c, def) in schema.cols.iter().enumerate() {
            if def.store == ColStore::Int
                && let Some(raw_ch) = &urec.chunks[c]
            {
                let ch = parse_f1_chunk(raw_ch)?;
                let vals = ch.decode_i64(host)?;
                let mut sum = 0i128;
                for (ord, &v) in vals.iter().enumerate() {
                    let live = ((live_bm[ord / 64] >> (ord % 64)) & 1) != 0;
                    let null = ch
                        .nulls
                        .as_ref()
                        .is_some_and(|bm| ((bm[ord / 64] >> (ord % 64)) & 1) != 0);
                    if live && !null {
                        sum += i128::from(v);
                    }
                }
                col_sums.push(sum);
            } else {
                col_sums.push(0);
            }
        }
        out.push(NetUnitSummary {
            unit_idx: u as u32,
            live_rows,
            col_sums,
        });
    }
    Ok(out)
}

/// Computes per-superblock grouping of live write-buffer rows for analytical scans.
pub fn wbuf_all_by_sb<H: Host>(
    host: &H,
    rel: RelHandle,
    wbufs: &mut [WbufSeg],
) -> Result<BTreeMap<u32, Vec<WbufFeedRow>>, SiftError> {
    let mut sbs = Vec::new();
    for seg in wbufs.iter() {
        let sb0 = (seg.vbase / SIFT_SB_PAGES as u64) as u32;
        let sb1 = ((seg.vbase + u64::from(seg.vcap) - 1) / SIFT_SB_PAGES as u64) as u32;
        for sb in sb0..=sb1 {
            sbs.push(sb);
        }
    }
    sbs.sort_unstable();
    sbs.dedup();
    let mut by_sb = BTreeMap::new();
    for sb in sbs {
        let batch = wbuf_batch_for_sb(host, rel, wbufs, sb)?;
        if !batch.is_empty() {
            by_sb.insert(sb, batch);
        }
    }
    Ok(by_sb)
}
