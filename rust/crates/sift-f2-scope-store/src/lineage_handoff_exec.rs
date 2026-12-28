//! Full metadata-only compaction handoff executor for V3 partition-directory
//! and legacy partmap layouts (`src/col/f2/scope/lineage_handoff.c`).

use std::collections::{HashMap, HashSet};

use crate::lineage_handoff::{
    HandoffEventInput, HandoffMapPlanOutput, HandoffPartSlot, PlanHandoffMapCoreArgs,
    PlanHandoffV3RunsArgs, V3GenRun, adjust_v3_pdir_offsets, coalesce_v3_part_runs,
    plan_handoff_map_core, plan_handoff_v3_runs,
};

/// Wire size of `ScopeRootV3` (64 bytes).
pub(crate) const V3_ROOT_BYTES: usize = 64;
/// Wire size of `ScopePartitionV3` (40 bytes).
pub(crate) const V3_PDIR_BYTES: usize = 40;
/// Wire size of `ScopeGenerationRunV3` (24 bytes).
pub(crate) const V3_RUN_BYTES: usize = 24;
/// Wire size of `ScopeStreamV3` (32 bytes).
pub(crate) const V3_STREAM_BYTES: usize = 32;

/// Pure Rust representation of `ScopeRootV3` (64 bytes little-endian).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct V3RootHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub owner_gen: u64,
    pub epoch: u64,
    pub live_granules: u64,
    pub directory_off: u64,
    pub npartitions: u64,
    pub nstreams: u64,
    pub crc32c: u32,
    pub reserved: u32,
}

impl V3RootHeader {
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < V3_ROOT_BYTES {
            return None;
        }
        Some(Self {
            magic: u32::from_le_bytes(b[0..4].try_into().ok()?),
            version: u16::from_le_bytes(b[4..6].try_into().ok()?),
            flags: u16::from_le_bytes(b[6..8].try_into().ok()?),
            owner_gen: u64::from_le_bytes(b[8..16].try_into().ok()?),
            epoch: u64::from_le_bytes(b[16..24].try_into().ok()?),
            live_granules: u64::from_le_bytes(b[24..32].try_into().ok()?),
            directory_off: u64::from_le_bytes(b[32..40].try_into().ok()?),
            npartitions: u64::from_le_bytes(b[40..48].try_into().ok()?),
            nstreams: u64::from_le_bytes(b[48..56].try_into().ok()?),
            crc32c: u32::from_le_bytes(b[56..60].try_into().ok()?),
            reserved: u32::from_le_bytes(b[60..64].try_into().ok()?),
        })
    }

    pub fn encode(&self) -> [u8; V3_ROOT_BYTES] {
        let mut out = [0u8; V3_ROOT_BYTES];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..6].copy_from_slice(&self.version.to_le_bytes());
        out[6..8].copy_from_slice(&self.flags.to_le_bytes());
        out[8..16].copy_from_slice(&self.owner_gen.to_le_bytes());
        out[16..24].copy_from_slice(&self.epoch.to_le_bytes());
        out[24..32].copy_from_slice(&self.live_granules.to_le_bytes());
        out[32..40].copy_from_slice(&self.directory_off.to_le_bytes());
        out[40..48].copy_from_slice(&self.npartitions.to_le_bytes());
        out[48..56].copy_from_slice(&self.nstreams.to_le_bytes());
        out[56..60].copy_from_slice(&self.crc32c.to_le_bytes());
        out[60..64].copy_from_slice(&self.reserved.to_le_bytes());
        out
    }
}

/// Pure Rust representation of `ScopePartitionV3` (40 bytes little-endian).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct V3PartDirEntry {
    pub partition_id: u64,
    pub generation_runs_off: u64,
    pub generation_runs_count: u64,
    pub key_directory_off: u64,
    pub key_count: u64,
}

impl V3PartDirEntry {
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < V3_PDIR_BYTES {
            return None;
        }
        Some(Self {
            partition_id: u64::from_le_bytes(b[0..8].try_into().ok()?),
            generation_runs_off: u64::from_le_bytes(b[8..16].try_into().ok()?),
            generation_runs_count: u64::from_le_bytes(b[16..24].try_into().ok()?),
            key_directory_off: u64::from_le_bytes(b[24..32].try_into().ok()?),
            key_count: u64::from_le_bytes(b[32..40].try_into().ok()?),
        })
    }

    pub fn encode(&self) -> [u8; V3_PDIR_BYTES] {
        let mut out = [0u8; V3_PDIR_BYTES];
        out[0..8].copy_from_slice(&self.partition_id.to_le_bytes());
        out[8..16].copy_from_slice(&self.generation_runs_off.to_le_bytes());
        out[16..24].copy_from_slice(&self.generation_runs_count.to_le_bytes());
        out[24..32].copy_from_slice(&self.key_directory_off.to_le_bytes());
        out[32..40].copy_from_slice(&self.key_count.to_le_bytes());
        out
    }
}

/// Encode one `V3GenRun` into 24 little-endian bytes.
#[inline]
pub(crate) fn encode_v3_run(r: &V3GenRun) -> [u8; V3_RUN_BYTES] {
    let mut out = [0u8; V3_RUN_BYTES];
    out[0..8].copy_from_slice(&r.local_base.to_le_bytes());
    out[8..16].copy_from_slice(&r.part_gen.to_le_bytes());
    out[16..20].copy_from_slice(&r.physical_first.to_le_bytes());
    out[20..24].copy_from_slice(&r.granule_count.to_le_bytes());
    out
}

/// Decode one `V3GenRun` from 24 little-endian bytes.
#[inline]
pub(crate) fn decode_v3_run(b: &[u8]) -> Option<V3GenRun> {
    if b.len() < V3_RUN_BYTES {
        return None;
    }
    Some(V3GenRun {
        local_base: u64::from_le_bytes(b[0..8].try_into().ok()?),
        part_gen: u64::from_le_bytes(b[8..16].try_into().ok()?),
        physical_first: u32::from_le_bytes(b[16..20].try_into().ok()?),
        granule_count: u32::from_le_bytes(b[20..24].try_into().ok()?),
    })
}

/// One affected partition tracked during V3 handoff planning.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct V3AffPart {
    pub part_id: u64,
    pub pidx: u64,
    pub pdir: V3PartDirEntry,
    pub r0: u32,
    pub rcnt: u32,
    pub local_off: u32,
    pub out_off: u32,
    pub out_cnt: u32,
}

/// Result of a remap fallback when pure V3 run replay does not apply.
#[derive(Clone, Debug)]
pub struct V3RemapFallback {
    pub has_extra_or_rem: bool,
    pub nprod: u32,
    pub new_max_gen: u64,
    pub emit_runs: Vec<V3GenRun>,
    pub emit_cnts: Vec<u32>,
    pub local_offs: Vec<u32>,
}

/// Host callbacks required by [`execute_plan_handoff_v3`].
pub trait V3HandoffHost {
    type Error;

    fn find_part_dir(&mut self, part_id: u64)
    -> Result<Option<(u64, V3PartDirEntry)>, Self::Error>;
    fn read_part_dir(&mut self, off: u64, dst: &mut [u8]) -> Result<(), Self::Error>;
    fn plan_remap_fallback(
        &mut self,
        aff: &[V3AffPart],
        runs: &[V3GenRun],
    ) -> Result<Option<V3RemapFallback>, Self::Error>;
    fn discard_remap_fallback(&mut self);
    fn crc32c(&self, buf: &[u8]) -> u32;
}

/// Source of extra added parts / swaps produced by [`execute_plan_handoff_v3`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum V3ExtraSource {
    Pure {
        extra_indices: Vec<usize>,
        nprod: u32,
        gen_swaps: Vec<(u64, u64)>,
    },
    RemapFallback {
        nprod: u32,
    },
}

/// Complete output of [`execute_plan_handoff_v3`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct V3HandoffPlanResult {
    pub v3_part_dir: Vec<u8>,
    pub new_nparts: u32,
    pub new_total_g: u64,
    pub new_max_gen: u64,
    pub extra: V3ExtraSource,
    pub affected_count: u32,
    pub runs_read: u32,
}

/// Executes the complete V3 partition-directory compaction handoff planning
/// and binary directory rebuild in safe Rust.
pub fn execute_plan_handoff_v3<H: V3HandoffHost>(
    host: &mut H,
    old_root: V3RootHeader,
    old_nparts: u32,
    old_total_g: u64,
    old_max_gen: u64,
    retired: &[u64],
    added_gens: &[u64],
    events: &[HandoffEventInput],
    read_bloom: u64,
    allow_extra: bool,
) -> Result<Option<V3HandoffPlanResult>, H::Error> {
    let nparts_dir = old_root.npartitions;
    let nstreams = old_root.nstreams;
    let runs_off0 = old_root.directory_off + nparts_dir * (V3_PDIR_BYTES as u64);
    let streams_off0 = runs_off0 + u64::from(old_nparts) * (V3_RUN_BYTES as u64);

    let mut seen_pids: HashSet<u64> = HashSet::with_capacity(events.len().max(4));
    let mut aff: Vec<V3AffPart> = Vec::new();
    let mut naff_runs: u32 = 0;

    fn push_aff(
        aff: &mut Vec<V3AffPart>,
        naff_runs: &mut u32,
        part_id: u64,
        pidx: u64,
        pdir: V3PartDirEntry,
        runs_off0: u64,
    ) {
        let r0 = ((pdir.generation_runs_off - runs_off0) / (V3_RUN_BYTES as u64)) as u32;
        let rcnt = pdir.generation_runs_count as u32;
        aff.push(V3AffPart {
            part_id,
            pidx,
            pdir,
            r0,
            rcnt,
            local_off: 0,
            out_off: 0,
            out_cnt: 0,
        });
        *naff_runs += rcnt;
    }

    for ev in events {
        if !seen_pids.insert(ev.part_id) {
            continue;
        }
        let Some((pidx, pdir)) = host.find_part_dir(ev.part_id)? else {
            continue;
        };
        push_aff(&mut aff, &mut naff_runs, ev.part_id, pidx, pdir, runs_off0);
    }

    if !retired.is_empty() && nparts_dir > 0 {
        let ret_gens: HashSet<u64> = retired.iter().copied().collect();
        let mut pdir_buf = [0u8; V3_PDIR_BYTES];
        let mut run_buf = [0u8; V3_RUN_BYTES];
        for pidx in 0..nparts_dir {
            host.read_part_dir(
                old_root.directory_off + pidx * (V3_PDIR_BYTES as u64),
                &mut pdir_buf,
            )?;
            let Some(pdir) = V3PartDirEntry::decode(&pdir_buf) else {
                return Ok(None);
            };
            if seen_pids.contains(&pdir.partition_id) {
                continue;
            }
            let mut has_ret = false;
            for r in 0..pdir.generation_runs_count {
                host.read_part_dir(
                    pdir.generation_runs_off + r * (V3_RUN_BYTES as u64),
                    &mut run_buf,
                )?;
                if let Some(run) = decode_v3_run(&run_buf)
                    && run.part_gen != 0
                    && ret_gens.contains(&run.part_gen)
                {
                    has_ret = true;
                    break;
                }
            }
            if !has_ret {
                continue;
            }
            seen_pids.insert(pdir.partition_id);
            push_aff(
                &mut aff,
                &mut naff_runs,
                pdir.partition_id,
                pidx,
                pdir,
                runs_off0,
            );
        }
    }

    if aff.is_empty() {
        return Ok(None);
    }

    sift_host::sort::sort_by_key(&mut aff[..], |a| a.pidx);

    let mut runs: Vec<V3GenRun> = Vec::with_capacity(naff_runs as usize);
    let mut raw_runs_buf: Vec<u8> = Vec::new();
    let mut off: u32 = 0;
    for a in &mut aff {
        a.local_off = off;
        if a.rcnt > 0 {
            let nbytes = (a.rcnt as usize) * V3_RUN_BYTES;
            raw_runs_buf.resize(nbytes, 0);
            host.read_part_dir(a.pdir.generation_runs_off, &mut raw_runs_buf)?;
            for chunk in raw_runs_buf.chunks_exact(V3_RUN_BYTES) {
                if let Some(run) = decode_v3_run(chunk) {
                    runs.push(run);
                }
            }
        }
        off += a.rcnt;
    }

    let aff_pids: Vec<u64> = aff.iter().map(|a| a.part_id).collect();
    let aff_ranges: Vec<(usize, usize)> = aff
        .iter()
        .map(|a| (a.local_off as usize, a.rcnt as usize))
        .collect();

    let old_aff_live: u64 = runs
        .iter()
        .filter(|r| r.part_gen != 0)
        .map(|r| u64::from(r.granule_count))
        .sum();

    let (mut emit_runs, emit_cnts, max_gen, extra) = if let Some(v3out) =
        plan_handoff_v3_runs(PlanHandoffV3RunsArgs {
            aff_part_ids: &aff_pids,
            aff_ranges: &aff_ranges,
            runs: &mut runs,
            orig_max_gen: old_max_gen,
            retired,
            added_gens,
            events,
            read_bloom,
            allow_extra,
        }) {
        (
            runs,
            None,
            v3out.new_max_gen,
            V3ExtraSource::Pure {
                extra_indices: v3out.extra_indices,
                nprod: v3out.nprod,
                gen_swaps: v3out.gen_swaps,
            },
        )
    } else {
        if naff_runs == 0 {
            return Ok(None);
        }
        let Some(rm) = host.plan_remap_fallback(&aff, &runs)? else {
            return Ok(None);
        };
        if !allow_extra && rm.has_extra_or_rem {
            host.discard_remap_fallback();
            return Ok(None);
        }
        for (a, &lo) in aff.iter_mut().zip(rm.local_offs.iter()) {
            a.local_off = lo;
        }
        (
            rm.emit_runs,
            Some(rm.emit_cnts),
            rm.new_max_gen,
            V3ExtraSource::RemapFallback { nprod: rm.nprod },
        )
    };

    let mut out_aff_r: usize = 0;
    let mut new_aff_live: u64 = 0;
    for (idx, a) in aff.iter_mut().enumerate() {
        a.out_off = out_aff_r as u32;
        let cnt = emit_cnts
            .as_ref()
            .map_or(a.rcnt as usize, |c| c[idx] as usize);
        coalesce_v3_part_runs(
            &mut emit_runs,
            a.local_off as usize,
            cnt,
            &mut out_aff_r,
            &mut new_aff_live,
        );
        a.out_cnt = (out_aff_r as u32) - a.out_off;
    }

    let mut pdirs: Vec<V3PartDirEntry> = Vec::with_capacity(nparts_dir as usize);
    let mut run_delta: i64 = 0;
    if nparts_dir > 0 {
        let mut pdir_bytes = vec![0u8; (nparts_dir as usize) * V3_PDIR_BYTES];
        host.read_part_dir(old_root.directory_off, &mut pdir_bytes)?;
        for chunk in pdir_bytes.chunks_exact(V3_PDIR_BYTES) {
            let Some(pd) = V3PartDirEntry::decode(chunk) else {
                return Ok(None);
            };
            pdirs.push(pd);
        }
        let mut run_offs: Vec<u64> = pdirs.iter().map(|p| p.generation_runs_off).collect();
        let mut run_cnts: Vec<u64> = pdirs.iter().map(|p| p.generation_runs_count).collect();
        let specs: Vec<(u64, u32, u32)> = aff.iter().map(|a| (a.pidx, a.rcnt, a.out_cnt)).collect();
        run_delta =
            adjust_v3_pdir_offsets(&mut run_offs, &mut run_cnts, &specs, V3_RUN_BYTES as i64);
        for (i, pd) in pdirs.iter_mut().enumerate() {
            pd.generation_runs_off = run_offs[i];
            pd.generation_runs_count = run_cnts[i];
        }
    }

    let new_nparts = (i64::from(old_nparts) + run_delta) as u32;
    let total_bytes = V3_ROOT_BYTES
        + pdirs.len() * V3_PDIR_BYTES
        + (new_nparts as usize) * V3_RUN_BYTES
        + (nstreams as usize) * V3_STREAM_BYTES;
    let mut v3_part_dir: Vec<u8> = Vec::with_capacity(total_bytes);

    let mut root = old_root;
    root.owner_gen = max_gen;
    root.live_granules = old_root.live_granules - old_aff_live + new_aff_live;
    root.crc32c = 0;
    v3_part_dir.extend_from_slice(&root.encode());
    for pd in &pdirs {
        v3_part_dir.extend_from_slice(&pd.encode());
    }

    let mut prev_run_end: u32 = 0;
    let mut slice_buf: Vec<u8> = Vec::new();
    for a in &aff {
        if a.r0 > prev_run_end {
            let nbytes = ((a.r0 - prev_run_end) as usize) * V3_RUN_BYTES;
            slice_buf.resize(nbytes, 0);
            host.read_part_dir(
                runs_off0 + u64::from(prev_run_end) * (V3_RUN_BYTES as u64),
                &mut slice_buf,
            )?;
            v3_part_dir.extend_from_slice(&slice_buf);
        }
        for r in 0..(a.out_cnt as usize) {
            let run = &emit_runs[(a.out_off as usize) + r];
            v3_part_dir.extend_from_slice(&encode_v3_run(run));
        }
        prev_run_end = a.r0 + a.rcnt;
    }
    if old_nparts > prev_run_end {
        let nbytes = ((old_nparts - prev_run_end) as usize) * V3_RUN_BYTES;
        slice_buf.resize(nbytes, 0);
        host.read_part_dir(
            runs_off0 + u64::from(prev_run_end) * (V3_RUN_BYTES as u64),
            &mut slice_buf,
        )?;
        v3_part_dir.extend_from_slice(&slice_buf);
    }
    if nstreams > 0 {
        let nbytes = (nstreams as usize) * V3_STREAM_BYTES;
        slice_buf.resize(nbytes, 0);
        host.read_part_dir(streams_off0, &mut slice_buf)?;
        v3_part_dir.extend_from_slice(&slice_buf);
    }

    root.crc32c = host.crc32c(&v3_part_dir);
    v3_part_dir[0..V3_ROOT_BYTES].copy_from_slice(&root.encode());

    Ok(Some(V3HandoffPlanResult {
        v3_part_dir,
        new_nparts,
        new_total_g: old_total_g,
        new_max_gen: max_gen,
        extra,
        affected_count: aff.len() as u32,
        runs_read: naff_runs,
    }))
}

#[derive(Debug)]
pub struct ExecutePlanHandoffMapArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub old_partmap_bytes: &'a0 [u8],
    pub old_owner_bytes: Option<&'a1 [u8]>,
    pub nparts: u32,
    pub orig_total_g: u64,
    pub orig_max_gen: u64,
    pub retired: &'a2 [u64],
    pub added_gens: &'a3 [u64],
    pub events: &'a4 [HandoffEventInput],
    pub read_bloom: u64,
    pub allow_extra: bool,
}
/// Convenience wrapper for legacy (non-V3) map handoff over raw decoded byte buffers.
pub fn execute_plan_handoff_map(
    ExecutePlanHandoffMapArgs {
        old_partmap_bytes,
        old_owner_bytes,
        nparts,
        orig_total_g,
        orig_max_gen,
        retired,
        added_gens,
        events,
        read_bloom,
        allow_extra,
    }: ExecutePlanHandoffMapArgs<'_, '_, '_, '_, '_>,
) -> Option<HandoffMapPlanOutput> {
    let np = nparts as usize;
    if old_partmap_bytes.len() < np * 16 {
        return None;
    }
    let mut old_parts = Vec::with_capacity(np);
    for i in 0..np {
        let b = &old_partmap_bytes[i * 16..(i + 1) * 16];
        old_parts.push(HandoffPartSlot {
            part_gen: u64::from_le_bytes(b[0..8].try_into().ok()?),
            base_granule_idx: u32::from_le_bytes(b[8..12].try_into().ok()?),
            ngranules: u32::from_le_bytes(b[12..16].try_into().ok()?),
        });
    }
    let old_owners: Option<Vec<u64>> = match old_owner_bytes {
        Some(ob) if ob.len() >= np * 8 => {
            let mut v = Vec::with_capacity(np);
            for i in 0..np {
                v.push(u64::from_le_bytes(ob[i * 8..(i + 1) * 8].try_into().ok()?));
            }
            Some(v)
        }
        _ => None,
    };
    let _ = HashMap::<u64, usize>::new;
    plan_handoff_map_core(PlanHandoffMapCoreArgs {
        old_parts: &old_parts,
        old_owners: old_owners.as_deref(),
        orig_total_g,
        orig_max_gen,
        retired,
        added_gens,
        events,
        read_bloom,
        allow_extra,
    })
}
