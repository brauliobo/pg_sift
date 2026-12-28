//! Safe Rust implementations replacing heavy C algorithmic blocks in
//! `f2b_pg_hooks10.c`, `f2b_pg_hooks12_ext.c`, `f2b_pg_hooks12_ext2.c`,
//! `f2b_pg_hooks13_ext.c`, `f2b_pg_hooks2.c`, and `f2b_pg_hooks7.c`.

use std::collections::{BTreeMap, HashSet};

pub const SIFT_SCOPE_MEAS_CAP: usize = 128;
pub const SIFT_SCOPE_MAP_KEY_BYTES: usize = 64;
pub const SIFT_L1_REL_OFF: u32 = 1 << 5;
pub const SIFT_L1_CELL_REL: u32 = 1 << 6;

// ---------------------------------------------------------------------------
// 1. Map measure ranking, P1 inference, raw key counting & slot appending
// ---------------------------------------------------------------------------

/// One raw `(val_leaf, key_leaf, key, count)` candidate (or inexact marker).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MapKeyCount {
    pub val_leaf: u16,
    pub key_leaf: u16,
    pub key: [u8; SIFT_SCOPE_MAP_KEY_BYTES],
    pub count: u64,
    pub inexact_marker: bool,
}

/// Output entry matching `SiftScopeMapMeasure`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct MapMeasureEntry {
    pub slot: u16,
    pub val_leaf: u16,
    pub key_leaf: u16,
    pub key: [u8; SIFT_SCOPE_MAP_KEY_BYTES],
    pub has_bins: u8,
    pub complete: u8,
    pub bin_cut: [f64; 2],
}

impl Default for MapMeasureEntry {
    fn default() -> Self {
        Self {
            slot: 0,
            val_leaf: 0,
            key_leaf: 0,
            key: [0u8; SIFT_SCOPE_MAP_KEY_BYTES],
            has_bins: 0,
            complete: 0,
            bin_cut: [0.0, 0.0],
        }
    }
}

fn cstr_slice(buf: &[u8; SIFT_SCOPE_MAP_KEY_BYTES]) -> &[u8] {
    let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    &buf[..n]
}

/// Validates and packs a single map key string (`f2b_put_key`).
pub fn validate_map_key(bytes: &[u8]) -> Option<[u8; SIFT_SCOPE_MAP_KEY_BYTES]> {
    if bytes.is_empty()
        || bytes.len() >= SIFT_SCOPE_MAP_KEY_BYTES
        || core::str::from_utf8(bytes).is_err()
    {
        return None;
    }
    let mut key = [0u8; SIFT_SCOPE_MAP_KEY_BYTES];
    key[..bytes.len()].copy_from_slice(bytes);
    Some(key)
}

/// Ranks map measure candidates by `(count DESC, val_leaf ASC, key ASC)`, computes
/// per-leaf completeness, attaches cuts, and optionally appends spare slots for
/// complete leaves (replaces `f2b_radd`, `f2b_lsf`, `f2b_fin_pick`, `sift_f2b_hook_mm_pick`,
/// and `sift_f2b_hook_mm_from_p1`).
pub fn rank_and_finalize_map_measures<F>(
    items: &[MapKeyCount],
    pre_inexact_leaves: &[u16],
    base_nmeas: u16,
    allow_spare: bool,
    mut cuts_for_leaf: F,
) -> (Vec<MapMeasureEntry>, u16)
where
    F: FnMut(u16) -> Option<[f64; 2]>,
{
    let cap = SIFT_SCOPE_MEAS_CAP.saturating_sub(usize::from(base_nmeas));
    let mut grouped: BTreeMap<(u16, [u8; SIFT_SCOPE_MAP_KEY_BYTES]), (u16, u64)> = BTreeMap::new();
    let mut leaf_inex: Vec<(u16, u32, bool)> = Vec::new();
    let mut leaf_overflow = false;

    fn get_leaf(
        leaf_inex: &mut Vec<(u16, u32, bool)>,
        leaf_overflow: &mut bool,
        vl: u16,
    ) -> Option<usize> {
        if let Some(i) = leaf_inex.iter().position(|e| e.0 == vl) {
            return Some(i);
        }
        if leaf_inex.len() >= SIFT_SCOPE_MEAS_CAP {
            *leaf_overflow = true;
            return None;
        }
        leaf_inex.push((vl, 0, false));
        Some(leaf_inex.len() - 1)
    }

    for &vl in pre_inexact_leaves {
        if let Some(idx) = get_leaf(&mut leaf_inex, &mut leaf_overflow, vl) {
            leaf_inex[idx].2 = true;
        }
    }

    for it in items {
        if it.inexact_marker {
            if let Some(idx) = get_leaf(&mut leaf_inex, &mut leaf_overflow, it.val_leaf) {
                leaf_inex[idx].2 = true;
            }
            continue;
        }
        let ent = grouped
            .entry((it.val_leaf, it.key))
            .or_insert((it.key_leaf, 0));
        ent.0 = it.key_leaf;
        ent.1 = ent.1.wrapping_add(it.count);
    }

    let mut cands: Vec<(u64, u16, u16, [u8; SIFT_SCOPE_MAP_KEY_BYTES])> =
        Vec::with_capacity(grouped.len());
    for ((vl, key), (kl, cnt)) in grouped {
        if let Some(idx) = get_leaf(&mut leaf_inex, &mut leaf_overflow, vl) {
            leaf_inex[idx].1 += 1;
        }
        cands.push((cnt, vl, kl, key));
    }

    // Order matches `f2b_radd`: count DESC, val_leaf ASC, strcmp(key) ASC.
    sift_host::sort::sort_by(&mut cands[..], &mut |a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| cstr_slice(&a.3).cmp(cstr_slice(&b.3)))
    });
    if cands.len() > cap {
        cands.truncate(cap);
    }

    let n = cands.len();
    let mut out: Vec<MapMeasureEntry> = Vec::with_capacity(n + 8);
    for (i, &(_, vl, kl, key)) in cands.iter().enumerate() {
        let pk = cands.iter().filter(|c| c.1 == vl).count() as u32;
        let ls = leaf_inex.iter().find(|e| e.0 == vl);
        let complete = u8::from(!leaf_overflow && ls.is_some_and(|e| !e.2 && e.1 == pk));
        let cuts = cuts_for_leaf(vl);
        out.push(MapMeasureEntry {
            slot: base_nmeas + i as u16,
            val_leaf: vl,
            key_leaf: kl,
            key,
            has_bins: u8::from(cuts.is_some()),
            complete,
            bin_cut: cuts.unwrap_or([0.0, 0.0]),
        });
    }

    if allow_spare {
        for i in 0..n {
            if usize::from(base_nmeas) + out.len() >= SIFT_SCOPE_MEAS_CAP {
                break;
            }
            let mut sp = out[i];
            if out[..i].iter().any(|e| e.val_leaf == sp.val_leaf) || sp.complete == 0 {
                continue;
            }
            sp.slot = base_nmeas + out.len() as u16;
            sp.key = [0u8; SIFT_SCOPE_MAP_KEY_BYTES];
            out.push(sp);
        }
    }

    let built_n = out.len() as u16;
    (out, built_n)
}

/// Checks if `(val_leaf, key_bytes)` is present in `entries`, or appends/fills a spare slot
/// (replaces `f2b_map_key`).
pub fn map_key_try_append(
    entries: &mut Vec<MapMeasureEntry>,
    slot_cuts: &mut [[f64; 2]; SIFT_SCOPE_MEAS_CAP],
    rep: &MapMeasureEntry,
    key_bytes: &[u8],
    allow_append: bool,
) -> bool {
    if entries
        .iter()
        .any(|e| e.val_leaf == rep.val_leaf && e.key[0] != 0 && cstr_slice(&e.key) == key_bytes)
    {
        return true;
    }
    if !allow_append {
        return false;
    }
    let Some(packed) = validate_map_key(key_bytes) else {
        return false;
    };
    if let Some(spare) = entries
        .iter_mut()
        .find(|e| e.val_leaf == rep.val_leaf && e.key[0] == 0)
    {
        spare.key = packed;
        return true;
    }
    let Some(last) = entries.last() else {
        return false;
    };
    let next_slot = last.slot + 1;
    if usize::from(next_slot) >= SIFT_SCOPE_MEAS_CAP || entries.len() >= SIFT_SCOPE_MEAS_CAP {
        return false;
    }
    let mut m = *rep;
    m.slot = next_slot;
    m.key = packed;
    slot_cuts[usize::from(next_slot)] = m.bin_cut;
    entries.push(m);
    true
}

// ---------------------------------------------------------------------------
// 2. Handoff L1 node offset shifting & L0 slice remapping (`f2b_pg_hooks10.c`)
// ---------------------------------------------------------------------------

/// Offset/length subset of `SiftScopeL1Node` needed for handoff rewrite.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct L1NodeShift {
    pub flags: u32,
    pub nmonths: u16,
    pub ref_off: u32,
    pub ref_len: u32,
    pub bloom_off: u32,
    pub bloom_len: u32,
    pub all_cube_off: u32,
    pub all_cube_len: u32,
    pub month_dir_off: u32,
    pub day_off: u32,
    pub day_len: u32,
    pub excl_off: u32,
    pub excl_len: u32,
}

fn shift_u32(val: u32, delta: i64, what: &'static str) -> Result<u32, &'static str> {
    let next = i64::from(val) + delta;
    if next < 0 || next > i64::from(u32::MAX) {
        return Err(what);
    }
    Ok(next as u32)
}

/// Shifts all internal offsets of a rewritten L1 node block and patches its
/// inline `SiftScopeMonthCell` table, returning `(hi_u32, needs_64bit)`.
/// Replaces the 65-line offset relocation block in `sift_f2b_hook_handoff_build_object_run`.
pub fn handoff_patch_l1_node(
    nd: &mut L1NodeShift,
    blk: &mut [u8],
    orig_slen: u32,
    orig_ref_len: u32,
    at: u64,
) -> Result<(u32, bool), &'static str> {
    let ob = if (nd.flags & SIFT_L1_REL_OFF) != 0 {
        0
    } else {
        nd.ref_off
    };
    let cb = if (nd.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 {
        0
    } else {
        ob
    };
    let tail_len = orig_slen.saturating_sub(orig_ref_len);
    let blk_len = blk.len() as u64;
    let sh = blk_len as i64 - i64::from(orig_slen);
    nd.ref_len = (blk_len as u32).saturating_sub(tail_len);

    if nd.bloom_len > 0 {
        nd.bloom_off = shift_u32(nd.bloom_off - ob, sh, "scope level-1 bloom")?;
    }
    nd.all_cube_off = shift_u32(nd.all_cube_off - ob, sh, "scope level-1 cube")?;
    if nd.nmonths > 0 {
        nd.month_dir_off = shift_u32(nd.month_dir_off - ob, sh, "scope level-1 month directory")?;
        for m in 0..usize::from(nd.nmonths) {
            let off = nd.month_dir_off as usize + m * 12;
            if off + 12 > blk.len() {
                return Err("scope level-1 month cube");
            }
            let cur_off =
                u32::from_le_bytes([blk[off + 4], blk[off + 5], blk[off + 6], blk[off + 7]]);
            let new_off = shift_u32(cur_off - cb, sh, "scope level-1 month cube")?;
            blk[off + 4..off + 8].copy_from_slice(&new_off.to_le_bytes());
        }
    }
    if nd.day_len > 0 {
        nd.day_off = shift_u32(nd.day_off - ob, sh, "scope level-1 days")?;
    }
    if nd.excl_len > 0 {
        nd.excl_off = shift_u32(nd.excl_off - ob, sh, "scope level-1 excl")?;
    }

    if at + blk_len <= u64::from(u32::MAX) {
        nd.flags = (nd.flags & !SIFT_L1_REL_OFF) | SIFT_L1_CELL_REL;
        nd.ref_off = at as u32;
        if nd.bloom_len > 0 {
            nd.bloom_off = (at + u64::from(nd.bloom_off)) as u32;
        }
        nd.all_cube_off = (at + u64::from(nd.all_cube_off)) as u32;
        if nd.nmonths > 0 {
            nd.month_dir_off = (at + u64::from(nd.month_dir_off)) as u32;
        }
        if nd.day_len > 0 {
            nd.day_off = (at + u64::from(nd.day_off)) as u32;
        }
        if nd.excl_len > 0 {
            nd.excl_off = (at + u64::from(nd.excl_off)) as u32;
        }
        Ok((0, false))
    } else {
        nd.flags |= SIFT_L1_REL_OFF | SIFT_L1_CELL_REL;
        nd.ref_off = at as u32;
        Ok(((at >> 32) as u32, true))
    }
}

/// Remaps `global_granule_idx` (first `u32` of each 32-byte `SiftScopeL0SliceEntry`).
pub fn handoff_remap_l0_slices_bytes(entries: &mut [u8], remap: &[u32]) {
    for chunk in entries.chunks_exact_mut(32) {
        let g = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
        if g < remap.len() {
            chunk[0..4].copy_from_slice(&remap[g].to_le_bytes());
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Lineage lossless closure, folded check, prune mask & fast-flip fill plan
// ---------------------------------------------------------------------------

/// Checks whether any legacy lineage event matching `retired` has `flags & flag_mask != 0`
/// and accumulates folded row counts (`sift_f2b_hook_lineage_has_folded_run`).
pub fn lineage_check_has_folded(
    retired: &[u64],
    ev_flags: &[u32],
    ev_old_gens: &[&[u64]],
    ev_folded_rows: &[u64],
    flag_mask: u32,
    count_rows: bool,
) -> (bool, u64) {
    let rs: HashSet<u64> = retired.iter().copied().collect();
    let mut found = false;
    let mut rows = 0u64;
    for i in 0..ev_flags.len() {
        if !count_rows && found {
            break;
        }
        if (ev_flags[i] & flag_mask) == 0 {
            continue;
        }
        if ev_old_gens[i].iter().any(|g| rs.contains(g)) {
            found = true;
            rows += ev_folded_rows[i];
        }
    }
    (found, rows)
}

#[derive(Debug)]
pub struct LineageEvalRetiredLosslessArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9> {
    pub retired: &'a0 [u64],
    pub added: &'a1 [u64],
    pub xform_flags: &'a2 [u32],
    pub xform_srcs: &'a3 [&'a4 [u64]],
    pub xform_bad_mask: u32,
    pub legacy_flags: &'a5 [u32],
    pub legacy_olds: &'a6 [&'a7 [u64]],
    pub legacy_news: &'a8 [&'a9 [u64]],
    pub legacy_bad_mask: u32,
}
/// Evaluates whether every retired generation is losslessly covered by added
/// transform events and/or legacy lineage events (`sift_f2b_hook_lineage_retired_lossless_run`).
pub fn lineage_eval_retired_lossless(
    LineageEvalRetiredLosslessArgs {
        retired,
        added,
        xform_flags,
        xform_srcs,
        xform_bad_mask,
        legacy_flags,
        legacy_olds,
        legacy_news,
        legacy_bad_mask,
    }: LineageEvalRetiredLosslessArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    let mut nd: HashSet<u64> = retired.iter().copied().collect();
    let mut cov: HashSet<u64> = HashSet::with_capacity(nd.len());
    let add: HashSet<u64> = added.iter().copied().collect();

    for i in 0..xform_flags.len() {
        let srcs = xform_srcs[i];
        if srcs.iter().any(|g| nd.contains(g)) {
            if (xform_flags[i] & xform_bad_mask) != 0 {
                return false;
            }
            for &g in srcs {
                if nd.contains(&g) {
                    cov.insert(g);
                }
            }
        }
    }

    if cov.len() < nd.len() {
        for i in 0..legacy_flags.len() {
            let olds = legacy_olds[i];
            let news = legacy_news[i];
            if !olds.iter().any(|g| nd.contains(g)) {
                continue;
            }
            if (legacy_flags[i] & legacy_bad_mask) != 0 || news.is_empty() {
                return false;
            }
            for &g in olds {
                if nd.contains(&g) {
                    cov.insert(g);
                }
            }
            for &g in news {
                if !add.contains(&g) {
                    nd.insert(g);
                }
            }
        }
    }

    cov.len() == nd.len()
}

/// Computes reachability keep-mask for legacy lineage pruning (`sift_f2b_hook_lineage_prune_run`).
pub fn lineage_prune_keep_mask(
    named_init: &[u64],
    ev_olds: &[&[u64]],
    ev_news: &[&[u64]],
) -> (Vec<bool>, usize) {
    let mut named: HashSet<u64> = named_init.iter().copied().collect();
    let mut keep = vec![false; ev_olds.len()];
    let mut kept = 0usize;
    for i in 0..ev_olds.len() {
        if ev_olds[i].iter().any(|g| named.contains(g)) {
            keep[i] = true;
            kept += 1;
            for &ng in ev_news[i] {
                named.insert(ng);
            }
        }
    }
    (keep, kept)
}

/// One copy/fill operation emitted by [`fast_flip_plan_fill`] (`f2b_flip_fill`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FlipFillOp {
    /// 0 = meta, 1 = hot, 2 = zero-pad, 3 = read from old section
    pub kind: u8,
    pub src_off: u64,
    pub dst_off: u64,
    pub len: u64,
}

/// Plans all copy/zero/section-read steps for `f2b_flip_fill` in safe Rust.
pub fn fast_flip_plan_fill(
    mlen: u64,
    hlen: u64,
    spans: &[(u64, u64, u64)], // (dst, src, len)
    cur: &mut usize,
    mut off: u64,
    mut len: u64,
) -> Result<Vec<FlipFillOp>, u64> {
    let mut ops = Vec::new();
    let mut dst_off = 0u64;
    while len > 0 {
        if off < mlen + hlen {
            let in_meta = off < mlen;
            let bound = if in_meta { mlen } else { mlen + hlen };
            let tk = len.min(bound - off);
            ops.push(FlipFillOp {
                kind: if in_meta { 0 } else { 1 },
                src_off: if in_meta { off } else { off - mlen },
                dst_off,
                len: tk,
            });
            off += tk;
            dst_off += tk;
            len -= tk;
            continue;
        }
        if *cur > 0 && spans[*cur - 1].0 + spans[*cur - 1].2 > off {
            *cur = 0;
        }
        while *cur < spans.len() && spans[*cur].0 + spans[*cur].2 <= off {
            *cur += 1;
        }
        if *cur >= spans.len() {
            return Err(off);
        }
        let (s_dst, s_src, s_len) = spans[*cur];
        if off < s_dst {
            let pad = len.min(s_dst - off);
            ops.push(FlipFillOp {
                kind: 2,
                src_off: 0,
                dst_off,
                len: pad,
            });
            off += pad;
            dst_off += pad;
            len -= pad;
        } else {
            let tk = len.min(s_dst + s_len - off);
            ops.push(FlipFillOp {
                kind: 3,
                src_off: s_src + (off - s_dst),
                dst_off,
                len: tk,
            });
            off += tk;
            dst_off += tk;
            len -= tk;
        }
    }
    Ok(ops)
}

// ---------------------------------------------------------------------------
// 4. Impact estimation (`f2b_pg_hooks2.c`) & budget slicing (`f2b_pg_hooks7.c`)
// ---------------------------------------------------------------------------

/// Summarized per-part info for `f2b_plan_base_impact`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ImpactPartInfo {
    pub part_gen: u64,
    pub ngranules: u32,
    pub dirty_granules: u32,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub has_col_delta: bool,
}

/// Accumulates base-part impact metrics (`f2b_plan_base_impact`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BaseImpactOut {
    pub dirty_parts: u32,
    pub dirty_granules: u64,
    pub dirty_rows: u64,
    pub est_rewrite_bytes: u64,
    pub metadata_only_handoff: bool,
}

fn derived_dirty_rows(prior: u64, affected: u64, unknown_dead: bool) -> u64 {
    if unknown_dead {
        prior.max(affected)
    } else {
        prior.min(affected)
    }
}

#[derive(Debug)]
pub struct ComputeBaseImpactArgs<'a0, 'a1, 'a2> {
    pub all_added_gens: &'a0 [u64],
    pub dirty_added_gens: &'a1 [u64],
    pub parts: &'a2 [ImpactPartInfo],
    pub have_handoff: bool,
    pub nretired: u32,
    pub any_col_delta: bool,
    pub meta_part_dir_len: u64,
    pub meta_hdr_bytes: u64,
    pub ledger_first_nbytes: u64,
}
/// Pure safe Rust replacement for `f2b_plan_base_impact` set accounting and fallback rules.
pub fn compute_base_impact(
    ComputeBaseImpactArgs {
        all_added_gens,
        dirty_added_gens,
        parts,
        have_handoff,
        nretired,
        any_col_delta,
        meta_part_dir_len,
        meta_hdr_bytes,
        ledger_first_nbytes,
    }: ComputeBaseImpactArgs<'_, '_, '_>,
) -> BaseImpactOut {
    let all_set: HashSet<u64> = all_added_gens.iter().copied().collect();
    let dirty_set: HashSet<u64> = dirty_added_gens.iter().copied().collect();
    let mut out = BaseImpactOut::default();

    for p in parts {
        let ng = p.ngranules.max(1);
        if dirty_set.contains(&p.part_gen) {
            out.dirty_parts += 1;
            out.dirty_granules += u64::from(ng);
            out.dirty_rows += p.nrows;
            out.est_rewrite_bytes += p.nbytes;
        } else if !all_set.contains(&p.part_gen) && p.dirty_granules > 0 {
            let dg = u64::from(p.dirty_granules);
            let ng64 = u64::from(ng);
            let affected = (p.nrows * dg).div_ceil(ng64);
            out.dirty_parts += 1;
            out.dirty_granules += dg;
            out.dirty_rows +=
                derived_dirty_rows(p.ndead, affected, p.ndead == 0 && p.has_col_delta);
            out.est_rewrite_bytes += (p.nbytes * dg).div_ceil(ng64);
        }
    }

    if have_handoff && out.dirty_parts == 0 {
        out.metadata_only_handoff = true;
        out.est_rewrite_bytes += if meta_part_dir_len > 0 {
            meta_part_dir_len
        } else {
            meta_hdr_bytes
        };
    } else if !have_handoff && out.dirty_parts == 0 {
        if nretired > 0 {
            out.dirty_parts = nretired;
            out.dirty_granules = u64::from(nretired);
            out.est_rewrite_bytes += ledger_first_nbytes;
        } else if any_col_delta {
            out.dirty_parts = 1;
            out.dirty_granules = 1;
            out.est_rewrite_bytes += ledger_first_nbytes;
        }
    }
    out
}

#[derive(Debug)]
pub struct ApplyPairImpactArgs {
    pub cur_dirty_granules: u64,
    pub cur_dirty_rows: u64,
    pub cur_est_bytes: u64,
    pub kind: u8,
    pub changed_n: u32,
    pub ocr_nchunks: u32,
    pub marked_dirty_chunks: u32,
    pub marked_est_bytes: u64,
    pub ndirty_keys: u32,
    pub meta_nkeys: u32,
    pub total_linked_rows: u64,
    pub total_derived_bytes: u64,
}
/// Applies pair-edit impact onto an existing impact estimate (`sift_f2b_hook_impact_plan_run`).
pub fn apply_pair_impact(
    ApplyPairImpactArgs {
        cur_dirty_granules,
        cur_dirty_rows,
        cur_est_bytes,
        kind,
        changed_n,
        ocr_nchunks,
        marked_dirty_chunks,
        marked_est_bytes,
        ndirty_keys,
        meta_nkeys,
        total_linked_rows,
        total_derived_bytes,
    }: ApplyPairImpactArgs,
) -> (u32, u32, u64, u64, u64) {
    // returns (total_chunks, dirty_chunks, dirty_granules, dirty_rows, est_rewrite_bytes)
    let mk = u64::from(meta_nkeys.max(1));
    match kind {
        0 => {
            let dc = ocr_nchunks;
            let dg = cur_dirty_granules + u64::from(dc.max(1));
            let dr = cur_dirty_rows.max(total_linked_rows);
            let eb = cur_est_bytes + total_derived_bytes;
            (ocr_nchunks, dc, dg, dr, eb)
        }
        1 => {
            let dc = marked_dirty_chunks;
            let denom = if ocr_nchunks > 0 {
                u64::from(ocr_nchunks)
            } else {
                mk
            };
            let dg = cur_dirty_granules + u64::from(dc.max(1));
            let est_rows = (total_linked_rows * u64::from(dc.max(1))).div_ceil(denom);
            let dr = cur_dirty_rows.max(est_rows);
            let eb = cur_est_bytes + marked_est_bytes;
            (ocr_nchunks, dc, dg, dr, eb)
        }
        2 => {
            let dc = ndirty_keys.max(1);
            let dg = cur_dirty_granules + u64::from(dc);
            let est_rows = (total_linked_rows * u64::from(dc)).div_ceil(mk);
            let dr = cur_dirty_rows.max(est_rows);
            let eb = cur_est_bytes + (total_derived_bytes * u64::from(dc)) / mk;
            (0, dc, dg, dr, eb)
        }
        _ => {
            let dc = changed_n.min(meta_nkeys.max(1)).max(1);
            let dg = cur_dirty_granules + u64::from(dc);
            let est_rows = (total_linked_rows * u64::from(dc)).div_ceil(mk);
            let dr = cur_dirty_rows.max(est_rows);
            let eb = cur_est_bytes + (total_derived_bytes * u64::from(dc)) / mk;
            (0, dc, dg, dr, eb)
        }
    }
}

/// Computes how many leading parts fit within `cap` bytes (`sift_f2b_hook_input_slice_budget_run`).
pub fn plan_input_slice_take(part_nbytes: &[u64], blcksz: u64, cap: u64) -> (u32, u64) {
    let mut take = 0u32;
    let mut bytes = 0u64;
    for &nb in part_nbytes {
        let pb = nb.max(blcksz);
        if take > 0 && bytes + pb > cap {
            break;
        }
        bytes += pb;
        take += 1;
    }
    (take, bytes)
}

/// Aggregate metadata computed across sliced `SiftScopeInputPart`s.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct InputSliceSummary {
    pub rows: u64,
    pub pages: u64,
    pub max_gen: u64,
    pub granules: u32,
    pub first_part_id: u64,
    pub last_part_id: u64,
    pub ndistinct_parts: u32,
    pub multi_part_ids: bool,
}

/// Accumulates one part into `InputSliceSummary` and returns its `base` granule offset.
pub fn input_slice_accum_part(
    acc: &mut InputSliceSummary,
    part_gen: u64,
    nrows: u64,
    nbytes: u64,
    ngranules: u32,
    part_id: u64,
    page_payload: u64,
) -> u32 {
    let base = acc.granules;
    acc.rows += nrows;
    acc.pages += if nbytes == 0 {
        0
    } else {
        nbytes.div_ceil(page_payload)
    };
    if part_gen > acc.max_gen {
        acc.max_gen = part_gen;
    }
    acc.granules += ngranules;
    if part_id != 0 {
        if acc.first_part_id == 0 {
            acc.first_part_id = part_id;
        } else if acc.first_part_id != part_id {
            acc.multi_part_ids = true;
        }
        if part_id != acc.last_part_id {
            acc.last_part_id = part_id;
            acc.ndistinct_parts += 1;
        }
    }
    base
}
