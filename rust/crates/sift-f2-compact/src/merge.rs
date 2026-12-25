//! K-way sorted compaction merge (`merge.{h,c}`, `compact.c`) reusing
//! `sift-f2-l0::LoserTree`, dead-row stripping against `DV20` + MVCC horizon,
//! epoch splitting, and atomic manifest publish with FSM extent retirement.

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons};
use sift_f2_l0::{
    FROZEN_XID, INVALID_XID, LoserTree, PartSpec, RowBuf, RowBufCursor, XidOracle, XidStatus,
};
use sift_f2_manifest::{
    BoundBytes, ManifestEngine, SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_HAS_TIME0,
    SIFT_PART_FLAG_HAS_TIME1, SiftPartDesc,
};
use sift_f2_part::{
    Part, PartHost, SecInput, SiftZone, TidHashBuilder, encode_tid_offsets, encode_zones, open_part,
};
use sift_f2_wire::key_marks::{KeyMarksBuilder, SiftKeySpec};
use sift_f2_wire::tags::{SIFT_PART_FLAG_UNFROZEN, SIFT_PART_FLAG_UNKEYED, SiftSectionTag};
use sift_granule::{
    GDESC_ALL_FROZEN, GDESC_SINGLE_XACT, GRANULE_DESC_SIZE, GRANULE_ROWS, GranuleView,
};
use sift_host::{Host, RelHandle, SiftError};

use crate::alloc::{
    CompactPartMeta, commit_compaction_swap, effective_compress_tier, encode_row_vers,
    read_part_granules, resolve_partition_inputs, row_ver_at, write_compacted_part,
};
use crate::dead::{CompactAction, CompactFailReason, CompactResult, load_compact_dead};
use crate::epoch::{CompactCut, cut_splits, epoch_of_row, part_flag};
use crate::join::join_parts_zero_decode;
use crate::tiered::{DEFAULT_DEAD_REWRITE_PCT, SIFT_MAX_PART_LEVEL};

/// Input granule scheduling order across `n` inputs (`SiftCompactMerge`).
#[derive(Clone, Debug)]
pub struct MergeSchedule {
    pub sequential: bool,
    pub bounds: Vec<BoundBytes>,
    pub done: Vec<bool>,
}

impl MergeSchedule {
    pub fn begin(inputs: &[SiftPartDesc], sequential: bool) -> Self {
        let bounds = inputs.iter().map(|d| d.key_lo).collect();
        let done = vec![false; inputs.len()];
        Self {
            sequential,
            bounds,
            done,
        }
    }

    pub fn next_input(&self) -> Option<usize> {
        let mut least: Option<usize> = None;
        for i in 0..self.bounds.len() {
            if self.done[i] {
                continue;
            }
            if self.sequential {
                return Some(i);
            }
            if least.is_none_or(|l| self.bounds[i] < self.bounds[l]) {
                least = Some(i);
            }
        }
        least
    }

    pub fn mark_done(&mut self, i: usize) {
        if i < self.done.len() {
            self.done[i] = true;
        }
    }

    pub fn advance_bound(&mut self, i: usize, rb: &RowBuf) {
        if self.sequential || i >= self.bounds.len() {
            return;
        }
        for k in &rb.keys {
            if k.bytes > self.bounds[i] {
                self.bounds[i] = k.bytes;
            }
        }
    }

    pub fn has_row_past_next(&self, rb: &RowBuf) -> bool {
        let Some(next) = self.next_input() else {
            return false;
        };
        rb.keys.iter().any(|k| k.bytes > self.bounds[next])
    }
}

/// Stable input ordering by `key_lo`, breaking ties by original slot (`sift_compact_key_order`).
pub fn key_order(inputs: &[SiftPartDesc]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..inputs.len()).collect();
    order.sort_by(|&x, &y| {
        inputs[x]
            .key_lo
            .cmp(&inputs[y].key_lo)
            .then_with(|| x.cmp(&y))
    });
    order
}

/// Options controlling compaction execution (`execute_compaction`).
#[derive(Clone, Debug)]
pub struct CompactExecOpts {
    pub action: CompactAction,
    pub cut: CompactCut,
    pub horizon: u64,
    pub keep_level: bool,
    pub keep_dead: bool,
    pub granule_rows: usize,
    pub dead_rewrite_pct: u64,
    pub key_spec: Option<SiftKeySpec>,
    pub allow_micro_join: bool,
}

impl Default for CompactExecOpts {
    fn default() -> Self {
        Self {
            action: CompactAction::TryJoin,
            cut: CompactCut::none(),
            horizon: u64::MAX,
            keep_level: false,
            keep_dead: false,
            granule_rows: GRANULE_ROWS,
            dead_rewrite_pct: DEFAULT_DEAD_REWRITE_PCT,
            key_spec: None,
            allow_micro_join: true,
        }
    }
}

/// Reads all granules from `part` into a [`RowBuf`], filtering settled dead rows and
/// aborted inserters while freezing rows committed before `horizon`.
#[allow(clippy::too_many_arguments)]
pub fn read_part_filtered<H: Host + PartHost, O: XidOracle + ?Sized>(
    host: &H,
    rel: RelHandle,
    part: &Part,
    desc: &SiftPartDesc,
    spec: &PartSpec,
    horizon: u64,
    keep_dead: bool,
    oracle: &O,
    res: &mut CompactResult,
) -> Result<(RowBuf, Vec<u16>, bool), SiftError> {
    let pg = read_part_granules(host, rel, part, &format!("part {}", desc.part_gen))?;
    let (gdescs, grows, data_bytes) = (pg.gdescs, pg.grows, pg.data);
    let ng = gdescs.len();

    let dead = load_compact_dead(host, rel, desc, ng, &grows, horizon, oracle)?;
    if dead.unsettled && !keep_dead {
        return Ok((RowBuf::new(spec), grows, true));
    }
    res.stripped_xid = res.stripped_xid.max(dead.stripped_xid);

    let vers_bytes = part.read_section(host, rel, SiftSectionTag::SecVers as u16)?;
    let mut rb = RowBuf::new(spec);
    for (g, gd) in gdescs.iter().enumerate() {
        let start = gd.data_off as usize;
        let end = start + gd.data_len as usize;
        let gv = GranuleView::open(&data_bytes[start..end], Some(gd), None)?;
        let fallback_xmin = if (gd.flags & GDESC_ALL_FROZEN) != 0 {
            FROZEN_XID
        } else {
            gd.min_xid as u32
        };
        let has_per_row_vers = (gd.flags & (GDESC_ALL_FROZEN | GDESC_SINGLE_XACT)) == 0;
        let mut gran_rb = RowBuf::new(spec);
        gran_rb.append_from_granule(
            &gv,
            spec,
            fallback_xmin,
            gd.single_cmin,
            0,
            gv.nrows(),
            None,
            host,
        )?;
        for r in 0..gran_rb.len() {
            res.rows_in += 1;
            if !keep_dead && dead.settled.is_dead(g, r as u16) {
                res.dead_dropped += 1;
                continue;
            }
            let (row_xmin, row_cmin) = if has_per_row_vers {
                row_ver_at(vers_bytes.as_deref(), gd.row_base as usize + r)
                    .unwrap_or((gran_rb.xmin[r], gran_rb.cmin[r]))
            } else {
                (gran_rb.xmin[r], gran_rb.cmin[r])
            };
            let final_xmin = if row_xmin == FROZEN_XID || row_xmin == INVALID_XID {
                FROZEN_XID
            } else {
                match oracle.status(row_xmin) {
                    XidStatus::Aborted if !keep_dead => {
                        res.aborted_dropped += 1;
                        continue;
                    }
                    XidStatus::Committed if u64::from(row_xmin) < horizon => {
                        res.frozen += 1;
                        res.stripped_xid = res.stripped_xid.max(u64::from(row_xmin));
                        FROZEN_XID
                    }
                    _ => row_xmin,
                }
            };
            rb.copy_row_from(&gran_rb, r, final_xmin, row_cmin, 0)?;
        }
    }
    Ok((rb, grows, false))
}

/// K-way sorted merge of `inputs` using [`sift_f2_l0::LoserTree`] + [`RowBufCursor`].
pub fn kway_merge_rowbufs(inputs: &[RowBuf], spec: &PartSpec) -> Result<RowBuf, SiftError> {
    let cursors: Vec<RowBufCursor<'_>> = inputs
        .iter()
        .filter(|rb| !rb.is_empty())
        .map(|rb| RowBufCursor::new(rb, spec))
        .collect();
    if cursors.is_empty() {
        return Ok(RowBuf::new(spec));
    }
    let mut lt = LoserTree::new(cursors);
    let mut merged = RowBuf::new(spec);
    while let Some((_, cur)) = lt.winner() {
        let pos = cur.pos;
        let src = cur.rb;
        merged.copy_row_from(src, pos, src.xmin[pos], src.cmin[pos], 0)?;
        lt.advance();
    }
    Ok(merged)
}

/// Computes per-(column, granule) [`SiftZone`]s for rows `[r0..r1)` of `rb`.
pub(crate) fn compute_granule_zones(rb: &RowBuf, r0: usize, r1: usize) -> Vec<SiftZone> {
    let mut zones = Vec::with_capacity(rb.ncols());
    for c in 0..rb.ncols() {
        let isnull = &rb.cols[c].isnull[r0..r1];
        let z = match &rb.cols[c].values {
            sift_f2_l0::ColValues::Int(v) => SiftZone::from_ints(&v[r0..r1], Some(isnull)),
            sift_f2_l0::ColValues::F8(v) => SiftZone::from_floats(&v[r0..r1], Some(isnull)),
            sift_f2_l0::ColValues::Str(_) => SiftZone {
                min_raw: 0,
                max_raw: 0,
                nnull: isnull.iter().filter(|&&b| b).count() as u32,
                flags: sift_f2_part::SIFT_ZONE_NONE,
            },
        };
        zones.push(z);
    }
    zones
}

/// Encodes a sorted [`RowBuf`] into an immutable `PHD2` part on disk via [`FsmPartAlloc`],
/// returning the populated [`SiftPartDesc`] ready for manifest commit.
#[allow(clippy::too_many_arguments)]
pub fn write_rowbuf_as_part<H: Host + PartHost, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
    part_id: u32,
    part_gen: u64,
    level: u8,
    tier_flags: u16,
    rb: &RowBuf,
    spec: &PartSpec,
    granule_rows: usize,
    key_spec: Option<SiftKeySpec>,
    horizons: &FsmHorizons,
) -> Result<(SiftPartDesc, u64), SiftError> {
    let host = engine.host();
    let nrows = rb.len();
    let step = granule_rows.clamp(1, GRANULE_ROWS);
    let tier = effective_compress_tier(host, level);

    let mut data_buf = Vec::new();
    let mut gdescs = Vec::new();
    let mut per_gran_zones: Vec<Vec<SiftZone>> = Vec::new();
    let mut tid_offsets = Vec::new();
    let mut tid_hash = TidHashBuilder::new(false);
    let mut km_builder = key_spec
        .filter(SiftKeySpec::is_valid)
        .and_then(|ks| KeyMarksBuilder::new(ks, true).ok());

    let mut min_xid = u64::MAX;
    let mut max_xid = 0u64;
    let mut all_frozen = true;
    let mut needs_sec_vers = false;
    let mut tid_min = u64::MAX;
    let mut tid_max = 0u64;

    let mut r0 = 0usize;
    while r0 < nrows {
        let r1 = (r0 + step).min(nrows);
        let (gbytes, mut gd) = rb.encode_granule_slice(spec, r0, r1, tier, host)?;
        let mut gran_frozen = true;
        let first_x = rb.xmin[r0];
        let mut single_xact = true;
        let mut g_min_xid = u64::MAX;
        let mut g_max_xid = 0u64;
        for r in r0..r1 {
            let x = rb.xmin[r];
            if x != first_x {
                single_xact = false;
            }
            if x != FROZEN_XID && x != INVALID_XID {
                gran_frozen = false;
                all_frozen = false;
                g_min_xid = g_min_xid.min(u64::from(x));
                g_max_xid = g_max_xid.max(u64::from(x));
            }
            let tid = rb.tid[r];
            tid_min = tid_min.min(tid);
            tid_max = tid_max.max(tid);
        }
        tid_hash.add_granule(&rb.tid[r0..r1]);
        if gran_frozen {
            gd.flags |= GDESC_ALL_FROZEN;
            gd.min_xid = u64::from(FROZEN_XID);
            gd.max_xid = u64::from(FROZEN_XID);
        } else {
            gd.flags &= !GDESC_ALL_FROZEN;
            if single_xact {
                gd.flags |= GDESC_SINGLE_XACT;
                gd.single_cmin = rb.cmin[r0];
            } else {
                needs_sec_vers = true;
            }
            gd.min_xid = g_min_xid;
            gd.max_xid = g_max_xid;
            min_xid = min_xid.min(g_min_xid);
            max_xid = max_xid.max(g_max_xid);
        }
        gd.data_off = data_buf.len() as u64;
        gd.data_len = gbytes.len() as u32;
        gd.row_base = r0 as u64;
        data_buf.extend_from_slice(&gbytes);
        while (data_buf.len() & 7) != 0 {
            data_buf.push(0);
        }
        gdescs.push(gd);
        per_gran_zones.push(compute_granule_zones(rb, r0, r1));
        tid_offsets.push(data_buf.len() as u32);
        if let (Some(km), Some(ks)) = (km_builder.as_mut(), key_spec) {
            let kb = (ks.key_bytes as usize).min(40);
            km.add_raw(
                &rb.keys[r0].bytes[..kb],
                Some(&rb.keys[r1 - 1].bytes[..kb]),
                false,
            )?;
        }
        r0 = r1;
    }

    let ng = gdescs.len();
    let mut gdir_bytes = Vec::with_capacity(ng * GRANULE_DESC_SIZE);
    for gd in &gdescs {
        gdir_bytes.extend_from_slice(&gd.to_bytes());
    }
    let mut zones_col_major = Vec::with_capacity(spec.ncols() * ng);
    for c in 0..spec.ncols() {
        for gz in &per_gran_zones {
            zones_col_major.push(gz[c]);
        }
    }
    let zones_slices: Vec<&[SiftZone]> = if ng > 0 {
        zones_col_major.chunks(ng).collect()
    } else {
        Vec::new()
    };

    let mut secs = vec![
        SecInput::new(SiftSectionTag::SecGranules, data_buf),
        SecInput::new(SiftSectionTag::SecGranuleDir, gdir_bytes),
        SecInput::new(SiftSectionTag::SecZones, encode_zones(&zones_slices)),
        SecInput::new(
            SiftSectionTag::SecTidOffsets,
            encode_tid_offsets(&tid_offsets),
        ),
    ];
    if needs_sec_vers {
        secs.push(SecInput::new(
            SiftSectionTag::SecVers,
            encode_row_vers(&rb.xmin, &rb.cmin),
        ));
    }
    let mut ext_flags = 0u8;
    if let Some(km) = km_builder {
        secs.push(SecInput::new(SiftSectionTag::SecKeyMarks, km.finish()?));
        ext_flags |= sift_f2_manifest::wire::SIFT_PART_EXT_KEY_MARKS;
    }
    if nrows > 0 && ng > 0 {
        secs.push(SecInput::new(
            SiftSectionTag::SecTidHash,
            tid_hash.finish()?,
        ));
        ext_flags |= sift_f2_manifest::wire::SIFT_PART_EXT_TID_HASH;
    }

    let mut part_flags = tier_flags;
    if all_frozen {
        part_flags |= SIFT_PART_FLAG_ALL_VISIBLE as u16;
    } else {
        part_flags |= SIFT_PART_FLAG_UNFROZEN as u16;
    }
    if spec.sort_cols.is_empty() {
        part_flags |= SIFT_PART_FLAG_UNKEYED as u16;
    }

    let mut time_min = [i64::MAX; 2];
    let mut time_max = [i64::MIN; 2];
    for (slot, &tc_opt) in spec.time_cols.iter().enumerate() {
        if let Some(tc) = tc_opt {
            let mut tlo = i64::MAX;
            let mut thi = i64::MIN;
            for r in 0..nrows {
                let cell = rb.cell(tc, r);
                if !cell.isnull {
                    tlo = tlo.min(cell.i);
                    thi = thi.max(cell.i);
                }
            }
            if tlo <= thi {
                time_min[slot] = tlo;
                time_max[slot] = thi;
            }
            part_flags |= if slot == 0 {
                SIFT_PART_FLAG_HAS_TIME0 as u16
            } else {
                SIFT_PART_FLAG_HAS_TIME1 as u16
            };
        }
    }

    let key_lo = rb.keys.first().map_or([0u8; 40], |k| k.bytes);
    let key_hi = rb.keys.last().map_or([0u8; 40], |k| k.bytes);
    let pm = CompactPartMeta {
        part_id,
        part_gen,
        level,
        ncols: spec.ncols() as u16,
        flags: part_flags,
        ext_flags,
        nrows: nrows as u64,
        ngranules: ng as u32,
        granule_rows: step as u32,
        all_frozen,
        min_xid,
        max_xid,
        key_lo,
        key_hi,
        tid_min: if nrows > 0 { tid_min } else { 0 },
        tid_max: if nrows > 0 { tid_max } else { 0 },
        time_min,
        time_max,
    };
    let (desc, _) = write_compacted_part(engine, &pm, secs, horizons)?;
    Ok((desc, ng as u64))
}

/// Executes a full compaction of `gens` in partition `(part_id, key_lo)`:
/// tries zero-decode join when permitted, otherwise runs K-way `LoserTree` sorted merge with
/// dead-row stripping and epoch splitting, then publishes atomically via [`ManifestEngine`]
/// and quarantines all retired input + DV extents via `FsmEngine`.
#[allow(clippy::too_many_arguments)]
pub fn execute_compaction<
    H: Host + PartHost,
    L: BlockLifecycleHooks + Copy,
    O: XidOracle + ?Sized,
>(
    engine: &ManifestEngine<'_, H, L>,
    part_id: u64,
    key_lo: BoundBytes,
    gens: &[u64],
    spec: &PartSpec,
    opts: &CompactExecOpts,
    horizons: &FsmHorizons,
    oracle: &O,
) -> Result<(Vec<SiftPartDesc>, CompactResult), SiftError> {
    let host = engine.host();
    let rel = engine.rel();
    let inputs = resolve_partition_inputs(engine, part_id, key_lo, gens)?;

    if matches!(
        opts.action,
        CompactAction::TryJoin | CompactAction::JoinOnly
    ) && let Some((out_desc, res)) = join_parts_zero_decode(
        engine,
        part_id as u32,
        &inputs,
        spec,
        opts,
        horizons,
        oracle,
    )? {
        commit_compaction_swap(
            engine,
            part_id,
            key_lo,
            gens,
            &inputs,
            vec![out_desc],
            res.stripped_xid,
            horizons,
        )?;
        return Ok((vec![out_desc], res));
    }
    if opts.action == CompactAction::JoinOnly {
        return Ok((Vec::new(), CompactResult::default()));
    }

    let mut res = CompactResult {
        nparts_in: inputs.len(),
        ..CompactResult::default()
    };
    let mut max_level = 0u8;
    let mut input_rbs = Vec::with_capacity(inputs.len());
    for d in &inputs {
        max_level = max_level.max(d.level);
        let part = open_part(host, rel, d.header_blk, d.part_gen, part_id as u32)?;
        let (mut rb, _, unsettled) = read_part_filtered(
            host,
            rel,
            &part,
            d,
            spec,
            opts.horizon,
            opts.keep_dead,
            oracle,
            &mut res,
        )?;
        if unsettled {
            res.fail_reason = CompactFailReason::UnsettledDv;
            return Ok((Vec::new(), res));
        }
        rb.sort(spec);
        if !rb.is_empty() {
            input_rbs.push(rb);
        }
    }

    let merged = kway_merge_rowbufs(&input_rbs, spec)?;
    let out_level = if opts.keep_level {
        max_level
    } else {
        (max_level + 1).min(SIFT_MAX_PART_LEVEL)
    };
    res.promoted = out_level > max_level;

    let mut epoch_buckets: Vec<(i64, RowBuf)> = Vec::new();
    if !merged.is_empty() {
        if cut_splits(&opts.cut, spec) {
            let mut by_ep: std::collections::BTreeMap<i64, RowBuf> =
                std::collections::BTreeMap::new();
            for r in 0..merged.len() {
                let ep = epoch_of_row(&opts.cut, spec, &merged, r);
                let dst = by_ep.entry(ep).or_insert_with(|| RowBuf::new(spec));
                dst.copy_row_from(&merged, r, merged.xmin[r], merged.cmin[r], 0)?;
            }
            epoch_buckets.extend(by_ep);
        } else {
            epoch_buckets.push((0, merged));
        }
    }

    let mut outputs = Vec::with_capacity(epoch_buckets.len());
    for (ep, rb) in &epoch_buckets {
        if rb.is_empty() {
            continue;
        }
        let gen_id = engine.new_gen(1)?;
        let tf = if cut_splits(&opts.cut, spec) {
            part_flag(&opts.cut, *ep)
        } else {
            0
        };
        let (desc, ng) = write_rowbuf_as_part(
            engine,
            part_id as u32,
            gen_id,
            out_level,
            tf,
            rb,
            spec,
            opts.granule_rows,
            opts.key_spec,
            horizons,
        )?;
        if res.new_gen == 0 {
            res.new_gen = gen_id;
        }
        res.rows_out += desc.nrows;
        res.granules_written += ng;
        res.bytes_out += desc.nbytes;
        outputs.push(desc);
    }
    res.nparts_out = outputs.len();
    commit_compaction_swap(
        engine,
        part_id,
        key_lo,
        gens,
        &inputs,
        outputs.clone(),
        res.stripped_xid,
        horizons,
    )?;
    Ok((outputs, res))
}
