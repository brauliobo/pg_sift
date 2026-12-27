//! Full offline/online structural consistency checker (`sift.check()`) and
//! manifest inspector (`inspect_manifest`) verifying:
//! - Block 0 metapage, capability bits, anchors, `SiftOwnerRoot`, and `MINL` inline summary
//! - `PartDir` tree levels, CRCs, pack counts, fence ordering, and `[0, inf)` tiling
//! - `PartList` & F2.1 delta chains, bounds, L0/L1/time/xid/totals, header/slot uniqueness
//! - `PartTail` (`PTAL` ver 1/2), `ScopeDir` (`SCPD`), `TierDir` (`TRDR`/`TRDI`),
//!   `PackOwners` (`POWN`), `ColDelta`/`ColDeltaDir` (`CDLT`/`CDDR`), `KeyJournal` (`KJRN`)
//! - Extent non-overlap across all live structures AND `FsmEngine` free/quarantine/struct_q/slabs
//! - Orphan block detection across `0..high_water`.
//!
//! Mirrors `src/core/f2/manifest/check.c`, `src/col/f2/check*.c`, and `src/core/f2/inspect.c`.

use core::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use sift_f2_fsm::FsmStats;
use sift_f2_wire::caps::{
    SIFT_COMPAT_PACK_OWNERS, SIFT_COMPAT_PART_L1_COUNT, SIFT_COMPAT_PART_TAIL,
    SIFT_META_FLAG_L0_COUNT,
};
use sift_host::{BlockNo, Host, RelHandle, SiftError, check_interrupts};

use crate::bounds::{ZERO_BOUND, bound_cmp, bound_inf};
use crate::col_delta::read_col_delta_chain;
use crate::meta::MetaPage;
use crate::owners::walk_owner_tree;
use crate::part_tail::read_part_tail;
use crate::partdir::collect_all_partdir_blocks;
use crate::partlist::{fold_entry, read_partlist};
use crate::scopedir::read_scope_dir;
use crate::tierdir::read_tier_dir;
use crate::wire::{
    SIFT_PACKED_MAX_SLOTS, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_L1_MASK, SIFT_PARTENTRY_PACK_MASK,
    SIFT_TIER_DELETE_PENDING, SIFT_TIER_REMOTE_ONLY, part_pack_slot,
};

/// Summary report returned by [`check_manifest`] (`sift.check()`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CheckReport {
    pub manifest_version: u64,
    pub npartitions: u32,
    pub total_parts: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub total_l0: u64,
    pub nscopes: usize,
    pub ntier_refs: usize,
    pub nremote_parts: u64,
    pub max_delta_depth: u16,
    pub fsm_stats: Option<FsmStats>,
    pub checked_extents: usize,
    pub orphan_blocks: Vec<BlockNo>,
    pub owner_root_visited: bool,
    pub owner_nodes_visited: u64,
    pub owner_slots_visited: u64,
}

/// Runs the manifest directory consistency check (`sift_manifest_check`) over
/// Block 0, `PartDir`, `PartList`/deltas, `PartTail`, `ScopeDir`, `TierDir`,
/// and `PackOwners`. When `walk_col_deltas` is `true`, also validates every
/// attached `ColDelta` chain.
pub fn check_manifest_directory<H: Host>(
    host: &H,
    rel: RelHandle,
    walk_col_deltas: bool,
) -> Result<(MetaPage, CheckReport), SiftError> {
    let meta = MetaPage::read(host, rel, None, false)?;
    let hw = meta.data.high_water;
    let max_pages = hw.max(64) as usize;

    let (_, entries) = collect_all_partdir_blocks(
        host,
        rel,
        BlockNo::new(meta.data.partdir_root_blk),
        meta.data.partdir_level,
    )?;

    // Verify Block 0 MINL inline summary matches PartDir exactly when present.
    if let Some(inl) = &meta.inline_entries
        && inl.as_slice() != entries.as_slice()
    {
        return Err(SiftError::CorruptIndex {
            msg: "The inline summary of the metapage is not the partition directory.".to_owned(),
            detail: format!("inline={} vs dir={}", inl.len(), entries.len()),
        });
    }

    if entries.len() as u32 != meta.data.npartitions {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The directory lists {} partitions, the metapage counts {}.",
                entries.len(),
                meta.data.npartitions
            ),
            detail: String::new(),
        });
    }

    let scopes = read_scope_dir(host, rel, &meta.data)?;
    let tiers = read_tier_dir(host, rel, &meta.data)?;
    let live_tier_refs = tiers
        .refs
        .iter()
        .filter(|r| (r.flags & SIFT_TIER_DELETE_PENDING) == 0)
        .count();

    let mut rows = 0u64;
    let mut dead = 0u64;
    let mut bytes = 0u64;
    let mut l0 = 0u64;
    let mut total_parts = 0u64;
    let mut nremote = 0u64;
    let mut max_delta_depth = 0u16;

    // Header block uniqueness + packed slot map for PackOwners verification.
    let mut non_packed_headers: HashMap<BlockNo, u64> = HashMap::new();
    let mut packed_slots: BTreeMap<BlockNo, [u64; SIFT_PACKED_MAX_SLOTS]> = BTreeMap::new();

    for (i, e) in entries.iter().enumerate() {
        check_interrupts(host)?;

        // Verify partition key-space tiling [0, inf) and part_id bounds.
        let bad_first = i == 0 && bound_cmp(&e.key_lo, &ZERO_BOUND) != Ordering::Equal;
        let bad_mid = i + 1 < entries.len()
            && bound_cmp(&e.key_hi, &entries[i + 1].key_lo) != Ordering::Equal;
        let bad_last = i + 1 == entries.len() && !bound_inf(&e.key_hi);
        if bad_first || bad_mid || bad_last || e.part_id == 0 || e.part_id >= meta.data.next_part_id
        {
            return Err(SiftError::CorruptIndex {
                msg: format!("Partition {} does not tile the key space.", e.part_id),
                detail: String::new(),
            });
        }

        let pl = read_partlist(host, rel, e, max_pages)?;
        max_delta_depth = max_delta_depth.max(pl.delta_depth);
        if pl.parts.len() as u32 != e.nparts {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Partition {} counts {} parts, its list holds {}.",
                    e.part_id,
                    e.nparts,
                    pl.parts.len()
                ),
                detail: String::new(),
            });
        }

        // Verify PartTail and ColDelta anchor agreement.
        if e.is_tail_backed() {
            if (meta.data.common.compat_flags & SIFT_COMPAT_PART_TAIL) == 0 {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Partition {} uses a tail-backed entry without SIFT_COMPAT_PART_TAIL on the metapage.",
                        e.part_id
                    ),
                    detail: String::new(),
                });
            }
            if BlockNo::new(e.l0_slab_blk).is_valid() {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Tail-backed partition {} retains a legacy l0_slab_blk {}.",
                        e.part_id, e.l0_slab_blk
                    ),
                    detail: String::new(),
                });
            }
            let tv = read_part_tail(host, rel, e)?;
            let flag_cd = (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
            if flag_cd != tv.has_col_delta || (tv.has_col_delta && pl.parts.is_empty()) {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Partition {} and its tail page do not agree on a column delta chain.",
                        e.part_id
                    ),
                    detail: String::new(),
                });
            }
            if tv.has_col_delta && walk_col_deltas {
                let _ = read_col_delta_chain(
                    host,
                    rel,
                    e.part_id as u32,
                    &tv.col_delta,
                    None,
                    max_pages,
                )?;
            }
        } else {
            let flag_cd = (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
            if flag_cd != pl.anchor.has_chain() || (pl.anchor.has_chain() && pl.parts.is_empty()) {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Partition {} and the anchor in its part list do not agree on a column delta chain.",
                        e.part_id
                    ),
                    detail: String::new(),
                });
            }
            if pl.anchor.has_chain() && walk_col_deltas {
                let _ =
                    read_col_delta_chain(host, rel, e.part_id as u32, &pl.anchor, None, max_pages)?;
            }
        }

        // Fold parts and verify every summary field on SiftPartitionEntry matches.
        let mut folded = *e;
        fold_entry(&mut folded, &pl.parts);
        folded.l0_slab_blk = e.l0_slab_blk;
        folded.pend_del_blk = e.pend_del_blk;
        if e.is_tail_backed() {
            folded.flags |= crate::wire::SIFT_PARTENTRY_TAIL_BACKED;
        }
        folded.refresh_hot_active();

        if e.has_l1_count()
            && ((meta.data.common.compat_flags & SIFT_COMPAT_PART_L1_COUNT) == 0
                || folded.l1_count() != e.l1_count()
                || folded.small_l1_count() != e.small_l1_count())
        {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The L1 count of partition {} does not match its parts.",
                    e.part_id
                ),
                detail: String::new(),
            });
        }
        let flag_diff =
            (folded.flags ^ e.flags) & !(SIFT_PARTENTRY_PACK_MASK | SIFT_PARTENTRY_L1_MASK);
        if flag_diff != 0
            || folded.has_hot_part() != e.has_hot_part()
            || folded.time_min != e.time_min
            || folded.time_max != e.time_max
        {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The time bounds or flags of partition {} are not those of its parts.",
                    e.part_id
                ),
                detail: format!("flag_diff=0x{flag_diff:x}"),
            });
        }
        if folded.pack_count() > e.pack_count() {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The packing candidate count of partition {} is too low.",
                    e.part_id
                ),
                detail: String::new(),
            });
        }
        if folded.total_rows != e.total_rows
            || folded.total_dead != e.total_dead
            || folded.total_bytes != e.total_bytes
            || folded.l0_count != e.l0_count
            || folded.min_xid != e.min_xid
            || folded.max_xid != e.max_xid
        {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The totals of partition {} do not match its parts.",
                    e.part_id
                ),
                detail: String::new(),
            });
        }

        // Verify every part lies within partition bounds and check remote/header uniqueness.
        for p in &pl.parts {
            if bound_cmp(&p.key_lo, &e.key_lo) == Ordering::Less
                || (!bound_inf(&e.key_hi) && bound_cmp(&p.key_hi, &e.key_hi) != Ordering::Less)
            {
                return Err(SiftError::CorruptIndex {
                    msg: format!("A part of partition {} lies outside its range.", e.part_id),
                    detail: format!("part_gen={}", p.part_gen),
                });
            }
            if (p.ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
                let found = tiers
                    .refs
                    .binary_search_by_key(&p.part_gen, |r| r.part_gen)
                    .ok()
                    .map(|idx| tiers.refs[idx]);
                let Some(tref) = found else {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "Part {} is in object storage and the tier directory has no live ref for it.",
                            p.part_gen
                        ),
                        detail: String::new(),
                    });
                };
                if BlockNo::new(p.header_blk).is_valid()
                    || (tref.flags & SIFT_TIER_REMOTE_ONLY) == 0
                    || (tref.flags & SIFT_TIER_DELETE_PENDING) != 0
                {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "Part {} is in object storage with inconsistent tier ref.",
                            p.part_gen
                        ),
                        detail: String::new(),
                    });
                }
                nremote += 1;
            } else {
                let hblk = BlockNo::new(p.header_blk);
                if !hblk.is_valid() || hblk.as_u32() >= hw {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "Part {} header block {} is out of range (high_water={hw}).",
                            p.part_gen, p.header_blk
                        ),
                        detail: String::new(),
                    });
                }
                if (p.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
                    if non_packed_headers.contains_key(&hblk) {
                        return Err(SiftError::CorruptIndex {
                            msg: format!(
                                "Block {} is shared between packed and non-packed parts.",
                                hblk.as_u32()
                            ),
                            detail: String::new(),
                        });
                    }
                    let slot = usize::from(part_pack_slot(p.flags));
                    let slots = packed_slots
                        .entry(hblk)
                        .or_insert([0u64; SIFT_PACKED_MAX_SLOTS]);
                    if slots[slot] != 0 {
                        return Err(SiftError::CorruptIndex {
                            msg: format!(
                                "Block {} packed slot {slot} is claimed by more than one part.",
                                hblk.as_u32()
                            ),
                            detail: String::new(),
                        });
                    }
                    slots[slot] = p.part_gen;
                } else {
                    if packed_slots.contains_key(&hblk)
                        || non_packed_headers.insert(hblk, p.part_gen).is_some()
                    {
                        return Err(SiftError::CorruptIndex {
                            msg: format!(
                                "Block {} is the header of more than one part.",
                                hblk.as_u32()
                            ),
                            detail: String::new(),
                        });
                    }
                }
            }
        }

        rows = rows.saturating_add(e.total_rows);
        dead = dead.saturating_add(e.total_dead);
        bytes = bytes.saturating_add(e.total_bytes);
        l0 = l0.saturating_add(u64::from(e.l0_count));
        total_parts += pl.parts.len() as u64;
    }

    // Verify PackOwners matches packed_slots 1-to-1 when SIFT_COMPAT_PACK_OWNERS is set.
    let mut owner_root_visited = false;
    let mut owner_nodes_visited = 0u64;
    let mut owner_slots_visited = 0u64;
    if (meta.data.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 {
        let oroot = meta.owner_root.ok_or_else(|| SiftError::CorruptIndex {
            msg: "SIFT_COMPAT_PACK_OWNERS set without SiftOwnerRoot.".to_owned(),
            detail: String::new(),
        })?;
        owner_root_visited = true;
        let (owner_pages, owner_map) = walk_owner_tree(host, rel, &oroot)?;
        owner_nodes_visited = owner_pages.len() as u64;
        owner_slots_visited = owner_map.len() as u64;
        if owner_map != packed_slots {
            return Err(SiftError::CorruptIndex {
                msg: "The owner directory and part descriptors disagree on packed blocks."
                    .to_owned(),
                detail: format!(
                    "owner_blocks={} vs descriptor_packed_blocks={}",
                    owner_map.len(),
                    packed_slots.len()
                ),
            });
        }
    }

    if nremote != live_tier_refs as u64 {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The tier directory holds {live_tier_refs} live refs, the part lists name {nremote} parts in object storage."
            ),
            detail: String::new(),
        });
    }

    if rows != meta.data.total_rows
        || dead != meta.data.total_dead
        || bytes != meta.data.total_bytes
    {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The totals of the metapage ({} rows, {} dead, {} bytes) are not the sums of the partitions ({rows}, {dead}, {bytes}).",
                meta.data.total_rows, meta.data.total_dead, meta.data.total_bytes
            ),
            detail: String::new(),
        });
    }
    if (meta.data.state_flags & SIFT_META_FLAG_L0_COUNT) != 0 && l0 != meta.data.total_l0 {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The L0 count of the metapage ({}) is not the sum of the partitions ({l0}).",
                meta.data.total_l0
            ),
            detail: String::new(),
        });
    }

    let report = CheckReport {
        manifest_version: meta.data.manifest_version,
        npartitions: meta.data.npartitions,
        total_parts,
        total_rows: rows,
        total_dead: dead,
        total_bytes: bytes,
        total_l0: l0,
        nscopes: scopes.refs.len(),
        ntier_refs: tiers.refs.len(),
        nremote_parts: nremote,
        max_delta_depth,
        fsm_stats: None,
        checked_extents: 0,
        orphan_blocks: Vec::new(),
        owner_root_visited,
        owner_nodes_visited,
        owner_slots_visited,
    };
    Ok((meta, report))
}
