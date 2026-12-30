#![forbid(unsafe_code)]

//! Safe V1/V2/V3 derived directory layout, touched-page accounting, and writer
//! backing `src/col/f2/derived/ledger_dir.c`.

use crate::host_io::dir_read::KEYED_LINK_MODE;
use std::collections::HashSet;

use sift_f2_wire::epoch_wire::{
    DERIVED_DIR_V3_MAGIC, DIR_HEADER, DerivedBranchEntry, GRANULE_DIR_LEVELS, GRANULE_DIR_MAGIC,
    KEYED_DIR_MAGIC, LEAF_CAP, LOOKUP_CERT_BYTES, SiftDerivedEpoch, SiftDerivedWatermark,
    V3_BRANCH_CAP, V3_ROOT_LEAF_CAP,
};
use sift_f2_wire::page::{MAX_GENERIC_XLOG_PAGES, SIFT_PAGE_PAYLOAD};
use sift_host::SiftError;

use crate::dir_codec::compute_tree_shape_levels;
use crate::epoch_tree::inline_epoch_bytes;
use crate::record::INVALID_BLOCK_NUMBER;

use crate::host_io::DerivedPageHost;
use crate::host_io::DerivedRecReader;
use crate::host_io::DerivedRecStream;
use crate::host_io::append_inline_epochs_bytes;
use crate::host_io::encode_v3_root_wire;
use crate::host_io::epochs::write_epoch_chain_io;
use crate::host_io::flush_batch;
use crate::host_io::make_leaf_sep;
use crate::host_io::rec_cmp;
use crate::host_io::rec_key_fields;
use crate::host_io::recs_match_prior;
use crate::host_io::seal_derived_page;
use crate::host_io::v4_write::V4RootMeta;

pub(crate) const HAS_DV_LINK_MODE: u8 = 0x40;
pub(crate) const RESUME_LINK_MODE: u8 = 0x20;
pub(crate) const HAS_LOOKUP_CERT_MODE: u8 = 0x10;
const CERT_ROOT_LEAF_CAP: usize = (SIFT_PAGE_PAYLOAD - DIR_HEADER - 16 - LOOKUP_CERT_BYTES) / 384;
const BRANCH_CAP: usize = (SIFT_PAGE_PAYLOAD - DIR_HEADER) / 4;
const KEYED_BRANCH_CAP: usize = (SIFT_PAGE_PAYLOAD - DIR_HEADER - 16) / 4;
const CERT_BRANCH_CAP: usize = (SIFT_PAGE_PAYLOAD - DIR_HEADER - 16 - LOOKUP_CERT_BYTES) / 4;

#[inline]
fn fan_for(keyed: bool, certified: bool, v3: bool, v4: bool) -> usize {
    if v4 {
        sift_f2_wire::epoch_wire::V4_BRANCH_CAP
    } else if v3 {
        V3_BRANCH_CAP
    } else if certified {
        CERT_BRANCH_CAP
    } else if keyed {
        KEYED_BRANCH_CAP
    } else {
        BRANCH_CAP
    }
}

#[derive(Debug)]
pub struct CountDirTouchedPagesArgs<'a0, 'a1, 'a2, 'a3> {
    pub nrecords: usize,
    pub nleaves: usize,
    pub leaf_ends: Option<&'a0 [i32]>,
    pub blocks: &'a1 [u32],
    pub lookup_certified: bool,
    pub v3: bool,
    pub v4: bool,
    pub rec_derived_gens: Option<&'a2 [u64]>,
    pub moved_gens: &'a3 [u64],
    pub below: u32,
}
/// Counts leaf and branch pages that CoW below `below` will rewrite
/// (`sift_derived_dir_touched_pages` in `ledger_dir.c`).
pub fn count_dir_touched_pages(
    CountDirTouchedPagesArgs {
        nrecords,
        nleaves,
        leaf_ends,
        blocks,
        lookup_certified,
        v3,
        v4,
        rec_derived_gens,
        moved_gens,
        below,
    }: CountDirTouchedPagesArgs<'_, '_, '_, '_>,
) -> u32 {
    if blocks.len() <= 1 || nleaves == 0 {
        return blocks.len().max(1) as u32;
    }
    let fan = fan_for(true, lookup_certified, v3, v4);
    let Ok((count, offset, levels_i, npages_i)) =
        compute_tree_shape_levels(fan as i32, GRANULE_DIR_LEVELS, nleaves as i32)
    else {
        return blocks.len().max(1) as u32;
    };
    let levels = levels_i as usize;
    let npages = npages_i as usize;
    let moved: HashSet<u64> = moved_gens.iter().copied().collect();
    let mut dirty = vec![false; npages];
    let mut touched = 0u32;

    for at in 0..count[0] as usize {
        let idx = offset[0] as usize + at;
        let mut hit = blocks.get(idx).is_some_and(|&b| b >= below);
        if !hit
            && !moved.is_empty()
            && let Some(gens) = rec_derived_gens
        {
            let start = match leaf_ends {
                None => at * LEAF_CAP,
                Some(ends) => {
                    if at == 0 {
                        0
                    } else {
                        ends[at - 1] as usize
                    }
                }
            };
            let end = match leaf_ends {
                None => (start + LEAF_CAP).min(nrecords),
                Some(ends) => ends[at] as usize,
            };
            for &dg in &gens[start..end.min(gens.len())] {
                if dg != 0 && moved.contains(&dg) {
                    hit = true;
                    break;
                }
            }
        }
        dirty[idx] = hit;
        if hit {
            touched += 1;
        }
    }
    for level in 1..levels {
        for at in 0..count[level] as usize {
            let idx = offset[level] as usize + at;
            let mut hit = blocks.get(idx).is_some_and(|&b| b >= below) || level == levels - 1;
            if !hit {
                let c0 = at * fan;
                let c1 = (c0 + fan).min(count[level - 1] as usize);
                for c in c0..c1 {
                    if dirty[offset[level - 1] as usize + c] {
                        hit = true;
                        break;
                    }
                }
            }
            dirty[idx] = hit;
            if hit {
                touched += 1;
            }
        }
    }
    touched.max(1)
}

/// Optional prior V2/V3 directory info for CoW reuse in [`write_v2_v3_dir_io`].
#[derive(Copy, Clone, Debug)]
pub struct OldV2V3Dir<'a> {
    pub nrecords: usize,
    pub v3: bool,
    pub lookup_certified: bool,
    pub leaf_ends: &'a [i32],
    pub blocks: &'a [u32],
    pub validate_only: bool,
    pub root_branches: &'a [DerivedBranchEntry],
    pub epochs: &'a [SiftDerivedEpoch],
    pub epochs_rev: bool,
    pub has_epoch_head: bool,
}

/// Result of writing a V1/V2/V3 derived directory (`sift_derived_dir_write`).
#[derive(Clone, Debug)]
pub struct V2V3DirWriteOut {
    pub root_blk: u32,
    pub blocks: Vec<u32>,
    pub reused_pages: u64,
}

type V2V3LayoutPlan = (Option<Vec<i32>>, Option<Vec<i32>>, usize, bool);

fn plan_v2_v3_layout<R: DerivedRecReader, P: DerivedRecReader>(
    cur: &mut R,
    prev: Option<(&mut P, &[i32])>,
    n: usize,
    link_mode: u8,
    lookup_certified: bool,
    v3: bool,
    legacy_21: bool,
) -> Result<V2V3LayoutPlan, SiftError> {
    let full = n.div_ceil(LEAF_CAP).max(1);
    if legacy_21 {
        return Ok((None, None, full, false));
    }
    let root_leaf_cap = if v3 {
        V3_ROOT_LEAF_CAP
    } else if lookup_certified {
        CERT_ROOT_LEAF_CAP
    } else {
        LEAF_CAP
    };
    let min_leaves = if n > root_leaf_cap { full.max(2) } else { full };
    let Some((pr, old_ends)) = prev else {
        if min_leaves == 2 && full == 1 {
            return Ok((Some(vec![root_leaf_cap as i32, n as i32]), None, 2, true));
        }
        return Ok((None, None, min_leaves, true));
    };
    if min_leaves == 1 || old_ends.is_empty() {
        if min_leaves == 2 && full == 1 {
            return Ok((Some(vec![root_leaf_cap as i32, n as i32]), None, 2, true));
        }
        return Ok((None, None, min_leaves, true));
    }

    let mut end: Vec<i32> = Vec::with_capacity(2 * full);
    let mut prior: Vec<i32> = Vec::with_capacity(2 * full);
    let mut start = 0usize;
    let mut next_old = 0usize;
    let mut match_idx: i32 = -1;
    let mut fence = pr.get_raw(0)?;

    for i in 0..n {
        let item = cur.get_raw(i)?;
        let mut equal: i32 = -1;
        loop {
            if next_old >= old_ends.len() || rec_cmp(link_mode, &item, &fence) < 0 {
                break;
            }
            if rec_cmp(link_mode, &item, &fence) == 0 {
                equal = next_old as i32;
            }
            next_old += 1;
            if next_old < old_ends.len() {
                let ostart = old_ends[next_old - 1] as usize;
                fence = pr.get_raw(ostart)?;
            }
        }
        if i > start && (equal >= 0 || i - start == LEAF_CAP) {
            let prev_start = if end.len() <= 1 {
                0
            } else {
                end[end.len() - 2] as usize
            };
            if let Some(last) = end.last_mut()
                && i - prev_start <= LEAF_CAP
            {
                *last = i as i32;
            } else {
                end.push(i as i32);
                prior.push(match_idx);
            }
            start = i;
        }
        if start == i {
            match_idx = equal;
        }
    }
    let prev_start = if end.len() <= 1 {
        0
    } else {
        end[end.len() - 2] as usize
    };
    let tail_cap = if end.len() == 1 {
        root_leaf_cap
    } else {
        LEAF_CAP
    };
    if let Some(last) = end.last_mut()
        && n - prev_start <= tail_cap
    {
        *last = n as i32;
    } else {
        end.push(n as i32);
        prior.push(match_idx);
    }
    if end.len() == 1 && end[0] as usize > root_leaf_cap {
        end = vec![root_leaf_cap as i32, n as i32];
        prior.resize(2, -1);
        prior[1] = -1;
    }
    let leaves = end.len();
    Ok((Some(end), Some(prior), leaves, true))
}

fn build_v2_v3_page(
    meta: &V4RootMeta<'_>,
    level: usize,
    at: usize,
    nleaves: usize,
    is_root: bool,
    keyed: bool,
    v3: bool,
    entry_bytes: &[u8],
    nentries: usize,
    first_src_gen: u32,
    validated: SiftDerivedWatermark,
    generation: u64,
) -> Result<[u8; sift_f2_wire::page::BLCKSZ], SiftError> {
    let magic = if v3 {
        DERIVED_DIR_V3_MAGIC
    } else if keyed {
        KEYED_DIR_MAGIC
    } else {
        GRANULE_DIR_MAGIC
    };
    let cert = if !v3 && keyed && is_root && meta.lookup_certified {
        LOOKUP_CERT_BYTES
    } else {
        0
    };
    let extra = if is_root {
        if v3 {
            96
        } else if keyed {
            16 + cert
        } else {
            0
        }
    } else {
        0
    };
    let stamps = if extra > 0 {
        inline_epoch_bytes(&validated)
    } else {
        0
    };
    let mut payload = Vec::with_capacity(DIR_HEADER + extra + entry_bytes.len() + stamps);
    payload.extend_from_slice(&magic.to_le_bytes());
    payload.extend_from_slice(&(level as u16).to_le_bytes());
    payload.extend_from_slice(&(nentries as u16).to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    let ordinal = if extra > 0 {
        nleaves as u32
    } else if keyed && level == 0 {
        first_src_gen
    } else {
        at as u32
    };
    payload.extend_from_slice(&ordinal.to_le_bytes());

    if is_root {
        let mut lh = meta.link_header_bytes;
        if !v3 && extra > 0 {
            let mut lm = lh[17] | KEYED_LINK_MODE;
            if meta.has_dv {
                lm |= HAS_DV_LINK_MODE;
            }
            if meta.lookup_certified {
                lm |= HAS_LOOKUP_CERT_MODE;
            }
            if meta.resume.src_gen != 0 {
                lm |= RESUME_LINK_MODE;
            }
            lh[17] = lm;
        }
        payload.extend_from_slice(&lh);
        if v3 {
            payload.extend_from_slice(&encode_v3_root_wire(meta, validated));
        } else if extra > 0 {
            if meta.resume.src_gen != 0 {
                payload.extend_from_slice(&meta.resume.src_gen.to_le_bytes());
                payload.extend_from_slice(&meta.resume.granule.to_le_bytes());
                payload.extend_from_slice(&meta.resume.flags.to_le_bytes());
            } else {
                payload.extend_from_slice(&validated.version.to_le_bytes());
                payload.extend_from_slice(&validated.head.to_le_bytes());
                payload.extend_from_slice(&validated.count.to_le_bytes());
            }
            if meta.lookup_certified {
                for st in &meta.certified_lookup {
                    payload.extend_from_slice(&st.lineage.to_le_bytes());
                    payload.extend_from_slice(&st.xmin.to_le_bytes());
                    payload.extend_from_slice(&st.reserved.to_le_bytes());
                }
            }
        }
    } else {
        payload.extend_from_slice(&[0u8; 48]);
    }
    payload.extend_from_slice(entry_bytes);
    if stamps > 0 {
        append_inline_epochs_bytes(meta.epochs, validated.count as usize, &mut payload);
    }
    seal_derived_page(generation, &payload)
}

/// Writes a V1/V2/V3 derived directory (`sift_derived_dir_write` in `ledger_dir.c`).
pub fn write_v2_v3_dir_io<
    H: DerivedPageHost,
    R: DerivedRecReader,
    S: DerivedRecStream,
    P: DerivedRecReader,
>(
    host: &mut H,
    cur: &mut R,
    mut stream: Option<&mut S>,
    mut prev_rec: Option<&mut P>,
    meta: &V4RootMeta<'_>,
    old: Option<OldV2V3Dir<'_>>,
    v3: bool,
    legacy_21: bool,
    generation: u64,
    below: u32,
) -> Result<V2V3DirWriteOut, SiftError> {
    let old_shape = if let Some(o) = old {
        let ofan = fan_for(true, o.lookup_certified, o.v3, false);
        let (oc, oo, ol, _on) =
            compute_tree_shape_levels(ofan as i32, GRANULE_DIR_LEVELS, o.leaf_ends.len() as i32)?;
        Some((o, ofan, oc, oo, ol as usize))
    } else {
        None
    };

    let validate = old.is_some_and(|o| o.validate_only && below == INVALID_BLOCK_NUMBER);
    let (end_opt, prior_opt, nleaves, keyed) = if let Some(o) = old
        && validate
    {
        (Some(o.leaf_ends.to_vec()), None, o.leaf_ends.len(), true)
    } else {
        let prev_arg = if stream.is_some() {
            None
        } else {
            match (prev_rec.as_deref_mut(), old) {
                (Some(pr), Some(o)) if o.nrecords > 0 => Some((pr, o.leaf_ends)),
                _ => None,
            }
        };
        plan_v2_v3_layout(
            cur,
            prev_arg,
            meta.nrecords,
            meta.link_mode,
            meta.lookup_certified,
            v3,
            legacy_21,
        )?
    };

    let fan = fan_for(keyed, meta.lookup_certified, v3, false);
    let (count, offset, levels_i, npages_i) =
        compute_tree_shape_levels(fan as i32, GRANULE_DIR_LEVELS, nleaves as i32)?;
    let levels = levels_i as usize;
    let npages = npages_i as usize;
    let mut pages = vec![INVALID_BLOCK_NUMBER; npages];
    let mut seps = if v3 {
        vec![DerivedBranchEntry::default(); npages]
    } else {
        Vec::new()
    };

    let leaf_start = |ends: Option<&[i32]>, at: usize| -> usize {
        match ends {
            None => at * LEAF_CAP,
            Some(e) => {
                if at == 0 {
                    0
                } else {
                    e[at - 1] as usize
                }
            }
        }
    };
    let entry_count =
        |ends: Option<&[i32]>, nrec: usize, c: &[i32], f: usize, lv: usize, at: usize| -> usize {
            if lv == 0 {
                match ends {
                    Some(e) => e[at] as usize - if at == 0 { 0 } else { e[at - 1] as usize },
                    None => LEAF_CAP.min(nrec - at * LEAF_CAP),
                }
            } else {
                f.min(c[lv - 1] as usize - at * f)
            }
        };

    let mut validated = if !v3 && meta.resume.src_gen != 0 {
        SiftDerivedWatermark::default()
    } else {
        meta.validated
    };
    validated.head = INVALID_BLOCK_NUMBER;
    let top = levels - 1;
    let root_extra = if v3 {
        96
    } else {
        16 + if meta.lookup_certified {
            LOOKUP_CERT_BYTES
        } else {
            0
        }
    };
    let root_entry_sz = if top > 0 {
        if v3 { 24 } else { 4 }
    } else {
        384
    };
    let root_n = entry_count(end_opt.as_deref(), meta.nrecords, &count, fan, top, 0);
    let root_bytes = DIR_HEADER + root_extra + root_n * root_entry_sz;
    let mut ep_blocks = Vec::new();
    if validated.count > 0
        && (top > 0 || root_bytes + inline_epoch_bytes(&validated) > SIFT_PAGE_PAYLOAD)
    {
        let (old_ep, old_blks, can_reuse) = match old {
            Some(o) => (
                Some(o.epochs),
                Some(o.blocks),
                o.epochs_rev && o.has_epoch_head,
            ),
            None => (None, None, false),
        };
        let (head, blks) = write_epoch_chain_io(
            host,
            meta.epochs,
            old_ep,
            old_blks,
            can_reuse,
            generation,
            below,
        )?;
        validated.head = head;
        ep_blocks = blks;
    }

    if let Some(o) = old
        && validate
    {
        pages[..npages - 1].copy_from_slice(&o.blocks[..npages - 1]);
        if v3 && top > 0 {
            let roff = offset[top - 1] as usize;
            seps[roff..roff + o.root_branches.len()].copy_from_slice(o.root_branches);
        }
    }

    let mut reused = 0u64;
    let start_level = if validate { levels - 1 } else { 0 };
    for level in start_level..levels {
        let streaming = level == 0 && stream.is_some();
        let batch_max = if streaming {
            MAX_GENERIC_XLOG_PAGES
        } else {
            64
        };
        let mut blks = Vec::with_capacity(batch_max);
        let mut imgs = Vec::with_capacity(batch_max);
        let lvl_cnt = count[level] as usize;
        let lvl_off = offset[level] as usize;
        let is_root = level == levels - 1;

        for at in 0..lvl_cnt {
            let n = entry_count(end_opt.as_deref(), meta.nrecords, &count, fan, level, at);
            let was = if level == 0
                && let Some(ref pr) = prior_opt
            {
                pr[at]
            } else {
                at as i32
            };

            if level == 0 {
                let start = leaf_start(end_opt.as_deref(), at);
                let mut recs: Vec<[u8; 384]> = Vec::with_capacity(n);
                if let Some(ref mut st) = stream {
                    for _ in 0..n {
                        let Some(r) = st.next_raw()? else {
                            return Err(SiftError::corrupt_index(
                                "truncated sorted granule directory stream",
                            ));
                        };
                        recs.push(r);
                    }
                } else {
                    for i in 0..n {
                        recs.push(cur.get_raw(start + i)?);
                    }
                }
                let mut did_reuse = false;
                if keyed
                    && let (Some((o, ofan, oc, oo, ol)), Some(pr)) =
                        (&old_shape, prev_rec.as_deref_mut())
                    && v3 == o.v3
                    && level + 1 < levels.min(*ol)
                    && was >= 0
                    && (was as usize) < oc[0] as usize
                {
                    let wu = was as usize;
                    let on = entry_count(Some(o.leaf_ends), o.nrecords, oc, *ofan, 0, wu);
                    let ob = o.blocks[oo[0] as usize + wu];
                    if n == on
                        && (below == INVALID_BLOCK_NUMBER || ob < below)
                        && recs_match_prior(pr, leaf_start(Some(o.leaf_ends), wu), &recs)?
                    {
                        reused += 1;
                        pages[lvl_off + at] = ob;
                        if v3 && n > 0 {
                            seps[lvl_off + at] = make_leaf_sep(meta.link_mode, &recs[n - 1], ob, n);
                        }
                        did_reuse = true;
                    }
                }
                if did_reuse {
                    continue;
                }
                let blk = host.alloc_meta()?;
                pages[lvl_off + at] = blk;
                if v3 && n > 0 {
                    seps[lvl_off + at] = make_leaf_sep(meta.link_mode, &recs[n - 1], blk, n);
                }
                let mut ebytes = Vec::with_capacity(n * 384);
                for r in &recs {
                    ebytes.extend_from_slice(r);
                }
                let first_gen = recs.first().map_or(0, |r| rec_key_fields(r).0 as u32);
                blks.push(blk);
                imgs.push(build_v2_v3_page(
                    meta, level, at, nleaves, is_root, keyed, v3, &ebytes, n, first_gen, validated,
                    generation,
                )?);
            } else if v3 {
                let child_base = offset[level - 1] as usize + at * fan;
                let old_view =
                    old_shape
                        .as_ref()
                        .map(|(o, ofan, oc, oo, ol)| crate::host_io::OldBranchView {
                            v3: o.v3,
                            levels: *ol,
                            fan: *ofan,
                            count: oc,
                            offset: oo,
                            blocks: o.blocks,
                        });
                let Some(blk) = crate::host_io::place_v3_branch_at(
                    host,
                    levels,
                    fan,
                    offset[level - 1],
                    level,
                    at,
                    n,
                    lvl_off,
                    child_base,
                    below,
                    old_view,
                    &mut pages,
                    &mut seps,
                    &mut reused,
                )?
                else {
                    continue;
                };
                let mut ebytes = Vec::with_capacity(n * 24);
                for e in &seps[child_base..child_base + n] {
                    ebytes.extend_from_slice(&e.max_src_gen.to_le_bytes());
                    ebytes.extend_from_slice(&e.max_subkey.to_le_bytes());
                    ebytes.extend_from_slice(&e.child_blk.to_le_bytes());
                    ebytes.extend_from_slice(&e.subtree_records.to_le_bytes());
                }
                blks.push(blk);
                imgs.push(build_v2_v3_page(
                    meta, level, at, nleaves, is_root, keyed, true, &ebytes, n, 0, validated,
                    generation,
                )?);
            } else {
                let child_base = offset[level - 1] as usize + at * fan;
                if keyed
                    && let Some((o, ofan, ref oc, ref oo, ol)) = old_shape
                    && !o.v3
                    && level + 1 < levels.min(ol)
                    && was >= 0
                    && (was as usize) < oc[level] as usize
                {
                    let wu = was as usize;
                    let on = entry_count(Some(o.leaf_ends), o.nrecords, oc, ofan, level, wu);
                    let ob = o.blocks[oo[level] as usize + wu];
                    let ocb = oo[level - 1] as usize + wu * ofan;
                    if n == on
                        && (below == INVALID_BLOCK_NUMBER || ob < below)
                        && pages[child_base..child_base + n] == o.blocks[ocb..ocb + n]
                    {
                        reused += 1;
                        pages[lvl_off + at] = ob;
                        continue;
                    }
                }
                let blk = host.alloc_meta()?;
                pages[lvl_off + at] = blk;
                let mut ebytes = Vec::with_capacity(n * 4);
                for &cb in &pages[child_base..child_base + n] {
                    ebytes.extend_from_slice(&cb.to_le_bytes());
                }
                blks.push(blk);
                imgs.push(build_v2_v3_page(
                    meta, level, at, nleaves, is_root, keyed, false, &ebytes, n, 0, validated,
                    generation,
                )?);
            }
            if blks.len() == batch_max {
                flush_batch(host, &mut blks, &mut imgs)?;
            }
        }
        flush_batch(host, &mut blks, &mut imgs)?;
    }

    let root_blk = pages[npages - 1];
    pages.extend_from_slice(&ep_blocks);
    Ok(V2V3DirWriteOut {
        root_blk,
        blocks: pages,
        reused_pages: reused,
    })
}
