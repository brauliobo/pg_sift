//! Format 2.3–2.5 Durable Transformation Log (`TRMR` root, `TRME` v1..v2 events,
//! `TRMC` corrections) matching `src/col/f2/compact/{transform_log,transform_log_gc}.{h,c}`.

use std::collections::HashSet;

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons};
use sift_f2_manifest::{
    ManifestEngine, SIFT_SCOPE_LINEAGE_ORD, SIFT_SCOPEREF_LINEAGE, SiftManifestScopeRef,
    read_scope_dir,
};
use sift_f2_part::{PartHost, PartWriteOpts, SecInput, open_part, write_part};
use sift_f2_wire::tags::{
    SIFT_PART_FLAG_SCOPE, SIFT_PARTHDR_VERSION_2_4, SIFT_SEC_FLAG_REQUIRED, SiftSectionTag,
};
use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_ROOT_MAGIC, SIFT_TRANSFORM_VERSION, SIFT_XFORM_F_COMPLETE_CORR,
    SiftTransformDirEntry, SiftTransformDirHdr, SiftTransformOutEntry, SiftTransformRoot,
    TransformEventWire,
};
use sift_host::{BlockNo, BlockOwnerKind, ExtentRange, Host, RelHandle, SiftError};

use crate::alloc::{FsmPartAlloc, le, part_owned_ranges};
use crate::dict::{TransformCorrSection, decode_trmc, encode_trmc};
use crate::transform_draft::TransformDraft;

/// Decoded `TRMR` transformation log root (`SiftTransformRootView`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TransformRootData {
    pub root: SiftTransformRoot,
    pub dir_hdr: SiftTransformDirHdr,
    pub dir: Vec<SiftTransformDirEntry>,
    pub out_idx: Vec<SiftTransformOutEntry>,
}

/// Decoded event + optional corrections section (`SiftTransformEventView`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DecodedTransformEvent {
    pub event: TransformEventWire,
    pub corrs: Option<TransformCorrSection>,
}

impl TransformRootData {
    /// Encodes `TRMR` root header + `SiftTransformDirHdr` + `dir[]` + sorted `out_idx[]`.
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        let mut sorted_out = self.out_idx.clone();
        sorted_out.sort_by(|a, b| {
            a.out_gen
                .cmp(&b.out_gen)
                .then_with(|| a.dir_idx.cmp(&b.dir_idx))
        });

        let total = SiftTransformRoot::WIRE_SIZE
            + SiftTransformDirHdr::WIRE_SIZE
            + self.dir.len() * SiftTransformDirEntry::WIRE_SIZE
            + sorted_out.len() * SiftTransformOutEntry::WIRE_SIZE;
        let mut buf = vec![0u8; total];

        let mut root = self.root;
        root.magic = SIFT_TRANSFORM_ROOT_MAGIC;
        root.version = SIFT_TRANSFORM_VERSION;
        root.encode(&mut buf)?;

        let mut at = SiftTransformRoot::WIRE_SIZE;
        le::put_u32_at(&mut buf, at, self.dir.len() as u32);
        le::put_u32_at(&mut buf, at + 4, sorted_out.len() as u32);
        le::put_u64_at(&mut buf, at + 8, self.dir_hdr.retired_seq);
        at += SiftTransformDirHdr::WIRE_SIZE;

        for e in &self.dir {
            le::put_u64_at(&mut buf, at, e.seq);
            le::put_u64_at(&mut buf, at + 8, e.event_gen);
            le::put_u32_at(&mut buf, at + 16, e.header_blk);
            le::put_u32_at(&mut buf, at + 20, e.flags);
            le::put_u64_at(&mut buf, at + 24, e.manifest_after);
            at += SiftTransformDirEntry::WIRE_SIZE;
        }
        for oe in &sorted_out {
            le::put_u64_at(&mut buf, at, oe.out_gen);
            le::put_u32_at(&mut buf, at + 8, oe.dir_idx);
            le::put_u32_at(&mut buf, at + 12, oe.dst_idx);
            at += SiftTransformOutEntry::WIRE_SIZE;
        }
        Ok(buf)
    }

    /// Decodes and validates a `TRMR` root payload (`sift_transform_parse_root_bytes`).
    pub fn decode(raw: &[u8]) -> Result<Self, SiftError> {
        let root = SiftTransformRoot::decode(raw)?;
        if root.magic != SIFT_TRANSFORM_ROOT_MAGIC {
            return Err(SiftError::CorruptIndex {
                msg: "The transformation log root has invalid magic.".to_owned(),
                detail: format!("magic=0x{:08x}", root.magic),
            });
        }
        if root.version != SIFT_TRANSFORM_VERSION {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The transformation log root has unsupported version {}.",
                    root.version
                ),
                detail: String::new(),
            });
        }
        let hdr_end = SiftTransformRoot::WIRE_SIZE + SiftTransformDirHdr::WIRE_SIZE;
        if raw.len() < hdr_end {
            return Err(SiftError::CorruptIndex {
                msg: "The transformation log root is truncated.".to_owned(),
                detail: String::new(),
            });
        }
        let at0 = SiftTransformRoot::WIRE_SIZE;
        let dir_hdr = SiftTransformDirHdr {
            ndir: le::u32_at(raw, at0),
            nout_idx: le::u32_at(raw, at0 + 4),
            retired_seq: le::u64_at(raw, at0 + 8),
        };
        let need = (hdr_end as u64)
            .checked_add(u64::from(dir_hdr.ndir) * (SiftTransformDirEntry::WIRE_SIZE as u64))
            .and_then(|v| {
                v.checked_add(
                    u64::from(dir_hdr.nout_idx) * (SiftTransformOutEntry::WIRE_SIZE as u64),
                )
            })
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "The transformation log root size overflows.".to_owned(),
                detail: String::new(),
            })?;
        if need != raw.len() as u64 {
            return Err(SiftError::CorruptIndex {
                msg: "The transformation log root has invalid length.".to_owned(),
                detail: format!("need={need} actual={}", raw.len()),
            });
        }

        let mut at = hdr_end;
        let mut dir = Vec::with_capacity(dir_hdr.ndir as usize);
        for _ in 0..dir_hdr.ndir {
            dir.push(SiftTransformDirEntry {
                seq: le::u64_at(raw, at),
                event_gen: le::u64_at(raw, at + 8),
                header_blk: le::u32_at(raw, at + 16),
                flags: le::u32_at(raw, at + 20),
                manifest_after: le::u64_at(raw, at + 24),
            });
            at += SiftTransformDirEntry::WIRE_SIZE;
        }
        let mut out_idx = Vec::with_capacity(dir_hdr.nout_idx as usize);
        for _ in 0..dir_hdr.nout_idx {
            let oe = SiftTransformOutEntry {
                out_gen: le::u64_at(raw, at),
                dir_idx: le::u32_at(raw, at + 8),
                dst_idx: le::u32_at(raw, at + 12),
            };
            if oe.dir_idx >= dir_hdr.ndir {
                return Err(SiftError::CorruptIndex {
                    msg: "The transformation log output index points past directory.".to_owned(),
                    detail: format!("dir_idx={} ndir={}", oe.dir_idx, dir_hdr.ndir),
                });
            }
            out_idx.push(oe);
            at += SiftTransformOutEntry::WIRE_SIZE;
        }
        Ok(Self {
            root,
            dir_hdr,
            dir,
            out_idx,
        })
    }

    /// Binary-searches `out_idx` for `out_gen`, returning `(dir_idx, dst_idx)`
    /// (`sift_transform_find_output`).
    pub fn find_output(&self, out_gen: u64) -> Option<(usize, u32)> {
        let pos = self.out_idx.partition_point(|e| e.out_gen < out_gen);
        let entry = self.out_idx.get(pos)?;
        (entry.out_gen == out_gen).then_some((entry.dir_idx as usize, entry.dst_idx))
    }

    /// Highest event sequence with `manifest_after <= max_manifest_version`
    /// (`sift_transform_max_seq_at_version`).
    pub fn max_seq_at_version(&self, max_manifest_version: u64) -> u64 {
        if max_manifest_version == 0 {
            return 0;
        }
        for e in self.dir.iter().rev() {
            if e.manifest_after <= max_manifest_version {
                return e.seq;
            }
        }
        0
    }
}

/// Finds the `SIFT_SCOPE_LINEAGE_ORD` scope ref in the relation's `ScopeDir`, if present.
pub fn find_lineage_scope_ref<H: Host, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
) -> Result<Option<SiftManifestScopeRef>, SiftError> {
    let meta = engine.read_meta()?;
    let scopes = read_scope_dir(engine.host(), engine.rel(), &meta.data)?;
    Ok(scopes.refs.into_iter().find(|r| {
        r.scope_ord == SIFT_SCOPE_LINEAGE_ORD
            && (r.flags & SIFT_SCOPEREF_LINEAGE) != 0
            && BlockNo::new(r.header_blk).is_valid()
    }))
}

fn write_lineage_part<H: Host + PartHost, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
    gen_id: u64,
    nrows: u64,
    secs: Vec<SecInput>,
    horizons: &FsmHorizons,
) -> Result<SiftManifestScopeRef, SiftError> {
    let lc = engine.lifecycle();
    let mut alloc = FsmPartAlloc::new(engine.fsm(), &lc, horizons);
    let opts = PartWriteOpts {
        version: SIFT_PARTHDR_VERSION_2_4,
        part_id: 0,
        part_gen: gen_id,
        level: 0,
        ncols: 0,
        flags: SIFT_PART_FLAG_SCOPE,
        nrows,
        ngranules: 0,
        ..PartWriteOpts::default()
    };
    let wres = write_part(engine.host(), engine.rel(), &mut alloc, &opts, secs)?;
    if let Some(ref proof) = wres.commit_proof {
        alloc.promote_all(proof, BlockOwnerKind::ScopeDir, gen_id);
    }
    Ok(SiftManifestScopeRef {
        header_blk: wres.header_blk,
        scope_ord: SIFT_SCOPE_LINEAGE_ORD,
        flags: SIFT_SCOPEREF_LINEAGE,
        pad: 0,
        meta_gen: gen_id,
    })
}

/// Reads the current `TRMR` root from the relation's `ScopeDir` (`sift_transform_read_root`).
pub fn read_transform_root<H: Host + PartHost, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
) -> Result<Option<(SiftManifestScopeRef, TransformRootData)>, SiftError> {
    let Some(sref) = find_lineage_scope_ref(engine)? else {
        return Ok(None);
    };
    let part = open_part(
        engine.host(),
        engine.rel(),
        sref.header_blk,
        sref.meta_gen,
        0,
    )?;
    let Some(raw) = part.read_section(
        engine.host(),
        engine.rel(),
        SiftSectionTag::SecTransformEvent as u16,
    )?
    else {
        return Ok(None);
    };
    let root = TransformRootData::decode(&raw)?;
    Ok(Some((sref, root)))
}

/// Reads and verifies one `TRME` event part (and optional `TRMC` corrections)
/// (`sift_transform_read_event`).
pub fn read_transform_event<H: PartHost>(
    host: &H,
    rel: RelHandle,
    entry: &SiftTransformDirEntry,
    load_corrs: bool,
) -> Result<DecodedTransformEvent, SiftError> {
    let part = open_part(host, rel, entry.header_blk, entry.event_gen, 0)?;
    let ev_raw = part
        .read_section(host, rel, SiftSectionTag::SecTransformEvent as u16)?
        .ok_or_else(|| SiftError::CorruptIndex {
            msg: "The transformation event part is missing SEC_TRANSFORM_EVENT.".to_owned(),
            detail: String::new(),
        })?;
    let event = TransformEventWire::decode(&ev_raw)?;
    let corrs = if load_corrs && event.hdr.ncorrections > 0 {
        let corr_raw = part
            .read_section(host, rel, SiftSectionTag::SecTransformCorrections as u16)?
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "The transformation event part is missing SEC_TRANSFORM_CORRECTIONS."
                    .to_owned(),
                detail: String::new(),
            })?;
        Some(decode_trmc(&corr_raw, Some(event.hdr.ncorrections))?)
    } else {
        None
    };
    Ok(DecodedTransformEvent { event, corrs })
}

/// Appends one or more [`TransformDraft`]s to the durable `TransformLog`, writing immutable
/// event parts + a new CoW `TRMR` root part and publishing via `ScopeDir` CAS in
/// [`ManifestEngine`], quarantining the superseded `TRMR` root extents.
pub fn append_transform_drafts<H: Host + PartHost, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
    drafts: &[TransformDraft],
    manifest_before: u64,
    manifest_after: u64,
    horizons: &FsmHorizons,
) -> Result<(SiftManifestScopeRef, TransformRootData), SiftError> {
    let existing = read_transform_root(engine)?;
    let (old_ref, mut root_data, old_root_extents) = match existing {
        Some((sref, rd)) => {
            let old_part = open_part(
                engine.host(),
                engine.rel(),
                sref.header_blk,
                sref.meta_gen,
                0,
            )?;
            let exts = part_owned_ranges(&old_part)?;
            (Some(sref), rd, exts)
        }
        None => (
            None,
            TransformRootData {
                root: SiftTransformRoot {
                    magic: SIFT_TRANSFORM_ROOT_MAGIC,
                    version: SIFT_TRANSFORM_VERSION,
                    flags: 0,
                    next_seq: 1,
                    first_seq: 0,
                    last_seq: 0,
                    by_output_blk: BlockNo::INVALID.as_u32(),
                    by_sequence_blk: BlockNo::INVALID.as_u32(),
                    directory_gen: 0,
                },
                dir_hdr: SiftTransformDirHdr::default(),
                dir: Vec::new(),
                out_idx: Vec::new(),
            },
            Vec::new(),
        ),
    };

    for draft in drafts {
        let seq = root_data.root.next_seq.max(1);
        root_data.root.next_seq = seq + 1;
        if root_data.root.first_seq == 0 {
            root_data.root.first_seq = seq;
        }
        root_data.root.last_seq = seq;

        let ev_wire = draft.to_event_wire(seq, manifest_before, manifest_after);
        let ev_bytes = ev_wire.encode()?;
        let mut secs = vec![
            SecInput::new(SiftSectionTag::SecTransformEvent, ev_bytes)
                .with_flags(SIFT_SEC_FLAG_REQUIRED),
        ];
        if !draft.corrs.is_empty() {
            let corr_bytes = encode_trmc(&draft.corrs, &draft.corr_payload, draft.fold_overflow)?;
            let cflags = if (draft.flags & SIFT_XFORM_F_COMPLETE_CORR) != 0 {
                SIFT_SEC_FLAG_REQUIRED
            } else {
                0
            };
            secs.push(
                SecInput::new(SiftSectionTag::SecTransformCorrections, corr_bytes)
                    .with_flags(cflags),
            );
        }
        let ev_gen = engine.new_gen(1)?;
        let ev_ref = write_lineage_part(engine, ev_gen, draft.outs.len() as u64, secs, horizons)?;

        let dir_idx = root_data.dir.len() as u32;
        root_data.dir.push(SiftTransformDirEntry {
            seq,
            event_gen: ev_gen,
            header_blk: ev_ref.header_blk,
            flags: u32::from(draft.flags),
            manifest_after,
        });
        for (dst_idx, op) in draft.outs.iter().enumerate() {
            root_data.out_idx.push(SiftTransformOutEntry {
                out_gen: op.generation,
                dir_idx,
                dst_idx: dst_idx as u32,
            });
        }
    }

    root_data.out_idx.sort_by(|a, b| {
        a.out_gen
            .cmp(&b.out_gen)
            .then_with(|| a.dir_idx.cmp(&b.dir_idx))
    });
    root_data.dir_hdr.ndir = root_data.dir.len() as u32;
    root_data.dir_hdr.nout_idx = root_data.out_idx.len() as u32;
    let root_gen = engine.new_gen(1)?;
    root_data.root.directory_gen = root_gen;

    let root_bytes = root_data.encode()?;
    let root_secs = vec![
        SecInput::new(SiftSectionTag::SecTransformEvent, root_bytes)
            .with_flags(SIFT_SEC_FLAG_REQUIRED),
    ];
    let new_ref = write_lineage_part(
        engine,
        root_gen,
        root_data.dir.len() as u64,
        root_secs,
        horizons,
    )?;

    let batch = sift_f2_manifest::PartEditBatch {
        update_scopes: vec![new_ref],
        expect_scopes: old_ref.map(|r| vec![r]),
        release_extents: old_root_extents,
        ..Default::default()
    };
    let cres = engine.commit_batch(&batch, horizons)?;
    if !cres.scope_applied {
        return Err(SiftError::Serialization {
            msg: "concurrent TransformRoot CAS conflict".to_owned(),
        });
    }
    Ok((new_ref, root_data))
}

/// Verifies every event in the relation's durable `TransformLog` (`sift_transform_verify`).
pub fn verify_transform_log<H: Host + PartHost, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
) -> Result<usize, SiftError> {
    let Some((_, root)) = read_transform_root(engine)? else {
        return Ok(0);
    };
    for e in &root.dir {
        let _ = read_transform_event(engine.host(), engine.rel(), e, true)?;
    }
    Ok(root.dir.len())
}

/// Prunes obsolete events from the `TransformLog` whose outputs are no longer needed by
/// `named_gens`, `min_preagg_version`, or `min_corr_ack_seq`, retiring pruned event parts
/// and the superseded root part to FSM quarantine (`sift_transform_prune`).
pub fn prune_transform_log<H: Host + PartHost, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
    named_gens: &mut HashSet<u64>,
    min_preagg_version: u64,
    min_corr_ack_seq: u64,
    horizons: &FsmHorizons,
) -> Result<usize, SiftError> {
    let Some((old_ref, rv)) = read_transform_root(engine)? else {
        return Ok(0);
    };
    if rv.dir.is_empty() {
        return Ok(0);
    }

    let mut keep = vec![false; rv.dir.len()];
    let mut nkeep = 0usize;
    let mut retired_seq = rv.dir_hdr.retired_seq;

    for (i, de) in rv.dir.iter().enumerate() {
        if (min_preagg_version != u64::MAX && de.manifest_after > min_preagg_version)
            || (min_corr_ack_seq != u64::MAX && de.seq > min_corr_ack_seq)
        {
            keep[i] = true;
            nkeep += 1;
            continue;
        }
        if named_gens.is_empty() {
            if BlockNo::new(de.header_blk).is_valid() && de.seq > retired_seq {
                retired_seq = de.seq;
            }
            continue;
        }
        if let Ok(decoded) = read_transform_event(engine.host(), engine.rel(), de, false) {
            if decoded
                .event
                .srcs
                .iter()
                .any(|s| named_gens.contains(&s.generation))
            {
                keep[i] = true;
                nkeep += 1;
                for o in &decoded.event.outs {
                    named_gens.insert(o.generation);
                }
            } else if de.seq > retired_seq {
                retired_seq = de.seq;
            }
        }
    }

    let pruned = rv.dir.len() - nkeep;
    if pruned == 0 {
        return Ok(0);
    }

    let mut release_extents: Vec<ExtentRange> = Vec::new();
    let old_root_part = open_part(
        engine.host(),
        engine.rel(),
        old_ref.header_blk,
        old_ref.meta_gen,
        0,
    )?;
    release_extents.extend(part_owned_ranges(&old_root_part)?);
    for (i, de) in rv.dir.iter().enumerate() {
        if !keep[i] && BlockNo::new(de.header_blk).is_valid() {
            let ep = open_part(engine.host(), engine.rel(), de.header_blk, de.event_gen, 0)?;
            release_extents.extend(part_owned_ranges(&ep)?);
        }
    }

    let new_ref = if nkeep > 0 {
        let mut old_to_new = vec![0u32; rv.dir.len()];
        let mut kdir = Vec::with_capacity(nkeep);
        for (i, de) in rv.dir.iter().enumerate() {
            if keep[i] {
                old_to_new[i] = kdir.len() as u32;
                kdir.push(*de);
            }
        }
        let mut kout = Vec::new();
        for oe in &rv.out_idx {
            if keep[oe.dir_idx as usize] {
                kout.push(SiftTransformOutEntry {
                    out_gen: oe.out_gen,
                    dir_idx: old_to_new[oe.dir_idx as usize],
                    dst_idx: oe.dst_idx,
                });
            }
        }
        let new_gen = engine.new_gen(1)?;
        let new_root = TransformRootData {
            root: SiftTransformRoot {
                magic: SIFT_TRANSFORM_ROOT_MAGIC,
                version: SIFT_TRANSFORM_VERSION,
                flags: rv.root.flags,
                next_seq: rv.root.next_seq,
                first_seq: kdir.first().map_or(0, |d| d.seq),
                last_seq: kdir.last().map_or(0, |d| d.seq),
                by_output_blk: BlockNo::INVALID.as_u32(),
                by_sequence_blk: BlockNo::INVALID.as_u32(),
                directory_gen: new_gen,
            },
            dir_hdr: SiftTransformDirHdr {
                ndir: kdir.len() as u32,
                nout_idx: kout.len() as u32,
                retired_seq,
            },
            dir: kdir,
            out_idx: kout,
        };
        let bytes = new_root.encode()?;
        let secs = vec![
            SecInput::new(SiftSectionTag::SecTransformEvent, bytes)
                .with_flags(SIFT_SEC_FLAG_REQUIRED),
        ];
        write_lineage_part(engine, new_gen, new_root.dir.len() as u64, secs, horizons)?
    } else {
        SiftManifestScopeRef {
            header_blk: BlockNo::INVALID.as_u32(),
            scope_ord: SIFT_SCOPE_LINEAGE_ORD,
            flags: SIFT_SCOPEREF_LINEAGE,
            pad: 0,
            meta_gen: 0,
        }
    };

    let batch = sift_f2_manifest::PartEditBatch {
        update_scopes: vec![new_ref],
        expect_scopes: Some(vec![old_ref]),
        release_extents,
        ..Default::default()
    };
    engine.commit_batch(&batch, horizons)?;
    Ok(pruned)
}

/// Collects all blocks owned by the `TransformRoot` part plus all event parts referenced by it.
pub fn collect_transform_log_blocks<H: PartHost>(
    host: &H,
    rel: RelHandle,
    root_ref: &SiftManifestScopeRef,
) -> Result<Vec<ExtentRange>, SiftError> {
    let mut out = Vec::new();
    let root_part = open_part(host, rel, root_ref.header_blk, root_ref.meta_gen, 0)?;
    out.extend(part_owned_ranges(&root_part)?);
    if let Some(raw) =
        root_part.read_section(host, rel, SiftSectionTag::SecTransformEvent as u16)?
    {
        let rd = TransformRootData::decode(&raw)?;
        for de in &rd.dir {
            if BlockNo::new(de.header_blk).is_valid() {
                let ep = open_part(host, rel, de.header_blk, de.event_gen, 0)?;
                out.extend(part_owned_ranges(&ep)?);
            }
        }
    }
    Ok(out)
}
