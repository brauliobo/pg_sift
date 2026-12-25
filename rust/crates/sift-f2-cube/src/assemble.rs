//! Scope summary object emitter, reader, and incremental refresh assembler
//! matching `src/col/f2/cube/{object.c,emit.c,assemble.c}` and commits
//! `820e929caa` & `7db70655d5`.
//!
//! Combines:
//! - `SCM6` trailer + section directory using [`sift_f2_wire::tags::SiftSectionTag`].
//! - Type-safe [`TopKSection`] (never wraps [`crate::ring_io::TopKBlocks`] in a flat
//!   `SecCursor`, and patches via [`topk_append_blocks`]).
//! - [`OptWriters`] seeding strictly below 50% dirty keys (`should_seed_opt_writers`).

use sift_f2_wire::tags::SiftSectionTag;
use sift_host::{Host, SiftError};

use crate::builder::BuiltKeySummary;
use crate::le;
use crate::native_v3::{ScopeKeyPartEntry, V3KeyPartRoute, V3ScopeInfo};
use crate::opt_stream::{
    OptStreamReader, OptStreamSources, OptWriters, SIFT_OPT_STREAM_MAGIC_DSET,
    SIFT_OPT_STREAM_MAGIC_GROUP, should_seed_opt_writers,
};
use crate::ring_io::{
    TopKSection, can_append_topk, open_topk_section, topk_append_blocks, write_topk_section,
};
use crate::shape::{
    SIFT_L2_PART_LOCAL, SIFT_SCOPE_META_MAGIC, SIFT_SCOPE_META_VER, SiftScopeCubeAcc,
    SiftScopeNeedMask,
};
use crate::wire::{
    SEC_ENTRY_SIZE, SiftScopeSecEntry, SiftScopeTrailer, TRAILER_SIZE, decode_cube_ext,
    encode_cube_ex,
};

/// Key directory entry inside the emitted scope object (`L2` index).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeKeyDirEntry {
    pub scope_key: i64,
    pub all_cube_off: u64,
    pub all_cube_len: u32,
    pub topk_off: u64,
    pub topk_count: u16,
    pub topk_bytes: u32,
    /// Per-key L2 flags (`SIFT_L2_PART_LOCAL`, etc.).
    pub l2_flags: u32,
    /// Owning partition id when single-partition (`0` when multi-part / unknown).
    pub single_part_id: u64,
}

const KEY_DIR_ENTRY_SIZE: usize = 44;

impl ScopeKeyDirEntry {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.scope_key.to_le_bytes());
        out.extend_from_slice(&self.all_cube_off.to_le_bytes());
        out.extend_from_slice(&self.all_cube_len.to_le_bytes());
        out.extend_from_slice(&self.topk_off.to_le_bytes());
        out.extend_from_slice(&self.topk_count.to_le_bytes());
        out.extend_from_slice(&(self.topk_bytes as u16).to_le_bytes());
        out.extend_from_slice(&self.l2_flags.to_le_bytes());
        out.extend_from_slice(&self.single_part_id.to_le_bytes());
    }

    fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < KEY_DIR_ENTRY_SIZE {
            return Err(SiftError::corrupt_data("truncated ScopeKeyDirEntry"));
        }
        Ok(Self {
            scope_key: le::i64_at(bytes, 0),
            all_cube_off: le::u64_at(bytes, 8),
            all_cube_len: le::u32_at(bytes, 16),
            topk_off: le::u64_at(bytes, 20),
            topk_count: le::u16_at(bytes, 28),
            topk_bytes: u32::from(le::u16_at(bytes, 30)),
            l2_flags: le::u32_at(bytes, 32),
            single_part_id: le::u64_at(bytes, 36),
        })
    }
}

/// Per-key Format 2.3–2.5 native v3 metadata passed to [`emit_scope_object_v3`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeKeyV3Meta {
    pub l2_flags: u32,
    pub single_part_id: u64,
}

/// Optional Format 2.3–2.5 native v3 and L0 sections passed to [`emit_scope_object_v3`].
#[derive(Copy, Clone, Debug, Default)]
pub struct EmitScopeV3Sections<'a> {
    pub key_meta: &'a [ScopeKeyV3Meta],
    pub key_part_route: Option<&'a [u8]>,
    pub part_cubes: Option<&'a [u8]>,
    pub meta_flags: u32,
    pub l0_bytes: Option<&'a [u8]>,
    pub nl0_slices: u32,
}

/// Options controlling scope object emission (`emit_scope_object`).
#[derive(Copy, Clone, Debug, Default)]
pub struct EmitScopeOptions {
    pub opt_stream_v2: bool,
    pub use_opt_streams: bool,
    pub topk_wide: bool,
}

/// Emits a self-contained Format 2.5 scope summary byte image with `SCM6` trailer,
/// `SEC_SCOPE_HDR`, `SEC_SCOPE_L2`, `SEC_SCOPE_TOPK`, optional `OptStream` v1/v2
/// (`SEC_SCOPE_DSET_STREAMS`, `SEC_SCOPE_LAZY_GROUPS`, `SEC_SCOPE_OPT_DIR`),
/// optional `SEC_SCOPE_LIST_CUBE`, and optional `SEC_SCOPE_ENTITY_MONTH`.
pub fn emit_scope_object(
    keys: &[BuiltKeySummary],
    opts: EmitScopeOptions,
    list_cube: Option<&[u8]>,
    entity_month: Option<&[u8]>,
    host: Option<&dyn Host>,
) -> Result<Vec<u8>, SiftError> {
    emit_scope_object_v3(keys, opts, list_cube, entity_month, None, host)
}

/// Emits a Format 2.5 scope summary byte image with optional native v3 partition
/// cube sections (`SEC_SCOPE_KEY_PART_ROUTE`, `SEC_SCOPE_PART_CUBES`) and L0 slices.
pub fn emit_scope_object_v3(
    keys: &[BuiltKeySummary],
    opts: EmitScopeOptions,
    list_cube: Option<&[u8]>,
    entity_month: Option<&[u8]>,
    v3: Option<&EmitScopeV3Sections<'_>>,
    host: Option<&dyn Host>,
) -> Result<Vec<u8>, SiftError> {
    let mut out = Vec::new();
    let mut dir: Vec<SiftScopeSecEntry> = Vec::new();

    let mut opt_writers = if opts.use_opt_streams {
        Some(OptWriters::new(4 * 1024 * 1024, None, opts.opt_stream_v2))
    } else {
        None
    };

    // 1. SEC_SCOPE_L2: key all_cubes + trailing key directory table.
    let l2_start = out.len() as u64;
    let mut kdir = Vec::with_capacity(keys.len());
    for (idx, k) in keys.iter().enumerate() {
        let rel_off = out.len() as u64 - l2_start;
        let before = out.len();
        encode_cube_ex(&k.all_cube, opt_writers.as_mut(), 128, host, &mut out)?;
        let len = (out.len() - before) as u32;
        let km = v3
            .and_then(|s| s.key_meta.get(idx).copied())
            .unwrap_or_default();
        kdir.push(ScopeKeyDirEntry {
            scope_key: k.scope_key,
            all_cube_off: rel_off,
            all_cube_len: len,
            topk_off: 0,
            topk_count: k.topk_count,
            topk_bytes: k.topk_ring_bytes.len() as u32,
            l2_flags: km.l2_flags,
            single_part_id: km.single_part_id,
        });
    }

    // 2. SEC_SCOPE_TOPK: flat (<= 256 keys) or 256-key KeyBlocked (> 256 keys).
    let ring_vecs: Vec<Vec<u8>> = keys.iter().map(|k| k.topk_ring_bytes.clone()).collect();
    let encoded_topk = write_topk_section(&ring_vecs, host);
    for (entry, &toff) in kdir.iter_mut().zip(&encoded_topk.key_offsets) {
        entry.topk_off = toff;
    }

    // Append key directory footer to SEC_SCOPE_L2 before closing L2 section.
    let kdir_rel = out.len() as u64 - l2_start;
    for ke in &kdir {
        ke.encode(&mut out);
    }
    out.extend_from_slice(&(keys.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&kdir_rel.to_le_bytes());
    push_sec(
        &mut dir,
        SiftSectionTag::SecScopeL2 as u16,
        0,
        l2_start,
        out.len() as u64 - l2_start,
    );

    // Emit SEC_SCOPE_TOPK.
    pad8(&mut out);
    let topk_start = out.len() as u64;
    out.extend_from_slice(&encoded_topk.bytes);
    push_sec(
        &mut dir,
        SiftSectionTag::SecScopeTopk as u16,
        encoded_topk.flags,
        topk_start,
        encoded_topk.bytes.len() as u64,
    );

    // 3. Optional Format 2.5 list_cube, native v3 sections, L0 slices, and entity_month
    //    (emitted before OptStreams so ChunkTree packs them in hot/EM streams with zero gaps).
    let optional_secs: [(u16, Option<&[u8]>); 5] = [
        (SiftSectionTag::SecScopeListCube as u16, list_cube),
        (
            SiftSectionTag::SecScopeKeyPartRoute as u16,
            v3.and_then(|s| s.key_part_route),
        ),
        (
            SiftSectionTag::SecScopePartCubes as u16,
            v3.and_then(|s| s.part_cubes),
        ),
        (
            SiftSectionTag::SecScopeL0Slice as u16,
            v3.and_then(|s| s.l0_bytes),
        ),
        (0x040F, entity_month),
    ];
    for (tag, data_opt) in optional_secs {
        if let Some(data) = data_opt {
            emit_opt_sec(&mut out, &mut dir, tag, data);
        }
    }

    // 4. OptStreams (v1 or v2), immediately preceding SEC_SCOPE_HDR.
    if let Some(mut ow) = opt_writers {
        if opts.opt_stream_v2 {
            let v2 = ow.emit_v2(host)?;
            emit_opt_sec(
                &mut out,
                &mut dir,
                SiftSectionTag::SecScopeDsetStreams as u16,
                &v2.dset_payload,
            );
            emit_opt_sec(
                &mut out,
                &mut dir,
                SiftSectionTag::SecScopeLazyGroups as u16,
                &v2.group_payload,
            );
            emit_opt_sec(
                &mut out,
                &mut dir,
                SiftSectionTag::SecScopeOptDir as u16,
                &v2.opt_dir,
            );
        } else {
            let dset_v1 = ow.dset.emit_v1(host)?;
            let grp_v1 = ow.group.emit_v1(host)?;
            emit_opt_sec(
                &mut out,
                &mut dir,
                SiftSectionTag::SecScopeDsetStreams as u16,
                &dset_v1,
            );
            emit_opt_sec(
                &mut out,
                &mut dir,
                SiftSectionTag::SecScopeLazyGroups as u16,
                &grp_v1,
            );
        }
    }

    // 5. SEC_SCOPE_HDR (20 B header: magic, version, topk_wide, nkeys, meta_flags, nl0_slices).
    emit_scope_hdr(
        &mut out,
        &mut dir,
        opts.topk_wide,
        keys.len() as u32,
        v3.map_or(0, |s| s.meta_flags),
        v3.map_or(0, |s| s.nl0_slices),
    );

    // 6. Section directory + SCM6 trailer.
    pad8(&mut out);
    let dir_off = out.len() as u64;
    for e in &dir {
        e.encode(&mut out);
    }
    let trailer = SiftScopeTrailer {
        magic: SIFT_SCOPE_META_MAGIC,
        nsec: dir.len() as u32,
        dir_off,
    };
    trailer.encode(&mut out);
    Ok(out)
}

/// Opened scope summary object with type-safe [`TopKSection`], unified v1/v2 `OptStream`,
/// optional native v3 partition cubes (`SEC_SCOPE_KEY_PART_ROUTE` + `SEC_SCOPE_PART_CUBES`),
/// and optional inherited L0 slice metadata.
#[derive(Debug)]
pub struct ScopeObject {
    bytes: Vec<u8>,
    pub nkeys: usize,
    pub topk_wide: bool,
    pub meta_flags: u32,
    pub nl0_slices: u32,
    pub l0_bytes: Vec<u8>,
    pub sections: Vec<SiftScopeSecEntry>,
    pub key_dir: Vec<ScopeKeyDirEntry>,
    pub topk: TopKSection,
    pub v3_route: Option<V3KeyPartRoute>,
}

impl ScopeObject {
    pub fn open(bytes: Vec<u8>, host: Option<&dyn Host>) -> Result<Self, SiftError> {
        if bytes.len() < TRAILER_SIZE {
            return Err(SiftError::corrupt_data("truncated scope object trailer"));
        }
        let trailer = SiftScopeTrailer::decode(&bytes[bytes.len() - TRAILER_SIZE..])?;
        if trailer.magic != SIFT_SCOPE_META_MAGIC {
            return Err(SiftError::corrupt_data("invalid scope object magic"));
        }
        let dir_bytes = (trailer.nsec as usize) * SEC_ENTRY_SIZE;
        let dir_off = trailer.dir_off as usize;
        if dir_off + dir_bytes + TRAILER_SIZE != bytes.len() {
            return Err(SiftError::corrupt_data(
                "scope object directory offset mismatch",
            ));
        }
        let mut sections = Vec::with_capacity(trailer.nsec as usize);
        for i in 0..trailer.nsec as usize {
            let e = SiftScopeSecEntry::decode(
                &bytes[dir_off + i * SEC_ENTRY_SIZE..dir_off + (i + 1) * SEC_ENTRY_SIZE],
            )?;
            if (e.off + e.len) as usize > dir_off {
                return Err(SiftError::corrupt_data(
                    "scope section exceeds directory offset",
                ));
            }
            sections.push(e);
        }
        let hdr_sec = find_sec(&sections, SiftSectionTag::SecScopeHdr as u16)
            .ok_or_else(|| SiftError::corrupt_data("missing SEC_SCOPE_HDR"))?;
        let hdr_slice = &bytes[hdr_sec.off as usize..(hdr_sec.off + hdr_sec.len) as usize];
        if hdr_slice.len() < 16 || le::u32_at(hdr_slice, 0) != SIFT_SCOPE_META_MAGIC {
            return Err(SiftError::corrupt_data("invalid SEC_SCOPE_HDR"));
        }
        let topk_wide = le::u16_at(hdr_slice, 6) != 0;
        let nkeys = le::u32_at(hdr_slice, 8) as usize;
        let meta_flags = le::u32_at(hdr_slice, 12);
        let nl0_slices = if hdr_slice.len() >= 20 {
            le::u32_at(hdr_slice, 16)
        } else {
            0
        };

        let l2_sec = find_sec(&sections, SiftSectionTag::SecScopeL2 as u16)
            .ok_or_else(|| SiftError::corrupt_data("missing SEC_SCOPE_L2"))?;
        let l2_slice = &bytes[l2_sec.off as usize..(l2_sec.off + l2_sec.len) as usize];
        if l2_slice.len() < 16 {
            return Err(SiftError::corrupt_data("truncated SEC_SCOPE_L2 footer"));
        }
        let l2_nkeys = le::u32_at(l2_slice, l2_slice.len() - 16) as usize;
        let kdir_rel = le::u64_at(l2_slice, l2_slice.len() - 8) as usize;
        if l2_nkeys != nkeys || kdir_rel + nkeys * KEY_DIR_ENTRY_SIZE + 16 != l2_slice.len() {
            return Err(SiftError::corrupt_data(
                "SEC_SCOPE_L2 key directory mismatch",
            ));
        }
        let mut key_dir = Vec::with_capacity(nkeys);
        for i in 0..nkeys {
            let at = kdir_rel + i * KEY_DIR_ENTRY_SIZE;
            key_dir.push(ScopeKeyDirEntry::decode(
                &l2_slice[at..at + KEY_DIR_ENTRY_SIZE],
            )?);
        }

        let topk_sec = find_sec(&sections, SiftSectionTag::SecScopeTopk as u16)
            .ok_or_else(|| SiftError::corrupt_data("missing SEC_SCOPE_TOPK"))?;
        let topk_bytes =
            bytes[topk_sec.off as usize..(topk_sec.off + topk_sec.len) as usize].to_vec();
        let topk = open_topk_section(topk_bytes, topk_sec.flags, nkeys, 1, host)?;

        let route_sec = find_sec(&sections, SiftSectionTag::SecScopeKeyPartRoute as u16);
        let cubes_sec = find_sec(&sections, SiftSectionTag::SecScopePartCubes as u16);
        let v3_route = match (route_sec, cubes_sec) {
            (Some(rs), Some(cs)) => Some(V3KeyPartRoute::open(
                &bytes[rs.off as usize..(rs.off + rs.len) as usize],
                &bytes[cs.off as usize..(cs.off + cs.len) as usize],
            )?),
            (Some(_), None) => {
                return Err(SiftError::corrupt_data(
                    "SEC_SCOPE_KEY_PART_ROUTE present without SEC_SCOPE_PART_CUBES",
                ));
            }
            _ => None,
        };
        let l0_bytes = find_sec(&sections, SiftSectionTag::SecScopeL0Slice as u16)
            .map(|e| bytes[e.off as usize..(e.off + e.len) as usize].to_vec())
            .unwrap_or_default();

        Ok(Self {
            bytes,
            nkeys,
            topk_wide,
            meta_flags,
            nl0_slices,
            l0_bytes,
            sections,
            key_dir,
            topk,
            v3_route,
        })
    }

    /// Binary-searches `key_dir` by `scope_key` (`sift_scope_l2_find_ord`).
    pub fn find_key(&self, scope_key: i64) -> Option<usize> {
        self.key_dir
            .binary_search_by_key(&scope_key, |e| e.scope_key)
            .ok()
    }

    /// Returns the native v3 partition-cube route entries for `key_ord`.
    pub fn v3_key_part_span(&self, key_ord: usize) -> &[ScopeKeyPartEntry] {
        self.v3_route
            .as_ref()
            .map_or(&[], |r| r.key_span(key_ord as u32))
    }

    /// Diagnostic v3 routing summary matching `sift._test_f2_scope_v3_info`.
    pub fn v3_info(&self) -> V3ScopeInfo {
        let part_local_keys = self
            .key_dir
            .iter()
            .filter(|e| (e.l2_flags & SIFT_L2_PART_LOCAL) != 0)
            .count();
        let key_route_bytes = self
            .section_slice(SiftSectionTag::SecScopeKeyPartRoute as u16)
            .map_or(0, <[u8]>::len);
        let part_cubes_bytes = self
            .section_slice(SiftSectionTag::SecScopePartCubes as u16)
            .map_or(0, <[u8]>::len);
        let nentries = self.v3_route.as_ref().map_or(0, |r| r.entries.len());
        V3ScopeInfo {
            part_local_keys,
            key_route_bytes,
            part_cubes_bytes,
            nentries,
        }
    }

    /// Inherits base L0 slices onto a `delta_overlay` that has no L0 section of its own
    /// (`sift_scope_dj_open` in `src/col/f2/scope/delta_journal.c`).
    pub fn inherit_l0_from_base(&mut self, base: &Self) {
        if self.l0_bytes.is_empty() && !base.l0_bytes.is_empty() {
            self.l0_bytes = base.l0_bytes.clone();
            self.nl0_slices = base.nl0_slices;
        }
    }

    pub fn section_slice(&self, tag: u16) -> Option<&[u8]> {
        find_sec(&self.sections, tag).map(|e| &self.bytes[e.off as usize..(e.off + e.len) as usize])
    }

    pub fn read_key_cube(
        &self,
        key_idx: usize,
        need: SiftScopeNeedMask,
        host: Option<&dyn Host>,
    ) -> Result<SiftScopeCubeAcc, SiftError> {
        let ke = self
            .key_dir
            .get(key_idx)
            .copied()
            .ok_or_else(|| SiftError::corrupt_data("key_idx out of range"))?;
        let l2 = self
            .section_slice(SiftSectionTag::SecScopeL2 as u16)
            .ok_or_else(|| SiftError::corrupt_data("missing SEC_SCOPE_L2"))?;
        let cbytes =
            &l2[ke.all_cube_off as usize..(ke.all_cube_off as usize + ke.all_cube_len as usize)];
        let dset_sec = self.section_slice(SiftSectionTag::SecScopeDsetStreams as u16);
        let group_sec = self.section_slice(SiftSectionTag::SecScopeLazyGroups as u16);
        let opt_dir = self.section_slice(SiftSectionTag::SecScopeOptDir as u16);

        let mut sources = OptStreamSources {
            dset: match (dset_sec, opt_dir) {
                (Some(p), Some(d)) if !p.is_empty() && !d.is_empty() => Some(
                    OptStreamReader::open_v2(p, d, SIFT_OPT_STREAM_MAGIC_DSET, None)?,
                ),
                (Some(p), _) if !p.is_empty() => {
                    Some(OptStreamReader::open_v1(p, SIFT_OPT_STREAM_MAGIC_DSET)?)
                }
                _ => None,
            },
            group: match (group_sec, opt_dir) {
                (Some(p), Some(d)) if !p.is_empty() && !d.is_empty() => Some(
                    OptStreamReader::open_v2(p, d, SIFT_OPT_STREAM_MAGIC_GROUP, None)?,
                ),
                (Some(p), _) if !p.is_empty() => {
                    Some(OptStreamReader::open_v1(p, SIFT_OPT_STREAM_MAGIC_GROUP)?)
                }
                _ => None,
            },
        };
        let has_opt = sources.dset.is_some() || sources.group.is_some();
        decode_cube_ext(
            cbytes,
            need,
            if has_opt { Some(&mut sources) } else { None },
            host,
        )
    }

    pub fn read_key_topk_raw(
        &mut self,
        key_idx: usize,
        host: Option<&dyn Host>,
    ) -> Result<Vec<u8>, SiftError> {
        let ke = self
            .key_dir
            .get(key_idx)
            .copied()
            .ok_or_else(|| SiftError::corrupt_data("key_idx out of range"))?;
        let mut buf = vec![0u8; ke.topk_bytes as usize];
        self.topk.read_ring_at(ke.topk_off, &mut buf, host)?;
        Ok(buf)
    }
}

/// Outcome of an incremental refresh decision (`7db70655d5` + `820e929caa`).
#[derive(Clone, Debug)]
pub struct RefreshPatchResult {
    pub opt_writers_seeded: bool,
    pub topk_section: TopKSection,
    pub topk_flags: u16,
    pub patch_delta_off: u64,
}

/// Performs a multi-block-safe `SEC_SCOPE_TOPK` refresh/patch and evaluates the
/// `< 50%` dirty-key opt-writer seeding rule (`7db70655d5` + `820e929caa`).
pub fn refresh_patch_topk(
    old: &mut ScopeObject,
    patch: &mut ScopeObject,
    dirty_keys: usize,
    host: Option<&dyn Host>,
) -> Result<RefreshPatchResult, SiftError> {
    let opt_writers_seeded = should_seed_opt_writers(dirty_keys, old.nkeys);
    let pat_len = patch.topk.total_raw_len();
    if !can_append_topk(&old.topk, pat_len) {
        return Err(SiftError::limit(
            "patch TopK bytes exceed last key-block capacity; full TopK rewrite required",
            "Trigger full SEC_SCOPE_TOPK rewrite.",
        ));
    }
    let (bytes, flags, delta) = topk_append_blocks(&mut old.topk, &mut patch.topk, host)?;
    let combined_section = open_topk_section(bytes, flags, old.nkeys, 1, host)?;
    Ok(RefreshPatchResult {
        opt_writers_seeded,
        topk_section: combined_section,
        topk_flags: flags,
        patch_delta_off: delta,
    })
}

fn find_sec(sections: &[SiftScopeSecEntry], tag: u16) -> Option<SiftScopeSecEntry> {
    sections.iter().copied().find(|e| e.tag == tag)
}

fn push_sec(dir: &mut Vec<SiftScopeSecEntry>, tag: u16, flags: u16, off: u64, len: u64) {
    dir.push(SiftScopeSecEntry {
        tag,
        flags,
        pad: 0,
        off,
        len,
    });
}

fn emit_scope_hdr(
    out: &mut Vec<u8>,
    dir: &mut Vec<SiftScopeSecEntry>,
    topk_wide: bool,
    nkeys: u32,
    meta_flags: u32,
    nl0_slices: u32,
) {
    let mut hdr = Vec::with_capacity(20);
    hdr.extend_from_slice(&SIFT_SCOPE_META_MAGIC.to_le_bytes());
    hdr.extend_from_slice(&SIFT_SCOPE_META_VER.to_le_bytes());
    hdr.extend_from_slice(&u16::from(topk_wide).to_le_bytes());
    hdr.extend_from_slice(&nkeys.to_le_bytes());
    hdr.extend_from_slice(&meta_flags.to_le_bytes());
    hdr.extend_from_slice(&nl0_slices.to_le_bytes());
    emit_opt_sec(out, dir, SiftSectionTag::SecScopeHdr as u16, &hdr);
}

fn emit_opt_sec(out: &mut Vec<u8>, dir: &mut Vec<SiftScopeSecEntry>, tag: u16, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    pad8(out);
    let start = out.len() as u64;
    out.extend_from_slice(data);
    push_sec(dir, tag, 0, start, data.len() as u64);
}

use sift_abi::align::pad8;
