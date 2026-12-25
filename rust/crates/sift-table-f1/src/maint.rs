#![forbid(unsafe_code)]

//! Format 1 `sift_table` maintenance: `VACUUM`, inline/async promote, group freeze
//! & merge, auto-defrag policy, and `verify_f1_table` (`sift.check`).
//!
//! Mirrors `src/table/f1/{promote.c, freeze.c, verify.c}` and
//! `src/table/f1/vacuum/{vacuum.c, copy.c, maint.c}`.

use sift_abi::pg::FROZEN_XID;
use std::collections::HashSet;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_col_api::ColRow;
use sift_f1_store::enc::{
    DltaRowRec, SIFT_COL_FORMAT_VERS, SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_REC_DEAD, SIFT_TBL_REC_SPEC,
};
use sift_f1_store::live::{live1_bits, live1_clear};
use sift_f1_store::seg::F1SegmentReader;
use sift_f1_store::store::read_dir;
use sift_f1_store::tomb::{SIFT_TOMB_HOT, SiftTomb, SiftTombKind};
use sift_f1_store::wire::{
    SIFT_SEG_DIRTY, SIFT_SEG_VERS, SIFT_TBL_SEG_WBUF, SiftKey, SiftPageType, SiftSegEntry,
    SiftSegKind, check_f1_page, page_payload, sift_key_make,
};
use sift_host::{BlockNo, ExtentRange, Host, RelHandle, SiftError};

use crate::am::F1TableRel;
use crate::load::{TableSegBuildOpts, VersionedRow, build_table_column_segment};
use crate::maint_verify::{
    immutable_seg_extents, publish_dir_default, replace_segments_and_publish, rewrite_tomb_log,
    visit_seg_live_rows,
};
use crate::mvcc::{DelState, F1XidOracle, F1XidState, del_state, read_seg_vers};
use crate::options::{F1KeyState, F1OptId, F1TableOptions, compute_key_state, seg_is_unfrozen};
use crate::wbuf::{
    TblPageHdr, WbufSeg, decode_col_row, flag_wbuf_sealed_pages, read_page_rec, read_rec_payload,
    read_wbuf_header, set_wbuf_rec_flags, wbuf_extents, wbuf_page_at,
};

pub use crate::maint_verify::{
    AutoDefragDecision, F1TableVerifyReport, auto_defrag_decide, net_refresh, verify_f1_table,
};

/// Default settle merge steps (`SIFT_TBL_SETTLE_STEPS`).
pub const SIFT_TBL_SETTLE_STEPS: usize = 4;
/// Backpressure settle merge steps (`SIFT_TBL_ROOM_STEPS`).
pub const SIFT_TBL_ROOM_STEPS: usize = 16;
/// Reads threshold for auto-defrag (`PASS_READS` in `vacuum/maint.c`).
pub const AUTO_DEFRAG_PASS_READS: f64 = 38.0;
/// Merge fan-in cap (`SIFT_MERGE_FANIN`).
pub const SIFT_TBL_MERGE_FANIN: usize = 8;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum SegClass {
    Wait,
    Final,
    Unfrozen,
}

fn dir_pressure(nsegs: usize, opts: &F1TableOptions) -> bool {
    nsegs > opts.max_segments / 2
}

/// Iterates non-overflow data records of `seg` across page indices `pages`.
/// Returns `Ok(false)` if `on_rec` requested early stop, `Ok(true)` otherwise.
pub(crate) fn visit_wbuf_data_recs<H: Host>(
    host: &H,
    rel: RelHandle,
    seg: &mut WbufSeg,
    page_indices: impl IntoIterator<Item = usize>,
    stop_on_missing: bool,
    mut on_rec: impl FnMut(&mut WbufSeg, u32, u16, &DltaRowRec) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    for p in page_indices {
        let Some(blk) = wbuf_page_at(host, rel, seg, p)? else {
            if stop_on_missing {
                break;
            }
            continue;
        };
        host.read_page(rel, blk.as_u32(), &mut raw)?;
        let _ = check_f1_page(blk, &raw, SiftPageType::WbufData, seg.generation)?;
        let ph = TblPageHdr::decode(page_payload(&raw)?)?;
        if (ph.flags & SIFT_TBL_PAGE_OVFDATA) != 0 {
            continue;
        }
        let vblock = (seg.vbase + p as u64) as u32;
        for off in 1..=ph.nrows {
            let Some(rec) = read_page_rec(&raw, seg.generation, off)? else {
                continue;
            };
            if !on_rec(seg, vblock, off, &rec)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn classify_wbuf<H: Host, O: F1XidOracle>(
    host: &H,
    rel: RelHandle,
    seg: &mut WbufSeg,
    oldest_xid: u32,
    vacuum: bool,
    pressure: bool,
    oracle: &O,
) -> Result<SegClass, SiftError> {
    let mut unfrozen = false;
    let npages = seg.pages.len();
    let completed =
        visit_wbuf_data_recs(host, rel, seg, (0..npages).rev(), false, |_, _, _, rec| {
            if (rec.flags & SIFT_TBL_REC_DEAD) != 0 {
                return Ok(vacuum);
            }
            if (rec.flags & SIFT_TBL_REC_SPEC) != 0 {
                return Ok(false);
            }
            let final_row = rec.xmin == 0
                || rec.xmin == FROZEN_XID
                || (rec.xmin < oldest_xid && oracle.xid_state(rec.xmin) == F1XidState::Committed);
            if !final_row {
                if !pressure {
                    return Ok(false);
                }
                unfrozen = true;
            }
            Ok(true)
        })?;
    Ok(if !completed {
        SegClass::Wait
    } else if unfrozen {
        SegClass::Unfrozen
    } else {
        SegClass::Final
    })
}

/// Promotes sealed `DLTA` write buffers into immutable column segments (`sift_tbl_promote`).
///
/// Under normal load promotes write buffers whose rows are all final (`< oldest_xid`).
/// Under directory pressure (`nsegs > max_segments / 2` or `force_pressure`) promotes
/// non-speculative write buffers into unfrozen column groups carrying `COLV` (`SIFT_SEG_VERS`).
/// Returns `(promoted_count, released_extents)`.
#[allow(clippy::too_many_arguments)]
pub fn promote_sealed<H: Host, O: F1XidOracle, A>(
    host: &H,
    tbl: &mut F1TableRel,
    oldest_xid: u32,
    vacuum: bool,
    force_pressure: bool,
    oracle: &O,
    mut alloc_block: A,
) -> Result<(usize, Vec<ExtentRange>), SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    tbl.refresh(host)?;
    let Some(dir) = tbl.dir.clone() else {
        return Ok((0, Vec::new()));
    };
    let pressure = force_pressure || dir_pressure(dir.segs.len(), &tbl.options);
    let mut promoted = 0usize;
    let mut released_all = Vec::new();
    let build_opts = TableSegBuildOpts::from_table_opts(&tbl.options, &tbl.schema);

    for e in &dir.segs {
        if e.seg_kind() != Some(SiftSegKind::WbufSealed) || (e.flags & SIFT_TBL_SEG_WBUF) == 0 {
            continue;
        }
        flag_wbuf_sealed_pages(host, tbl.rel, e.generation, BlockNo::new(e.header_blk))?;
        let (_, dlta) = read_wbuf_header(host, tbl.rel, e.generation, e.header_blk)?;
        let mut seg = WbufSeg {
            generation: e.generation,
            hdr_blk: BlockNo::new(e.header_blk),
            vbase: dlta.vbase,
            vcap: dlta.vcap,
            sealed: true,
            format_minor: e.format,
            pages: dlta.pages,
        };
        let class = classify_wbuf(
            host, tbl.rel, &mut seg, oldest_xid, vacuum, pressure, oracle,
        )?;
        if class == SegClass::Wait {
            continue;
        }

        let mut vrows = Vec::new();
        let npages = seg.pages.len();
        visit_wbuf_data_recs(
            host,
            tbl.rel,
            &mut seg,
            0..npages,
            false,
            |s, vblock, off, rec| {
                if (rec.flags & SIFT_TBL_REC_DEAD) != 0 {
                    return Ok(true);
                }
                let payload = read_rec_payload(host, tbl.rel, s.generation, rec)?;
                let tid = sift_key_make(vblock, off);
                let row = decode_col_row(tid, &payload)?;
                let is_final = rec.xmin == 0
                    || rec.xmin == FROZEN_XID
                    || (rec.xmin < oldest_xid
                        && oracle.xid_state(rec.xmin) == F1XidState::Committed);
                vrows.push(VersionedRow {
                    row,
                    xmin: if is_final { FROZEN_XID } else { rec.xmin },
                    cmin: if is_final { 0 } else { rec.cmin },
                });
                Ok(true)
            },
        )?;

        let old_extents = wbuf_extents(host, tbl.rel, e)?;
        let built_opt = build_table_column_segment(
            host,
            tbl.rel,
            &tbl.schema,
            vrows,
            &build_opts,
            &mut alloc_block,
        )?;
        let drop_gens = HashSet::from([e.generation]);
        replace_segments_and_publish(
            host,
            tbl,
            &drop_gens,
            built_opt.as_ref(),
            &old_extents,
            u64::from(oldest_xid),
            &mut alloc_block,
        )?;
        released_all.extend(old_extents);
        promoted += 1;
    }

    if promoted > 0 {
        tbl.refresh_full(host)?;
    }
    Ok((promoted, released_all))
}

/// Freezes unfrozen column groups whose live rows all committed before `oldest_xid`
/// (`sift_tbl_freeze_groups` in `freeze.c`). Returns count of groups frozen.
pub fn freeze_groups<H: Host, O: F1XidOracle, A>(
    host: &H,
    tbl: &mut F1TableRel,
    oldest_xid: u32,
    oracle: &O,
    mut alloc_block: A,
) -> Result<usize, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    tbl.refresh(host)?;
    let Some(dir) = tbl.dir.clone() else {
        return Ok(0);
    };
    let mut to_freeze: HashSet<u64> = HashSet::new();
    for e in &dir.segs {
        if !seg_is_unfrozen(e) {
            continue;
        }
        let Some(sv) = read_seg_vers(host, tbl.rel, e)? else {
            to_freeze.insert(e.generation);
            continue;
        };
        if sv.max_xid >= oldest_xid {
            continue;
        }
        let reader = F1SegmentReader::open(host, tbl.rel, *e)?;
        let mut all_final = true;
        'units: for (u, r) in reader.sbdir.iter().enumerate() {
            let live_bm = live1_bits(host, tbl.rel, &reader.live, r.rank_base, r.nrows)?;
            for (ord, &xm) in sv.units_xmin[u].iter().enumerate() {
                let is_live = ((live_bm[ord / 64] >> (ord % 64)) & 1) != 0;
                if !is_live || xm == 0 || xm == FROZEN_XID {
                    continue;
                }
                if xm >= oldest_xid || oracle.xid_state(xm) != F1XidState::Committed {
                    all_final = false;
                    break 'units;
                }
            }
        }
        if all_final {
            to_freeze.insert(e.generation);
        }
    }

    if to_freeze.is_empty() {
        return Ok(0);
    }
    let mut cur_dir = read_dir(host, tbl.rel, None)?;
    for s in &mut cur_dir.segs {
        if to_freeze.contains(&s.generation) {
            if s.format < SIFT_COL_FORMAT_VERS {
                s.reserved = 0;
            }
            s.flags &= !SIFT_SEG_VERS;
        }
    }
    let mut meta = cur_dir.meta;
    publish_dir_default(host, tbl.rel, &mut meta, &cur_dir.segs, &mut alloc_block)?;
    tbl.refresh_full(host)?;
    Ok(to_freeze.len())
}

/// Drops immutable column groups that have zero live rows left (`sift_tbl_drop_dead_groups`).
pub fn drop_dead_groups<H: Host, A>(
    host: &H,
    tbl: &mut F1TableRel,
    safexid: u64,
    mut alloc_block: A,
) -> Result<usize, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    tbl.refresh(host)?;
    let Some(dir) = tbl.dir.clone() else {
        return Ok(0);
    };
    let mut drop_gens: HashSet<u64> = HashSet::new();
    let mut release_extents = Vec::new();
    for e in &dir.segs {
        if e.seg_kind() != Some(SiftSegKind::Immutable) {
            continue;
        }
        if !seg_is_unfrozen(e) && (e.flags & SIFT_SEG_DIRTY) == 0 {
            continue;
        }
        let reader = F1SegmentReader::open(host, tbl.rel, *e)?;
        let mut live_rows = 0u64;
        for r in &reader.sbdir {
            let bm = live1_bits(host, tbl.rel, &reader.live, r.rank_base, r.nrows)?;
            live_rows += bm.iter().map(|w| u64::from(w.count_ones())).sum::<u64>();
        }
        if live_rows == 0 {
            drop_gens.insert(e.generation);
            release_extents.extend(immutable_seg_extents(host, tbl.rel, e)?);
        }
    }
    if drop_gens.is_empty() {
        return Ok(0);
    }
    replace_segments_and_publish(
        host,
        tbl,
        &drop_gens,
        None,
        &release_extents,
        safexid,
        &mut alloc_block,
    )?;
    tbl.refresh_full(host)?;
    Ok(drop_gens.len())
}

/// Merges either one segment exceeding `dead_rewrite_pct` dead rows OR up to
/// `SIFT_TBL_MERGE_FANIN` smallest immutable segments (`sift_tbl_merge` in `freeze.c`).
/// Returns total input bytes merged (`0` if nothing to merge).
pub fn merge_step<H: Host, O: F1XidOracle, A>(
    host: &H,
    tbl: &mut F1TableRel,
    oldest_xid: u32,
    oracle: &O,
    mut alloc_block: A,
) -> Result<u64, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    tbl.refresh(host)?;
    let Some(dir) = tbl.dir.clone() else {
        return Ok(0);
    };
    let dead_pct = tbl.options.get_int(F1OptId::DeadRewritePct).max(1) as u64;
    let mut imm: Vec<SiftSegEntry> = dir
        .segs
        .iter()
        .copied()
        .filter(|s| s.seg_kind() == Some(SiftSegKind::Immutable))
        .collect();
    if imm.is_empty() {
        return Ok(0);
    }

    // 1. Prefer rewriting any single segment exceeding `dead_rewrite_pct`.
    let mut selected: Vec<SiftSegEntry> = Vec::new();
    let mut worst: Option<(u64, SiftSegEntry)> = None;
    for &e in &imm {
        if (e.flags & SIFT_SEG_DIRTY) == 0 || e.ndocs == 0 {
            continue;
        }
        let reader = F1SegmentReader::open(host, tbl.rel, e)?;
        let mut live = 0u64;
        for r in &reader.sbdir {
            let bm = live1_bits(host, tbl.rel, &reader.live, r.rank_base, r.nrows)?;
            live += bm.iter().map(|w| u64::from(w.count_ones())).sum::<u64>();
        }
        let dead = e.ndocs.saturating_sub(live);
        let pct = dead * 100 / e.ndocs;
        if pct >= dead_pct && worst.is_none_or(|(wp, _)| pct > wp) {
            worst = Some((pct, e));
        }
    }
    if let Some((_, e)) = worst {
        selected.push(e);
    } else if imm.len() >= 2 {
        imm.sort_by_key(|s| s.bytes);
        selected.extend(imm.into_iter().take(SIFT_TBL_MERGE_FANIN));
    } else {
        return Ok(0);
    }

    let input_bytes: u64 = selected.iter().map(|s| s.bytes).sum();
    let mut merged_rows = Vec::new();
    let mut release_extents = Vec::new();
    let mut old_gens = HashSet::new();

    for &e in &selected {
        old_gens.insert(e.generation);
        release_extents.extend(immutable_seg_extents(host, tbl.rel, &e)?);
        visit_seg_live_rows(
            host,
            tbl.rel,
            &tbl.schema,
            e,
            (0, 0),
            |tid, xm, cm, vals| {
                if xm != 0 && xm != FROZEN_XID && oracle.xid_state(xm) == F1XidState::Aborted {
                    return;
                }
                let is_final = xm == 0
                    || xm == FROZEN_XID
                    || (xm < oldest_xid && oracle.xid_state(xm) == F1XidState::Committed);
                merged_rows.push(VersionedRow {
                    row: ColRow::new(tid, vals),
                    xmin: if is_final { FROZEN_XID } else { xm },
                    cmin: if is_final { 0 } else { cm },
                });
            },
        )?;
    }

    let build_opts = TableSegBuildOpts::from_table_opts(&tbl.options, &tbl.schema);
    let built_opt = build_table_column_segment(
        host,
        tbl.rel,
        &tbl.schema,
        merged_rows,
        &build_opts,
        &mut alloc_block,
    )?;
    replace_segments_and_publish(
        host,
        tbl,
        &old_gens,
        built_opt.as_ref(),
        &release_extents,
        u64::from(oldest_xid),
        &mut alloc_block,
    )?;
    tbl.refresh_full(host)?;
    Ok(input_bytes.max(1))
}

/// Settles closed write buffers: promotes, freezes, and runs up to `steps` merges while
/// under directory pressure (`sift_tbl_settle`).
pub fn settle<H: Host, O: F1XidOracle, A>(
    host: &H,
    tbl: &mut F1TableRel,
    oldest_xid: u32,
    steps: usize,
    oracle: &O,
    mut alloc_block: A,
) -> Result<usize, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let (promoted, _) = promote_sealed(
        host,
        tbl,
        oldest_xid,
        false,
        false,
        oracle,
        &mut alloc_block,
    )?;
    let _ = freeze_groups(host, tbl, oldest_xid, oracle, &mut alloc_block)?;
    for _ in 0..steps {
        let nsegs = tbl.dir.as_ref().map_or(0, |d| d.segs.len());
        if !dir_pressure(nsegs, &tbl.options) {
            break;
        }
        if merge_step(host, tbl, oldest_xid, oracle, &mut alloc_block)? == 0 {
            break;
        }
    }
    Ok(promoted)
}

/// Summary report returned by [`vacuum_table`].
#[derive(Clone, Debug, Default)]
pub struct F1VacuumReport {
    pub dead_wbuf_rows: u64,
    pub dead_group_rows: u64,
    pub promoted: usize,
    pub dropped_groups: usize,
    pub frozen_groups: usize,
    pub merged_steps: usize,
    pub tombs_before: usize,
    pub tombs_after: usize,
    pub net_refreshed: usize,
    pub key_state: F1KeyState,
    pub key_order_drifted: bool,
}

/// Full Format 1 `VACUUM` (`sift_tbl_relation_vacuum` in `vacuum/vacuum.c`).
pub fn vacuum_table<H: Host, O: F1XidOracle, A>(
    host: &H,
    tbl: &mut F1TableRel,
    oldest_xid: u32,
    oracle: &O,
    mut alloc_block: A,
) -> Result<F1VacuumReport, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    tbl.refresh(host)?;
    tbl.sync_tomb(host)?;
    let mut rep = F1VacuumReport::default();
    if !tbl.initialized {
        return Ok(rep);
    }

    // 1. Close open write buffer if it has any pages so VACUUM can promote it.
    let _ = tbl.close_wbuf(host, 1, &mut alloc_block)?;

    // 2. Collect removable dead TIDs from tombstone log.
    let mut removable_dead_tids: HashSet<SiftKey> = HashSet::new();
    if let Some(tlog) = &tbl.tomb {
        rep.tombs_before = tlog.entries().len();
        for e in tlog.entries() {
            if e.kind == SiftTombKind::Lock as u16 {
                continue;
            }
            if oracle.xid_state(e.xid) == F1XidState::Committed
                && oracle.is_removable(e.xid, oldest_xid)
            {
                removable_dead_tids.insert(e.key);
            }
        }
    }

    // 3. Mark dead/aborted rows in sealed write buffers with `SIFT_TBL_REC_DEAD`.
    for seg in &mut tbl.wbufs {
        let npages = seg.pages.len();
        visit_wbuf_data_recs(
            host,
            tbl.rel,
            seg,
            0..npages,
            false,
            |s, vblock, off, rec| {
                if (rec.flags & SIFT_TBL_REC_DEAD) != 0 {
                    return Ok(true);
                }
                let tid = sift_key_make(vblock, off);
                let aborted = rec.xmin != 0
                    && rec.xmin != FROZEN_XID
                    && oracle.xid_state(rec.xmin) == F1XidState::Aborted;
                if aborted || removable_dead_tids.contains(&tid) {
                    let _ =
                        set_wbuf_rec_flags(host, tbl.rel, s, vblock, off, SIFT_TBL_REC_DEAD, 0)?;
                    rep.dead_wbuf_rows += 1;
                }
                Ok(true)
            },
        )?;
    }

    // 4. Clear `Live1` bits in immutable groups for removable deletes & aborted unfrozen rows.
    let mut dirty_gens: HashSet<u64> = HashSet::new();
    if let Some(dir) = tbl.dir.clone() {
        for e in &dir.segs {
            if e.seg_kind() != Some(SiftSegKind::Immutable) {
                continue;
            }
            let sv = read_seg_vers(host, tbl.rel, e)?;
            let mut reader = F1SegmentReader::open(host, tbl.rel, *e)?;
            let mut any_cleared = false;
            for u in 0..reader.sbdir.len() {
                let sbref = reader.sbdir[u];
                let live_bm =
                    live1_bits(host, tbl.rel, &reader.live, sbref.rank_base, sbref.nrows)?;
                let urec = reader.read_unit(u)?;
                let mut dead_ranks = Vec::new();
                for (ord, &tid) in urec.keys.iter().enumerate() {
                    if ((live_bm[ord / 64] >> (ord % 64)) & 1) == 0 {
                        continue;
                    }
                    let aborted = sv.as_ref().is_some_and(|v| {
                        let xm = v.units_xmin[u][ord];
                        xm != 0 && xm != FROZEN_XID && oracle.xid_state(xm) == F1XidState::Aborted
                    });
                    if aborted || removable_dead_tids.contains(&tid) {
                        dead_ranks.push(sbref.rank_base + ord as u64);
                    }
                }
                if !dead_ranks.is_empty() {
                    live1_clear(host, tbl.rel, &reader.live, u as u32, &dead_ranks)?;
                    rep.dead_group_rows += dead_ranks.len() as u64;
                    any_cleared = true;
                }
            }
            if any_cleared {
                dirty_gens.insert(e.generation);
            }
        }
    }
    if !dirty_gens.is_empty() {
        let mut cur_dir = read_dir(host, tbl.rel, None)?;
        for s in &mut cur_dir.segs {
            if dirty_gens.contains(&s.generation) {
                s.flags |= SIFT_SEG_DIRTY;
            }
        }
        let mut meta = cur_dir.meta;
        publish_dir_default(host, tbl.rel, &mut meta, &cur_dir.segs, &mut alloc_block)?;
        tbl.refresh_full(host)?;
    }

    // 5. Promote sealed write buffers (dropping DEAD rows), drop 100%-dead groups, freeze, merge.
    let (promoted, _) =
        promote_sealed(host, tbl, oldest_xid, true, false, oracle, &mut alloc_block)?;
    rep.promoted = promoted;
    rep.dropped_groups = drop_dead_groups(host, tbl, u64::from(oldest_xid), &mut alloc_block)?;
    rep.frozen_groups = freeze_groups(host, tbl, oldest_xid, oracle, &mut alloc_block)?;
    if merge_step(host, tbl, oldest_xid, oracle, &mut alloc_block)? > 0 {
        rep.merged_steps += 1;
    }

    // 6. Compact tombstone log: keep active/unremovable entries and frozen HOT roots for live chains.
    if let Some(old_tomb) = tbl.tomb.clone() {
        let mut kept: Vec<SiftTomb> = Vec::new();
        for &e in old_tomb.entries() {
            if e.kind == SiftTombKind::Lock as u16 {
                if oracle.xid_state(e.xid) == F1XidState::InProgress {
                    kept.push(e);
                }
                continue;
            }
            if oracle.xid_state(e.xid) == F1XidState::Aborted {
                continue;
            }
            if !oracle.is_removable(e.xid, oldest_xid) {
                kept.push(e);
                continue;
            }
            // Keep a frozen HOT redirect if the successor chain still has a live row.
            if e.kind == SiftTombKind::Update as u16 && (e.flags & SIFT_TOMB_HOT) != 0 {
                let mut tail = e.succ;
                let mut live_tail = false;
                for _ in 0..1024 {
                    let ds = del_state(oracle, Some(&old_tomb), tail, None);
                    if ds.state == DelState::Updated && ds.hot && ds.succ != 0 {
                        tail = ds.succ;
                    } else {
                        live_tail = ds.state != DelState::Deleted
                            || !oracle.is_removable(ds.xid, oldest_xid);
                        break;
                    }
                }
                if live_tail {
                    let mut frozen_hop = e;
                    frozen_hop.xid = FROZEN_XID;
                    frozen_hop.cid = 0;
                    frozen_hop.succ = tail;
                    kept.push(frozen_hop);
                }
            }
        }
        rep.tombs_after = kept.len();
        if kept.len() < old_tomb.entries().len() {
            rewrite_tomb_log(
                host,
                tbl,
                &old_tomb,
                &kept,
                u64::from(oldest_xid),
                &mut alloc_block,
            )?;
        }
    }

    // 7. Refresh net pre-aggregates on remaining dirty immutable segments.
    rep.net_refreshed = net_refresh(host, tbl, &mut alloc_block)?;

    // 8. Check `key_order` drift.
    rep.key_state = compute_key_state(host, tbl.rel, &tbl.schema, &tbl.options, tbl.dir.as_ref())?;
    rep.key_order_drifted = rep.key_state.has_drifted();

    Ok(rep)
}
