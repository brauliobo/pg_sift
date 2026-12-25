//! Format 2.3–2.5 native v3 partition-local cubes (`SEC_SCOPE_KEY_PART_ROUTE`
//! `0x0422` `SKR3`, `SEC_SCOPE_PART_CUBES` `0x041D`), delta-journal emission,
//! and overlay-aware compaction matching `src/col/f2/cube/{native_v3.c,part_contrib.c,
//! part_contrib_codec.c,assemble.c,refresh.c}` and commit `fcd204eec3`.

use std::collections::{BTreeMap, BTreeSet};

use sift_host::{Host, SiftError};

use crate::assemble::{
    EmitScopeOptions, EmitScopeV3Sections, ScopeKeyDirEntry, ScopeKeyV3Meta, ScopeObject,
    emit_scope_object_v3,
};
use crate::builder::BuiltKeySummary;
use crate::dayblock::SiftScopeDayTable;
use crate::le;
use crate::shape::{
    SIFT_L2_PART_LOCAL, SIFT_SMETA_NATIVE_V3, SIFT_SMETA_PART_ALIGNED, SiftScopeCubeAcc,
    SiftScopeNeedMask, SiftScopeShape,
};
use crate::wire::{decode_cube, encode_cube};

pub const SIFT_SCOPE_KEY_ROUTE_MAGIC: u32 = 0x534B_5233; // "SKR3"
pub const SIFT_SCOPE_ROOT_V3_VER: u16 = 3;
pub const KEY_PART_ROUTE_HDR_SIZE: usize = 32;
pub const KEY_PART_ENTRY_SIZE: usize = 24;

/// Returns `true` when `shape` requires per-partition contribution cubes
/// (`sift_shape_needs_pcontrib` in `part_contrib.h`).
#[inline]
pub const fn shape_needs_pcontrib(shape: SiftScopeShape) -> bool {
    shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0
}

/// 32-byte header of `SEC_SCOPE_KEY_PART_ROUTE` (`ScopeKeyPartRouteHdr` in `record.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeKeyPartRouteHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nentries: u32,
    pub nkeys_routed: u32,
    pub entries_off: u64,
    pub payload_bytes: u64,
}

impl ScopeKeyPartRouteHdr {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.nentries.to_le_bytes());
        out.extend_from_slice(&self.nkeys_routed.to_le_bytes());
        out.extend_from_slice(&self.entries_off.to_le_bytes());
        out.extend_from_slice(&self.payload_bytes.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < KEY_PART_ROUTE_HDR_SIZE {
            return Err(SiftError::corrupt_data("truncated ScopeKeyPartRouteHdr"));
        }
        Ok(Self {
            magic: le::u32_at(bytes, 0),
            version: le::u16_at(bytes, 4),
            flags: le::u16_at(bytes, 6),
            nentries: le::u32_at(bytes, 8),
            nkeys_routed: le::u32_at(bytes, 12),
            entries_off: le::u64_at(bytes, 16),
            payload_bytes: le::u64_at(bytes, 24),
        })
    }

    pub fn validate(&self, route_len: usize, cubes_len: usize) -> Result<(), SiftError> {
        let expected_len = (self.entries_off as usize)
            .checked_add((self.nentries as usize).saturating_mul(KEY_PART_ENTRY_SIZE))
            .ok_or_else(|| SiftError::corrupt_data("ScopeKeyPartRouteHdr entry table overflow"))?;
        if self.magic != SIFT_SCOPE_KEY_ROUTE_MAGIC
            || self.version != SIFT_SCOPE_ROOT_V3_VER
            || self.entries_off != KEY_PART_ROUTE_HDR_SIZE as u64
            || expected_len != route_len
            || self.payload_bytes > cubes_len as u64
        {
            return Err(SiftError::corrupt_data("invalid ScopeKeyPartRouteHdr"));
        }
        Ok(())
    }
}

/// 24-byte routing entry in `SEC_SCOPE_KEY_PART_ROUTE` (`ScopeKeyPartEntry` in `record.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeKeyPartEntry {
    pub key_ord: u32,
    pub cube_len: u32,
    pub partition_id: u64,
    pub cube_off: u64,
}

impl ScopeKeyPartEntry {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.key_ord.to_le_bytes());
        out.extend_from_slice(&self.cube_len.to_le_bytes());
        out.extend_from_slice(&self.partition_id.to_le_bytes());
        out.extend_from_slice(&self.cube_off.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < KEY_PART_ENTRY_SIZE {
            return Err(SiftError::corrupt_data("truncated ScopeKeyPartEntry"));
        }
        Ok(Self {
            key_ord: le::u32_at(bytes, 0),
            cube_len: le::u32_at(bytes, 4),
            partition_id: le::u64_at(bytes, 8),
            cube_off: le::u64_at(bytes, 16),
        })
    }
}

/// Decoded `SEC_SCOPE_KEY_PART_ROUTE` + `SEC_SCOPE_PART_CUBES` pair.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct V3KeyPartRoute {
    pub hdr: ScopeKeyPartRouteHdr,
    pub entries: Vec<ScopeKeyPartEntry>,
    pub cubes_bytes: Vec<u8>,
}

impl V3KeyPartRoute {
    pub fn open(route_bytes: &[u8], cubes_bytes: &[u8]) -> Result<Self, SiftError> {
        let hdr = ScopeKeyPartRouteHdr::decode(route_bytes)?;
        hdr.validate(route_bytes.len(), cubes_bytes.len())?;
        let raw_table = &route_bytes[hdr.entries_off as usize..];
        let mut entries: Vec<ScopeKeyPartEntry> = Vec::with_capacity(hdr.nentries as usize);
        for chunk in raw_table.chunks_exact(KEY_PART_ENTRY_SIZE) {
            let e = ScopeKeyPartEntry::decode(chunk)?;
            let span_ok = (e.cube_off as usize)
                .checked_add(e.cube_len as usize)
                .is_some_and(|end| end <= cubes_bytes.len());
            if !span_ok {
                return Err(SiftError::corrupt_data(
                    "ScopeKeyPartEntry cube span exceeds SEC_SCOPE_PART_CUBES",
                ));
            }
            if let Some(prev) = entries.last()
                && (e.key_ord < prev.key_ord
                    || (e.key_ord == prev.key_ord && e.partition_id <= prev.partition_id))
            {
                return Err(SiftError::corrupt_data(
                    "SEC_SCOPE_KEY_PART_ROUTE entries out of order",
                ));
            }
            entries.push(e);
        }
        Ok(Self {
            hdr,
            entries,
            cubes_bytes: cubes_bytes.to_vec(),
        })
    }

    /// Binary-searches the contiguous entry range for `key_ord` (`sift_v3_route_key_range`).
    pub fn key_span(&self, key_ord: u32) -> &[ScopeKeyPartEntry] {
        let lo = self.entries.partition_point(|e| e.key_ord < key_ord);
        let hi = self.entries[lo..].partition_point(|e| e.key_ord == key_ord) + lo;
        &self.entries[lo..hi]
    }

    pub fn part_cube_bytes(&self, entry: &ScopeKeyPartEntry) -> Result<&[u8], SiftError> {
        let start = entry.cube_off as usize;
        let end = start
            .checked_add(entry.cube_len as usize)
            .ok_or_else(|| SiftError::corrupt_data("part cube span overflow"))?;
        self.cubes_bytes
            .get(start..end)
            .ok_or_else(|| SiftError::corrupt_data("part cube span out of bounds"))
    }

    pub fn read_part_cube(
        &self,
        entry: &ScopeKeyPartEntry,
        host: Option<&dyn Host>,
    ) -> Result<SiftScopeCubeAcc, SiftError> {
        let slice = self.part_cube_bytes(entry)?;
        decode_cube(slice, host)
    }
}

/// Diagnostic summary mirroring `sift._test_f2_scope_v3_info`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct V3ScopeInfo {
    pub part_local_keys: usize,
    pub key_route_bytes: usize,
    pub part_cubes_bytes: usize,
    pub nentries: usize,
}

/// Writer building `SEC_SCOPE_KEY_PART_ROUTE` (`SKR3`) and `SEC_SCOPE_PART_CUBES`
/// (`SiftPartContribWriter` in `src/col/f2/cube/part_contrib.c`).
#[derive(Clone, Debug, Default)]
pub struct PartContribWriter {
    entries: BTreeMap<(u32, u64), Vec<u8>>,
}

impl PartContribWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_bytes(&mut self, key_ord: u32, partition_id: u64, bytes: &[u8]) {
        self.entries.insert((key_ord, partition_id), bytes.to_vec());
    }

    pub fn add_cube(
        &mut self,
        key_ord: u32,
        partition_id: u64,
        cube: &SiftScopeCubeAcc,
        host: Option<&dyn Host>,
    ) -> Result<(), SiftError> {
        let mut buf = Vec::new();
        encode_cube(cube, host, &mut buf)?;
        self.entries.insert((key_ord, partition_id), buf);
        Ok(())
    }

    /// Copies partition cubes for `src_ord` from `src` into `dst_ord`, skipping any
    /// `partition_id` in `skip_parts` (`sift_pcw_copy_key_filtered`).
    pub fn copy_key_filtered(
        &mut self,
        dst_ord: u32,
        src: &ScopeObject,
        src_ord: usize,
        skip_parts: &[u64],
    ) -> Result<usize, SiftError> {
        let Some(route) = &src.v3_route else {
            return Ok(0);
        };
        let span = route.key_span(src_ord as u32);
        let mut copied = 0usize;
        for e in span {
            if skip_parts.contains(&e.partition_id) {
                continue;
            }
            let bytes = route.part_cube_bytes(e)?;
            self.add_bytes(dst_ord, e.partition_id, bytes);
            copied += 1;
        }
        Ok(copied)
    }

    /// Finalizes into `(SEC_SCOPE_KEY_PART_ROUTE, SEC_SCOPE_PART_CUBES)` byte vectors
    /// (`sift_v3_emit_part_cubes`).
    pub fn finish(&self) -> (Vec<u8>, Vec<u8>) {
        if self.entries.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut cubes = Vec::new();
        let mut route_entries = Vec::with_capacity(self.entries.len());
        let mut prev_key: Option<u32> = None;
        let mut nkeys_routed = 0u32;

        for (&(key_ord, partition_id), bytes) in &self.entries {
            if prev_key != Some(key_ord) {
                prev_key = Some(key_ord);
                nkeys_routed += 1;
            }
            let cube_off = cubes.len() as u64;
            cubes.extend_from_slice(bytes);
            route_entries.push(ScopeKeyPartEntry {
                key_ord,
                cube_len: bytes.len() as u32,
                partition_id,
                cube_off,
            });
        }

        let hdr = ScopeKeyPartRouteHdr {
            magic: SIFT_SCOPE_KEY_ROUTE_MAGIC,
            version: SIFT_SCOPE_ROOT_V3_VER,
            flags: 0,
            nentries: route_entries.len() as u32,
            nkeys_routed,
            entries_off: KEY_PART_ROUTE_HDR_SIZE as u64,
            payload_bytes: cubes.len() as u64,
        };
        let mut route =
            Vec::with_capacity(KEY_PART_ROUTE_HDR_SIZE + route_entries.len() * KEY_PART_ENTRY_SIZE);
        hdr.encode(&mut route);
        for e in &route_entries {
            e.encode(&mut route);
        }
        (route, cubes)
    }
}

/// Loads untouched (cold) partition contributions for `key_ord` from `old`, excluding
/// `dirty_parts` (`sift_pcontrib_load_cold` in `part_contrib_codec.c`).
///
/// Rejects any `SIFT_L2_PART_LOCAL` key whose route span is empty when `shape`
/// requires partition contributions (preventing silent corruption / missing partitions).
pub fn load_cold_part_cubes(
    old: &ScopeObject,
    key_ord: usize,
    dirty_parts: &[u64],
    shape: SiftScopeShape,
    host: Option<&dyn Host>,
) -> Result<Option<SiftScopeCubeAcc>, SiftError> {
    let ke = old
        .key_dir
        .get(key_ord)
        .copied()
        .ok_or_else(|| SiftError::corrupt_data("load_cold_part_cubes: key_ord out of range"))?;
    let span = old.v3_key_part_span(key_ord);
    if span.is_empty() {
        if (ke.l2_flags & SIFT_L2_PART_LOCAL) != 0 && shape_needs_pcontrib(shape) {
            return Err(SiftError::corrupt_data(
                "scope join L2 merge: damaged native v3 partition cubes",
            ));
        }
        if ke.single_part_id == 0 || dirty_parts.contains(&ke.single_part_id) {
            return Ok(None);
        }
        let cube = old.read_key_cube(key_ord, SiftScopeNeedMask::ALL, host)?;
        return Ok(Some(cube));
    }

    let route = old.v3_route.as_ref().ok_or_else(|| {
        SiftError::corrupt_data("scope join L2 merge: damaged native v3 partition cubes")
    })?;
    let mut kept: Option<SiftScopeCubeAcc> = None;
    for e in span {
        if dirty_parts.contains(&e.partition_id) {
            continue;
        }
        let pc = route.read_part_cube(e, host)?;
        match kept.as_mut() {
            Some(acc) => acc.merge_from(&pc)?,
            None => kept = Some(pc),
        }
    }
    Ok(kept)
}

/// Resolution of a key's prior state across `base` and optional `delta_overlay`
/// (`sift_plan_resolve_old` in `src/col/f2/cube/int.h`).
#[derive(Copy, Clone, Debug)]
pub struct ResolvedOldKey<'a> {
    pub meta: &'a ScopeObject,
    pub key_ord: usize,
    pub entry: ScopeKeyDirEntry,
    pub from_overlay: bool,
}

/// Resolves `scope_key` from `overlay` first (if present), else from `base`.
pub fn resolve_old_key<'a>(
    base: &'a ScopeObject,
    overlay: Option<&'a ScopeObject>,
    scope_key: i64,
) -> Option<ResolvedOldKey<'a>> {
    if let Some(ov) = overlay
        && let Some(ord) = ov.find_key(scope_key)
    {
        return Some(ResolvedOldKey {
            meta: ov,
            key_ord: ord,
            entry: ov.key_dir[ord],
            from_overlay: true,
        });
    }
    let ord = base.find_key(scope_key)?;
    Some(ResolvedOldKey {
        meta: base,
        key_ord: ord,
        entry: base.key_dir[ord],
        from_overlay: false,
    })
}

/// Per-key refresh delta describing rebuilt partitions and their fresh cubes.
#[derive(Clone, Debug)]
pub struct DirtyKeyUpdate {
    pub scope_key: i64,
    pub rebuilt_parts: Vec<u64>,
    pub fresh_part_cubes: BTreeMap<u64, SiftScopeCubeAcc>,
}

/// Eligibility controls for [`try_emit_delta_journal_object`] (`sift_refresh_try_delta_journal`).
#[derive(Copy, Clone, Debug)]
pub struct DeltaJournalEmitOptions {
    pub max_key_pct: u64,
    pub min_base_keys: usize,
    pub new_l0_slices: u32,
    pub fresh_l0_slices: u32,
    pub retired_gens: u32,
    pub has_part_owners: bool,
}

impl Default for DeltaJournalEmitOptions {
    fn default() -> Self {
        Self {
            max_key_pct: 15,
            min_base_keys: 32,
            new_l0_slices: 0,
            fresh_l0_slices: 0,
            retired_gens: 0,
            has_part_owners: true,
        }
    }
}

fn make_summary(scope_key: i64, all_cube: SiftScopeCubeAcc) -> BuiltKeySummary {
    BuiltKeySummary {
        scope_key,
        all_cube,
        months: BTreeMap::new(),
        days: SiftScopeDayTable::default(),
        l1_nodes: Vec::new(),
        topk_ring_bytes: Vec::new(),
        topk_count: 0,
        l2_from_l1: false,
    }
}

fn copy_untouched_key(
    src: &ScopeObject,
    src_ord: usize,
    out_ord: u32,
    pcw: &mut PartContribWriter,
    keys_out: &mut Vec<BuiltKeySummary>,
    meta_out: &mut Vec<ScopeKeyV3Meta>,
    host: Option<&dyn Host>,
) -> Result<(), SiftError> {
    let ke = src.key_dir[src_ord];
    let cube = src.read_key_cube(src_ord, SiftScopeNeedMask::ALL, host)?;
    pcw.copy_key_filtered(out_ord, src, src_ord, &[])?;
    keys_out.push(make_summary(ke.scope_key, cube));
    meta_out.push(ScopeKeyV3Meta {
        l2_flags: ke.l2_flags,
        single_part_id: ke.single_part_id,
    });
    Ok(())
}

fn apply_dirty_key_update(
    resolved: Option<ResolvedOldKey<'_>>,
    update: &DirtyKeyUpdate,
    shape: SiftScopeShape,
    out_ord: u32,
    pcw: &mut PartContribWriter,
    keys_out: &mut Vec<BuiltKeySummary>,
    meta_out: &mut Vec<ScopeKeyV3Meta>,
    host: Option<&dyn Host>,
) -> Result<bool, SiftError> {
    let mut part_ids = BTreeSet::new();
    let mut kept_parts: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut merged: Option<SiftScopeCubeAcc> = None;

    if let Some(old_ref) = resolved {
        if let Some(cold) = load_cold_part_cubes(
            old_ref.meta,
            old_ref.key_ord,
            &update.rebuilt_parts,
            shape,
            host,
        )? {
            merged = Some(cold);
        }
        let old_span = old_ref.meta.v3_key_part_span(old_ref.key_ord);
        if !old_span.is_empty() {
            let route = old_ref
                .meta
                .v3_route
                .as_ref()
                .ok_or_else(|| SiftError::corrupt_data("missing v3_route for routed key"))?;
            for e in old_span {
                if !update.rebuilt_parts.contains(&e.partition_id) {
                    part_ids.insert(e.partition_id);
                    kept_parts.push((e.partition_id, route.part_cube_bytes(e)?.to_vec()));
                }
            }
        } else if old_ref.entry.single_part_id != 0
            && !update.rebuilt_parts.contains(&old_ref.entry.single_part_id)
        {
            part_ids.insert(old_ref.entry.single_part_id);
            let old_cube =
                old_ref
                    .meta
                    .read_key_cube(old_ref.key_ord, SiftScopeNeedMask::ALL, host)?;
            let mut buf = Vec::new();
            encode_cube(&old_cube, host, &mut buf)?;
            kept_parts.push((old_ref.entry.single_part_id, buf));
        }
    }

    for (&pid, fcube) in &update.fresh_part_cubes {
        if fcube.row_count == 0 {
            continue;
        }
        part_ids.insert(pid);
        match merged.as_mut() {
            Some(acc) => acc.merge_from(fcube)?,
            None => merged = Some(fcube.clone()),
        }
    }

    let Some(all_cube) = merged.filter(|c| c.row_count > 0) else {
        return Ok(false);
    };

    let multi_part = part_ids.len() >= 2 && shape_needs_pcontrib(shape);
    let (l2_flags, single_part_id) = if multi_part {
        for (pid, bytes) in &kept_parts {
            pcw.add_bytes(out_ord, *pid, bytes);
        }
        for (&pid, fcube) in &update.fresh_part_cubes {
            if fcube.row_count > 0 {
                pcw.add_cube(out_ord, pid, fcube, host)?;
            }
        }
        (SIFT_L2_PART_LOCAL, 0)
    } else {
        let only_pid = part_ids.iter().next().copied().unwrap_or(0);
        (0, only_pid)
    };

    keys_out.push(make_summary(update.scope_key, all_cube));
    meta_out.push(ScopeKeyV3Meta {
        l2_flags,
        single_part_id,
    });
    Ok(true)
}

/// Attempts to emit a native v3 `SEC_SCOPE_DELTA_JOURNAL` object image carrying
/// `SEC_SCOPE_KEY_PART_ROUTE` and `SEC_SCOPE_PART_CUBES` (`sift_refresh_try_delta_journal`).
///
/// Returns `Ok(None)` when the update must fall back to full compaction (e.g.,
/// new L0 slices present, dirty key already in `overlay`, base too small, or
/// overlay + dirty keys exceed `max_key_pct` of base).
pub fn try_emit_delta_journal_object(
    base: &ScopeObject,
    overlay: Option<&ScopeObject>,
    updates: &[DirtyKeyUpdate],
    shape: SiftScopeShape,
    opts: DeltaJournalEmitOptions,
    host: Option<&dyn Host>,
) -> Result<Option<Vec<u8>>, SiftError> {
    let ov_nkeys = overlay.map_or(0, |o| o.nkeys);
    let max_keys = ((base.nkeys as u64) * opts.max_key_pct / 100) as usize;
    if !shape_needs_pcontrib(shape)
        || opts.retired_gens != 0
        || opts.new_l0_slices != 0
        || opts.fresh_l0_slices != 0
        || base.nkeys < opts.min_base_keys
        || updates.is_empty()
        || ov_nkeys + updates.len() > max_keys
    {
        return Ok(None);
    }

    let mut resolved_plans = Vec::with_capacity(updates.len());
    for (i, u) in updates.iter().enumerate() {
        if i > 0 && u.scope_key <= updates[i - 1].scope_key {
            return Ok(None);
        }
        let Some(res) = resolve_old_key(base, overlay, u.scope_key) else {
            return Ok(None);
        };
        if res.from_overlay {
            return Ok(None);
        }
        resolved_plans.push(res);
    }

    let mut keys_out = Vec::with_capacity(ov_nkeys + updates.len());
    let mut meta_out = Vec::with_capacity(ov_nkeys + updates.len());
    let mut pcw = PartContribWriter::new();
    let mut ovi = 0usize;
    let mut ip = 0usize;

    while ovi < ov_nkeys || ip < updates.len() {
        let ov_key = overlay
            .filter(|_| ovi < ov_nkeys)
            .map(|o| o.key_dir[ovi].scope_key);
        let up_key = updates.get(ip).map(|u| u.scope_key);

        if let (Some(ov), Some(ok)) = (overlay, ov_key)
            && up_key.is_none_or(|uk| ok < uk)
        {
            let out_ord = keys_out.len() as u32;
            copy_untouched_key(
                ov,
                ovi,
                out_ord,
                &mut pcw,
                &mut keys_out,
                &mut meta_out,
                host,
            )?;
            ovi += 1;
        } else {
            let out_ord = keys_out.len() as u32;
            let _ = apply_dirty_key_update(
                Some(resolved_plans[ip]),
                &updates[ip],
                shape,
                out_ord,
                &mut pcw,
                &mut keys_out,
                &mut meta_out,
                host,
            )?;
            ip += 1;
        }
    }

    if keys_out.is_empty() {
        return Ok(None);
    }

    let (route_bytes, cubes_bytes) = pcw.finish();
    let mut meta_flags = base.meta_flags;
    if opts.has_part_owners {
        meta_flags |= SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3;
    } else {
        meta_flags &= !(SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3);
    }
    let v3 = EmitScopeV3Sections {
        key_meta: &meta_out,
        key_part_route: if opts.has_part_owners && !route_bytes.is_empty() {
            Some(&route_bytes)
        } else {
            None
        },
        part_cubes: if opts.has_part_owners && !cubes_bytes.is_empty() {
            Some(&cubes_bytes)
        } else {
            None
        },
        meta_flags,
        l0_bytes: None,
        nl0_slices: 0,
    };
    let bytes = emit_scope_object_v3(
        &keys_out,
        EmitScopeOptions {
            opt_stream_v2: false,
            use_opt_streams: false,
            topk_wide: base.topk_wide,
        },
        None,
        None,
        Some(&v3),
        host,
    )?;
    Ok(Some(bytes))
}

/// Compacts `base` + optional `overlay` + sorted `updates` into a new base
/// `ScopeObject` image (`sift_refresh_run` in `src/col/f2/cube/assemble.c`).
///
/// Guarantees:
/// 1. Untouched keys present in `overlay` copy both their L2 record AND their
///    native v3 partition cubes from `overlay` (not stale `base`).
/// 2. Dirty keys already present in `overlay` resolve (`from_overlay = true`),
///    load cold partition cubes, and join against `overlay` (preserving prior
///    delta-journal updates with zero lost rows).
pub fn compact_scope_with_overlay(
    base: &ScopeObject,
    overlay: Option<&ScopeObject>,
    updates: &[DirtyKeyUpdate],
    shape: SiftScopeShape,
    emit_opts: EmitScopeOptions,
    host: Option<&dyn Host>,
) -> Result<Vec<u8>, SiftError> {
    let mut all_keys = BTreeSet::new();
    for ke in &base.key_dir {
        all_keys.insert(ke.scope_key);
    }
    if let Some(ov) = overlay {
        for ke in &ov.key_dir {
            all_keys.insert(ke.scope_key);
        }
    }
    let update_map: BTreeMap<i64, &DirtyKeyUpdate> =
        updates.iter().map(|u| (u.scope_key, u)).collect();
    for &sk in update_map.keys() {
        all_keys.insert(sk);
    }

    let mut keys_out = Vec::with_capacity(all_keys.len());
    let mut meta_out = Vec::with_capacity(all_keys.len());
    let mut pcw = PartContribWriter::new();

    for sk in all_keys {
        let out_ord = keys_out.len() as u32;
        if let Some(&upd) = update_map.get(&sk) {
            let resolved = resolve_old_key(base, overlay, sk);
            let _ = apply_dirty_key_update(
                resolved,
                upd,
                shape,
                out_ord,
                &mut pcw,
                &mut keys_out,
                &mut meta_out,
                host,
            )?;
        } else if let Some(resolved) = resolve_old_key(base, overlay, sk) {
            copy_untouched_key(
                resolved.meta,
                resolved.key_ord,
                out_ord,
                &mut pcw,
                &mut keys_out,
                &mut meta_out,
                host,
            )?;
        }
    }

    let (route_bytes, cubes_bytes) = pcw.finish();
    let meta_flags = base.meta_flags | SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3;
    let v3 = EmitScopeV3Sections {
        key_meta: &meta_out,
        key_part_route: (!route_bytes.is_empty()).then_some(route_bytes.as_slice()),
        part_cubes: (!cubes_bytes.is_empty()).then_some(cubes_bytes.as_slice()),
        meta_flags,
        l0_bytes: (!base.l0_bytes.is_empty()).then_some(base.l0_bytes.as_slice()),
        nl0_slices: base.nl0_slices,
    };
    emit_scope_object_v3(&keys_out, emit_opts, None, None, Some(&v3), host)
}
