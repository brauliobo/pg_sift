//! Derived Ledger V0..V4 reader (`PGD1..PGD4`) supporting full decode and
//! header-only health checks via exhaustive `V4LeafReadMode::VerifyOnly`.

use sift_f2_wire::epoch_wire::{
    DERIVED_ROOT_V3_HAS_CORR_ACK, DERIVED_ROOT_V3_HAS_DIAG, DERIVED_ROOT_V3_HAS_DV,
    DERIVED_ROOT_V3_HAS_LOOKUP_CERT, DERIVED_ROOT_V3_HAS_RESUME, DERIVED_ROOT_V3_HAS_VALIDATED,
    DIR_HEADER, DerivedBranchEntry, DerivedRootV3, DerivedRootWire, GRANULE_DIR_LEVELS,
    GranuleDirPageHdr, LEAF_CAP, SiftDerivedEpoch, SiftDerivedWatermark, SortedEpochs,
    V4_LEAF_LZ4_CAP,
};
use sift_f2_wire::page::{BLCKSZ, PageReader, SiftPageType};
use sift_host::{Host, RelHandle, SiftError};

use crate::epoch_tree::{inline_epoch_bytes, read_epoch_chain, read_epoch_tree, tree_shape_levels};
use crate::record::{DerivedRecord, INVALID_BLOCK_NUMBER, u32_at};
use crate::v4_leaf::{Lz4Codec, V4LeafReadMode, decode_v4_leaf};

use super::{DerivedLedger, DerivedLedgerVersion, LedgerReadMode, fanout_for, validate_record};

fn check_branch_entries(
    blkno: u32,
    entries: &[DerivedBranchEntry],
    is_root: bool,
    total_records: usize,
) -> Result<(), SiftError> {
    let mut sum = 0u64;
    for (i, e) in entries.iter().enumerate() {
        if e.child_blk == INVALID_BLOCK_NUMBER || e.subtree_records == 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} has an invalid V3/V4 branch entry."),
                detail: format!("idx={i}"),
            });
        }
        if i > 0 {
            let prev = &entries[i - 1];
            let prev_key = (prev.max_src_gen, prev.max_subkey);
            let cur_key = (e.max_src_gen, e.max_subkey);
            if prev_key >= cur_key {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {blkno} has unordered V3/V4 branch separators."),
                    detail: format!("prev={prev_key:?} cur={cur_key:?}"),
                });
            }
        }
        sum += u64::from(e.subtree_records);
    }
    if is_root && sum != total_records as u64 {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blkno} root branch record sum mismatch."),
            detail: format!("sum={sum} expected={total_records}"),
        });
    }
    Ok(())
}

/// Reads a derived ledger (`V0V1..V4`) from disk.
///
/// When `read_mode == LedgerReadMode::HeaderOnly`, verifies root + first-leaf
/// header via [`V4LeafReadMode::VerifyOnly`] (eliminating `ledger_dir.c:274` NULL deref).
#[allow(clippy::too_many_arguments)]
pub fn read_ledger<H: Host, C: Lz4Codec + ?Sized>(
    host: &H,
    codec: &C,
    rel: RelHandle,
    root_blk: u32,
    expected_gen: u64,
    nrecords: usize,
    read_mode: LedgerReadMode,
) -> Result<DerivedLedger, SiftError> {
    let mut buf = [0u8; BLCKSZ];
    host.read_page(rel, root_blk, &mut buf)?;
    let pr = PageReader::open(&buf)?;
    pr.expect(SiftPageType::DerivedLink, expected_gen, 0)?;
    pr.verify_sum()?;

    let root_wire = DerivedRootWire::decode(pr.payload())?;
    let mut ledger = DerivedLedger {
        root_blk,
        ..DerivedLedger::default()
    };
    let (version, page_hdr, nleaves) = match root_wire {
        DerivedRootWire::V0V1 { page_hdr } => {
            ledger.header = page_hdr.root;
            ledger.version = Some(DerivedLedgerVersion::V0V1);
            let leaves = nrecords.div_ceil(LEAF_CAP).max(1);
            (DerivedLedgerVersion::V0V1, page_hdr, leaves)
        }
        DerivedRootWire::V2 {
            page_hdr,
            has_dv,
            validated,
            resume,
            certified_lookup,
        } => {
            ledger.header = page_hdr.root;
            ledger.version = Some(DerivedLedgerVersion::V2);
            ledger.has_dv = has_dv;
            ledger.validated = validated.unwrap_or(SiftDerivedWatermark {
                version: 0,
                head: INVALID_BLOCK_NUMBER,
                count: 0,
            });
            ledger.resume = resume.unwrap_or_default();
            if let Some(cert) = certified_lookup {
                ledger.lookup_certified = true;
                ledger.certified_lookup = cert;
            }
            let leaves = validate_leaf_count(root_blk, "V2", page_hdr.ordinal, nrecords)?;
            (DerivedLedgerVersion::V2, page_hdr, leaves)
        }
        DerivedRootWire::V3 { page_hdr, root } => {
            apply_v3_root(&mut ledger, page_hdr, &root, root_blk)?;
            ledger.version = Some(DerivedLedgerVersion::V3);
            let leaves = validate_leaf_count(root_blk, "V3", page_hdr.ordinal, nrecords)?;
            (DerivedLedgerVersion::V3, page_hdr, leaves)
        }
        DerivedRootWire::V4 { page_hdr, root } => {
            apply_v3_root(&mut ledger, page_hdr, &root.v3, root_blk)?;
            ledger.version = Some(DerivedLedgerVersion::V4);
            ledger.epoch_digest = root.epoch_digest;
            ledger.epoch_levels = root.epoch_levels;
            ledger.epoch_pages = root.epoch_pages;
            if ledger.validated.count > 0 && ledger.validated.head != INVALID_BLOCK_NUMBER {
                if ledger.epoch_levels == 0 || ledger.epoch_levels > 3 || ledger.epoch_pages == 0 {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "Block {root_blk} has an invalid Format 2.5 EpochTree header."
                        ),
                        detail: String::new(),
                    });
                }
            } else if ledger.epoch_levels != 0 || ledger.epoch_pages != 0 {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {root_blk} has unexpected Format 2.5 EpochTree metadata."),
                    detail: String::new(),
                });
            }
            let leaves = page_hdr.ordinal as usize;
            if leaves == 0 || leaves * V4_LEAF_LZ4_CAP < nrecords {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {root_blk} has invalid V4 leaf count {leaves}."),
                    detail: String::new(),
                });
            }
            (DerivedLedgerVersion::V4, page_hdr, leaves)
        }
    };

    let fan = fanout_for(version, ledger.lookup_certified);
    let (count, offset, levels, npages) = tree_shape_levels(fan, GRANULE_DIR_LEVELS, nleaves)?;
    if usize::from(page_hdr.level) != levels - 1 {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {root_blk} directory root level mismatch."),
            detail: format!("found {} expected {}", page_hdr.level, levels - 1),
        });
    }

    let hdr_bytes = root_wire.header_bytes();
    let inline_ep = if version.is_keyed() && ledger.resume.src_gen == 0 {
        inline_epoch_bytes(&ledger.validated)
    } else {
        0
    };
    let payload = pr.payload();
    if payload.len() < hdr_bytes + inline_ep {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {root_blk} truncated payload."),
            detail: String::new(),
        });
    }

    let mut dir_blocks = vec![INVALID_BLOCK_NUMBER; npages];
    dir_blocks[offset[levels - 1]] = root_blk;

    if levels == 1 {
        let leaf_slice = &payload[hdr_bytes..payload.len() - inline_ep];
        decode_leaf_into(
            codec,
            version,
            root_blk,
            leaf_slice,
            usize::from(page_hdr.n),
            true,
            page_hdr.ordinal,
            read_mode,
            &mut ledger,
        )?;
        if inline_ep > 0 {
            let ep_slice = &payload[payload.len() - inline_ep..];
            for i in 0..ledger.validated.count as usize {
                let off = i * SiftDerivedEpoch::WIRE_SIZE;
                ledger.epochs.push(SiftDerivedEpoch::decode(
                    &ep_slice[off..off + SiftDerivedEpoch::WIRE_SIZE],
                )?);
            }
        }
        if read_mode == LedgerReadMode::Full {
            ledger.leaf_end.push(ledger.records.len());
            ledger.dir_blocks = dir_blocks;
        }
    } else {
        let branch_slice = &payload[hdr_bytes..];
        let children = decode_branch_children(
            root_blk,
            version,
            branch_slice,
            usize::from(page_hdr.n),
            true,
            nrecords,
        )?;
        let walk_limit = if read_mode == LedgerReadMode::HeaderOnly {
            1
        } else {
            children.len()
        };
        for (i, &child_blk) in children.iter().take(walk_limit).enumerate() {
            read_subtree(
                host,
                codec,
                rel,
                version,
                child_blk,
                levels - 2,
                i,
                &count,
                &offset,
                fan,
                read_mode,
                &mut dir_blocks,
                &mut ledger,
            )?;
        }
        if read_mode == LedgerReadMode::Full {
            ledger.dir_blocks = dir_blocks;
        }
    }

    if read_mode == LedgerReadMode::Full {
        if ledger.records.len() != nrecords {
            return Err(SiftError::CorruptIndex {
                msg: "Derived ledger record count disagrees with metapage.".to_owned(),
                detail: format!("read={} expected={nrecords}", ledger.records.len()),
            });
        }
        let link_mode = ledger.link_mode()?;
        for (i, r) in ledger.records.iter().enumerate() {
            let prev = if i > 0 {
                Some(&ledger.records[i - 1])
            } else {
                None
            };
            validate_record(link_mode, r, prev, false)?;
        }
        if version.is_keyed()
            && ledger.resume.src_gen == 0
            && ledger.validated.count > 0
            && ledger.validated.head != INVALID_BLOCK_NUMBER
        {
            if version == DerivedLedgerVersion::V4 {
                let res = read_epoch_tree(
                    host,
                    codec,
                    rel,
                    &ledger.validated,
                    ledger.epoch_levels,
                    ledger.epoch_pages,
                )?;
                let se = SortedEpochs::validate(&res.epochs)?;
                if ledger.epoch_digest != 0 && se.digest() != ledger.epoch_digest {
                    return Err(SiftError::CorruptIndex {
                        msg: "Format 2.5 EpochTree digest disagrees with DerivedRootV4.".to_owned(),
                        detail: format!(
                            "computed=0x{:016x} stored=0x{:016x}",
                            se.digest(),
                            ledger.epoch_digest
                        ),
                    });
                }
                ledger.epochs = res.epochs;
                ledger.epoch_blocks = res.pages;
                ledger.epoch_leaf_end = res.leaf_end;
            } else {
                let (ep, blks, rev) = read_epoch_chain(host, rel, &ledger.validated)?;
                ledger.epochs = ep;
                ledger.epoch_blocks = blks;
                ledger.epochs_rev = rev;
            }
        }
    }

    Ok(ledger)
}

fn validate_leaf_count(
    root_blk: u32,
    ver: &str,
    ordinal: u32,
    nrecords: usize,
) -> Result<usize, SiftError> {
    let leaves = ordinal as usize;
    if leaves == 0 || leaves * LEAF_CAP < nrecords {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {root_blk} has invalid {ver} leaf count {leaves}."),
            detail: String::new(),
        });
    }
    Ok(leaves)
}

fn apply_v3_root(
    ledger: &mut DerivedLedger,
    page_hdr: GranuleDirPageHdr,
    root: &DerivedRootV3,
    root_blk: u32,
) -> Result<(), SiftError> {
    ledger.header = page_hdr.root;
    ledger.has_dv = (root.flags & DERIVED_ROOT_V3_HAS_DV) != 0;
    ledger.lookup_certified = (root.flags & DERIVED_ROOT_V3_HAS_LOOKUP_CERT) != 0;
    ledger.has_diag = (root.flags & DERIVED_ROOT_V3_HAS_DIAG) != 0;
    ledger.certified_lookup = root.certified_lookup;
    ledger.next_slice_id = root.next_slice_id;
    ledger.corr_ack_seq = if (root.flags & DERIVED_ROOT_V3_HAS_CORR_ACK) != 0 {
        root.corr_ack_seq
    } else {
        0
    };
    ledger.total_slack_bytes = root.total_slack_bytes;
    if ledger.has_diag {
        ledger.diag_flags = (root.diag_version >> 16) as u16;
        ledger.diag_dirty_granules = root.diag_dirty_granules;
    }
    if (root.flags & DERIVED_ROOT_V3_HAS_RESUME) != 0 {
        if root.resume.src_gen == 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {root_blk} has an invalid derived resume cursor."),
                detail: String::new(),
            });
        }
        ledger.resume = root.resume;
    }
    if (root.flags & DERIVED_ROOT_V3_HAS_VALIDATED) != 0 {
        if root.validated.count == 0 && root.validated.head != INVALID_BLOCK_NUMBER {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {root_blk} has an invalid derived validation watermark."),
                detail: String::new(),
            });
        }
        ledger.validated = root.validated;
    } else {
        ledger.validated = SiftDerivedWatermark {
            version: 0,
            head: INVALID_BLOCK_NUMBER,
            count: 0,
        };
    }
    Ok(())
}

fn decode_branch_children(
    blkno: u32,
    version: DerivedLedgerVersion,
    branch_slice: &[u8],
    n: usize,
    is_root: bool,
    total_records: usize,
) -> Result<Vec<u32>, SiftError> {
    if version.is_v3_or_newer() {
        let need = n * DerivedBranchEntry::WIRE_SIZE;
        if branch_slice.len() != need {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} branch payload size mismatch."),
                detail: format!("len={} expected={need}", branch_slice.len()),
            });
        }
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            let off = i * DerivedBranchEntry::WIRE_SIZE;
            entries.push(DerivedBranchEntry::decode(
                &branch_slice[off..off + DerivedBranchEntry::WIRE_SIZE],
            )?);
        }
        check_branch_entries(blkno, &entries, is_root, total_records)?;
        Ok(entries.into_iter().map(|e| e.child_blk).collect())
    } else {
        let need = n * 4;
        if branch_slice.len() != need {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} V0..V2 branch payload size mismatch."),
                detail: format!("len={} expected={need}", branch_slice.len()),
            });
        }
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let child = u32_at(branch_slice, i * 4);
            if child == INVALID_BLOCK_NUMBER {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {blkno} has invalid child block number."),
                    detail: String::new(),
                });
            }
            out.push(child);
        }
        Ok(out)
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_leaf_into<C: Lz4Codec + ?Sized>(
    codec: &C,
    version: DerivedLedgerVersion,
    blkno: u32,
    leaf_slice: &[u8],
    n: usize,
    is_root: bool,
    page_ordinal: u32,
    read_mode: LedgerReadMode,
    ledger: &mut DerivedLedger,
) -> Result<(), SiftError> {
    if version == DerivedLedgerVersion::V4 {
        let mode = match read_mode {
            LedgerReadMode::HeaderOnly => V4LeafReadMode::VerifyOnly,
            LedgerReadMode::Full => V4LeafReadMode::DecodeAll(&mut ledger.records),
        };
        let res = decode_v4_leaf(codec, blkno, leaf_slice, n, mode)?;
        if res.used_bytes != leaf_slice.len() {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} V4 leaf trailing garbage."),
                detail: format!("used={} avail={}", res.used_bytes, leaf_slice.len()),
            });
        }
        if !is_root
            && let Some(fg) = res.first_src_gen
            && page_ordinal != fg as u32
        {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} has an invalid derived directory generation."),
                detail: format!("ordinal={page_ordinal} first_gen={}", fg as u32),
            });
        }
        return Ok(());
    }

    let need = n * DerivedRecord::WIRE_SIZE;
    if leaf_slice.len() != need {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blkno} leaf payload size mismatch."),
            detail: format!("len={} expected={need}", leaf_slice.len()),
        });
    }
    if n > 0 && version.is_keyed() && !is_root {
        let rec0 = DerivedRecord::decode(&leaf_slice[..DerivedRecord::WIRE_SIZE])?;
        if page_ordinal != rec0.link.src_gen as u32 {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} has an invalid derived directory generation."),
                detail: format!(
                    "ordinal={page_ordinal} first_gen={}",
                    rec0.link.src_gen as u32
                ),
            });
        }
    }
    if read_mode == LedgerReadMode::Full {
        for i in 0..n {
            let off = i * DerivedRecord::WIRE_SIZE;
            ledger.records.push(DerivedRecord::decode(
                &leaf_slice[off..off + DerivedRecord::WIRE_SIZE],
            )?);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn read_subtree<H: Host, C: Lz4Codec + ?Sized>(
    host: &H,
    codec: &C,
    rel: RelHandle,
    version: DerivedLedgerVersion,
    blkno: u32,
    level: usize,
    at: usize,
    count: &[usize],
    offset: &[usize],
    fan: usize,
    read_mode: LedgerReadMode,
    dir_blocks: &mut [u32],
    ledger: &mut DerivedLedger,
) -> Result<(), SiftError> {
    let mut buf = [0u8; BLCKSZ];
    host.read_page(rel, blkno, &mut buf)?;
    let pr = PageReader::open(&buf)?;
    pr.expect(SiftPageType::DerivedLink, 0, 0)?;
    pr.verify_sum()?;
    let hdr = GranuleDirPageHdr::decode(pr.payload())?;
    if hdr.magic != version.magic() || usize::from(hdr.level) != level {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blkno} derived directory node magic/level mismatch."),
            detail: format!("magic=0x{:08x} level={}", hdr.magic, hdr.level),
        });
    }
    dir_blocks[offset[level] + at] = blkno;
    let body = &pr.payload()[DIR_HEADER..];
    if level == 0 {
        decode_leaf_into(
            codec,
            version,
            blkno,
            body,
            usize::from(hdr.n),
            false,
            hdr.ordinal,
            read_mode,
            ledger,
        )?;
        if read_mode == LedgerReadMode::Full {
            ledger.leaf_end.push(ledger.records.len());
        }
        return Ok(());
    }
    if hdr.ordinal as usize != at {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blkno} branch ordinal mismatch."),
            detail: format!("found {} expected {at}", hdr.ordinal),
        });
    }
    let children = decode_branch_children(blkno, version, body, usize::from(hdr.n), false, 0)?;
    let walk_limit = if read_mode == LedgerReadMode::HeaderOnly {
        1
    } else {
        children.len()
    };
    let expected_ch = fan.min(count[level - 1] - at * fan);
    if children.len() != expected_ch {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blkno} branch child count mismatch."),
            detail: format!("found {} expected {expected_ch}", children.len()),
        });
    }
    for (i, &child_blk) in children.iter().take(walk_limit).enumerate() {
        read_subtree(
            host,
            codec,
            rel,
            version,
            child_blk,
            level - 1,
            at * fan + i,
            count,
            offset,
            fan,
            read_mode,
            dir_blocks,
            ledger,
        )?;
    }
    Ok(())
}
