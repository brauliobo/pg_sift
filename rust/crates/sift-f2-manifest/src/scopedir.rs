//! `ScopeDir` (`SCPD`) CoW page chain for scope summary roots & lineage
//! (`SIFT_SCOPE_LINEAGE_ORD = 65534`), with expected-ref CAS matching
//! `src/core/f2/manifest/scopedir.c`.

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_wire::page::{BLCKSZ, PageReader, SiftPageType};
use sift_host::{BlockNo, BlockOwnerKind, Host, RelHandle, SiftError};

use crate::io::{
    ChainReadSpec, ChainReader, ChainWriter, decode_fixed_entries, seal_entry_page,
    validate_dir_root_count,
};
use crate::wire::{
    SIFT_SCOPE_ORD_MAX, SIFT_SCOPEDIR_CAP, SIFT_SCOPEDIR_HDR_SIZE, SIFT_SCOPEDIR_MAGIC,
    SIFT_SCOPEREF_SIZE, SiftColMetaPageData, SiftManifestScopeRef, SiftScopeDirPageData,
};

/// Result of reading the `ScopeDir` chain.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeDirRead {
    pub refs: Vec<SiftManifestScopeRef>,
    pub blocks: Vec<BlockNo>,
    pub pages_read: usize,
}

/// Reads and validates the `ScopeDir` chain named by `meta` (`read_scope_chain`).
pub fn read_scope_dir<H: Host>(
    host: &H,
    rel: RelHandle,
    meta: &SiftColMetaPageData,
) -> Result<ScopeDirRead, SiftError> {
    let head = BlockNo::new(meta.scope_dir_blk);
    let max_scopes = u32::from(SIFT_SCOPE_ORD_MAX) + 1;
    if !validate_dir_root_count(head, meta.nscopes, max_scopes, "scopes", "scope directory")? {
        return Ok(ScopeDirRead::default());
    }

    let mut refs = Vec::with_capacity(meta.nscopes as usize);
    let mut blocks = Vec::new();
    let spec = ChainReadSpec {
        what: "the scope directory of the manifest",
        page_type: SiftPageType::ScopeDir,
        magic: SIFT_SCOPEDIR_MAGIC,
        expected_gen: meta.scope_dir_gen,
        expected_part_id: 0,
        max_pages: meta.high_water.max(16) as usize,
    };
    let reader = ChainReader::new(host, rel);
    let pages_read = reader.walk(head, &spec, |blk, page| {
        let pr = PageReader::open(page)?;
        let payload = pr.payload();
        let hdr = SiftScopeDirPageData::decode(payload)?;
        let n = usize::from(hdr.nentries);
        if hdr.scope_dir_gen != meta.scope_dir_gen
            || n == 0
            || n > SIFT_SCOPEDIR_CAP
            || refs.len() + n > meta.nscopes as usize
            || payload.len() < SIFT_SCOPEDIR_HDR_SIZE + n * SIFT_SCOPEREF_SIZE
        {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: the scope directory page holds {} scopes, the metapage says {} in all.",
                    blk.as_u32(),
                    hdr.nentries,
                    meta.nscopes
                ),
                detail: String::new(),
            });
        }
        refs.extend(decode_fixed_entries(
            payload,
            SIFT_SCOPEDIR_HDR_SIZE,
            SIFT_SCOPEREF_SIZE,
            n,
            SiftManifestScopeRef::decode,
        )?);
        blocks.push(blk);
        Ok(BlockNo::new(hdr.next_blk))
    })?;

    if refs.len() != meta.nscopes as usize {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The scope directory holds {} scopes, the metapage says {}.",
                refs.len(),
                meta.nscopes
            ),
            detail: String::new(),
        });
    }
    for i in 1..refs.len() {
        if refs[i - 1].scope_ord >= refs[i].scope_ord {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The scope directory is not in ascending scope order at scope {}.",
                    refs[i].scope_ord
                ),
                detail: String::new(),
            });
        }
    }

    Ok(ScopeDirRead {
        refs,
        blocks,
        pages_read,
    })
}

/// Formats one sealed `SCPD` page image.
pub fn format_scope_dir_page(
    img: &mut [u8; BLCKSZ],
    generation: u64,
    manifest_version: u64,
    next_blk: BlockNo,
    refs: &[SiftManifestScopeRef],
) -> Result<(), SiftError> {
    if refs.is_empty() || refs.len() > SIFT_SCOPEDIR_CAP {
        return Err(SiftError::InvalidParam {
            msg: format!("ScopeDir page entry count {} out of bounds", refs.len()),
        });
    }
    let hdr = SiftScopeDirPageData {
        magic: SIFT_SCOPEDIR_MAGIC,
        nentries: refs.len() as u16,
        flags: 0,
        crc32c: 0,
        next_blk: next_blk.as_u32(),
        manifest_version,
        scope_dir_gen: generation,
    };
    seal_entry_page(
        img,
        SiftPageType::ScopeDir,
        generation,
        0,
        SIFT_SCOPEDIR_HDR_SIZE,
        SIFT_SCOPEREF_SIZE,
        refs,
        true,
        |b| hdr.encode(b),
        |r, b| r.encode(b),
    )
}

/// Merges `updates` by `scope_ord` into `existing` (later update for the same
/// `scope_ord` wins), validating optional `expect_scopes` CAS preconditions.
///
/// Returns `Ok(None)` when `expect_scopes` did not match, or `Ok(Some(merged))`
/// containing sorted refs.
pub fn merge_scope_refs(
    existing: &[SiftManifestScopeRef],
    updates: &[SiftManifestScopeRef],
    expect_scopes: Option<&[SiftManifestScopeRef]>,
) -> Result<Option<Vec<SiftManifestScopeRef>>, SiftError> {
    if let Some(expected) = expect_scopes {
        for exp in expected {
            let cur_match = existing.iter().find(|r| r.scope_ord == exp.scope_ord);
            let ok = match cur_match {
                Some(cur) => {
                    exp.flags != 0
                        && cur.flags == exp.flags
                        && cur.header_blk == exp.header_blk
                        && cur.meta_gen == exp.meta_gen
                }
                None => exp.flags == 0,
            };
            if !ok {
                return Ok(None);
            }
        }
    }

    let mut keyed: Vec<(u16, usize, SiftManifestScopeRef)> = Vec::with_capacity(updates.len());
    for (seq, r) in updates.iter().enumerate() {
        if r.scope_ord > SIFT_SCOPE_ORD_MAX {
            return Err(SiftError::InvalidParam {
                msg: format!("scope ordinal {} is out of range", r.scope_ord),
            });
        }
        keyed.push((r.scope_ord, seq, *r));
    }
    keyed.sort_by_key(|(ord, seq, _)| (*ord, *seq));

    // Deduplicate keeping the latest update per scope_ord.
    let mut dedup: Vec<SiftManifestScopeRef> = Vec::with_capacity(keyed.len());
    for i in 0..keyed.len() {
        if i + 1 < keyed.len() && keyed[i + 1].0 == keyed[i].0 {
            continue;
        }
        dedup.push(keyed[i].2);
    }

    let mut merged = Vec::with_capacity(existing.len() + dedup.len());
    let mut ci = 0usize;
    for upd in dedup {
        while ci < existing.len() && existing[ci].scope_ord < upd.scope_ord {
            merged.push(existing[ci]);
            ci += 1;
        }
        if ci < existing.len() && existing[ci].scope_ord == upd.scope_ord {
            ci += 1;
        }
        merged.push(upd);
    }
    while ci < existing.len() {
        merged.push(existing[ci]);
        ci += 1;
    }
    Ok(Some(merged))
}

/// Result of writing a new CoW `ScopeDir` chain.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopeDirWriteResult {
    pub head_blk: BlockNo,
    pub nscopes: u32,
    pub scope_dir_gen: u64,
    pub new_blocks: Vec<BlockNo>,
    pub retired_blocks: Vec<BlockNo>,
    pub applied: bool,
}

/// Writes a new CoW `ScopeDir` chain via `FsmEngine` + `ChainWriter`.
#[allow(clippy::too_many_arguments)]
pub fn write_scope_dir<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    refs: &[SiftManifestScopeRef],
    new_gen: u64,
    new_version: u64,
    retired_blocks: Vec<BlockNo>,
) -> Result<ScopeDirWriteResult, SiftError> {
    if refs.is_empty() {
        return Ok(ScopeDirWriteResult {
            head_blk: BlockNo::INVALID,
            nscopes: 0,
            scope_dir_gen: 0,
            new_blocks: Vec::new(),
            retired_blocks,
            applied: true,
        });
    }
    let writer = ChainWriter::new(host, rel);
    let (head_blk, new_blocks) = writer.write_chain_with_fsm(
        fsm,
        lifecycle,
        horizons,
        refs.len(),
        SIFT_SCOPEDIR_CAP,
        BlockOwnerKind::ScopeDir,
        new_gen,
        |img, from, cnt, next| {
            format_scope_dir_page(img, new_gen, new_version, next, &refs[from..from + cnt])
        },
    )?;
    Ok(ScopeDirWriteResult {
        head_blk,
        nscopes: refs.len() as u32,
        scope_dir_gen: new_gen,
        new_blocks,
        retired_blocks,
        applied: true,
    })
}

/// Returns `true` if any `ScopeDir` page lies at or above `lo` (for tail rehoming).
pub fn scope_dir_has_blocks_from<H: Host>(
    host: &H,
    rel: RelHandle,
    meta: &SiftColMetaPageData,
    lo: BlockNo,
) -> Result<bool, SiftError> {
    let cur = read_scope_dir(host, rel, meta)?;
    Ok(cur.blocks.iter().any(|b| b.as_u32() >= lo.as_u32()))
}
