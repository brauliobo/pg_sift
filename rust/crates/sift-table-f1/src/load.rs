#![forbid(unsafe_code)]

//! Format 1 `sift_table` direct-to-group bulk load (`COPY` / `CTAS` / `REFRESH MV`),
//! bulk refusal checks, and `VACUUM FULL` / `CLUSTER` bulk rewrite (`bulk.c`).
//!
//! Mirrors `src/table/f1/load/{load.c, ring.c, write.c, refusal.c}` and `src/table/f1/bulk.c`.

use sift_abi::pg::FROZEN_XID;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use sift_codec::CcPolicy;
use sift_col_api::{
    ColRow, ColSchema, ColStore, ColValue, SIFT_COL_FORMAT_MINOR_DEFAULT, f8_to_key,
};
use sift_f1_col::to_store_col;
use sift_f1_store::dict::{DICT_LOOKUP_COUNT, DictSerializeOpts, F1Dict};
use sift_f1_store::dirchain::{ChainBelowMode, ChainCaps};
use sift_f1_store::enc::{
    ChunkMeta, SIFT_COL_FORMAT_VERS, SiftCZone, encode_colu_unit, encode_i64_chunk,
    encode_str_chunk,
};
use sift_f1_store::f1_preagg::{CubeMeasureData, F1CubeBlob, F1CubeDim, F1LeafAgg};
use sift_f1_store::f1_scope::SegmentScopeMeta;
use sift_f1_store::live::{LiveRun, payload_pages};
use sift_f1_store::seg::{F1SegmentBuildInput, F1UnitInput, write_f1_segment};
use sift_f1_store::store::{publish_dir, read_dir, read_meta, reserve_gen};
use sift_f1_store::wire::{
    SIFT_SB_PAGES, SIFT_TBL_META_FLAG, SiftKey, SiftSegEntry, sift_block_sb, sift_key_block,
    sift_key_make,
};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

use crate::am::F1TableRel;
use crate::mvcc::F1XidOracle;
use crate::options::{F1OptId, F1TableOptions};
use crate::scan::F1TableScan;
use crate::wbuf::SIFT_TBL_MAX_OFF;

/// Table metadata flags evaluated by [`check_bulk_refusal`] and [`is_parallel_ring_unsafe`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BulkTableFlags {
    pub has_triggers_or_fk: bool,
    pub published_for_logical: bool,
    pub all_tables_logical_slot: bool,
    pub row_expr_calls_user_fn: bool,
    pub has_unique_index: bool,
    pub has_exclusion_constraint: bool,
    pub index_expr_calls_user_fn: bool,
    pub has_non_plain_btree_index: bool,
    pub has_identity_col: bool,
    pub expr_parallel_unsafe: bool,
}

/// Returns the human-readable refusal reason if a bulk load must keep `DLTA` write
/// buffers (`sift_tbl_bulk_refusal` in `load/refusal.c`), or `None` if direct-to-group
/// bulk loading is allowed.
pub const fn check_bulk_refusal(f: &BulkTableFlags) -> Option<&'static str> {
    if f.has_triggers_or_fk {
        return Some("a trigger or a foreign key can read the table");
    }
    if f.published_for_logical {
        return Some("the table is published for logical decoding");
    }
    if f.all_tables_logical_slot {
        return Some("a logical slot of the database decodes every table");
    }
    if f.row_expr_calls_user_fn {
        return Some("a default, a check or a domain of the table calls a function of the user");
    }
    if f.has_unique_index {
        return Some("a unique index checks the rows of the load");
    }
    if f.has_exclusion_constraint {
        return Some("an exclusion constraint checks the rows of the load");
    }
    if f.index_expr_calls_user_fn {
        return Some("an index expression or predicate calls a function of the user");
    }
    None
}

/// Returns true when a direct-to-group bulk load cannot run its parallel worker ring
/// (`load_row_work_unsafe_in_parallel_mode` in `load/refusal.c`).
pub const fn is_parallel_ring_unsafe(f: &BulkTableFlags) -> bool {
    f.has_triggers_or_fk
        || f.has_non_plain_btree_index
        || f.has_identity_col
        || f.expr_parallel_unsafe
}

/// One row with optional version metadata passed to [`build_table_column_segment`].
#[derive(Clone, Debug)]
pub struct VersionedRow {
    pub row: ColRow,
    /// `0` or `FROZEN_XID` means frozen; normal xid means unfrozen (`COLV`).
    pub xmin: u32,
    pub cmin: u32,
}

/// Output of [`build_table_column_segment`].
#[derive(Clone, Debug)]
pub struct BuiltTableSegment {
    pub entry: SiftSegEntry,
    pub live: LiveRun,
    pub ktabs: HashMap<usize, F1CubeDim>,
    pub max_blk: BlockNo,
}

/// Configuration for building an F1 table column segment (shared by bulk load, promote, merge, rewrite).
#[derive(Clone, Debug)]
pub struct TableSegBuildOpts {
    pub format_minor: u8,
    pub dict_lookup: bool,
    pub key_table: bool,
    pub cube_dims: Vec<usize>,
    pub cube_measures: Vec<usize>,
    pub policy: CcPolicy,
    pub net_payload: Option<Vec<u8>>,
}

impl TableSegBuildOpts {
    pub fn from_table_opts(opts: &F1TableOptions, schema: &ColSchema) -> Self {
        let mut cube_dims = Vec::new();
        let mut cube_measures = Vec::new();
        for (c, def) in schema.cols.iter().enumerate() {
            if def.parent >= 0 {
                continue;
            }
            if def.store == ColStore::Int {
                if cube_dims.is_empty() {
                    cube_dims.push(c);
                } else if cube_measures.len() < 4 {
                    cube_measures.push(c);
                }
            }
        }
        Self {
            format_minor: SIFT_COL_FORMAT_MINOR_DEFAULT.max(SIFT_COL_FORMAT_VERS),
            dict_lookup: opts.get_bool(F1OptId::DictLookup),
            key_table: opts.get_bool(F1OptId::KeyTable),
            cube_dims,
            cube_measures,
            policy: CcPolicy::default(),
            net_payload: None,
        }
    }
}

/// Encodes `rows` (grouped by superblock `sb`, sorted ascending by `tid`) into one
/// immutable Format 1 column segment on `host` (with `COLU`, `COLD`, `COLZ`, `COLP`,
/// optional `COLV` for unfrozen rows, `LST1`, `Live1`, `MRR1`).
pub fn build_table_column_segment<H: Host, A>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    rows: Vec<VersionedRow>,
    opts: &TableSegBuildOpts,
    mut alloc_block: A,
) -> Result<Option<BuiltTableSegment>, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    if rows.is_empty() {
        return Ok(None);
    }
    let ncols = schema.ncols();
    let generation = reserve_gen(host, rel)?;

    let mut by_sb: BTreeMap<u32, Vec<VersionedRow>> = BTreeMap::new();
    for vr in rows {
        let sb = sift_block_sb(sift_key_block(vr.row.tid));
        by_sb.entry(sb).or_default().push(vr);
    }
    for list in by_sb.values_mut() {
        list.sort_by_key(|v| v.row.tid);
    }

    let stores: Vec<sift_f1_store::enc::ColStore> =
        schema.cols.iter().map(|d| to_store_col(d.store)).collect();

    // Build per-segment string dictionaries for all `ColStore::Str` columns.
    let mut dict_maps: Vec<Option<HashMap<Vec<u8>, u32>>> = vec![None; ncols];
    let mut dict_strings: Vec<Vec<Vec<u8>>> = vec![Vec::new(); ncols];
    let mut dict_counts: Vec<Vec<u32>> = vec![Vec::new(); ncols];
    for (c, dm) in dict_maps.iter_mut().enumerate().take(ncols) {
        if schema.cols[c].store == ColStore::Str {
            *dm = Some(HashMap::new());
        }
    }
    for list in by_sb.values() {
        for vr in list {
            for (c, dm) in dict_maps.iter_mut().enumerate().take(ncols) {
                if schema.cols[c].store == ColStore::Str
                    && let Some(b) = vr.row.vals.get(c).and_then(ColValue::as_bytes)
                    && let Some(map) = dm.as_mut()
                {
                    if let Some(&code) = map.get(b) {
                        dict_counts[c][code as usize] += 1;
                    } else {
                        let code = dict_strings[c].len() as u32;
                        map.insert(b.to_vec(), code);
                        dict_strings[c].push(b.to_vec());
                        dict_counts[c].push(1);
                    }
                }
            }
        }
    }

    let mut seg_dicts: Vec<Option<(F1Dict, DictSerializeOpts)>> = Vec::with_capacity(ncols);
    for c in 0..ncols {
        if schema.cols[c].store == ColStore::Str && !dict_strings[c].is_empty() {
            let refs: Vec<&[u8]> = dict_strings[c].iter().map(Vec::as_slice).collect();
            let mut d = F1Dict::from_strings(&refs)?;
            if opts.dict_lookup {
                d.rows = Some(dict_counts[c].clone());
            }
            let dopts = DictSerializeOpts {
                form: if opts.dict_lookup {
                    DICT_LOOKUP_COUNT
                } else {
                    sift_f1_store::dict::DICT_PLAIN
                },
                hashed: true,
                ..DictSerializeOpts::default()
            };
            seg_dicts.push(Some((d, dopts)));
        } else {
            seg_dicts.push(None);
        }
    }

    let any_unfrozen = by_sb
        .values()
        .flatten()
        .any(|vr| vr.xmin != 0 && vr.xmin != FROZEN_XID);

    type KtabSample = (Option<i64>, Vec<Option<i64>>);
    let mut units = Vec::with_capacity(by_sb.len());
    let mut ktab_rows: HashMap<usize, Vec<KtabSample>> = HashMap::new();
    let total_rows: u64 = by_sb.values().map(|v| v.len() as u64).sum();

    for (sb, list) in &by_sb {
        let nrows = list.len();
        let keys: Vec<SiftKey> = list.iter().map(|vr| vr.row.tid).collect();
        let mut chunks: Vec<Option<Vec<u8>>> = Vec::with_capacity(ncols);
        let mut zones: Vec<SiftCZone> = Vec::with_capacity(ncols);
        let mut leaf_aggs: Vec<Option<F1LeafAgg>> = Vec::with_capacity(ncols);

        for (c, dict_map_opt) in dict_maps.iter().enumerate().take(ncols) {
            let st = schema.cols[c].store;
            let nwords = nrows.div_ceil(64);
            let mut nulls = vec![0u64; nwords];
            let mut any_null = false;
            for (i, vr) in list.iter().enumerate() {
                if vr.row.vals.get(c).is_none_or(ColValue::is_null) {
                    nulls[i / 64] |= 1u64 << (i % 64);
                    any_null = true;
                }
            }
            let meta = ChunkMeta {
                nulls: any_null.then_some(nulls.as_slice()),
                ..ChunkMeta::default()
            };
            match st {
                ColStore::Int | ColStore::F4 | ColStore::F8 => {
                    let mut ivals = Vec::with_capacity(nrows);
                    for vr in list {
                        let v = vr.row.vals.get(c);
                        let k = match (st, v) {
                            (ColStore::Int, Some(cv)) => cv.as_i64().unwrap_or(0),
                            (ColStore::F4 | ColStore::F8, Some(cv)) => {
                                f8_to_key(cv.as_f64().unwrap_or(0.0))
                            }
                            _ => 0,
                        };
                        ivals.push(k);
                    }
                    let enc = encode_i64_chunk(host, &ivals, &meta, Some(&opts.policy))?;
                    let z = SiftCZone::from_i64(&ivals, meta.nulls, None, to_store_col(st));
                    let la = (st == ColStore::Int).then(|| F1LeafAgg::compute(&ivals, meta.nulls));
                    chunks.push(Some(enc));
                    zones.push(z);
                    leaf_aggs.push(la);
                }
                ColStore::Str => {
                    let map = dict_map_opt.as_ref();
                    let mut codes = Vec::with_capacity(nrows);
                    for vr in list {
                        let code = vr
                            .row
                            .vals
                            .get(c)
                            .and_then(ColValue::as_bytes)
                            .and_then(|b| map.and_then(|m| m.get(b).copied()))
                            .unwrap_or(0);
                        codes.push(i64::from(code));
                    }
                    let enc = encode_i64_chunk(host, &codes, &meta, Some(&opts.policy))?;
                    let z = SiftCZone::from_i64(
                        &codes,
                        meta.nulls,
                        None,
                        sift_f1_store::enc::ColStore::Str,
                    );
                    chunks.push(Some(enc));
                    zones.push(z);
                    leaf_aggs.push(None);
                }
                ColStore::Var => {
                    let mut strs: Vec<&[u8]> = Vec::with_capacity(nrows);
                    for vr in list {
                        strs.push(
                            vr.row
                                .vals
                                .get(c)
                                .and_then(ColValue::as_bytes)
                                .unwrap_or(&[]),
                        );
                    }
                    let enc = encode_str_chunk(host, &strs, &meta, &opts.policy, false)?;
                    let nnull = if any_null {
                        nulls.iter().map(|w| w.count_ones()).sum()
                    } else {
                        0
                    };
                    chunks.push(Some(enc));
                    zones.push(SiftCZone {
                        nvals: nrows as u32,
                        nnull,
                        ..SiftCZone::default()
                    });
                    leaf_aggs.push(None);
                }
            }
        }

        // Build mini-cube for unit when `cube_dims` is configured.
        let cube_blob = if !opts.cube_dims.is_empty() {
            let mut dims = Vec::new();
            for &dcol in &opts.cube_dims {
                let mut dim_entries = Vec::with_capacity(nrows);
                for vr in list {
                    let gk = vr.row.vals.get(dcol).and_then(ColValue::as_i64);
                    let mvals: Vec<Option<i64>> = opts
                        .cube_measures
                        .iter()
                        .map(|&mc| vr.row.vals.get(mc).and_then(ColValue::as_i64))
                        .collect();
                    dim_entries.push((gk, mvals.clone()));
                    if opts.key_table {
                        ktab_rows.entry(dcol).or_default().push((gk, mvals));
                    }
                }
                dims.push(build_cube_dim(dcol, &opts.cube_measures, &dim_entries));
            }
            let blob = F1CubeBlob { dims };
            blob.encode()?
        } else {
            Vec::new()
        };

        let vers = if any_unfrozen {
            let xmins: Vec<u32> = list
                .iter()
                .map(|vr| if vr.xmin == FROZEN_XID { 0 } else { vr.xmin })
                .collect();
            let cmins: Vec<u32> = list.iter().map(|vr| vr.cmin).collect();
            Some((xmins, cmins))
        } else {
            None
        };

        let encoded_unit = encode_colu_unit(*sb, &keys, &chunks)?;
        units.push(F1UnitInput {
            sb: *sb,
            nrows: nrows as u32,
            encoded_unit,
            zones,
            leaf_aggs,
            cube_blob,
            vers,
        });
    }

    let nsb = units.len() as u32;
    let live_bytes = sift_f1_store::live::live_start_offset(nsb.max(1)) + total_rows.div_ceil(8);
    let live_npages = payload_pages(live_bytes).max(1);

    let mut max_blk = BlockNo::new(0);
    let mut track_alloc = || -> Result<BlockNo, SiftError> {
        let b = alloc_block()?;
        if b.as_u32() > max_blk.as_u32() {
            max_blk = b;
        }
        Ok(b)
    };

    let live_first = track_alloc()?;
    for _ in 1..live_npages {
        let _ = track_alloc()?;
    }
    let hdr_blk = track_alloc()?;

    let input = F1SegmentBuildInput {
        generation,
        format_minor: opts.format_minor,
        stores,
        units,
        dicts: seg_dicts,
        super_block: None,
        scope_meta: SegmentScopeMeta::default(),
        net_payload: opts.net_payload.clone(),
    };
    let (entry, live) = write_f1_segment(host, rel, input, &mut track_alloc, live_first, hdr_blk)?;

    let mut ktabs = HashMap::new();
    if opts.key_table {
        for (dcol, entries) in ktab_rows {
            ktabs.insert(dcol, build_cube_dim(dcol, &opts.cube_measures, &entries));
        }
    }

    Ok(Some(BuiltTableSegment {
        entry,
        live,
        ktabs,
        max_blk,
    }))
}

fn build_cube_dim(
    dim_col: usize,
    measures: &[usize],
    rows: &[(Option<i64>, Vec<Option<i64>>)],
) -> F1CubeDim {
    type MeasAcc = (u32, i128, i64, i64);
    type GrpAcc = (u32, Vec<MeasAcc>);
    let mut grouped: BTreeMap<i64, GrpAcc> = BTreeMap::new();
    let mut null_grp: Option<GrpAcc> = None;

    for (gk, mvals) in rows {
        let entry = match gk {
            Some(k) => grouped
                .entry(*k)
                .or_insert_with(|| (0, vec![(0, 0, i64::MAX, i64::MIN); measures.len()])),
            None => null_grp
                .get_or_insert_with(|| (0, vec![(0, 0, i64::MAX, i64::MIN); measures.len()])),
        };
        entry.0 += 1;
        for (mi, mv) in mvals.iter().enumerate() {
            if let Some(v) = mv {
                let s = &mut entry.1[mi];
                s.0 += 1;
                s.1 += i128::from(*v);
                s.2 = s.2.min(*v);
                s.3 = s.3.max(*v);
            }
        }
    }

    let mut keys = Vec::with_capacity(grouped.len());
    let mut counts = Vec::with_capacity(grouped.len() + usize::from(null_grp.is_some()));
    let mut m_nn = vec![Vec::new(); measures.len()];
    let mut m_sum = vec![Vec::new(); measures.len()];
    let mut m_min = vec![Vec::new(); measures.len()];
    let mut m_max = vec![Vec::new(); measures.len()];

    for (k, (cnt, ms)) in grouped {
        keys.push(k);
        counts.push(cnt);
        for (mi, (nn, sum, mn, mx)) in ms.into_iter().enumerate() {
            m_nn[mi].push(nn);
            m_sum[mi].push(sum);
            m_min[mi].push(if nn > 0 { mn } else { 0 });
            m_max[mi].push(if nn > 0 { mx } else { 0 });
        }
    }
    let has_null = if let Some((cnt, ms)) = null_grp {
        counts.push(cnt);
        for (mi, (nn, sum, mn, mx)) in ms.into_iter().enumerate() {
            m_nn[mi].push(nn);
            m_sum[mi].push(sum);
            m_min[mi].push(if nn > 0 { mn } else { 0 });
            m_max[mi].push(if nn > 0 { mx } else { 0 });
        }
        true
    } else {
        false
    };

    let mut meas_data = Vec::with_capacity(measures.len());
    for (mi, &mcol) in measures.iter().enumerate() {
        meas_data.push(CubeMeasureData::Int {
            leaf: mcol as u16,
            nn: core::mem::take(&mut m_nn[mi]),
            sum: core::mem::take(&mut m_sum[mi]),
            min: Some(core::mem::take(&mut m_min[mi])),
            max: Some(core::mem::take(&mut m_max[mi])),
        });
    }
    F1CubeDim {
        leaf: dim_col as u32,
        has_null,
        minmax: true,
        keys,
        counts,
        measures: meas_data,
    }
}

// ============================================================================
// Direct-to-Group Bulk Loader (`table/f1/load/load.c`)
// ============================================================================

/// Direct-to-group bulk loader for `COPY` / `CREATE TABLE AS` / `REFRESH MV`.
#[derive(Debug)]
pub struct F1BulkLoader {
    xid: u32,
    cid: u32,
    frozen: bool,
    cur_vblock: u64,
    cur_off: u16,
    rows_per_seg: usize,
    pending: Vec<VersionedRow>,
    pub published_segments: Vec<BuiltTableSegment>,
}

impl F1BulkLoader {
    /// Checks whether direct-to-group bulk load is enabled & permitted (`sift_tbl_load_wanted`).
    pub fn wanted(opts: &F1TableOptions, flags: &BulkTableFlags) -> bool {
        opts.get_bool(F1OptId::BulkGroups) && check_bulk_refusal(flags).is_none()
    }

    /// Starts a direct-to-group load on `tbl`, reserving virtual blocks starting at a fresh superblock.
    pub fn begin<H: Host, A>(
        host: &H,
        tbl: &mut F1TableRel,
        xid: u32,
        cid: u32,
        frozen: bool,
        rows_per_seg: usize,
        mut alloc_block: A,
    ) -> Result<Self, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        tbl.ensure_init(host, &mut alloc_block)?;
        tbl.refresh(host)?;
        let next_vb = tbl.dir.as_ref().map_or(0, |d| d.meta.sum_dl);
        let sb = SIFT_SB_PAGES as u64;
        let start_vb = next_vb.div_ceil(sb) * sb;
        Ok(Self {
            xid,
            cid,
            frozen,
            cur_vblock: start_vb,
            cur_off: 0,
            rows_per_seg: rows_per_seg.max(1),
            pending: Vec::new(),
            published_segments: Vec::new(),
        })
    }

    /// Buffers one row and assigns its permanent dense TID (`sift_tbl_load_row`).
    pub fn load_row<H: Host, A>(
        &mut self,
        host: &H,
        tbl: &mut F1TableRel,
        vals: Vec<ColValue>,
        alloc_block: A,
    ) -> Result<SiftKey, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        if self.cur_off >= SIFT_TBL_MAX_OFF {
            self.cur_vblock += 1;
            self.cur_off = 0;
        }
        self.cur_off += 1;
        let tid = sift_key_make(self.cur_vblock as u32, self.cur_off);
        self.pending.push(VersionedRow {
            row: ColRow::new(tid, vals),
            xmin: if self.frozen { FROZEN_XID } else { self.xid },
            cmin: if self.frozen { 0 } else { self.cid },
        });
        if self.pending.len() >= self.rows_per_seg {
            self.flush_segment(host, tbl, alloc_block)?;
        }
        Ok(tid)
    }

    fn flush_segment<H: Host, A>(
        &mut self,
        host: &H,
        tbl: &mut F1TableRel,
        mut alloc_block: A,
    ) -> Result<(), SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        if self.pending.is_empty() {
            return Ok(());
        }
        let batch = core::mem::take(&mut self.pending);
        let build_opts = TableSegBuildOpts::from_table_opts(&tbl.options, &tbl.schema);
        let Some(built) = build_table_column_segment(
            host,
            tbl.rel,
            &tbl.schema,
            batch,
            &build_opts,
            &mut alloc_block,
        )?
        else {
            return Ok(());
        };
        let mut dir = read_dir(host, tbl.rel, None)?;
        dir.segs.push(built.entry);
        let mut meta = read_meta(host, tbl.rel)?;
        meta.flags |= SIFT_TBL_META_FLAG;
        let next_sb_vb =
            (self.cur_vblock + 1).div_ceil(SIFT_SB_PAGES as u64) * SIFT_SB_PAGES as u64;
        meta.sum_dl = meta.sum_dl.max(next_sb_vb);
        meta.high_water = meta.high_water.max(built.max_blk.as_u32() + 1);
        let _ = publish_dir(
            host,
            tbl.rel,
            &mut meta,
            &dir.segs,
            &[],
            ChainCaps::default(),
            0,
            ChainBelowMode::Defer,
            |_| Ok(Some(alloc_block()?)),
        )?;
        self.published_segments.push(built);
        // Advance vblock to next superblock boundary so each segment owns disjoint superblocks.
        self.cur_vblock = next_sb_vb;
        self.cur_off = 0;
        tbl.refresh_full(host)?;
        Ok(())
    }

    /// Flushes any buffered rows into a final column segment (`sift_tbl_load_finish`).
    pub fn finish<H: Host, A>(
        mut self,
        host: &H,
        tbl: &mut F1TableRel,
        alloc_block: A,
    ) -> Result<Vec<BuiltTableSegment>, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        self.flush_segment(host, tbl, alloc_block)?;
        Ok(self.published_segments)
    }
}

// ============================================================================
// VACUUM FULL / CLUSTER Bulk Rewrite (`table/f1/bulk.c`)
// ============================================================================

/// Bulk rewrite builder for `VACUUM FULL` / `CLUSTER` (`SiftTblBulk` in `bulk.c`).
#[derive(Debug)]
pub struct F1BulkRewrite {
    rows: Vec<Vec<ColValue>>,
    rows_per_seg: usize,
}

impl F1BulkRewrite {
    pub fn begin(rows_per_seg: usize) -> Self {
        Self {
            rows: Vec::new(),
            rows_per_seg: rows_per_seg.max(1),
        }
    }

    pub fn add_row(&mut self, vals: Vec<ColValue>) {
        self.rows.push(vals);
    }

    /// Copies all stored rows from `old_tbl` accepted by `keep` (`sift_tbl_bulk_copy`).
    pub fn copy_from_old<H: Host, O: F1XidOracle, F>(
        &mut self,
        host: &H,
        old_tbl: &mut F1TableRel,
        oracle: &O,
        mut keep: F,
    ) -> Result<usize, SiftError>
    where
        F: FnMut(&crate::mvcc::F1RowVer) -> bool,
    {
        let mut scan =
            F1TableScan::begin(host, old_tbl, crate::mvcc::F1Snapshot::Any, 0, u32::MAX)?;
        let mut kept = 0usize;
        while let Some(stored) = scan.next_stored(oracle)? {
            if keep(&stored.ver) {
                self.rows.push(stored.row.vals);
                kept += 1;
            }
        }
        Ok(kept)
    }

    /// Sorts rows by `new_tbl.options.key_order` (if configured, nulls last), assigns
    /// dense TIDs starting at `(0, 1)`, writes immutable column segments, and publishes
    /// them onto `new_tbl` in a single atomic directory switch (`sift_tbl_bulk_finish`).
    pub fn finish<H: Host, A>(
        mut self,
        host: &H,
        new_tbl: &mut F1TableRel,
        mut alloc_block: A,
    ) -> Result<Vec<BuiltTableSegment>, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        new_tbl.ensure_init(host, &mut alloc_block)?;
        let key_cols = new_tbl.options.key_order_cols(&new_tbl.schema);
        if !key_cols.is_empty() {
            self.rows
                .sort_by(|a, b| compare_rows_by_cols(a, b, &key_cols));
        }

        let build_opts = TableSegBuildOpts::from_table_opts(&new_tbl.options, &new_tbl.schema);
        let mut built_all = Vec::new();
        let mut next_vb = 0u64;
        let mut max_blk = BlockNo::new(0);

        for chunk in self.rows.chunks(self.rows_per_seg) {
            let mut vrows = Vec::with_capacity(chunk.len());
            let mut vb = next_vb;
            let mut off = 0u16;
            for vals in chunk {
                if off >= SIFT_TBL_MAX_OFF {
                    vb += 1;
                    off = 0;
                }
                off += 1;
                vrows.push(VersionedRow {
                    row: ColRow::new(sift_key_make(vb as u32, off), vals.clone()),
                    xmin: FROZEN_XID,
                    cmin: 0,
                });
            }
            if let Some(b) = build_table_column_segment(
                host,
                new_tbl.rel,
                &new_tbl.schema,
                vrows,
                &build_opts,
                &mut alloc_block,
            )? {
                if b.max_blk.as_u32() > max_blk.as_u32() {
                    max_blk = b.max_blk;
                }
                built_all.push(b);
            }
            next_vb = (vb + 1).div_ceil(SIFT_SB_PAGES as u64) * SIFT_SB_PAGES as u64;
        }

        let mut dir = read_dir(host, new_tbl.rel, None)?;
        for b in &built_all {
            dir.segs.push(b.entry);
        }
        let mut meta = read_meta(host, new_tbl.rel)?;
        meta.flags |= SIFT_TBL_META_FLAG;
        meta.sum_dl = meta.sum_dl.max(next_vb);
        meta.high_water = meta.high_water.max(max_blk.as_u32() + 1);
        crate::maint_verify::publish_dir_default(
            host,
            new_tbl.rel,
            &mut meta,
            &dir.segs,
            &mut alloc_block,
        )?;
        new_tbl.refresh_full(host)?;
        Ok(built_all)
    }
}

fn compare_rows_by_cols(a: &[ColValue], b: &[ColValue], cols: &[usize]) -> Ordering {
    for &c in cols {
        let va = a.get(c);
        let vb = b.get(c);
        let ord = match (va.filter(|v| !v.is_null()), vb.filter(|v| !v.is_null())) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater, // nulls last
            (Some(_), None) => Ordering::Less,
            (Some(x), Some(y)) => {
                if let (Some(xi), Some(yi)) = (x.as_i64(), y.as_i64()) {
                    xi.cmp(&yi)
                } else if let (Some(xf), Some(yf)) = (x.as_f64(), y.as_f64()) {
                    f8_to_key(xf).cmp(&f8_to_key(yf))
                } else {
                    x.as_bytes().unwrap_or(&[]).cmp(y.as_bytes().unwrap_or(&[]))
                }
            }
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}
