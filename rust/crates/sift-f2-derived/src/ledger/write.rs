//! Derived Ledger V0..V4 writer (`PGD1..PGD4`) with CoW leaf/branch reuse and WAL batching.

use std::collections::HashMap;

use sift_f2_wire::caps::SiftDerivedLinkHeader;
use sift_f2_wire::epoch_wire::{
    DERIVED_DIR_V4_MAGIC, DIR_HEADER, DerivedBranchEntry, DerivedRootV3, DerivedRootV4,
    DerivedRootWire, DerivedV4LeafHeader, GRANULE_DIR_LEVELS, GranuleDirPageHdr, LEAF_CAP,
    LOOKUP_CERT_BYTES, SiftDerivedEpoch, SiftDerivedWatermark, SortedEpochs, V3_ROOT_LEAF_CAP,
    V4_BRANCH_CAP, V4_LEAF_LZ4_CAP, V4_LEAF_PAYLOAD, V4_ROOT_LEAF_PAYLOAD,
};
use sift_f2_wire::page::{
    BLCKSZ, MAX_GENERIC_XLOG_PAGES, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType,
};
use sift_host::{AllocatedExtent, Host, RelHandle, SiftError};

use crate::epoch_tree::{
    DerivedBlockAlloc, PriorEpochTree, commit_full_pages, inline_epoch_bytes, tree_shape_levels,
    write_epoch_chain, write_epoch_tree,
};
use crate::record::{DerivedRecord, INVALID_BLOCK_NUMBER, put_u32_at};
use crate::v4_leaf::{Lz4Codec, V4LeafPack};

use super::{
    DerivedLedger, DerivedLedgerVersion, LedgerWriteOptions, LedgerWriteResult, fanout_for,
    validate_record,
};

fn branch_summary(children: &[DerivedBranchEntry], blk: u32) -> DerivedBranchEntry {
    let total: u32 = children.iter().map(|c| c.subtree_records).sum();
    let last = children[children.len() - 1];
    DerivedBranchEntry {
        max_src_gen: last.max_src_gen,
        max_subkey: last.max_subkey,
        child_blk: blk,
        subtree_records: total,
    }
}

fn root_wire_for(
    version: DerivedLedgerVersion,
    page_hdr: GranuleDirPageHdr,
    ledger: &DerivedLedger,
    validated: SiftDerivedWatermark,
    epoch_digest: u64,
    epoch_levels: u16,
    epoch_pages: u32,
) -> DerivedRootWire {
    match version {
        DerivedLedgerVersion::V0V1 => DerivedRootWire::V0V1 { page_hdr },
        DerivedLedgerVersion::V2 => {
            let resume = (ledger.resume.src_gen != 0).then_some(ledger.resume);
            let val = if resume.is_some() {
                None
            } else {
                Some(validated)
            };
            let cert = ledger.lookup_certified.then_some(ledger.certified_lookup);
            DerivedRootWire::V2 {
                page_hdr,
                has_dv: ledger.has_dv,
                validated: val,
                resume,
                certified_lookup: cert,
            }
        }
        DerivedLedgerVersion::V3 => DerivedRootWire::V3 {
            page_hdr,
            root: ledger.encode_root_v3(validated),
        },
        DerivedLedgerVersion::V4 => DerivedRootWire::V4 {
            page_hdr,
            root: ledger.encode_root_v4(validated, epoch_digest, epoch_levels, epoch_pages),
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn write_dir_page_hdr(
    pw: &mut PageWriter<'_>,
    is_root: bool,
    version: DerivedLedgerVersion,
    page_hdr: GranuleDirPageHdr,
    ledger: &DerivedLedger,
    validated: SiftDerivedWatermark,
    epoch_digest: u64,
    epoch_levels: u16,
    epoch_pages: u32,
) -> Result<usize, SiftError> {
    if is_root {
        let rw = root_wire_for(
            version,
            page_hdr,
            ledger,
            validated,
            epoch_digest,
            epoch_levels,
            epoch_pages,
        );
        let mut hbuf = vec![0u8; rw.header_bytes()];
        rw.encode(&mut hbuf)?;
        pw.write_payload_at(0, &hbuf)?;
        Ok(hbuf.len())
    } else {
        let mut hbuf = [0u8; DIR_HEADER];
        page_hdr.encode(&mut hbuf)?;
        pw.write_payload_at(0, &hbuf)?;
        Ok(DIR_HEADER)
    }
}

pub(crate) fn append_epochs_to_page(
    pw: &mut PageWriter<'_>,
    off: &mut usize,
    epochs: &[SiftDerivedEpoch],
) -> Result<(), SiftError> {
    for e in epochs {
        let mut eb = [0u8; SiftDerivedEpoch::WIRE_SIZE];
        e.encode(&mut eb)?;
        pw.write_payload_at(*off, &eb)?;
        *off += SiftDerivedEpoch::WIRE_SIZE;
    }
    Ok(())
}

fn finish_and_queue_page<H: Host, A: DerivedBlockAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &A,
    generation: u64,
    ext: AllocatedExtent,
    img: Box<[u8; BLCKSZ]>,
    pending: &mut Vec<(AllocatedExtent, Box<[u8; BLCKSZ]>)>,
) -> Result<(), SiftError> {
    pending.push((ext, img));
    if pending.len() == MAX_GENERIC_XLOG_PAGES {
        commit_full_pages(host, rel, alloc, generation, pending)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_branch_levels<H: Host, A: DerivedBlockAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &A,
    ledger: &DerivedLedger,
    version: DerivedLedgerVersion,
    generation: u64,
    fan: usize,
    nleaves: usize,
    count: &[usize],
    offset: &[usize],
    levels: usize,
    validated: SiftDerivedWatermark,
    epoch_digest: u64,
    epoch_levels: u16,
    epoch_pages: u32,
    dir_blocks: &mut [u32],
    seps: &mut [DerivedBranchEntry],
    pending: &mut Vec<(AllocatedExtent, Box<[u8; BLCKSZ]>)>,
) -> Result<(), SiftError> {
    for level in 1..levels {
        for at in 0..count[level] {
            let n_ch = fan.min(count[level - 1] - at * fan);
            let ch_base = offset[level - 1] + at * fan;
            let children: Vec<DerivedBranchEntry> = seps[ch_base..ch_base + n_ch].to_vec();
            let slot = offset[level] + at;
            let is_root = level + 1 == levels;

            let ext = alloc.alloc_meta_block()?;
            let blk = ext.range().start.as_u32();
            dir_blocks[slot] = blk;
            seps[slot] = branch_summary(&children, blk);

            let mut img = Box::new([0u8; BLCKSZ]);
            let mut pw = PageWriter::init(&mut img, SiftPageType::DerivedLink, generation, 0);
            let ordinal = if is_root && version.is_keyed() {
                nleaves as u32
            } else {
                at as u32
            };
            let page_hdr = GranuleDirPageHdr {
                magic: version.magic(),
                level: level as u16,
                n: n_ch as u16,
                crc32c: 0,
                ordinal,
                root: if is_root {
                    ledger.header
                } else {
                    SiftDerivedLinkHeader::default()
                },
            };
            let mut off = write_dir_page_hdr(
                &mut pw,
                is_root,
                version,
                page_hdr,
                ledger,
                validated,
                epoch_digest,
                epoch_levels,
                epoch_pages,
            )?;
            if version.is_v3_or_newer() {
                for ch in &children {
                    let mut cb = [0u8; DerivedBranchEntry::WIRE_SIZE];
                    ch.encode(&mut cb)?;
                    pw.write_payload_at(off, &cb)?;
                    off += DerivedBranchEntry::WIRE_SIZE;
                }
            } else {
                for ch in &children {
                    let mut bb = [0u8; 4];
                    put_u32_at(&mut bb, 0, ch.child_blk);
                    pw.write_payload_at(off, &bb)?;
                    off += 4;
                }
            }
            pw.set_used(off)?;
            pw.seal()?;
            finish_and_queue_page(host, rel, alloc, generation, ext, img, pending)?;
        }
        commit_full_pages(host, rel, alloc, generation, pending)?;
    }
    Ok(())
}

/// Publishes `ledger` to disk under `version` (`PGD1..PGD4`) using WAL-safe
/// `XlogGuard` transactions (≤ 4 pages each) and optional CoW reuse from `previous`.
#[allow(clippy::too_many_arguments)]
pub fn write_ledger<H: Host, C: Lz4Codec + ?Sized, A: DerivedBlockAlloc>(
    host: &H,
    codec: &C,
    rel: RelHandle,
    alloc: &A,
    ledger: &DerivedLedger,
    previous: Option<&DerivedLedger>,
    generation: u64,
    opts: LedgerWriteOptions,
) -> Result<LedgerWriteResult, SiftError> {
    let mode = ledger.link_mode()?;
    for (i, rec) in ledger.records.iter().enumerate() {
        let prev = if i > 0 {
            Some(&ledger.records[i - 1])
        } else {
            None
        };
        validate_record(mode, rec, prev, false)?;
    }

    let version = ledger.target_write_version(previous, opts.version, opts.f25_write_allowed);
    let sorted_epochs = SortedEpochs::validate(&ledger.epochs)?;

    if version == DerivedLedgerVersion::V4 {
        write_ledger_v4(
            host,
            codec,
            rel,
            alloc,
            ledger,
            previous,
            sorted_epochs,
            generation,
            opts,
        )
    } else {
        write_ledger_v0_v3(
            host,
            rel,
            alloc,
            ledger,
            previous,
            sorted_epochs,
            version,
            generation,
            opts,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn write_ledger_v4<H: Host, C: Lz4Codec + ?Sized, A: DerivedBlockAlloc>(
    host: &H,
    codec: &C,
    rel: RelHandle,
    alloc: &A,
    ledger: &DerivedLedger,
    previous: Option<&DerivedLedger>,
    sorted_epochs: SortedEpochs<'_>,
    generation: u64,
    opts: LedgerWriteOptions,
) -> Result<LedgerWriteResult, SiftError> {
    let mode = ledger.link_mode()?;
    let n = ledger.records.len();
    let mut scratch = Vec::new();

    let mut packs: Vec<V4LeafPack> = Vec::new();
    let mut leaf_end: Vec<usize> = Vec::new();
    if n == 0 {
        packs.push(V4LeafPack::new());
        leaf_end.push(0);
    } else {
        let mut root_pack = V4LeafPack::new();
        let mut all_fit_root = n <= V4_LEAF_LZ4_CAP;
        if all_fit_root {
            for rec in &ledger.records {
                if !root_pack.try_add(
                    codec,
                    rec,
                    V4_ROOT_LEAF_PAYLOAD,
                    opts.allow_lz4,
                    &mut scratch,
                ) {
                    all_fit_root = false;
                    break;
                }
            }
        }
        if all_fit_root {
            packs.push(root_pack);
            leaf_end.push(n);
        } else {
            let mut cur = V4LeafPack::new();
            for (i, rec) in ledger.records.iter().enumerate() {
                if !cur.try_add(codec, rec, V4_LEAF_PAYLOAD, opts.allow_lz4, &mut scratch) {
                    if cur.is_empty() {
                        return Err(SiftError::Invariant {
                            msg: "single DerivedRecord failed to fit in V4 leaf".to_owned(),
                        });
                    }
                    packs.push(cur);
                    leaf_end.push(i);
                    cur = V4LeafPack::new();
                    if !cur.try_add(codec, rec, V4_LEAF_PAYLOAD, opts.allow_lz4, &mut scratch) {
                        return Err(SiftError::Invariant {
                            msg: "single DerivedRecord failed to fit in fresh V4 leaf".to_owned(),
                        });
                    }
                }
            }
            if !cur.is_empty() {
                packs.push(cur);
                leaf_end.push(n);
            }
        }
    }

    let nleaves = packs.len();
    let (count, offset, levels, npages) =
        tree_shape_levels(V4_BRANCH_CAP, GRANULE_DIR_LEVELS, nleaves)?;

    let mut validated = SiftDerivedWatermark {
        version: ledger.validated.version,
        head: INVALID_BLOCK_NUMBER,
        count: sorted_epochs.len() as u32,
    };
    let epoch_digest = sorted_epochs.digest();
    let mut epoch_levels = 0u16;
    let mut epoch_pages = 0u32;
    let mut epoch_blocks = Vec::new();
    let mut epoch_leaf_end = Vec::new();
    let mut reused_pages = 0usize;

    let can_inline_epochs = levels == 1 && !sorted_epochs.is_empty() && {
        let used = DIR_HEADER
            + DerivedRootV4::WIRE_SIZE
            + DerivedV4LeafHeader::WIRE_SIZE
            + packs[0].disk_bytes();
        used + inline_epoch_bytes(&validated) <= SIFT_PAGE_PAYLOAD
    };
    if !sorted_epochs.is_empty() && !can_inline_epochs {
        let prior_ep = previous.and_then(|p| {
            if p.version == Some(DerivedLedgerVersion::V4)
                && p.epoch_levels > 0
                && !p.epoch_blocks.is_empty()
                && !p.epoch_leaf_end.is_empty()
            {
                SortedEpochs::validate(&p.epochs)
                    .ok()
                    .map(|se| PriorEpochTree {
                        epochs: se,
                        levels: p.epoch_levels,
                        leaf_end: &p.epoch_leaf_end,
                        pages: &p.epoch_blocks,
                    })
            } else {
                None
            }
        });
        let ep_res = write_epoch_tree(
            host,
            codec,
            rel,
            alloc,
            sorted_epochs,
            prior_ep.as_ref(),
            generation,
            opts.below,
            opts.allow_lz4,
        )?;
        validated.head = ep_res.root_blk;
        epoch_levels = ep_res.levels;
        epoch_pages = ep_res.npages;
        epoch_blocks = ep_res.pages;
        epoch_leaf_end = ep_res.leaf_end;
        reused_pages += ep_res.reused_pages;
    }

    let mut dir_blocks = vec![INVALID_BLOCK_NUMBER; npages];
    let mut seps = vec![DerivedBranchEntry::default(); npages];

    let prev_v4_leaf_map: HashMap<(usize, usize), u32> = previous
        .filter(|p| {
            p.version == Some(DerivedLedgerVersion::V4) && p.dir_blocks.len() >= p.leaf_end.len()
        })
        .map(|p| {
            let mut map = HashMap::new();
            for (idx, &end) in p.leaf_end.iter().enumerate() {
                let start = if idx == 0 { 0 } else { p.leaf_end[idx - 1] };
                map.insert((start, end), p.dir_blocks[idx]);
            }
            map
        })
        .unwrap_or_default();

    let mut pending: Vec<(AllocatedExtent, Box<[u8; BLCKSZ]>)> = Vec::new();
    for (at, pack) in packs.iter().enumerate() {
        let start = if at == 0 { 0 } else { leaf_end[at - 1] };
        let end = leaf_end[at];
        let is_root = levels == 1;

        if !is_root
            && let Some(p) = previous
            && let Some(&old_blk) = prev_v4_leaf_map.get(&(start, end))
            && opts.below.is_none_or(|b| old_blk < b)
            && end <= p.records.len()
            && p.records[start..end] == ledger.records[start..end]
        {
            dir_blocks[at] = old_blk;
            let last = &ledger.records[end - 1];
            seps[at] = DerivedBranchEntry {
                max_src_gen: last.link.src_gen,
                max_subkey: last.max_subkey(mode),
                child_blk: old_blk,
                subtree_records: (end - start) as u32,
            };
            reused_pages += 1;
            continue;
        }

        let ext = alloc.alloc_meta_block()?;
        let blk = ext.range().start.as_u32();
        dir_blocks[at] = blk;

        let mut img = Box::new([0u8; BLCKSZ]);
        let mut pw = PageWriter::init(&mut img, SiftPageType::DerivedLink, generation, 0);
        let ordinal = if is_root {
            1
        } else {
            pack.first_src_gen().unwrap_or(0) as u32
        };
        let page_hdr = GranuleDirPageHdr {
            magic: DERIVED_DIR_V4_MAGIC,
            level: 0,
            n: pack.len() as u16,
            crc32c: 0,
            ordinal,
            root: if is_root {
                ledger.header
            } else {
                SiftDerivedLinkHeader::default()
            },
        };
        let hdr_len = write_dir_page_hdr(
            &mut pw,
            is_root,
            DerivedLedgerVersion::V4,
            page_hdr,
            ledger,
            validated,
            epoch_digest,
            epoch_levels,
            epoch_pages,
        )?;
        let leaf_len = DerivedV4LeafHeader::WIRE_SIZE + pack.disk_bytes();
        let mut lbuf = vec![0u8; leaf_len];
        let written = pack.emit(&mut lbuf)?;
        pw.write_payload_at(hdr_len, &lbuf[..written])?;
        let used = hdr_len + written;
        let inline_ep = (is_root && can_inline_epochs).then_some(sorted_epochs.as_slice());
        seal_leaf_page(&mut pw, used, inline_ep)?;
        if !is_root {
            seps[at] = leaf_branch_sep(&ledger.records[start..end], mode, blk);
        }
        finish_and_queue_page(host, rel, alloc, generation, ext, img, &mut pending)?;
    }
    commit_full_pages(host, rel, alloc, generation, &mut pending)?;

    write_branch_levels(
        host,
        rel,
        alloc,
        ledger,
        DerivedLedgerVersion::V4,
        generation,
        V4_BRANCH_CAP,
        nleaves,
        &count,
        &offset,
        levels,
        validated,
        epoch_digest,
        epoch_levels,
        epoch_pages,
        &mut dir_blocks,
        &mut seps,
        &mut pending,
    )?;

    Ok(LedgerWriteResult {
        root_blk: dir_blocks[npages - 1],
        version: DerivedLedgerVersion::V4,
        nrecords: n as u32,
        levels: levels as u16,
        nleaves: nleaves as u32,
        dir_blocks,
        epoch_blocks,
        leaf_end,
        epoch_leaf_end,
        validated,
        epoch_digest,
        epoch_levels,
        epoch_pages,
        reused_pages,
    })
}

#[allow(clippy::too_many_arguments)]
fn write_ledger_v0_v3<H: Host, A: DerivedBlockAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &A,
    ledger: &DerivedLedger,
    previous: Option<&DerivedLedger>,
    sorted_epochs: SortedEpochs<'_>,
    version: DerivedLedgerVersion,
    generation: u64,
    opts: LedgerWriteOptions,
) -> Result<LedgerWriteResult, SiftError> {
    let mode = ledger.link_mode()?;
    let n = ledger.records.len();
    let root_leaf_cap = match version {
        DerivedLedgerVersion::V0V1 => LEAF_CAP,
        DerivedLedgerVersion::V2 => {
            let ext_sz = SiftDerivedWatermark::WIRE_SIZE
                + if ledger.lookup_certified {
                    LOOKUP_CERT_BYTES
                } else {
                    0
                };
            (SIFT_PAGE_PAYLOAD - DIR_HEADER - ext_sz) / DerivedRecord::WIRE_SIZE
        }
        DerivedLedgerVersion::V3 => V3_ROOT_LEAF_CAP,
        DerivedLedgerVersion::V4 => unreachable!("V4 handled separately"),
    };

    let mut leaf_end = Vec::new();
    if n == 0 {
        leaf_end.push(0);
    } else if n <= root_leaf_cap {
        leaf_end.push(n);
    } else {
        let mut pos = 0usize;
        while pos < n {
            pos = (pos + LEAF_CAP).min(n);
            leaf_end.push(pos);
        }
    }

    let nleaves = leaf_end.len();
    let fan = fanout_for(version, ledger.lookup_certified);
    let (count, offset, levels, npages) = tree_shape_levels(fan, GRANULE_DIR_LEVELS, nleaves)?;

    let mut validated = SiftDerivedWatermark {
        version: ledger.validated.version,
        head: INVALID_BLOCK_NUMBER,
        count: if version.is_keyed() {
            sorted_epochs.len() as u32
        } else {
            0
        },
    };
    let mut epoch_blocks = Vec::new();
    let root_ext_bytes = match version {
        DerivedLedgerVersion::V0V1 => 0,
        DerivedLedgerVersion::V2 => {
            SiftDerivedWatermark::WIRE_SIZE
                + if ledger.lookup_certified {
                    LOOKUP_CERT_BYTES
                } else {
                    0
                }
        }
        DerivedLedgerVersion::V3 => DerivedRootV3::WIRE_SIZE,
        DerivedLedgerVersion::V4 => unreachable!(),
    };
    let can_inline_epochs = version.is_keyed() && levels == 1 && !sorted_epochs.is_empty() && {
        let used = DIR_HEADER + root_ext_bytes + n * DerivedRecord::WIRE_SIZE;
        used + inline_epoch_bytes(&validated) <= SIFT_PAGE_PAYLOAD
    };
    if version.is_keyed() && !sorted_epochs.is_empty() && !can_inline_epochs {
        let (head, blks) = write_epoch_chain(
            host,
            rel,
            alloc,
            sorted_epochs,
            previous.map(|p| p.epochs.as_slice()),
            previous.map(|p| p.epoch_blocks.as_slice()),
            previous.is_some_and(|p| p.epochs_rev),
            generation,
            opts.below,
        )?;
        validated.head = head;
        epoch_blocks = blks;
    }

    let mut dir_blocks = vec![INVALID_BLOCK_NUMBER; npages];
    let mut seps = vec![DerivedBranchEntry::default(); npages];
    let mut pending: Vec<(AllocatedExtent, Box<[u8; BLCKSZ]>)> = Vec::new();

    for at in 0..nleaves {
        let start = if at == 0 { 0 } else { leaf_end[at - 1] };
        let end = leaf_end[at];
        let is_root = levels == 1;
        let ext = alloc.alloc_meta_block()?;
        let blk = ext.range().start.as_u32();
        dir_blocks[at] = blk;

        let mut img = Box::new([0u8; BLCKSZ]);
        let mut pw = PageWriter::init(&mut img, SiftPageType::DerivedLink, generation, 0);
        let ordinal = if is_root {
            if version.is_keyed() { 1 } else { 0 }
        } else if version.is_keyed() {
            ledger.records[start].link.src_gen as u32
        } else {
            at as u32
        };
        let page_hdr = GranuleDirPageHdr {
            magic: version.magic(),
            level: 0,
            n: (end - start) as u16,
            crc32c: 0,
            ordinal,
            root: if is_root {
                ledger.header
            } else {
                SiftDerivedLinkHeader::default()
            },
        };
        let mut off = write_dir_page_hdr(
            &mut pw, is_root, version, page_hdr, ledger, validated, 0, 0, 0,
        )?;
        for rec in &ledger.records[start..end] {
            let mut rb = [0u8; DerivedRecord::WIRE_SIZE];
            rec.encode(&mut rb)?;
            pw.write_payload_at(off, &rb)?;
            off += DerivedRecord::WIRE_SIZE;
        }
        let inline_ep = (is_root && can_inline_epochs).then_some(sorted_epochs.as_slice());
        seal_leaf_page(&mut pw, off, inline_ep)?;
        if !is_root {
            seps[at] = leaf_branch_sep(&ledger.records[start..end], mode, blk);
        }
        finish_and_queue_page(host, rel, alloc, generation, ext, img, &mut pending)?;
    }
    commit_full_pages(host, rel, alloc, generation, &mut pending)?;

    write_branch_levels(
        host,
        rel,
        alloc,
        ledger,
        version,
        generation,
        fan,
        nleaves,
        &count,
        &offset,
        levels,
        validated,
        0,
        0,
        0,
        &mut dir_blocks,
        &mut seps,
        &mut pending,
    )?;

    Ok(LedgerWriteResult {
        root_blk: dir_blocks[npages - 1],
        version,
        nrecords: n as u32,
        levels: levels as u16,
        nleaves: nleaves as u32,
        dir_blocks,
        epoch_blocks,
        leaf_end,
        epoch_leaf_end: Vec::new(),
        validated,
        epoch_digest: 0,
        epoch_levels: 0,
        epoch_pages: 0,
        reused_pages: 0,
    })
}

fn seal_leaf_page(
    pw: &mut PageWriter<'_>,
    mut used: usize,
    inline_epochs: Option<&[SiftDerivedEpoch]>,
) -> Result<(), SiftError> {
    if let Some(epochs) = inline_epochs {
        append_epochs_to_page(pw, &mut used, epochs)?;
    }
    pw.set_used(used)?;
    pw.seal()?;
    Ok(())
}

fn leaf_branch_sep(
    recs: &[DerivedRecord],
    mode: sift_f2_wire::caps::SiftDerivedLinkMode,
    blk: u32,
) -> DerivedBranchEntry {
    let last = &recs[recs.len() - 1];
    DerivedBranchEntry {
        max_src_gen: last.link.src_gen,
        max_subkey: last.max_subkey(mode),
        child_blk: blk,
        subtree_records: recs.len() as u32,
    }
}
