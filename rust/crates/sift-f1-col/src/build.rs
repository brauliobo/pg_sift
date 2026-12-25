#![forbid(unsafe_code)]

//! Format 1 index build, empty init, and streaming write-buffer promotion
//! (`src/col/f1/build/*`).

use std::collections::{BTreeMap, HashMap};

use sift_codec::CcPolicy;
use sift_col_api::{
    ColRow, ColSchema, ColStore, ColValue, SIFT_COL_FORMAT_GORDER, SIFT_COL_FORMAT_KEYED,
    SIFT_COL_FORMAT_MINOR_DEFAULT, SIFT_COL_FORMAT_TABFIRST, SIFT_COL_META_FLAG, f8_to_key,
};
use sift_f1_store::dict::{DICT_LOOKUP_COUNT, DictSerializeOpts, F1Dict};
use sift_f1_store::dirchain::{ChainBelowMode, ChainCaps};
use sift_f1_store::enc::{
    ChunkMeta, SiftCZone, encode_colk_unit, encode_colu_unit, encode_i64_chunk, encode_str_chunk,
};
use sift_f1_store::f1_preagg::{CubeMeasureData, F1CubeBlob, F1CubeDim, F1LeafAgg};
use sift_f1_store::f1_scope::SegmentScopeMeta;
use sift_f1_store::gorder::{CogdBlock, CogdBuildOpts, CogdTrailer, build_cogd_block};
use sift_f1_store::live::{LiveRun, payload_pages};
use sift_f1_store::seg::{F1SegmentBuildInput, F1UnitInput, write_f1_segment};
use sift_f1_store::store::{init_store, publish_dir, read_dir, read_meta, reserve_gen};
use sift_f1_store::wire::{
    SIFT_FORMAT_MINOR_BASE, SIFT_SEG_BYKEY, SIFT_SEG_KEYED, SiftMetaPage, SiftSegEntry,
};
use sift_host::{BlockNo, CommitProof, Host, RelHandle, SiftError};

use crate::order::{ExternalRowSorter, SortKeySpec, cut_rows_into_units};
use crate::to_store_col;
use crate::wbuf::WbufStream;

/// Configuration for building an immutable Format 1 column segment (`F1BuildConfig`).
#[derive(Clone, Debug)]
pub struct F1BuildConfig {
    pub format_minor: u8,
    pub key_cut: Vec<SortKeySpec>,
    pub tabfirst: bool,
    pub unit_rows: usize,
    pub sort_run_limit: usize,
    pub cube_dims: Vec<usize>,
    pub cube_measures: Vec<usize>,
    pub gorder_cols: Vec<usize>,
    pub dict_counts: bool,
    pub policy: CcPolicy,
    pub scope_meta: SegmentScopeMeta,
}

impl Default for F1BuildConfig {
    fn default() -> Self {
        Self {
            format_minor: SIFT_COL_FORMAT_MINOR_DEFAULT,
            key_cut: Vec::new(),
            tabfirst: true,
            unit_rows: 4096,
            sort_run_limit: 8192,
            cube_dims: Vec::new(),
            cube_measures: Vec::new(),
            gorder_cols: Vec::new(),
            dict_counts: true,
            policy: CcPolicy::default(),
            scope_meta: SegmentScopeMeta::default(),
        }
    }
}

/// Built Format 1 segment metadata plus optional in-memory `COGD` global-order blocks
/// and segment-level key table (`Ktab`) summaries.
#[derive(Clone, Debug)]
pub struct BuiltF1Segment {
    pub entry: SiftSegEntry,
    pub live: LiveRun,
    /// Per-column `COGD` global order blocks built for `cfg.gorder_cols`.
    pub gorders: HashMap<usize, CogdBlock>,
    /// Per-column segment-level key tables (`leaf -> F1CubeDim` over entire segment).
    pub ktabs: HashMap<usize, F1CubeDim>,
}

/// Initializes an empty Format 1 `sift_col` index on Block 0 and Block 1 (`ambuildempty`).
pub fn ambuildempty<H: Host>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
) -> Result<CommitProof, SiftError> {
    let meta = SiftMetaPage {
        format_minor: SIFT_FORMAT_MINOR_BASE,
        analyzer_hash: schema.hash,
        flags: SIFT_COL_META_FLAG,
        ..SiftMetaPage::default()
    };
    init_store(host, rel, &meta)
}

/// Builds a single immutable Format 1 segment from `rows`, writes all pages to `host`,
/// and returns [`BuiltF1Segment`] (does not publish the directory yet).
pub fn build_segment_from_rows<H: Host, A>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    rows: Vec<ColRow>,
    cfg: &F1BuildConfig,
    mut alloc_block: A,
) -> Result<BuiltF1Segment, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let ncols = schema.ncols();
    let generation = reserve_gen(host, rel)?;

    // Sort rows when key_cut is active, otherwise keep TID order per superblock.
    let ordered_rows = if !cfg.key_cut.is_empty() {
        let mut sorter =
            ExternalRowSorter::new(schema.clone(), cfg.key_cut.clone(), cfg.sort_run_limit);
        for r in rows {
            sorter.push(r);
        }
        sorter.finish()
    } else {
        rows
    };

    let cut_units = cut_rows_into_units(ordered_rows, &cfg.key_cut, cfg.unit_rows)?;
    let stores: Vec<sift_f1_store::enc::ColStore> =
        schema.cols.iter().map(|d| to_store_col(d.store)).collect();

    // 1. Build per-segment string dictionaries for all `ColStore::Str` leaves.
    let mut dict_maps: Vec<Option<HashMap<Vec<u8>, u32>>> = vec![None; ncols];
    let mut dict_strings: Vec<Vec<Vec<u8>>> = vec![Vec::new(); ncols];
    let mut dict_row_counts: Vec<Vec<u32>> = vec![Vec::new(); ncols];
    for (c, dm) in dict_maps.iter_mut().enumerate().take(ncols) {
        if schema.cols[c].store == ColStore::Str {
            *dm = Some(HashMap::new());
        }
    }
    for u in &cut_units {
        for r in &u.rows {
            for c in 0..ncols {
                if schema.cols[c].store != ColStore::Str {
                    continue;
                }
                if schema.cols[c].parent >= 0 {
                    for ev in &r.elems[c] {
                        if let Some(b) = ev.as_bytes() {
                            intern_seg_str(
                                &mut dict_maps[c],
                                &mut dict_strings[c],
                                &mut dict_row_counts[c],
                                b,
                            );
                        }
                    }
                } else if let Some(b) = r.vals[c].as_bytes() {
                    intern_seg_str(
                        &mut dict_maps[c],
                        &mut dict_strings[c],
                        &mut dict_row_counts[c],
                        b,
                    );
                }
            }
        }
    }

    let mut f1_dicts: Vec<Option<(F1Dict, DictSerializeOpts)>> = Vec::with_capacity(ncols);
    for c in 0..ncols {
        if schema.cols[c].store == ColStore::Str && !dict_strings[c].is_empty() {
            let refs: Vec<&[u8]> = dict_strings[c].iter().map(Vec::as_slice).collect();
            let dict = if cfg.dict_counts {
                F1Dict::from_strings_with_counts(&refs, dict_row_counts[c].clone())?
            } else {
                F1Dict::from_strings(&refs)?
            };
            let opts = DictSerializeOpts {
                form: DICT_LOOKUP_COUNT,
                hashed: true,
                pack_perm: true,
                tsig: false,
                policy: Some(cfg.policy),
            };
            f1_dicts.push(Some((dict, opts)));
        } else {
            f1_dicts.push(None);
        }
    }

    // 2. Encode each unit (`COLU` or `COLK`), zones, 128-bit leaf aggs, and mini-cubes.
    let mut unit_inputs = Vec::with_capacity(cut_units.len());
    let mut gorder_acc: HashMap<usize, Vec<(Option<i64>, u64)>> = HashMap::new();
    for &gc in &cfg.gorder_cols {
        gorder_acc.insert(gc, Vec::new());
    }
    let mut ktab_rows: Vec<(Vec<Option<i64>>, u32)> = Vec::new();

    for u in &cut_units {
        let nrows = u.rows.len();
        let keys: Vec<u64> = u.rows.iter().map(|r| r.tid).collect();
        let mut chunks: Vec<Option<Vec<u8>>> = Vec::with_capacity(ncols);
        let mut zones: Vec<SiftCZone> = Vec::with_capacity(ncols);
        let mut leaf_aggs: Vec<Option<F1LeafAgg>> = Vec::with_capacity(ncols);
        let mut unit_col_keys: Vec<Vec<Option<i64>>> = vec![Vec::new(); ncols];

        for c in 0..ncols {
            let def = &schema.cols[c];
            let vals_iter: Vec<&ColValue> = if def.parent >= 0 {
                u.rows.iter().flat_map(|r| r.elems[c].iter()).collect()
            } else {
                u.rows.iter().map(|r| &r.vals[c]).collect()
            };
            let n = vals_iter.len();
            let (nulls_bm, ovf_bm) = crate::scan_decode::collect_null_ovf_bitmaps(
                vals_iter.iter().map(|v| (v.is_null(), v.overflow)),
                n,
            );
            let meta = ChunkMeta {
                nulls: nulls_bm.as_deref(),
                ovf: ovf_bm.as_deref(),
                ovf_tags: None,
                kinds: Default::default(),
            };

            if def.store == ColStore::Var {
                let slices: Vec<&[u8]> = vals_iter
                    .iter()
                    .map(|v| v.as_bytes().unwrap_or(&[]))
                    .collect();
                let ch = encode_str_chunk(host, &slices, &meta, &cfg.policy, false)?;
                chunks.push(Some(ch));
                let dummy = vec![0i64; n];
                zones.push(SiftCZone::from_i64(&dummy, meta.nulls, meta.ovf, stores[c]));
                leaf_aggs.push(None);
                continue;
            }

            let mut kvals = vec![0i64; n];
            let mut opt_keys = Vec::with_capacity(n);
            for (i, v) in vals_iter.iter().enumerate() {
                if v.is_null() || v.overflow {
                    opt_keys.push(None);
                    continue;
                }
                let k = match def.store {
                    ColStore::Int => v.as_i64().unwrap_or(0),
                    ColStore::F4 | ColStore::F8 => f8_to_key(v.as_f64().unwrap_or(0.0)),
                    ColStore::Str => {
                        let b = v.as_bytes().unwrap_or(&[]);
                        dict_maps[c]
                            .as_ref()
                            .and_then(|m| m.get(b).copied())
                            .map_or(0, i64::from)
                    }
                    ColStore::Var => 0,
                };
                kvals[i] = k;
                opt_keys.push(Some(k));
            }

            if let Some(acc) = gorder_acc.get_mut(&c)
                && def.parent < 0
            {
                for (i, &tid) in keys.iter().enumerate() {
                    acc.push((opt_keys[i], tid));
                }
            }

            let zone = SiftCZone::from_i64(&kvals, meta.nulls, meta.ovf, stores[c]);
            let lagg = if stores[c] == sift_f1_store::enc::ColStore::Int {
                Some(F1LeafAgg::compute(&kvals, meta.nulls))
            } else {
                None
            };
            let ch = encode_i64_chunk(host, &kvals, &meta, None)?;
            chunks.push(Some(ch));
            zones.push(zone);
            leaf_aggs.push(lagg);
            if def.parent < 0 {
                unit_col_keys[c] = opt_keys;
            }
        }

        // Build unit mini-cube for configured dimensions/measures.
        let cube_blob = if !cfg.cube_dims.is_empty() && nrows > 0 {
            let mut dims = Vec::new();
            for &dim_col in &cfg.cube_dims {
                if dim_col < ncols && schema.cols[dim_col].parent < 0 {
                    dims.push(build_cube_dim(
                        dim_col as u32,
                        &unit_col_keys[dim_col],
                        &cfg.cube_measures,
                        &unit_col_keys,
                        &stores,
                    ));
                }
            }
            if dims.is_empty() {
                Vec::new()
            } else {
                F1CubeBlob { dims }.encode()?
            }
        } else {
            Vec::new()
        };

        // Accumulate segment-level key table inputs.
        if !cfg.cube_dims.is_empty() {
            for r in 0..nrows {
                let row_keys: Vec<Option<i64>> = (0..ncols)
                    .map(|c| unit_col_keys[c].get(r).copied().flatten())
                    .collect();
                ktab_rows.push((row_keys, 1));
            }
        }

        let encoded_unit = if u.keyed {
            encode_colk_unit(&keys, &chunks, cfg.tabfirst)?
        } else {
            encode_colu_unit(u.unit_id, &keys, &chunks)?
        };
        unit_inputs.push(F1UnitInput {
            sb: u.unit_id,
            nrows: nrows as u32,
            encoded_unit,
            zones,
            leaf_aggs,
            cube_blob,
            vers: None,
        });
    }

    // Determine effective format minor.
    let mut format_minor = cfg.format_minor;
    if !cfg.key_cut.is_empty() {
        format_minor = format_minor.max(if cfg.tabfirst {
            SIFT_COL_FORMAT_TABFIRST
        } else {
            SIFT_COL_FORMAT_KEYED
        });
    }
    if !cfg.gorder_cols.is_empty() {
        format_minor = format_minor.max(SIFT_COL_FORMAT_GORDER);
    }

    let nsb = (unit_inputs.len() as u32).max(1);
    let total_rows: u64 = unit_inputs.iter().map(|u| u64::from(u.nrows)).sum();
    let live_pages =
        payload_pages(sift_f1_store::live::live_start_offset(nsb) + total_rows.div_ceil(8)).max(1);
    let live_first = alloc_block()?;
    for _ in 1..live_pages {
        let _ = alloc_block()?;
    }
    let hdr_blk = alloc_block()?;

    let mut scope_meta = cfg.scope_meta.clone();
    if !cfg.key_cut.is_empty() && scope_meta.cut_leaves.is_empty() {
        scope_meta.cut_leaves = cfg.key_cut.iter().map(|s| s.leaf as i16).collect();
    }

    let build_in = F1SegmentBuildInput {
        generation,
        format_minor,
        stores: stores.clone(),
        units: unit_inputs,
        dicts: f1_dicts,
        super_block: None,
        scope_meta,
        net_payload: None,
    };
    let (mut entry, live) =
        write_f1_segment(host, rel, build_in, &mut alloc_block, live_first, hdr_blk)?;
    if !cfg.key_cut.is_empty() {
        entry.flags |= SIFT_SEG_KEYED | SIFT_SEG_BYKEY;
    }

    // Build COGD v1 global-order blocks for requested columns.
    let mut gorders = HashMap::new();
    for (col, mut pairs) in gorder_acc {
        pairs.sort_by(|a, b| match (a.0, b.0) {
            (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.1.cmp(&b.1)),
            (Some(_), None) => core::cmp::Ordering::Less,
            (None, Some(_)) => core::cmp::Ordering::Greater,
            (None, None) => a.1.cmp(&b.1),
        });
        let nvals = pairs.iter().take_while(|p| p.0.is_some()).count() as u32;
        let gkeys: Vec<i64> = pairs.iter().map(|p| p.0.unwrap_or(0)).collect();
        let gaddrs: Vec<u64> = pairs.iter().map(|p| p.1).collect();
        let opts = CogdBuildOpts {
            policy: cfg.policy,
            ..CogdBuildOpts::default()
        };
        let raw = build_cogd_block(host, &gkeys, &gaddrs, nvals, &opts, &CogdTrailer::None)?;
        let blk = CogdBlock::parse(&raw)?;
        gorders.insert(col, blk);
    }

    // Build segment-level key tables (`ktabs`) for cube dimensions.
    let mut ktabs = HashMap::new();
    if !ktab_rows.is_empty() {
        let mut all_cols: Vec<Vec<Option<i64>>> = vec![Vec::with_capacity(ktab_rows.len()); ncols];
        for (rk, _) in &ktab_rows {
            for c in 0..ncols {
                all_cols[c].push(rk[c]);
            }
        }
        for &dim_col in &cfg.cube_dims {
            if dim_col < ncols && schema.cols[dim_col].parent < 0 {
                ktabs.insert(
                    dim_col,
                    build_cube_dim(
                        dim_col as u32,
                        &all_cols[dim_col],
                        &cfg.cube_measures,
                        &all_cols,
                        &stores,
                    ),
                );
            }
        }
    }

    Ok(BuiltF1Segment {
        entry,
        live,
        gorders,
        ktabs,
    })
}

fn intern_seg_str(
    map: &mut Option<HashMap<Vec<u8>, u32>>,
    strings: &mut Vec<Vec<u8>>,
    counts: &mut Vec<u32>,
    bytes: &[u8],
) {
    if let Some(m) = map.as_mut() {
        if let Some(&code) = m.get(bytes) {
            counts[code as usize] += 1;
        } else {
            let code = strings.len() as u32;
            strings.push(bytes.to_vec());
            counts.push(1);
            m.insert(bytes.to_vec(), code);
        }
    }
}

fn build_cube_dim(
    dim_leaf: u32,
    dim_vals: &[Option<i64>],
    measures: &[usize],
    all_cols: &[Vec<Option<i64>>],
    stores: &[sift_f1_store::enc::ColStore],
) -> F1CubeDim {
    let mut groups: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    let mut null_rows: Vec<usize> = Vec::new();
    for (row_idx, &v) in dim_vals.iter().enumerate() {
        match v {
            Some(k) => groups.entry(k).or_default().push(row_idx),
            None => null_rows.push(row_idx),
        }
    }
    let has_null = !null_rows.is_empty();
    let mut keys = Vec::with_capacity(groups.len() + usize::from(has_null));
    let mut counts = Vec::with_capacity(groups.len() + usize::from(has_null));
    let mut group_row_lists: Vec<Vec<usize>> =
        Vec::with_capacity(groups.len() + usize::from(has_null));
    for (k, rows) in groups {
        keys.push(k);
        counts.push(rows.len() as u32);
        group_row_lists.push(rows);
    }
    if has_null {
        keys.push(0);
        counts.push(null_rows.len() as u32);
        group_row_lists.push(null_rows);
    }

    let mut meas_data = Vec::new();
    for &mleaf in measures {
        if mleaf >= stores.len() || all_cols[mleaf].len() != dim_vals.len() {
            continue;
        }
        if stores[mleaf] == sift_f1_store::enc::ColStore::Float {
            let mut nn = Vec::with_capacity(group_row_lists.len());
            let mut sum = Vec::with_capacity(group_row_lists.len());
            for rlist in &group_row_lists {
                let mut c_nn = 0u32;
                let mut s = 0.0f64;
                for &r in rlist {
                    if let Some(k) = all_cols[mleaf][r] {
                        c_nn += 1;
                        s += sift_col_api::f8_from_key(k);
                    }
                }
                nn.push(c_nn);
                sum.push(s);
            }
            meas_data.push(CubeMeasureData::Float {
                leaf: mleaf as u16,
                nn,
                sum,
                min: None,
                max: None,
            });
        } else {
            let mut nn = Vec::with_capacity(group_row_lists.len());
            let mut sum = Vec::with_capacity(group_row_lists.len());
            let mut mn = Vec::with_capacity(group_row_lists.len());
            let mut mx = Vec::with_capacity(group_row_lists.len());
            for rlist in &group_row_lists {
                let mut c_nn = 0u32;
                let mut s = 0i128;
                let mut lo = i64::MAX;
                let mut hi = i64::MIN;
                for &r in rlist {
                    if let Some(k) = all_cols[mleaf][r] {
                        c_nn += 1;
                        s += i128::from(k);
                        lo = lo.min(k);
                        hi = hi.max(k);
                    }
                }
                nn.push(c_nn);
                sum.push(s);
                mn.push(if c_nn > 0 { lo } else { 0 });
                mx.push(if c_nn > 0 { hi } else { 0 });
            }
            meas_data.push(CubeMeasureData::Int {
                leaf: mleaf as u16,
                nn,
                sum,
                min: Some(mn),
                max: Some(mx),
            });
        }
    }

    F1CubeDim {
        leaf: dim_leaf,
        has_null,
        minmax: true,
        keys,
        counts,
        measures: meas_data,
    }
}

/// Full initial index build (`ambuild`): initializes Block 0/1, builds segment, publishes directory.
pub fn ambuild<H: Host, A>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    rows: Vec<ColRow>,
    cfg: &F1BuildConfig,
    mut alloc_block: A,
) -> Result<(CommitProof, Option<BuiltF1Segment>), SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let init_proof = ambuildempty(host, rel, schema)?;
    if rows.is_empty() {
        return Ok((init_proof, None));
    }
    let built = build_segment_from_rows(host, rel, schema, rows, cfg, &mut alloc_block)?;
    let mut meta = read_meta(host, rel)?;
    meta.ndocs = built.entry.ndocs;
    meta.next_gen = meta.next_gen.max(built.entry.generation + 1);
    update_meta_hwm(host, rel, &mut meta, &built.entry)?;

    let _pub = publish_dir(
        host,
        rel,
        &mut meta,
        &[built.entry],
        &[],
        ChainCaps::default(),
        0,
        ChainBelowMode::Defer,
        |_| Ok(Some(alloc_block()?)),
    )?;
    Ok((init_proof, Some(built)))
}

/// Streaming promotion from a [`WbufStream`] into a new immutable segment (`col/f1/maint/promote.c`).
pub fn build_from_wbuf<H: Host, A>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    stream: WbufStream,
    cfg: &F1BuildConfig,
    alloc_block: A,
) -> Result<Option<BuiltF1Segment>, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    if stream.total_rows() == 0 {
        return Ok(None);
    }
    let rows = stream.into_all_rows();
    let built = build_segment_from_rows(host, rel, schema, rows, cfg, alloc_block)?;
    Ok(Some(built))
}

/// Updates `meta.high_water` to cover all blocks referenced by `entry` and current directory.
pub fn update_meta_hwm<H: Host>(
    host: &H,
    rel: RelHandle,
    meta: &mut SiftMetaPage,
    entry: &SiftSegEntry,
) -> Result<(), SiftError> {
    meta.high_water = meta.high_water.max(entry.header_blk + 1);
    if entry.kind == sift_f1_store::wire::SiftSegKind::Immutable as u8 {
        let hdr = sift_f1_store::store::read_seghdr(host, rel, entry)?;
        for ext in &hdr.extents {
            meta.high_water = meta.high_water.max(ext.end_raw());
        }
        if hdr.live_npages > 0 {
            meta.high_water = meta.high_water.max(hdr.live_first + hdr.live_npages);
        }
    }
    let cur = read_dir(host, rel, None)?;
    if let Some(chain) = cur.chain {
        for b in chain.blocks {
            meta.high_water = meta.high_water.max(b.as_u32() + 1);
        }
    }
    Ok(())
}
