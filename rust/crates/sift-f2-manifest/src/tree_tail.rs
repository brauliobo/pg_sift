//! Safe Rust CoW `PartDir` tree snapshot/builder (`tree_io.c`, `manifest.c`),
//! `PartTail` edit/head-commit/padding state machines (`tail.c`, `part_edit.c`),
//! and `PartList` edit planner (`part_edit.c`).

use sift_f2_wire::caps::{
    SIFT_COMPAT_COL_DELTA_DIR, SIFT_COMPAT_PART_TAIL, SIFT_F2_FMT_2_3, SIFT_F23_CDDIR_V2,
    SIFT_F23_PTAL_V2,
};
use sift_f2_wire::page::{BLCKSZ, PageReader};
use sift_host::{BlockNo, SiftError};

use crate::bounds::{BoundBytes, bound_cmp, bound_inf, bound_overlaps};
use crate::manifest::edit::check_part_in_partition;
use crate::part_tail::{PartTailView, format_part_tail_page, l0_bounds_widen};
use crate::partdir::{
    dir_pack_count_from_page, int_search, leaf_search, validate_partdir_page_buf,
};
use crate::partlist::delta_fits;
use crate::partlist_stream::{
    format_and_summarize_interior, format_and_summarize_leaf, summarize_interior_keys,
};
use crate::wire::{
    SIFT_CDLA_INDEXED_DIR, SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_TIME1, SIFT_PACKED_MIN_BATCH,
    SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_TAIL_VER, SIFT_PART_TAIL_VER_LEGACY,
    SIFT_PARTDIR_HDR_SIZE, SIFT_PARTDIR_INT_CAP, SIFT_PARTDIR_KEY_SIZE, SIFT_PARTDIR_LEAF_CAP,
    SIFT_PARTDIR_MAX_LEVEL, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_SIZE, SIFT_PARTLIST_CAP,
    SIFT_PARTLIST_DELTA_MAX_DEPTH, SiftColDeltaAnchor, SiftL0Bounds, SiftPartDesc, SiftPartDirKey,
    SiftPartitionEntry,
};

const INVALID_BLK: u32 = BlockNo::INVALID.as_u32();
const SIFT_PACK_COUNT_BASE: u32 = u32::MAX - SIFT_PACKED_MIN_BATCH;

/* ---- CoW PartDir Tree Snapshot & Builder (`tree_io.c` + `manifest.c`) ---- */

#[derive(Clone, Debug)]
struct OldNode {
    blk: u32,
    keys: Vec<SiftPartDirKey>,
    kept: bool,
    parent_idx: usize,
    parent_pos: usize,
}

/// Complete or sparse-path `PartDir` snapshot loaded for a manifest change (`Tree` in `int.h`).
#[derive(Clone, Debug)]
pub struct PartDirTreeState {
    pub root_level: u16,
    pub sparse: bool,
    pub pages_read: i32,
    pub leaves: Vec<SiftPartDirKey>,
    pub leaf_entries: Vec<Option<Vec<SiftPartitionEntry>>>,
    lvl: [Vec<OldNode>; SIFT_PARTDIR_MAX_LEVEL as usize + 1],
}

fn decode_int_keys(page: &[u8; BLCKSZ]) -> Result<Vec<SiftPartDirKey>, SiftError> {
    let reader = PageReader::open(page)?;
    let payload = reader.payload();
    let n = usize::from(crate::le::u16_at(payload, 6));
    let mut keys = Vec::with_capacity(n);
    for i in 0..n {
        let off = SIFT_PARTDIR_HDR_SIZE + i * SIFT_PARTDIR_KEY_SIZE;
        keys.push(SiftPartDirKey::decode(
            &payload[off..off + SIFT_PARTDIR_KEY_SIZE],
        )?);
    }
    Ok(keys)
}

fn decode_leaf_entries(page: &[u8; BLCKSZ]) -> Result<Vec<SiftPartitionEntry>, SiftError> {
    let reader = PageReader::open(page)?;
    let payload = reader.payload();
    let n = usize::from(crate::le::u16_at(payload, 6));
    let mut ents = Vec::with_capacity(n);
    for i in 0..n {
        let off = SIFT_PARTDIR_HDR_SIZE + i * SIFT_PARTENTRY_SIZE;
        ents.push(SiftPartitionEntry::decode(
            &payload[off..off + SIFT_PARTENTRY_SIZE],
        )?);
    }
    Ok(ents)
}

impl PartDirTreeState {
    /// Reads either the full `PartDir` tree (`keys.is_empty()` or `root_level < 2`) or only
    /// the interior paths and leaves covering `keys` (`sift_mf_read_tree_paths` in `tree_io.c`).
    pub fn load(
        root_blk: u32,
        root_level: u16,
        keys: &[BoundBytes],
        mut read_dir: impl FnMut(u32, u16) -> Result<[u8; BLCKSZ], SiftError>,
    ) -> Result<Self, SiftError> {
        let top = usize::from(root_level);
        if top > SIFT_PARTDIR_MAX_LEVEL as usize {
            return Err(SiftError::corrupt_index(format!(
                "invalid partdir level {root_level}"
            )));
        }
        let mut lvl: [Vec<OldNode>; SIFT_PARTDIR_MAX_LEVEL as usize + 1] =
            core::array::from_fn(|_| Vec::new());
        let mut pages_read = 0i32;
        let sparse = top >= 2 && !keys.is_empty();

        let leaves = if top == 0 {
            vec![SiftPartDirKey {
                child_blk: root_blk,
                ..SiftPartDirKey::default()
            }]
        } else {
            let mut load_node = |blk: u32,
                                 level: u16,
                                 parent_idx: usize,
                                 parent_pos: usize|
             -> Result<OldNode, SiftError> {
                let pg = read_dir(blk, level)?;
                pages_read += 1;
                Ok(OldNode {
                    blk,
                    keys: decode_int_keys(&pg)?,
                    kept: false,
                    parent_idx,
                    parent_pos,
                })
            };
            lvl[top].push(load_node(root_blk, root_level, 0, 0)?);
            if !sparse {
                for l in (1..top).rev() {
                    let mut nodes = Vec::new();
                    for (i, parent) in lvl[l + 1].iter().enumerate() {
                        for (k, key) in parent.keys.iter().enumerate() {
                            nodes.push(load_node(key.child_blk, l as u16, i, k)?);
                        }
                    }
                    lvl[l] = nodes;
                }
            } else {
                let mut node_of = vec![0usize; keys.len()];
                for l in (1..top).rev() {
                    let np = lvl[l + 1].len();
                    let slots = np * SIFT_PARTDIR_INT_CAP;
                    let mut wanted = vec![false; slots];
                    let mut child_idx = vec![0usize; slots];
                    for (i, key) in keys.iter().enumerate() {
                        let p = node_of[i];
                        let pos = int_search(&lvl[l + 1][p].keys, key);
                        let slot = p * SIFT_PARTDIR_INT_CAP + pos;
                        wanted[slot] = true;
                        node_of[i] = slot;
                    }
                    let mut nodes = Vec::new();
                    for (p, parent) in lvl[l + 1].iter().enumerate() {
                        for (pos, kref) in parent.keys.iter().enumerate() {
                            let slot = p * SIFT_PARTDIR_INT_CAP + pos;
                            if wanted[slot] {
                                let idx = nodes.len();
                                nodes.push(load_node(kref.child_blk, l as u16, p, pos)?);
                                child_idx[slot] = idx;
                            }
                        }
                    }
                    lvl[l] = nodes;
                    for slot in &mut node_of {
                        *slot = child_idx[*slot];
                    }
                }
            }
            let mut all_leaves = Vec::new();
            for node in &lvl[1] {
                all_leaves.extend_from_slice(&node.keys);
            }
            all_leaves
        };

        let mut leaf_entries = vec![None; leaves.len()];
        if keys.is_empty() {
            for (i, leaf) in leaves.iter().enumerate() {
                let pg = read_dir(leaf.child_blk, 0)?;
                pages_read += 1;
                leaf_entries[i] = Some(decode_leaf_entries(&pg)?);
            }
        } else {
            for key in keys {
                let leaf = int_search(&leaves, key);
                if leaf_entries[leaf].is_none() {
                    let pg = read_dir(leaves[leaf].child_blk, 0)?;
                    pages_read += 1;
                    leaf_entries[leaf] = Some(decode_leaf_entries(&pg)?);
                }
            }
        }

        Ok(Self {
            root_level,
            sparse,
            pages_read,
            leaves,
            leaf_entries,
            lvl,
        })
    }

    /// Rebuilds modified leaves + interior CoW nodes (`write_leaves` + `write_interior` +
    /// `write_sparse` in `manifest.c`). Returns `(new_root_blk, new_level, dead_interior_blks)`.
    pub fn build_cow_directory(
        &mut self,
        new_version: u64,
        first: usize,
        span: usize,
        explicit_leaves: Option<(&[i32], &[i32])>,
        ents: &[SiftPartitionEntry],
        mut alloc_blk: impl FnMut() -> Result<u32, SiftError>,
        mut write_pages: impl FnMut(&[u32], &[u8]) -> Result<(), SiftError>,
    ) -> Result<(u32, u16, Vec<u32>), SiftError> {
        let mut write_leaf_run =
            |slice: &[SiftPartitionEntry]| -> Result<Vec<SiftPartDirKey>, SiftError> {
                let n = slice.len();
                let nl = n.div_ceil(SIFT_PARTDIR_LEAF_CAP);
                let per = if nl > 0 { n.div_ceil(nl) } else { 0 };
                let mut blks = Vec::with_capacity(nl);
                let mut imgs = vec![0u8; nl * BLCKSZ];
                let mut out_keys = Vec::with_capacity(nl);
                for p in 0..nl {
                    let blk = alloc_blk()?;
                    let from = p * per;
                    let cnt = per.min(n - from);
                    let mut img = [0u8; BLCKSZ];
                    let key = format_and_summarize_leaf(
                        &mut img,
                        BlockNo::new(blk),
                        new_version,
                        &slice[from..from + cnt],
                    )?;
                    blks.push(blk);
                    imgs[p * BLCKSZ..(p + 1) * BLCKSZ].copy_from_slice(&img);
                    out_keys.push(key);
                }
                if nl > 0 {
                    write_pages(&blks, &imgs)?;
                }
                Ok(out_keys)
            };

        let leaf_refs: Vec<SiftPartDirKey> = if let Some((leaves_idx, offsets)) = explicit_leaves {
            let mut refs = self.leaves.clone();
            for i in 0..span {
                let lo = offsets[i] as usize;
                let hi = offsets[i + 1] as usize;
                let built = write_leaf_run(&ents[lo..hi])?;
                if built.len() != 1 {
                    return Err(SiftError::invariant(
                        "combined multi-leaf publish changed leaf count",
                    ));
                }
                refs[leaves_idx[i] as usize] = built[0];
            }
            refs
        } else {
            let built = write_leaf_run(ents)?;
            if self.sparse {
                if built.len() != span || span != 1 {
                    return Err(SiftError::invariant(
                        "a change that read one path of the partition directory changed the number of its leaves",
                    ));
                }
                let mut refs = self.leaves.clone();
                refs[first] = built[0];
                refs
            } else {
                let mut refs = Vec::with_capacity(self.leaves.len() - span + built.len());
                refs.extend_from_slice(&self.leaves[..first]);
                refs.extend_from_slice(&built);
                refs.extend_from_slice(&self.leaves[first + span..]);
                refs
            }
        };

        let mut write_one_int =
            |keys: &[SiftPartDirKey], level: u16| -> Result<(u32, SiftPartDirKey), SiftError> {
                let blk = alloc_blk()?;
                let mut img = [0u8; BLCKSZ];
                let kref = format_and_summarize_interior(
                    &mut img,
                    BlockNo::new(blk),
                    level,
                    new_version,
                    keys,
                )?;
                write_pages(&[blk], &img)?;
                Ok((blk, kref))
            };

        let mut dead = Vec::new();
        if self.sparse {
            let top = usize::from(self.root_level);
            let mut up: [Vec<SiftPartDirKey>; SIFT_PARTDIR_MAX_LEVEL as usize + 1] =
                core::array::from_fn(|_| Vec::new());
            for (l, up_lvl) in up.iter_mut().enumerate().take(top + 1).skip(2) {
                *up_lvl = vec![SiftPartDirKey::default(); self.lvl[l].len() * SIFT_PARTDIR_INT_CAP];
                for (i, node) in self.lvl[l].iter().enumerate() {
                    let base = i * SIFT_PARTDIR_INT_CAP;
                    up_lvl[base..base + node.keys.len()].copy_from_slice(&node.keys);
                }
            }
            let mut first_leaf = 0usize;
            for node in &self.lvl[1] {
                let n = node.keys.len();
                let (_, kref) = write_one_int(&leaf_refs[first_leaf..first_leaf + n], 1)?;
                up[2][node.parent_idx * SIFT_PARTDIR_INT_CAP + node.parent_pos] = kref;
                dead.push(node.blk);
                first_leaf += n;
            }
            for l in 2..top {
                let mut updates = Vec::with_capacity(self.lvl[l].len());
                for (i, node) in self.lvl[l].iter().enumerate() {
                    let base = i * SIFT_PARTDIR_INT_CAP;
                    let (_, kref) = write_one_int(&up[l][base..base + node.keys.len()], l as u16)?;
                    updates.push((
                        node.parent_idx * SIFT_PARTDIR_INT_CAP + node.parent_pos,
                        kref,
                    ));
                    dead.push(node.blk);
                }
                for (slot, kref) in updates {
                    up[l + 1][slot] = kref;
                }
            }
            let top_n = self.lvl[top][0].keys.len();
            let (root_blk, _) = write_one_int(&up[top][..top_n], top as u16)?;
            dead.push(self.lvl[top][0].blk);
            return Ok((root_blk, self.root_level, dead));
        }

        let (root_blk, root_lvl) = if leaf_refs.len() == 1 {
            (leaf_refs[0].child_blk, 0u16)
        } else {
            let mut cur = leaf_refs;
            let mut out = (INVALID_BLK, 0u16);
            for l in 1..=(SIFT_PARTDIR_MAX_LEVEL as usize) {
                let nn = cur.len().div_ceil(SIFT_PARTDIR_INT_CAP);
                if l == SIFT_PARTDIR_MAX_LEVEL as usize && nn > 1 {
                    return Err(SiftError::limit(
                        "sift index has more partitions than four levels of the directory hold",
                        "Merge empty partitions, or REINDEX the index.",
                    ));
                }
                let mut refs = Vec::with_capacity(nn);
                for j in 0..nn {
                    let from = j * SIFT_PARTDIR_INT_CAP;
                    let cnt = SIFT_PARTDIR_INT_CAP.min(cur.len() - from);
                    let slice = &cur[from..from + cnt];
                    let kref = if j < self.lvl[l].len() && self.lvl[l][j].keys == slice {
                        let blk = self.lvl[l][j].blk;
                        self.lvl[l][j].kept = true;
                        summarize_interior_keys(BlockNo::new(blk), slice)
                    } else {
                        write_one_int(slice, l as u16)?.1
                    };
                    refs.push(kref);
                }
                if nn == 1 {
                    out = (refs[0].child_blk, l as u16);
                    break;
                }
                cur = refs;
            }
            out
        };

        for l in 1..=(SIFT_PARTDIR_MAX_LEVEL as usize) {
            for node in &self.lvl[l] {
                if !node.kept {
                    dead.push(node.blk);
                }
            }
        }
        Ok((root_blk, root_lvl, dead))
    }
}

/// Walks the `PartDir` tree over `[lo, hi)` invoking `on_entry` until it returns `true`
/// (`match_range` in `tree_io.c`).
#[inline]
pub fn match_partdir_range(
    blk: u32,
    level: u16,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack: bool,
    read_dir: &mut impl FnMut(u32, u16) -> Result<[u8; BLCKSZ], SiftError>,
    on_entry: &mut impl FnMut(&SiftPartitionEntry) -> Result<bool, SiftError>,
) -> Result<(bool, u32), SiftError> {
    match_partdir_range_dyn(blk, level, lo, hi, pack, read_dir, on_entry)
}

fn match_partdir_range_dyn(
    blk: u32,
    level: u16,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack: bool,
    read_dir: &mut dyn FnMut(u32, u16) -> Result<[u8; BLCKSZ], SiftError>,
    on_entry: &mut dyn FnMut(&SiftPartitionEntry) -> Result<bool, SiftError>,
) -> Result<(bool, u32), SiftError> {
    let page = read_dir(blk, level)?;
    validate_partdir_page_buf(&page, BlockNo::new(blk), level)?;
    let reader = PageReader::open(&page)?;
    let payload = reader.payload();
    let raw_pack = crate::le::u32_at(payload, 12);
    let count = if raw_pack == 0 {
        dir_pack_count_from_page(&page)?
    } else {
        raw_pack - 1
    };

    let mut found = false;
    if level == 0 {
        let ents = decode_leaf_entries(&page)?;
        let start = lo.map_or(0, |k| leaf_search(&ents, k));
        for e in &ents[start..] {
            if let Some(hi_b) = hi
                && !bound_inf(hi_b)
                && bound_cmp(&e.key_lo, hi_b) != core::cmp::Ordering::Less
            {
                break;
            }
            if (!pack || entry_pack_count(e) > 0) && bound_overlaps(&e.key_lo, &e.key_hi, lo, hi) {
                found = on_entry(e)?;
                if found {
                    break;
                }
            }
        }
    } else {
        let keys = decode_int_keys(&page)?;
        let start = lo.map_or(0, |k| int_search(&keys, k));
        for k in &keys[start..] {
            if let Some(hi_b) = hi
                && !bound_inf(hi_b)
                && bound_cmp(&k.key_lo, hi_b) != core::cmp::Ordering::Less
            {
                break;
            }
            if !pack || child_pack_count(k) > 0 {
                let (child_found, child_pack) = match_partdir_range_dyn(
                    k.child_blk,
                    level - 1,
                    lo,
                    hi,
                    pack,
                    read_dir,
                    on_entry,
                )?;
                if k.pack_count >= SIFT_PACK_COUNT_BASE
                    && child_pack_count(k) != child_pack.min(SIFT_PACKED_MIN_BATCH)
                {
                    return Err(SiftError::corrupt_index(format!(
                        "Block {blk}: the packing candidate count for partition directory block {} does not match its entries.",
                        k.child_blk
                    )));
                }
                found = child_found;
                if found {
                    break;
                }
            }
        }
    }
    Ok((found, count))
}

#[inline]
fn child_pack_count(k: &SiftPartDirKey) -> u32 {
    if k.pack_count >= SIFT_PACK_COUNT_BASE {
        k.pack_count - SIFT_PACK_COUNT_BASE
    } else {
        SIFT_PACKED_MIN_BATCH
    }
}

#[inline]
fn entry_pack_count(e: &SiftPartitionEntry) -> u32 {
    let c = (e.flags >> 6) & 0x3;
    if c != 0 {
        c - 1
    } else {
        e.nparts
            .saturating_sub(u32::from(e.l0_count))
            .min(SIFT_PACKED_MIN_BATCH)
    }
}

/* ---- PartTail & L0Bounds state machines (`tail.c` + `part_edit.c`) ---- */

/// 4x geometric headroom padding on whichever side of a time bound grew (`l0_bounds_pad_time`).
pub fn pad_l0_time_bounds(cur: &SiftL0Bounds, next: &mut SiftL0Bounds) {
    for (s, bit) in [(0usize, SIFT_L0B_HAS_TIME0), (1usize, SIFT_L0B_HAS_TIME1)] {
        if (cur.flags & bit) == 0 || (next.flags & bit) == 0 {
            continue;
        }
        let (cur_lo, cur_hi) = (cur.time_min[s], cur.time_max[s]);
        let (new_lo, new_hi) = (next.time_min[s], next.time_max[s]);
        if cur_lo > cur_hi || new_lo > new_hi {
            continue;
        }
        let span = new_hi.abs_diff(new_lo);
        let pad = span.saturating_mul(3);
        if new_hi > cur_hi {
            let room = i64::MAX.abs_diff(new_hi);
            next.time_max[s] = if pad >= room {
                i64::MAX
            } else {
                new_hi.wrapping_add_unsigned(pad)
            };
        }
        if new_lo < cur_lo {
            let room = new_lo.abs_diff(i64::MIN);
            next.time_min[s] = if pad >= room {
                i64::MIN
            } else {
                new_lo.wrapping_sub_unsigned(pad)
            };
        }
    }
}

/// Evaluates `sift_part_tail_widen_l0_bounds`: returns `None` if no update is needed,
/// or `Some((next_bounds, in_place))` when an update should be written.
pub fn eval_widen_l0_bounds(
    tail_backed: bool,
    l0_head: u32,
    tail_blk: u32,
    tail_ver: u16,
    format_minor: u16,
    cur: &SiftL0Bounds,
    add: &SiftL0Bounds,
) -> Option<(SiftL0Bounds, bool)> {
    if !tail_backed || l0_head == INVALID_BLK {
        return None;
    }
    let mut next = l0_bounds_widen(true, cur, add);
    if &next == cur {
        return None;
    }
    if tail_blk != INVALID_BLK && tail_ver < SIFT_PART_TAIL_VER && format_minor < SIFT_F2_FMT_2_3 {
        return None;
    }
    pad_l0_time_bounds(cur, &mut next);
    let in_place = tail_blk != INVALID_BLK && tail_ver >= SIFT_PART_TAIL_VER;
    Some((next, in_place))
}

#[derive(Debug)]
pub struct CanCommitHeadsInPlaceArgs<'a0> {
    pub tail_backed: bool,
    pub tail_blk: u32,
    pub tail_ver: u16,
    pub entry_flags: u32,
    pub format_minor: u16,
    pub compat_flags: u64,
    pub set_l0_bounds: bool,
    pub has_other_edits: bool,
    pub eff_l0: u32,
    pub eff_pd: u32,
    pub set_cd: bool,
    pub eff_cd: &'a0 SiftColDeltaAnchor,
}
/// Evaluates whether `sift_part_tail_commit_heads` can take the in-place `PartTail` fast path.
pub fn can_commit_heads_in_place(
    CanCommitHeadsInPlaceArgs {
        tail_backed,
        tail_blk,
        tail_ver,
        entry_flags,
        format_minor,
        compat_flags,
        set_l0_bounds,
        has_other_edits,
        eff_l0,
        eff_pd,
        set_cd,
        eff_cd,
    }: CanCommitHeadsInPlaceArgs<'_>,
) -> bool {
    if !tail_backed || tail_blk == INVALID_BLK || has_other_edits {
        return false;
    }
    if tail_ver < SIFT_PART_TAIL_VER && set_l0_bounds && format_minor >= SIFT_F2_FMT_2_3 {
        return false;
    }
    let need_cd_compat = set_cd
        && (eff_cd.flags & SIFT_CDLA_INDEXED_DIR) != 0
        && (compat_flags & SIFT_COMPAT_COL_DELTA_DIR) == 0;
    let cd_has_chain = eff_cd.has_chain();
    let cd_flag_diff = ((entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0) != cd_has_chain;
    !need_cd_compat
        && !cd_flag_diff
        && (eff_l0 != INVALID_BLK || eff_pd != INVALID_BLK || cd_has_chain)
}

/// Computes `sift_plan_tail_stats` summary over a slice of `(total_rows, l0_head, pd_head, has_cd)`.
pub fn summarize_plan_tail_stats(items: &[(u64, u32, u32, bool)]) -> (bool, f64) {
    let mut rows = 0u64;
    let mut addressed = 0u64;
    let mut has_l0 = false;
    for &(part_rows, l0_head, pd_head, has_cd) in items {
        rows = rows.saturating_add(part_rows);
        has_l0 |= l0_head != INVALID_BLK;
        if pd_head != INVALID_BLK || has_cd {
            addressed = addressed.saturating_add(part_rows);
        }
    }
    let addr_frac = if rows > 0 {
        addressed as f64 / rows as f64
    } else {
        0.0
    };
    (has_l0, addr_frac)
}

/// Checks whether a `PartTail` edit applies cleanly and formats the replacement `PartTail` page
/// image when needed (`sift_mf_apply_tail_edit` in `part_edit.c`).
#[derive(Clone, Debug)]
pub struct TailEditPlan {
    pub need_new_tail: bool,
    pub new_tail_img: [u8; BLCKSZ],
    pub has_col_delta: bool,
    pub new_min_xid: u64,
    pub set_cd_dir: bool,
    pub set_part_tail: bool,
    pub set_ptal_v2: bool,
}

#[derive(Debug)]
pub struct PlanTailEditArgs<'a0> {
    pub ent: &'a0 SiftPartitionEntry,
    pub view: PartTailView,
    pub meta_format_minor: u16,
    pub meta_compat_flags: u64,
    pub set_l0_slab: bool,
    pub new_l0_blk: u32,
    pub new_l0_pages: u32,
    pub new_l0_rows: u64,
    pub set_l0_bounds: bool,
    pub new_l0_bounds: SiftL0Bounds,
    pub set_pend_del: bool,
    pub new_pd_blk: u32,
    pub new_pd_pages: u32,
    pub new_pd_recs: u64,
    pub set_col_delta: bool,
    pub new_col_delta: SiftColDeltaAnchor,
    pub tail_gen: u64,
}
pub fn plan_tail_edit(
    PlanTailEditArgs {
        ent,
        mut view,
        meta_format_minor,
        meta_compat_flags,
        set_l0_slab,
        new_l0_blk,
        new_l0_pages,
        new_l0_rows,
        set_l0_bounds,
        new_l0_bounds,
        set_pend_del,
        new_pd_blk,
        new_pd_pages,
        new_pd_recs,
        set_col_delta,
        new_col_delta,
        tail_gen,
    }: PlanTailEditArgs<'_>,
) -> Result<TailEditPlan, SiftError> {
    let mut new_min_xid = 0u64;
    let mut set_cd_dir = false;

    if set_l0_slab {
        view.l0_head = BlockNo::new(new_l0_blk);
        view.l0_pages = new_l0_pages;
        view.l0_rows = new_l0_rows;
        if new_l0_blk == INVALID_BLK {
            view.l0_bounds = SiftL0Bounds::default();
        }
    }
    if set_l0_bounds && view.l0_head.is_valid() {
        view.l0_bounds = new_l0_bounds;
    }
    if set_pend_del {
        view.pd_head = BlockNo::new(new_pd_blk);
        view.pd_pages = new_pd_pages;
        view.pd_recs = new_pd_recs;
    }
    if set_col_delta {
        if !new_col_delta.is_sane() {
            return Err(SiftError::invalid(format!(
                "the column delta anchor of partition {} is not valid",
                ent.part_id
            )));
        }
        view.col_delta = new_col_delta;
        view.has_col_delta = new_col_delta.has_chain();
        new_min_xid = new_col_delta.min_xid;
        if (new_col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0
            && ((meta_compat_flags & SIFT_COMPAT_COL_DELTA_DIR) == 0
                || (meta_format_minor >= SIFT_F2_FMT_2_3
                    && (meta_compat_flags & SIFT_F23_CDDIR_V2) == 0))
        {
            set_cd_dir = true;
        }
    }
    if view.has_col_delta && ent.nparts == 0 {
        return Err(SiftError::prereq(
            format!(
                "partition {} would keep a column delta chain and have no part",
                ent.part_id
            ),
            "The edit that drops the last part of a partition clears its chain.",
        ));
    }

    let need = view.l0_head.is_valid() || view.pd_head.is_valid() || view.has_col_delta;
    let mut img = [0u8; BLCKSZ];
    if need {
        view.tail_seq = view.tail_seq.saturating_add(1);
        view.tail_ver = if meta_format_minor >= SIFT_F2_FMT_2_3 {
            SIFT_PART_TAIL_VER
        } else {
            SIFT_PART_TAIL_VER_LEGACY
        };
        let page_data = crate::wire::SiftPartTailPageData {
            magic: crate::wire::SIFT_PART_TAIL_MAGIC,
            version: view.tail_ver,
            flags: 0,
            crc32c: 0,
            reserved: 0,
            tail_seq: view.tail_seq,
            l0_head: view.l0_head.as_u32(),
            l0_pages: view.l0_pages,
            l0_rows: view.l0_rows,
            pd_head: view.pd_head.as_u32(),
            pd_pages: view.pd_pages,
            pd_recs: view.pd_recs,
            col_delta: view.col_delta,
            l0_bounds: view.l0_bounds,
        };
        format_part_tail_page(&mut img, tail_gen, ent.part_id as u32, &page_data, true)?;
    }

    Ok(TailEditPlan {
        need_new_tail: need,
        new_tail_img: img,
        has_col_delta: view.has_col_delta,
        new_min_xid,
        set_cd_dir,
        set_part_tail: (meta_compat_flags & SIFT_COMPAT_PART_TAIL) == 0,
        set_ptal_v2: need
            && meta_format_minor >= SIFT_F2_FMT_2_3
            && (meta_compat_flags & SIFT_F23_PTAL_V2) == 0,
    })
}

#[derive(Debug)]
pub struct EvalFastAddPathArgs<'a0, 'a1> {
    pub f21: bool,
    pub ent: &'a0 SiftPartitionEntry,
    pub relist: bool,
    pub ndrop: usize,
    pub nupdate: usize,
    pub add_parts: &'a1 [SiftPartDesc],
    pub key_order_change_gen: u64,
    pub has_new_anchor: bool,
    pub prev_depth: u16,
}
/// Evaluates whether an ADD-only edit qualifies for the Format 2.1 O(1) delta fast path
/// (`edit_parts` in `part_edit.c`), validating all added parts.
pub fn eval_fast_add_path(
    EvalFastAddPathArgs {
        f21,
        ent,
        relist,
        ndrop,
        nupdate,
        add_parts,
        key_order_change_gen,
        has_new_anchor,
        prev_depth,
    }: EvalFastAddPathArgs<'_, '_>,
) -> Result<Option<u64>, SiftError> {
    for p in add_parts {
        if (p.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
            return Err(SiftError::invariant(
                "a packed descriptor must replace an existing generation",
            ));
        }
    }
    let eligible = f21
        && ent.has_l1_count()
        && !relist
        && ndrop == 0
        && nupdate == 0
        && !add_parts.is_empty()
        && ent.manifest_blk != INVALID_BLK
        && ent.nparts > 0
        && (ent.nparts as usize) + add_parts.len() > SIFT_PARTLIST_CAP
        && key_order_change_gen == 0
        && delta_fits(0, add_parts.len(), 0, has_new_anchor)
        && usize::from(prev_depth + 1) < SIFT_PARTLIST_DELTA_MAX_DEPTH;
    if !eligible {
        return Ok(None);
    }
    let mut min_xid = 0u64;
    for p in add_parts {
        check_part_in_partition(ent, p)?;
        if p.min_xid != 0 && (min_xid == 0 || p.min_xid < min_xid) {
            min_xid = p.min_xid;
        }
    }
    Ok(Some(min_xid))
}
