//! RAII `FsmEngine`-backed [`PageAlloc`] adapter (`FsmPartAlloc`) guaranteeing
//! zero leaked or double-freed extents on compaction/transform-log abort, plus
//! shared part-I/O, compaction-publish, and byte-cursor helpers.

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_l0::FROZEN_XID;
use sift_f2_manifest::{BoundBytes, ManifestEdit, ManifestEngine, SiftPartDesc, read_partlist};
use sift_f2_part::{
    PageAlloc, Part, PartHost, PartWriteOpts, PartWriteResult, SecInput, SiftExtent, open_part,
    write_part,
};
use sift_f2_wire::tags::{SIFT_PARTHDR_VERSION_2_4, SiftSectionTag};
use sift_granule::{CompressTier, GRANULE_DESC_SIZE, GranuleDesc};
use sift_host::{
    AllocatedExtent, BlockNo, BlockOwnerKind, CommitProof, ExtentRange, Host, RelHandle, SiftError,
};

#[inline]
pub(crate) fn corrupt(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(msg)
}

/// Zero-copy sequential little-endian cursor for wire decoding.
pub(crate) struct ByteReader<'a> {
    buf: &'a [u8],
    pos: usize,
    label: &'static str,
}

impl<'a> ByteReader<'a> {
    #[inline]
    pub(crate) const fn new(buf: &'a [u8], label: &'static str) -> Self {
        Self { buf, pos: 0, label }
    }

    #[inline]
    pub(crate) const fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], SiftError> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.buf.len())
            .ok_or_else(|| corrupt(format!("{} truncated", self.label)))?;
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, SiftError> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16, SiftError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, SiftError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, SiftError> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub(crate) fn i64(&mut self) -> Result<i64, SiftError> {
        Ok(self.u64()? as i64)
    }

    pub(crate) fn bytes(&mut self, n: usize) -> Result<&'a [u8], SiftError> {
        self.take(n)
    }

    pub(crate) fn expect_magic_version(
        &mut self,
        expected_magic: u32,
        expected_version: u16,
    ) -> Result<(u32, u16), SiftError> {
        let magic = self.u32()?;
        let version = self.u16()?;
        if magic != expected_magic || version != expected_version {
            return Err(corrupt(format!("{} header invalid", self.label)));
        }
        Ok((magic, version))
    }

    pub(crate) fn read_vec<T, F>(&mut self, count: u32, mut f: F) -> Result<Vec<T>, SiftError>
    where
        F: FnMut(&mut Self) -> Result<T, SiftError>,
    {
        let mut out = Vec::with_capacity(count as usize);
        for _ in 0..count {
            out.push(f(self)?);
        }
        Ok(out)
    }
}

/// `FsmEngine`-backed [`PageAlloc`] that tracks every allocated [`AllocatedExtent`]
/// and automatically releases all unpublished extents back to the FSM on drop if
/// [`Self::promote_all`] was not called after a WAL commit.
pub struct FsmPartAlloc<'a, H: Host, L: BlockLifecycleHooks> {
    fsm: &'a FsmEngine<'a, H, L>,
    lifecycle: &'a L,
    horizons: &'a FsmHorizons,
    pending: Vec<(AllocatedExtent, bool)>,
}

impl<H: Host, L: BlockLifecycleHooks> core::fmt::Debug for FsmPartAlloc<'_, H, L> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FsmPartAlloc")
            .field("pending", &self.pending.len())
            .finish()
    }
}

impl<'a, H: Host, L: BlockLifecycleHooks> FsmPartAlloc<'a, H, L> {
    pub fn new(fsm: &'a FsmEngine<'a, H, L>, lifecycle: &'a L, horizons: &'a FsmHorizons) -> Self {
        Self {
            fsm,
            lifecycle,
            horizons,
            pending: Vec::new(),
        }
    }

    /// Promotes every allocated extent to `BlockState::Live` using a verified
    /// [`CommitProof`], disarming rollback on drop.
    pub fn promote_all(mut self, proof: &CommitProof, data_kind: BlockOwnerKind, generation: u64) {
        for (ext, is_meta) in self.pending.drain(..) {
            let kind = if is_meta {
                BlockOwnerKind::PartHeader
            } else {
                data_kind
            };
            let _ = self.lifecycle.on_promote_live(ext, proof, kind, generation);
        }
    }

    /// Explicitly rolls back all unpublished extents to the FSM.
    pub fn rollback(mut self) -> Result<(), SiftError> {
        let mut first_err: Option<SiftError> = None;
        for (ext, _) in self.pending.drain(..) {
            if let Err(e) = self.fsm.release_unpublished_extent(ext)
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Returns all allocated [`ExtentRange`]s currently tracked.
    pub fn ranges(&self) -> Vec<ExtentRange> {
        self.pending.iter().map(|(e, _)| e.range()).collect()
    }
}

impl<H: Host, L: BlockLifecycleHooks> Drop for FsmPartAlloc<'_, H, L> {
    fn drop(&mut self) {
        for (ext, _) in self.pending.drain(..) {
            let _ = self.fsm.release_unpublished_extent(ext);
        }
    }
}

impl<H: Host, L: BlockLifecycleHooks> PageAlloc for FsmPartAlloc<'_, H, L> {
    fn alloc_extent(&mut self, nblocks: u32) -> Result<SiftExtent, SiftError> {
        let ext = self.fsm.alloc_extent(nblocks, self.horizons)?;
        let r = ext.range();
        self.pending.push((ext, false));
        Ok(SiftExtent::new(r.start.as_u32(), r.nblocks))
    }

    fn alloc_meta_page(&mut self) -> Result<u32, SiftError> {
        let ext = self.fsm.alloc_meta_page(self.horizons)?;
        let blk = ext.start().as_u32();
        self.pending.push((ext, true));
        Ok(blk)
    }
}

/// Converts a [`Part`]'s owned extents (`header_blk`, `extlist_pages`, and data `extents`)
/// into [`ExtentRange`]s suitable for FSM quarantine (`sift_compact_release_part`).
pub fn part_owned_ranges(part: &Part) -> Result<Vec<ExtentRange>, SiftError> {
    let mut out = Vec::new();
    for ext in part.owned_blocks() {
        if ext.nblocks > 0 {
            out.push(ExtentRange::new(BlockNo::new(ext.start), ext.nblocks)?);
        }
    }
    Ok(out)
}

/// Collects all local owned extents (part blocks + optional `DV20` blocks) for a list of
/// [`SiftPartDesc`]s, skipping remote and packed-slot parts.
pub fn collect_parts_release_extents<H: PartHost>(
    host: &H,
    rel: RelHandle,
    part_id: u32,
    descs: &[SiftPartDesc],
    include_dv: bool,
) -> Result<Vec<ExtentRange>, SiftError> {
    let mut out = Vec::new();
    for d in descs {
        if (d.ext_flags & sift_f2_manifest::SIFT_PART_EXT_REMOTE) == 0
            && (d.flags & (sift_f2_manifest::SIFT_PART_FLAG_PACKED_SLOT as u16)) == 0
            && BlockNo::new(d.header_blk).is_valid()
        {
            let part = open_part(host, rel, d.header_blk, d.part_gen, part_id)?;
            out.extend(part_owned_ranges(&part)?);
        }
        if include_dv && BlockNo::new(d.dv_blk).is_valid() && d.dv_nblocks > 0 {
            out.push(ExtentRange::new(BlockNo::new(d.dv_blk), d.dv_nblocks)?);
        }
    }
    Ok(out)
}

/// Selects a `CompressTier` supported by `host` for target `level`: downgrades `ColdL2`
/// to `WarmL1` when the host does not provide Zstd (e.g. pure-Rust `ShadowDisk`).
pub(crate) fn effective_compress_tier<H: Host>(host: &H, level: u8) -> CompressTier {
    match level {
        0 => CompressTier::HotL0,
        1 => CompressTier::WarmL1,
        _ => {
            let mut probe = [0u8; 96];
            if host.zstd_compress(&[0u8; 16], 0, &mut probe).is_ok() {
                CompressTier::ColdL2
            } else {
                CompressTier::WarmL1
            }
        }
    }
}

/// Decodes one 8-byte `(xmin, cmin)` entry at `row_idx` from raw `SEC_VERS` bytes.
#[inline]
pub(crate) fn row_ver_at(vers: Option<&[u8]>, row_idx: usize) -> Option<(u32, u32)> {
    let raw = vers?;
    let off = row_idx.checked_mul(8)?;
    if off + 8 > raw.len() {
        return None;
    }
    Some((le::u32_at(raw, off), le::u32_at(raw, off + 4)))
}

/// Encodes `(xmin, cmin)` pairs into raw 8-byte-per-row `SEC_VERS` bytes.
pub(crate) fn encode_row_vers(xmins: &[u32], cmins: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(xmins.len() * 8);
    for (&x, &c) in xmins.iter().zip(cmins.iter()) {
        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&c.to_le_bytes());
    }
    out
}

/// Decoded granule directory, per-granule row counts, and raw `SEC_GRANULES` bytes.
pub(crate) struct PartGranules {
    pub gdescs: Vec<GranuleDesc>,
    pub grows: Vec<u16>,
    pub data: Vec<u8>,
}

/// Reads and decodes a part's `SEC_GRANULE_DIR`, per-granule row counts, and raw `SEC_GRANULES`.
pub(crate) fn read_part_granules<H: PartHost>(
    host: &H,
    rel: RelHandle,
    part: &Part,
    ctx: &str,
) -> Result<PartGranules, SiftError> {
    let gdir = part
        .read_section(host, rel, SiftSectionTag::SecGranuleDir as u16)?
        .ok_or_else(|| corrupt(format!("{ctx}: missing SEC_GRANULE_DIR")))?;
    let data = part
        .read_section(host, rel, SiftSectionTag::SecGranules as u16)?
        .ok_or_else(|| corrupt(format!("{ctx}: missing SEC_GRANULES")))?;
    let ng = part.hdr.ngranules as usize;
    let mut gdescs = Vec::with_capacity(ng);
    let mut grows = Vec::with_capacity(ng);
    for g in 0..ng {
        let gd = GranuleDesc::from_bytes(&gdir[g * GRANULE_DESC_SIZE..])?;
        grows.push(gd.nrows);
        gdescs.push(gd);
    }
    Ok(PartGranules {
        gdescs,
        grows,
        data,
    })
}

/// Resolves input [`SiftPartDesc`]s for `gens` in partition `(part_id, key_lo)`.
pub(crate) fn resolve_partition_inputs<H: Host, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
    part_id: u64,
    key_lo: BoundBytes,
    gens: &[u64],
) -> Result<Vec<SiftPartDesc>, SiftError> {
    if gens.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: "compaction requires at least one input part generation".to_owned(),
        });
    }
    let (meta, mr) = engine.read_directory()?;
    let entry = mr
        .entries
        .iter()
        .find(|e| e.part_id == part_id && e.key_lo == key_lo)
        .ok_or_else(|| SiftError::InvalidParam {
            msg: format!("partition {part_id} not found for compaction"),
        })?;
    let pl = read_partlist(
        engine.host(),
        engine.rel(),
        entry,
        meta.data.high_water.max(64) as usize,
    )?;
    let mut inputs = Vec::with_capacity(gens.len());
    for &g in gens {
        let found = pl
            .parts
            .iter()
            .find(|p| p.part_gen == g)
            .copied()
            .ok_or_else(|| SiftError::InvalidParam {
                msg: format!("partition {part_id} has no part_gen {g}"),
            })?;
        inputs.push(found);
    }
    Ok(inputs)
}

/// Metadata parameters for [`write_compacted_part`].
pub(crate) struct CompactPartMeta {
    pub part_id: u32,
    pub part_gen: u64,
    pub level: u8,
    pub ncols: u16,
    pub flags: u16,
    pub ext_flags: u8,
    pub nrows: u64,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub all_frozen: bool,
    pub min_xid: u64,
    pub max_xid: u64,
    pub key_lo: BoundBytes,
    pub key_hi: BoundBytes,
    pub tid_min: u64,
    pub tid_max: u64,
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
}

/// Writes a `PHD2` compacted part through [`FsmPartAlloc`], promotes all allocated extents,
/// and constructs the matching [`SiftPartDesc`].
pub(crate) fn write_compacted_part<H: Host + PartHost, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
    pm: &CompactPartMeta,
    secs: Vec<SecInput>,
    horizons: &FsmHorizons,
) -> Result<(SiftPartDesc, PartWriteResult), SiftError> {
    let min_xid = if pm.all_frozen {
        u64::from(FROZEN_XID)
    } else if pm.min_xid == u64::MAX {
        0
    } else {
        pm.min_xid
    };
    let max_xid = if pm.all_frozen {
        u64::from(FROZEN_XID)
    } else {
        pm.max_xid
    };
    let opts = PartWriteOpts {
        version: SIFT_PARTHDR_VERSION_2_4,
        part_id: pm.part_id,
        part_gen: pm.part_gen,
        level: u16::from(pm.level),
        ncols: pm.ncols,
        flags: u32::from(pm.flags),
        nrows: pm.nrows,
        ngranules: pm.ngranules,
        granule_rows: pm.granule_rows,
        min_xid,
        max_xid,
        ..PartWriteOpts::default()
    };
    let lc = engine.lifecycle();
    let mut alloc = FsmPartAlloc::new(engine.fsm(), &lc, horizons);
    let wres = write_part(engine.host(), engine.rel(), &mut alloc, &opts, secs)?;
    if let Some(ref proof) = wres.commit_proof {
        alloc.promote_all(proof, BlockOwnerKind::PartData, pm.part_gen);
    }
    let desc = SiftPartDesc {
        part_gen: pm.part_gen,
        header_blk: wres.header_blk,
        level: pm.level,
        ext_flags: pm.ext_flags,
        flags: pm.flags,
        nrows: pm.nrows,
        ndead: 0,
        nbytes: wres.nbytes,
        min_xid,
        max_xid,
        key_lo: pm.key_lo,
        key_hi: pm.key_hi,
        tid_min: if pm.tid_min == u64::MAX {
            0
        } else {
            pm.tid_min
        },
        tid_max: pm.tid_max,
        time_min: pm.time_min,
        time_max: pm.time_max,
        ngranules: pm.ngranules,
        ..SiftPartDesc::default()
    };
    Ok((desc, wres))
}

/// Atomically swaps `drop_gens` for `add_parts` in partition `(part_id, key_lo)` and quarantines
/// all retired input + DV extents.
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_compaction_swap<H: Host + PartHost, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
    part_id: u64,
    key_lo: BoundBytes,
    drop_gens: &[u64],
    inputs: &[SiftPartDesc],
    add_parts: Vec<SiftPartDesc>,
    safe_xid: u64,
    horizons: &FsmHorizons,
) -> Result<(), SiftError> {
    let release_extents =
        collect_parts_release_extents(engine.host(), engine.rel(), part_id as u32, inputs, true)?;
    let edit = ManifestEdit {
        part_id,
        key_lo,
        drop_gens: drop_gens.to_vec(),
        add_parts,
        relist: true,
        release_extents,
        safe_xid,
        ..ManifestEdit::default()
    };
    engine.commit_edit(&edit, horizons)?;
    Ok(())
}

pub(crate) mod le {
    pub(crate) use sift_abi::bytes::{put_u16_at, put_u32_at, put_u64_at, u32_at, u64_at};
}
