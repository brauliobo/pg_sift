#![forbid(unsafe_code)]

//! Safe callback-driven Format 2.5 V4 derived directory writer backing
//! `src/col/f2/derived/ledger_dir_v4_write.c` (both streaming bsort and CoW).

use sift_f2_wire::epoch_wire::{
    DERIVED_DIR_V4_MAGIC, DIR_HEADER, DerivedBranchEntry, DerivedRootV4, GRANULE_DIR_LEVELS,
    SiftDerivedEpoch, SiftDerivedResumeCursor, SiftDerivedWatermark, V4_BRANCH_CAP,
    V4_LEAF_LZ4_CAP, V4_LEAF_PAYLOAD, V4_ROOT_LEAF_PAYLOAD,
};
use sift_f2_wire::page::{MAX_GENERIC_XLOG_PAGES, SIFT_PAGE_PAYLOAD};
use sift_host::SiftError;

use crate::dir_codec::compute_tree_shape_levels;
use crate::epoch_tree::inline_epoch_bytes;
use crate::record::{DerivedRecord, INVALID_BLOCK_NUMBER};
use crate::v4::Lz4Codec;
use crate::v4::V4LeafPack;

use super::epochs::{OldEpochTree, write_epoch_tree_io};
use super::{
    DerivedPageHost, DerivedRecReader, DerivedRecStream, append_inline_epochs_bytes,
    encode_v3_root_wire, flush_batch, make_leaf_sep, rec_cmp, rec_key_fields, recs_match_prior,
    seal_derived_page,
};

const DERIVED_ROOT_V4_BYTES: usize = 112;
const BRANCH_ENTRY_BYTES: usize = 24;

/// Ledger root metadata passed from C `SiftDerivedLedger` into V4 directory writers.
#[derive(Clone, Debug)]
pub struct V4RootMeta<'a> {
    pub link_header_bytes: [u8; 48],
    pub link_mode: u8,
    pub nrecords: usize,
    pub has_dv: bool,
    pub lookup_certified: bool,
    pub certified_lookup: [sift_f2_wire::epoch_wire::SiftConnStamp; 2],
    pub has_diag: bool,
    pub diag_flags: u16,
    pub diag_dirty_granules: u32,
    pub total_slack_bytes: u64,
    pub corr_ack_seq: u64,
    pub next_slice_id: u32,
    pub resume: SiftDerivedResumeCursor,
    pub validated: SiftDerivedWatermark,
    pub epochs: &'a [SiftDerivedEpoch],
    pub epoch_digest: u64,
    pub ext_write_allowed: bool,
}

/// Optional prior V4 directory metadata for CoW reuse.
#[derive(Copy, Clone, Debug)]
pub struct OldV4Dir<'a> {
    pub nrecords: usize,
    pub leaf_ends: &'a [i32],
    pub blocks: &'a [u32],
    pub root_blk: u32,
    pub validate_only: bool,
    pub root_branches: &'a [DerivedBranchEntry],
    pub old_epoch_tree: Option<OldEpochTree<'a>>,
}

/// Result of writing a V4 derived directory.
#[derive(Clone, Debug)]
pub struct V4DirWriteOut {
    pub root_blk: u32,
    pub blocks: Vec<u32>,
    pub reused_pages: u64,
}

fn encode_v4_root(
    meta: &V4RootMeta<'_>,
    validated: SiftDerivedWatermark,
    ep_levels: u16,
    ep_pages: u32,
) -> [u8; DERIVED_ROOT_V4_BYTES] {
    let v3 = encode_v3_root_wire(meta, validated);
    let mut out = [0u8; DERIVED_ROOT_V4_BYTES];
    out[0..96].copy_from_slice(&v3);
    out[96..104].copy_from_slice(&meta.epoch_digest.to_le_bytes());
    out[104..106].copy_from_slice(&ep_levels.to_le_bytes());
    out[106..108].copy_from_slice(&0u16.to_le_bytes());
    out[108..112].copy_from_slice(&ep_pages.to_le_bytes());
    let _ = core::mem::size_of::<DerivedRootV4>();
    out
}

fn pack_raw_records<C: Lz4Codec>(
    raws: &[[u8; 384]],
    max_payload: usize,
    allow_lz4: bool,
    lz4: &C,
) -> Result<(usize, Vec<u8>), SiftError> {
    let mut pack = V4LeafPack::new();
    let mut scratch = Vec::new();
    for r in raws {
        let rec = DerivedRecord::decode(r)?;
        if !pack.try_add(lz4, &rec, max_payload, allow_lz4, &mut scratch) {
            break;
        }
    }
    let count = pack.len();
    let mut dst = vec![0u8; 8 + max_payload];
    let emitted = pack.emit(&mut dst)?;
    dst.truncate(emitted);
    Ok((count, dst))
}

fn build_v4_leaf_page(
    meta: &V4RootMeta<'_>,
    packed_n: usize,
    packed_bytes: &[u8],
    first_gen: u32,
    is_root: bool,
    validated: SiftDerivedWatermark,
    ep_levels: u16,
    ep_pages: u32,
    generation: u64,
) -> Result<[u8; sift_f2_wire::page::BLCKSZ], SiftError> {
    let extra = if is_root { DERIVED_ROOT_V4_BYTES } else { 0 };
    let stamps = if is_root {
        inline_epoch_bytes(&validated)
    } else {
        0
    };
    let mut payload = Vec::with_capacity(DIR_HEADER + extra + packed_bytes.len() + stamps);
    payload.extend_from_slice(&DERIVED_DIR_V4_MAGIC.to_le_bytes());
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload.extend_from_slice(&(packed_n as u16).to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    let ordinal = if is_root { 1u32 } else { first_gen };
    payload.extend_from_slice(&ordinal.to_le_bytes());
    if is_root {
        payload.extend_from_slice(&meta.link_header_bytes);
        payload.extend_from_slice(&encode_v4_root(meta, validated, ep_levels, ep_pages));
    } else {
        payload.extend_from_slice(&[0u8; 48]);
    }
    payload.extend_from_slice(packed_bytes);
    if stamps > 0 {
        append_inline_epochs_bytes(meta.epochs, validated.count as usize, &mut payload);
    }
    seal_derived_page(generation, &payload)
}

#[allow(clippy::too_many_arguments)]
fn build_v4_branch_page(
    meta: &V4RootMeta<'_>,
    level: usize,
    at: usize,
    nleaves: usize,
    is_root: bool,
    entries: &[DerivedBranchEntry],
    validated: SiftDerivedWatermark,
    ep_levels: u16,
    ep_pages: u32,
    generation: u64,
) -> Result<[u8; sift_f2_wire::page::BLCKSZ], SiftError> {
    let extra = if is_root { DERIVED_ROOT_V4_BYTES } else { 0 };
    let mut payload = Vec::with_capacity(DIR_HEADER + extra + entries.len() * BRANCH_ENTRY_BYTES);
    payload.extend_from_slice(&DERIVED_DIR_V4_MAGIC.to_le_bytes());
    payload.extend_from_slice(&(level as u16).to_le_bytes());
    payload.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    let ordinal = if is_root { nleaves as u32 } else { at as u32 };
    payload.extend_from_slice(&ordinal.to_le_bytes());
    if is_root {
        payload.extend_from_slice(&meta.link_header_bytes);
        payload.extend_from_slice(&encode_v4_root(meta, validated, ep_levels, ep_pages));
    } else {
        payload.extend_from_slice(&[0u8; 48]);
    }
    for e in entries {
        payload.extend_from_slice(&e.max_src_gen.to_le_bytes());
        payload.extend_from_slice(&e.max_subkey.to_le_bytes());
        payload.extend_from_slice(&e.child_blk.to_le_bytes());
        payload.extend_from_slice(&e.subtree_records.to_le_bytes());
    }
    seal_derived_page(generation, &payload)
}

type OldBranchShape<'a> = (&'a [i32], &'a [i32], usize, &'a [u32]);

#[allow(clippy::too_many_arguments)]
fn write_v4_branches<H: DerivedPageHost>(
    host: &mut H,
    meta: &V4RootMeta<'_>,
    count: &[i32],
    offset: &[i32],
    levels: usize,
    old_shape: Option<OldBranchShape<'_>>,
    pages: &mut [u32],
    seps: &mut [DerivedBranchEntry],
    start_level: usize,
    validated: SiftDerivedWatermark,
    ep_levels: u16,
    ep_pages: u32,
    generation: u64,
    below: u32,
    reused: &mut u64,
) -> Result<(), SiftError> {
    let nleaves = count[0] as usize;
    for level in start_level..levels {
        let mut blks = Vec::with_capacity(64);
        let mut imgs = Vec::with_capacity(64);
        let lvl_cnt = count[level] as usize;
        let lvl_off = offset[level] as usize;
        let is_root = level == levels - 1;
        for at in 0..lvl_cnt {
            let child_base = offset[level - 1] as usize + at * V4_BRANCH_CAP;
            let n = V4_BRANCH_CAP.min(count[level - 1] as usize - at * V4_BRANCH_CAP);
            let old_view = old_shape
                .as_ref()
                .map(|(oc, oo, ol, ob)| super::OldBranchView {
                    v3: true,
                    levels: *ol,
                    fan: V4_BRANCH_CAP,
                    count: oc,
                    offset: oo,
                    blocks: ob,
                });
            let Some(blk) = super::place_v3_branch_at(
                host,
                levels,
                V4_BRANCH_CAP,
                offset[level - 1],
                level,
                at,
                n,
                lvl_off,
                child_base,
                below,
                old_view,
                pages,
                seps,
                reused,
            )?
            else {
                continue;
            };
            blks.push(blk);
            imgs.push(build_v4_branch_page(
                meta,
                level,
                at,
                nleaves,
                is_root,
                &seps[child_base..child_base + n],
                validated,
                ep_levels,
                ep_pages,
                generation,
            )?);
            if blks.len() == 64 {
                flush_batch(host, &mut blks, &mut imgs)?;
            }
        }
        flush_batch(host, &mut blks, &mut imgs)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_single_v4_root_leaf<H: DerivedPageHost, C: Lz4Codec>(
    host: &mut H,
    lz4: &C,
    meta: &V4RootMeta<'_>,
    packed: usize,
    bytes: &[u8],
    old_ep: Option<OldEpochTree<'_>>,
    generation: u64,
    below: u32,
    allow_lz4: bool,
) -> Result<V4DirWriteOut, SiftError> {
    let mut validated = meta.validated;
    validated.head = INVALID_BLOCK_NUMBER;
    let used = DIR_HEADER + DERIVED_ROOT_V4_BYTES + bytes.len();
    let mut ep_blocks = Vec::new();
    let mut ep_levels = 0u16;
    let mut ep_pages = 0u32;
    if validated.count > 0 && used + inline_epoch_bytes(&validated) > SIFT_PAGE_PAYLOAD {
        let ep = write_epoch_tree_io(host, lz4, meta.epochs, old_ep, generation, below, allow_lz4)?;
        validated.head = ep.root_blk;
        ep_levels = ep.levels;
        ep_pages = ep.npages;
        ep_blocks = ep.pages;
    }
    let root_blk = host.alloc_meta()?;
    let img = build_v4_leaf_page(
        meta, packed, bytes, 0, true, validated, ep_levels, ep_pages, generation,
    )?;
    host.write_pages(&[root_blk], &[img])?;
    let mut blocks = Vec::with_capacity(1 + ep_blocks.len());
    blocks.push(root_blk);
    blocks.extend_from_slice(&ep_blocks);
    Ok(V4DirWriteOut {
        root_blk,
        blocks,
        reused_pages: 0,
    })
}

/// Streams a sorted bsort record source directly into a Format 2.5 V4 directory
/// (`v4_write_stream_bsort` in `ledger_dir_v4_write.c`).
pub fn write_v4_dir_stream_io<H: DerivedPageHost, S: DerivedRecStream, C: Lz4Codec>(
    host: &mut H,
    stream: &mut S,
    lz4: &C,
    meta: &V4RootMeta<'_>,
    generation: u64,
    allow_lz4: bool,
) -> Result<V4DirWriteOut, SiftError> {
    let mut leaf_blks: Vec<u32> = Vec::new();
    let mut leaf_seps: Vec<DerivedBranchEntry> = Vec::new();
    let mut pending_blks: Vec<u32> = Vec::with_capacity(MAX_GENERIC_XLOG_PAGES);
    let mut pending_imgs = Vec::with_capacity(MAX_GENERIC_XLOG_PAGES);
    let mut window: Vec<[u8; 384]> = Vec::with_capacity(V4_LEAF_LZ4_CAP);
    let mut read_n = 0usize;
    let mut validated = meta.validated;
    validated.head = INVALID_BLOCK_NUMBER;

    while read_n < meta.nrecords || !window.is_empty() {
        let leaf_lim = if leaf_blks.is_empty() && pending_blks.is_empty() {
            V4_ROOT_LEAF_PAYLOAD
        } else {
            V4_LEAF_PAYLOAD
        };
        while window.len() < V4_LEAF_LZ4_CAP && read_n < meta.nrecords {
            let Some(rec) = stream.next_raw()? else {
                return Err(SiftError::CorruptIndex {
                    msg: "truncated sorted granule directory stream".to_owned(),
                    detail: String::new(),
                });
            };
            window.push(rec);
            read_n += 1;
        }
        let (packed, bytes) = pack_raw_records(&window, leaf_lim, allow_lz4, lz4)?;
        let first_gen = rec_key_fields(&window[0]).0 as u32;
        let last = window[packed - 1];
        window.drain(0..packed);

        if leaf_blks.is_empty()
            && pending_blks.is_empty()
            && window.is_empty()
            && read_n == meta.nrecords
        {
            return write_single_v4_root_leaf(
                host,
                lz4,
                meta,
                packed,
                &bytes,
                None,
                generation,
                INVALID_BLOCK_NUMBER,
                allow_lz4,
            );
        }

        let blk = host.alloc_meta()?;
        pending_blks.push(blk);
        pending_imgs.push(build_v4_leaf_page(
            meta, packed, &bytes, first_gen, false, validated, 0, 0, generation,
        )?);
        leaf_blks.push(blk);
        leaf_seps.push(make_leaf_sep(meta.link_mode, &last, blk, packed));
        if pending_blks.len() == MAX_GENERIC_XLOG_PAGES {
            flush_batch(host, &mut pending_blks, &mut pending_imgs)?;
        }
    }
    flush_batch(host, &mut pending_blks, &mut pending_imgs)?;

    let nleaves = leaf_blks.len();
    let (count, offset, levels_i, npages_i) =
        compute_tree_shape_levels(V4_BRANCH_CAP as i32, GRANULE_DIR_LEVELS, nleaves as i32)?;
    let levels = levels_i as usize;
    let npages = npages_i as usize;
    let mut pages = vec![INVALID_BLOCK_NUMBER; npages];
    let mut seps = vec![DerivedBranchEntry::default(); npages];
    pages[..nleaves].copy_from_slice(&leaf_blks);
    seps[..nleaves].copy_from_slice(&leaf_seps);

    let mut ep_blocks = Vec::new();
    let mut ep_levels = 0u16;
    let mut ep_pages = 0u32;
    if validated.count > 0 {
        let ep = write_epoch_tree_io(
            host,
            lz4,
            meta.epochs,
            None,
            generation,
            INVALID_BLOCK_NUMBER,
            allow_lz4,
        )?;
        validated.head = ep.root_blk;
        ep_levels = ep.levels;
        ep_pages = ep.npages;
        ep_blocks = ep.pages;
    }
    let mut reused = 0u64;
    write_v4_branches(
        host,
        meta,
        &count,
        &offset,
        levels,
        None,
        &mut pages,
        &mut seps,
        1,
        validated,
        ep_levels,
        ep_pages,
        generation,
        INVALID_BLOCK_NUMBER,
        &mut reused,
    )?;
    let root_blk = pages[npages - 1];
    pages.extend_from_slice(&ep_blocks);
    Ok(V4DirWriteOut {
        root_blk,
        blocks: pages,
        reused_pages: reused,
    })
}

fn plan_v4_layout<R: DerivedRecReader, P: DerivedRecReader, C: Lz4Codec>(
    cur: &mut R,
    prev: Option<(&mut P, &[i32])>,
    n: usize,
    link_mode: u8,
    allow_lz4: bool,
    lz4: &C,
) -> Result<(Vec<i32>, Vec<i32>), SiftError> {
    if n == 0 {
        return Ok((vec![0], vec![-1]));
    }
    let mut buf: Vec<[u8; 384]> = Vec::with_capacity(V4_LEAF_LZ4_CAP);
    if n <= V4_LEAF_LZ4_CAP {
        for i in 0..n {
            buf.push(cur.get_raw(i)?);
        }
        let (packed, _) = pack_raw_records(&buf, V4_ROOT_LEAF_PAYLOAD, allow_lz4, lz4)?;
        if packed == n {
            return Ok((vec![n as i32], vec![-1]));
        }
    }

    let mut end: Vec<i32> = Vec::new();
    let mut prior: Vec<i32> = Vec::new();
    let mut start = 0usize;
    let mut prev_opt = prev;
    let mut next_old = 0usize;
    let mut fence = [0u8; 384];
    let have_old = if let Some((ref mut pr, ends)) = prev_opt {
        if !ends.is_empty() {
            fence = pr.get_raw(0)?;
            true
        } else {
            false
        }
    } else {
        false
    };

    while start < n {
        let max_chunk = V4_LEAF_LZ4_CAP.min(n - start);
        buf.clear();
        let mut match_idx: i32 = -1;
        for chunk in 0..max_chunk {
            let item = cur.get_raw(start + chunk)?;
            let mut equal: i32 = -1;
            if have_old && let Some((ref mut pr, old_ends)) = prev_opt {
                while next_old < old_ends.len() && rec_cmp(link_mode, &item, &fence) >= 0 {
                    if rec_cmp(link_mode, &item, &fence) == 0 {
                        equal = next_old as i32;
                    }
                    next_old += 1;
                    if next_old < old_ends.len() {
                        let ostart = if next_old == 0 {
                            0
                        } else {
                            old_ends[next_old - 1] as usize
                        };
                        fence = pr.get_raw(ostart)?;
                    }
                }
            }
            if chunk > 0 && equal >= 0 {
                next_old = equal as usize;
                fence = item;
                break;
            }
            if chunk == 0 {
                match_idx = equal;
            }
            buf.push(item);
        }
        let chunk = buf.len();
        let (packed, _) = pack_raw_records(&buf, V4_LEAF_PAYLOAD, allow_lz4, lz4)?;
        if packed < chunk
            && have_old
            && let Some((ref mut pr, old_ends)) = prev_opt
        {
            let resume_item = cur.get_raw(start + packed)?;
            next_old = 0;
            fence = pr.get_raw(0)?;
            while next_old < old_ends.len() && rec_cmp(link_mode, &resume_item, &fence) > 0 {
                next_old += 1;
                if next_old < old_ends.len() {
                    let ostart = old_ends[next_old - 1] as usize;
                    fence = pr.get_raw(ostart)?;
                }
            }
        }
        start += packed;
        let lim = if start == n && end.is_empty() {
            V4_ROOT_LEAF_PAYLOAD
        } else {
            V4_LEAF_PAYLOAD
        };
        let mut coalesced = false;
        let cur_leaves = end.len();
        if cur_leaves > 0 {
            let prev_start = if cur_leaves == 1 {
                0
            } else {
                end[cur_leaves - 2] as usize
            };
            if start - prev_start <= V4_LEAF_LZ4_CAP {
                buf.clear();
                for i in prev_start..start {
                    buf.push(cur.get_raw(i)?);
                }
                let (p2, _) = pack_raw_records(&buf, lim, allow_lz4, lz4)?;
                if p2 == start - prev_start {
                    end[cur_leaves - 1] = start as i32;
                    prior[cur_leaves - 1] = -1;
                    coalesced = true;
                }
            }
        }
        if !coalesced {
            end.push(start as i32);
            prior.push(match_idx);
        }
    }
    if end.len() == 1 {
        buf.clear();
        for i in 0..n {
            buf.push(cur.get_raw(i)?);
        }
        let (p2, _) = pack_raw_records(&buf, V4_ROOT_LEAF_PAYLOAD, allow_lz4, lz4)?;
        if p2 != n {
            end = vec![(n / 2) as i32, n as i32];
            prior = vec![-1, -1];
        }
    }
    Ok((end, prior))
}

/// Writes a Format 2.5 V4 derived directory with CoW leaf/branch/EpochTree reuse
/// (`sift_derived_v4_dir_write` in `ledger_dir_v4_write.c`).
#[allow(clippy::too_many_arguments)]
pub fn write_v4_dir_io<
    H: DerivedPageHost,
    R: DerivedRecReader,
    P: DerivedRecReader,
    C: Lz4Codec,
>(
    host: &mut H,
    cur: &mut R,
    mut prev_rec: Option<&mut P>,
    lz4: &C,
    meta: &V4RootMeta<'_>,
    old: Option<OldV4Dir<'_>>,
    generation: u64,
    below: u32,
    allow_lz4: bool,
) -> Result<V4DirWriteOut, SiftError> {
    let old_shape = if let Some(o) = old {
        let (oc, oo, ol, _on) = compute_tree_shape_levels(
            V4_BRANCH_CAP as i32,
            GRANULE_DIR_LEVELS,
            o.leaf_ends.len() as i32,
        )?;
        Some((o, oc, oo, ol as usize))
    } else {
        None
    };
    let validate = old.is_some_and(|o| o.validate_only && below == INVALID_BLOCK_NUMBER);
    let (end, prior) = if let Some(o) = old
        && validate
    {
        (o.leaf_ends.to_vec(), Vec::new())
    } else {
        let prev_arg = match (prev_rec.as_deref_mut(), old) {
            (Some(pr), Some(o)) if o.nrecords > 0 => Some((pr, o.leaf_ends)),
            _ => None,
        };
        plan_v4_layout(cur, prev_arg, meta.nrecords, meta.link_mode, allow_lz4, lz4)?
    };

    let nleaves = end.len();
    let (count, offset, levels_i, npages_i) =
        compute_tree_shape_levels(V4_BRANCH_CAP as i32, GRANULE_DIR_LEVELS, nleaves as i32)?;
    let levels = levels_i as usize;
    let npages = npages_i as usize;
    let mut pages = vec![INVALID_BLOCK_NUMBER; npages];
    let mut seps = vec![DerivedBranchEntry::default(); npages];
    let mut validated = meta.validated;
    validated.head = INVALID_BLOCK_NUMBER;
    let old_ep = old.and_then(|o| o.old_epoch_tree);

    if levels == 1 {
        let mut buf = Vec::with_capacity(meta.nrecords);
        for i in 0..meta.nrecords {
            buf.push(cur.get_raw(i)?);
        }
        let (packed, bytes) = pack_raw_records(&buf, V4_ROOT_LEAF_PAYLOAD, allow_lz4, lz4)?;
        return write_single_v4_root_leaf(
            host, lz4, meta, packed, &bytes, old_ep, generation, below, allow_lz4,
        );
    }

    let mut ep_blocks = Vec::new();
    let mut ep_levels = 0u16;
    let mut ep_pages = 0u32;
    if validated.count > 0 {
        let ep = write_epoch_tree_io(host, lz4, meta.epochs, old_ep, generation, below, allow_lz4)?;
        validated.head = ep.root_blk;
        ep_levels = ep.levels;
        ep_pages = ep.npages;
        ep_blocks = ep.pages;
    }

    let mut reused = 0u64;
    if let Some(o) = old
        && validate
    {
        pages[..npages - 1].copy_from_slice(&o.blocks[..npages - 1]);
        let root_off = offset[levels - 2] as usize;
        let nroot = o.root_branches.len();
        seps[root_off..root_off + nroot].copy_from_slice(o.root_branches);
    } else {
        let mut pending_blks = Vec::with_capacity(MAX_GENERIC_XLOG_PAGES);
        let mut pending_imgs = Vec::with_capacity(MAX_GENERIC_XLOG_PAGES);
        let mut cur_buf = Vec::with_capacity(V4_LEAF_LZ4_CAP);
        for at in 0..nleaves {
            let start = if at == 0 { 0 } else { end[at - 1] as usize };
            let n = end[at] as usize - start;
            let was = if prior.is_empty() {
                at as i32
            } else {
                prior[at]
            };
            cur_buf.clear();
            for i in 0..n {
                cur_buf.push(cur.get_raw(start + i)?);
            }
            let mut did_reuse = false;
            if let (Some((o, oc, oo, ol)), Some(pr)) = (&old_shape, prev_rec.as_deref_mut())
                && *ol > 1
                && was >= 0
                && (was as usize) < oc[0] as usize
            {
                let wu = was as usize;
                let ostart = if wu == 0 {
                    0
                } else {
                    o.leaf_ends[wu - 1] as usize
                };
                let on = o.leaf_ends[wu] as usize - ostart;
                let ob = o.blocks[oo[0] as usize + wu];
                if n == on
                    && (below == INVALID_BLOCK_NUMBER || ob < below)
                    && recs_match_prior(pr, ostart, &cur_buf)?
                {
                    reused += 1;
                    pages[offset[0] as usize + at] = ob;
                    seps[offset[0] as usize + at] =
                        make_leaf_sep(meta.link_mode, &cur_buf[n - 1], ob, n);
                    did_reuse = true;
                }
            }
            if did_reuse {
                continue;
            }
            let (packed, bytes) = pack_raw_records(&cur_buf, V4_LEAF_PAYLOAD, allow_lz4, lz4)?;
            let first_gen = rec_key_fields(&cur_buf[0]).0 as u32;
            let blk = host.alloc_meta()?;
            pages[offset[0] as usize + at] = blk;
            seps[offset[0] as usize + at] = make_leaf_sep(meta.link_mode, &cur_buf[n - 1], blk, n);
            pending_blks.push(blk);
            pending_imgs.push(build_v4_leaf_page(
                meta, packed, &bytes, first_gen, false, validated, 0, 0, generation,
            )?);
            if pending_blks.len() == MAX_GENERIC_XLOG_PAGES {
                flush_batch(host, &mut pending_blks, &mut pending_imgs)?;
            }
        }
        flush_batch(host, &mut pending_blks, &mut pending_imgs)?;
    }

    let old_branch_arg = old_shape
        .as_ref()
        .map(|(o, oc, oo, ol)| (oc.as_slice(), oo.as_slice(), *ol, o.blocks));
    write_v4_branches(
        host,
        meta,
        &count,
        &offset,
        levels,
        old_branch_arg,
        &mut pages,
        &mut seps,
        if validate { levels - 1 } else { 1 },
        validated,
        ep_levels,
        ep_pages,
        generation,
        below,
        &mut reused,
    )?;
    let root_blk = pages[npages - 1];
    pages.extend_from_slice(&ep_blocks);
    Ok(V4DirWriteOut {
        root_blk,
        blocks: pages,
        reused_pages: reused,
    })
}
