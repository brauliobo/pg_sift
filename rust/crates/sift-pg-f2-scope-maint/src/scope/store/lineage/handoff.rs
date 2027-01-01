use crate::cube::abi::Section;
use crate::cube::abi::{ScopeGenerationRunV3C, ScopePartitionV3C};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::scope::store::common::CScopeNewPart;
use crate::scope::store::host_palloc;
use crate::scope::store::lineage::remap::{CSiftScopeGenSwap, RemapChanges, plan_remap};
use crate::scope::store::prebuilt_lineage::CSiftLineageLog;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::state::{CSiftScopePartMapEntry, alloc_copy_host as copy_to_host};
use core::mem::size_of;
use core::ptr;
use sift_f2_scope_store::lineage_handoff::{HandoffEventInput, HandoffGranMap};
use sift_f2_scope_store::lineage_handoff_exec::{
    V3AffPart, V3ExtraSource, V3HandoffHost, V3RemapFallback, V3RootHeader, execute_plan_handoff_map,
    execute_plan_handoff_v3,
};
use sift_host::SiftError;
#[derive(Copy, Clone, Debug, Default)]
#[repr(C)]
pub struct CScopeRootV3 {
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
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLineageHandoffOut {
    pub ok: bool,
    pub any_remapped: bool,
    pub pad0: [u8; 2],
    pub new_nparts: u32,
    pub new_total_g: u64,
    pub new_max_gen: u64,
    pub nproduced_added: u32,
    pub nextra_added: u32,
    pub min_extra_added: u32,
    pub ngen_swaps: u32,
    pub nrem_retired: u32,
    pub affected_count: u32,
    pub runs_read: u32,
    pub v3_part_dir_len: u32,
    pub extra_added: *mut CScopeNewPart,
    pub extra_added_bytes: *mut u64,
    pub rem_retired: *mut u64,
    pub gen_swaps: *mut CSiftScopeGenSwap,
    pub new_parts: *mut CSiftScopePartMapEntry,
    pub owners: *mut u64,
    pub remap: *mut u32,
    pub v3_part_dir_data: *mut u8,
}
use crate::cube::abi::{SiftScopeAbsorbedC, SiftScopeMetaC};
use crate::f2::cube::native_v3::{sift_rs_f2a_v3_part_dir_find_at, sift_v3_part_dir_crc};
use crate::scope::store::Phase;
use crate::scope::store::dims::lin_rt::sift_f2b_hook_lineage_map_holds;
unsafe fn build_event_inputs(
    log: &CSiftLineageLog<'_>,
    absorbed: &SiftScopeAbsorbedC,
    read_bloom: u64,
) -> Vec<HandoffEventInput> {
    unsafe {
        let evs = log.events();
        let mut out = Vec::with_capacity(evs.len());
        for ev in evs {
            let old_gens: Vec<u64> = ev.old_parts().iter().map(|p| p.part_gen).collect();
            let (new_gen, new_ngranules) = ev.new_parts().first().map_or((0, 0), |p| (p.part_gen, p.ngranules));
            let (gran_maps, maps_hold) = if ev.gran_map().is_empty() {
                (Vec::new(), false)
            } else {
                let mut holds = true;
                let mut gms = Vec::with_capacity(ev.gran_map().len());
                for g in ev.gran_map() {
                    if holds {
                        Phase::MapsHold.visit();
                        holds = sift_f2b_hook_lineage_map_holds(ev, g, absorbed, read_bloom);
                    }
                    gms.push(HandoffGranMap {
                        old_gen: g.old_gen,
                        old_granule: g.old_granule,
                        ngranules: g.ngranules,
                        new_granule: g.new_granule,
                    });
                }
                (gms, holds)
            };
            out.push(HandoffEventInput {
                part_id: ev.header().part_id,
                flags: ev.header().flags,
                has_folded_bloom: ev.folded_columns().is_some(),
                folded_att_bloom: ev.folded_columns().unwrap_or(0),
                nnew: ev.header().nnew,
                new_gen,
                new_ngranules,
                old_gens,
                gran_maps,
                maps_hold,
            });
        }
        out
    }
}
fn materialize_extra_parts(
    diff: &CSiftF2PartDiff,
    indices: &[usize],
) -> Result<(*mut CScopeNewPart, *mut u64), SiftError> {
    unsafe {
        if indices.is_empty() {
            return Ok((ptr::null_mut(), ptr::null_mut()));
        }
        let added = opt_slice(diff.added, diff.nadded as usize);
        let added_bytes =
            if diff.added_bytes.is_null() { &[][..] } else { opt_slice(diff.added_bytes, diff.nadded as usize) };
        let mut parts = Vec::with_capacity(indices.len());
        let mut bytes = if added_bytes.is_empty() { Vec::new() } else { Vec::with_capacity(indices.len()) };
        for &idx in indices {
            parts.push(added[idx]);
            if !added_bytes.is_empty() {
                bytes.push(added_bytes[idx]);
            }
        }
        let parts_ptr = copy_to_host(&parts)?;
        let bytes_ptr = if bytes.is_empty() { ptr::null_mut() } else { copy_to_host(&bytes)? };
        Ok((parts_ptr, bytes_ptr))
    }
}
struct PgV3Host<'a, 'log> {
    old: &'a SiftScopeMetaC,
    diff: &'a CSiftF2PartDiff,
    log: &'a CSiftLineageLog<'log>,
    absorbed: &'a SiftScopeAbsorbedC,
    read_bloom: u64,
    remap_out: Option<RemapChanges>,
}
impl V3HandoffHost for PgV3Host<'_, '_> {
    type Error = SiftError;
    fn find_part_dir(&mut self, part_id: u64) -> Result<Option<(u64, ScopePartitionV3C)>, SiftError> {
        let mut found = false;
        let mut pidx = 0u64;
        let mut pdir = ScopePartitionV3C::default();
        unsafe { sift_rs_f2a_v3_part_dir_find_at(self.old, part_id, &mut pidx, &mut pdir, &mut found)? };
        Ok(found.then_some((pidx, pdir)))
    }
    fn read_part_dir(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.old.part_dir.get().read_into(off, dst)
    }
    fn plan_remap_fallback(
        &mut self,
        aff: &[V3AffPart],
        _runs: &[ScopeGenerationRunV3C],
    ) -> Result<Option<V3RemapFallback>, SiftError> {
        let result = unsafe { plan_remap(self.old, self.diff, self.log, self.absorbed, aff, self.read_bloom)? };
        Ok(result.map(|(runs, changes)| {
            self.remap_out = Some(changes);
            runs
        }))
    }
    fn discard_remap_fallback(&mut self) {
        self.remap_out = None;
    }
    fn crc32c(&self, buf: &[u8]) -> u32 {
        unsafe { sift_v3_part_dir_crc(buf.as_ptr().cast(), buf.len() as u64) }
    }
}
pub(crate) unsafe fn sift_rs_f2b_lineage_plan_v3_exec(
    old: &SiftScopeMetaC,
    root_v3: &CScopeRootV3,
    old_nparts: u32,
    old_total_g: u64,
    old_max_gen: u64,
    diff: &CSiftF2PartDiff,
    log: &CSiftLineageLog<'_>,
    absorbed: &SiftScopeAbsorbedC,
    read_bloom: u64,
    allow_extra: bool,
    out: &mut CLineageHandoffOut,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (r_in, d_in, l_in) = (&*root_v3, &*diff, &*log);
        let events = build_event_inputs(l_in, absorbed, read_bloom);
        let (retired, added) =
            (opt_slice(d_in.retired, d_in.nretired as usize), opt_slice(d_in.added, d_in.nadded as usize));
        let added_gens: Vec<u64> = added.iter().map(|a| a.part_gen).collect();
        let old_root = V3RootHeader {
            magic: r_in.magic,
            version: r_in.version,
            flags: r_in.flags,
            owner_gen: r_in.owner_gen,
            epoch: r_in.epoch,
            live_granules: r_in.live_granules,
            directory_off: r_in.directory_off,
            npartitions: r_in.npartitions,
            nstreams: r_in.nstreams,
            crc32c: r_in.crc32c,
            reserved: r_in.reserved,
        };
        let mut host = PgV3Host { old, diff: d_in, log, absorbed, read_bloom, remap_out: None };
        let res = execute_plan_handoff_v3(
            &mut host,
            old_root,
            old_nparts,
            old_total_g,
            old_max_gen,
            retired,
            &added_gens,
            &events,
            read_bloom,
            allow_extra,
        )?;
        let Some(plan) = res else {
            out.ok = false;
            return Ok(());
        };
        #[cfg(feature = "testing")]
        crate::scope::store::pg_leaf::debug1_str(&format!(
            "scope handoff v3: partitions={} affected={} runs_read={} ok=1",
            r_in.npartitions, plan.affected_count, plan.runs_read
        ));
        let dir_buf = host_palloc(plan.v3_part_dir.len() + 1, false)?.cast::<u8>();
        let dst = opt_slice_mut(dir_buf, plan.v3_part_dir.len() + 1);
        dst[..plan.v3_part_dir.len()].copy_from_slice(&plan.v3_part_dir);
        dst[plan.v3_part_dir.len()] = 0;
        let (ex_parts, ex_bytes, nextra, min_extra, nprod, swaps_ptr, nswaps, rem_ptr, nrem) = match plan.extra {
            V3ExtraSource::Pure { extra_indices, nprod, gen_swaps } => {
                let (ep, eb) = materialize_extra_parts(d_in, &extra_indices)?;
                let c_swaps: Vec<CSiftScopeGenSwap> =
                    gen_swaps.iter().map(|&(old_gen, new_gen)| CSiftScopeGenSwap { old_gen, new_gen }).collect();
                let sp = if c_swaps.is_empty() { ptr::null_mut() } else { copy_to_host(&c_swaps)? };
                (ep, eb, extra_indices.len() as u32, 0u32, nprod, sp, c_swaps.len() as u32, ptr::null_mut(), 0u32)
            }
            V3ExtraSource::RemapFallback { nprod } => {
                let rm = host.remap_out.take().ok_or_else(|| {
                    crate::err_of(sift_abi::SiftStatus::ErrInvariant, "scope handoff: missing remap changes")
                })?;
                (
                    copy_to_host(&rm.parts)?,
                    copy_to_host(&rm.bytes)?,
                    rm.parts.len() as u32,
                    rm.min_added,
                    nprod,
                    copy_to_host(&rm.swaps)?,
                    rm.swaps.len() as u32,
                    copy_to_host(&rm.retired)?,
                    rm.retired.len() as u32,
                )
            }
        };
        *out = CLineageHandoffOut {
            ok: true,
            any_remapped: false,
            pad0: [0; 2],
            new_nparts: plan.new_nparts,
            new_total_g: plan.new_total_g,
            new_max_gen: plan.new_max_gen,
            nproduced_added: nprod,
            nextra_added: nextra,
            min_extra_added: min_extra,
            ngen_swaps: nswaps,
            nrem_retired: nrem,
            affected_count: plan.affected_count,
            runs_read: plan.runs_read,
            v3_part_dir_len: plan.v3_part_dir.len() as u32,
            extra_added: ex_parts,
            extra_added_bytes: ex_bytes,
            rem_retired: rem_ptr,
            gen_swaps: swaps_ptr,
            new_parts: ptr::null_mut(),
            owners: ptr::null_mut(),
            remap: ptr::null_mut(),
            v3_part_dir_data: dir_buf,
        };
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_lineage_plan_map_exec(
    partmap: Section<'_>,
    part_owner: Section<'_>,
    old_nparts: u32,
    old_total_g: u64,
    old_max_gen: u64,
    diff: &CSiftF2PartDiff,
    log: &CSiftLineageLog<'_>,
    absorbed: &SiftScopeAbsorbedC,
    read_bloom: u64,
    allow_extra: bool,
    out: &mut CLineageHandoffOut,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (d_in, l_in) = (diff, &*log);
        let np = old_nparts as usize;
        let mut pm_bytes = vec![0u8; np * size_of::<CSiftScopePartMapEntry>()];
        partmap.read_into(0, &mut pm_bytes)?;
        let ow_bytes = if !part_owner.is_empty() {
            let mut buf = vec![0u8; np * size_of::<u64>()];
            part_owner.read_into(0, &mut buf)?;
            Some(buf)
        } else {
            None
        };
        let events = build_event_inputs(l_in, absorbed, read_bloom);
        let (retired, added) =
            (opt_slice(d_in.retired, d_in.nretired as usize), opt_slice(d_in.added, d_in.nadded as usize));
        let added_gens: Vec<u64> = added.iter().map(|a| a.part_gen).collect();
        let Some(plan) = execute_plan_handoff_map(
            &pm_bytes,
            ow_bytes.as_deref(),
            old_nparts,
            old_total_g,
            old_max_gen,
            retired,
            &added_gens,
            &events,
            read_bloom,
            allow_extra,
        ) else {
            out.ok = false;
            return Ok(());
        };
        let arrays = crate::scope::store::state::alloc_handoff_map_arrays(&plan)?;
        let (extra_added, extra_added_bytes) = materialize_extra_parts(d_in, &plan.extra_indices)?;
        *out = CLineageHandoffOut {
            ok: true,
            any_remapped: plan.any_remapped,
            pad0: [0; 2],
            new_nparts: plan.parts.len() as u32,
            new_total_g: plan.new_total_g,
            new_max_gen: plan.new_max_gen,
            nproduced_added: plan.nprod,
            nextra_added: plan.extra_indices.len() as u32,
            min_extra_added: 0,
            ngen_swaps: arrays.ngen_swaps,
            nrem_retired: 0,
            affected_count: 0,
            runs_read: 0,
            v3_part_dir_len: 0,
            extra_added,
            extra_added_bytes,
            rem_retired: ptr::null_mut(),
            gen_swaps: arrays.gen_swaps,
            new_parts: arrays.new_parts,
            owners: arrays.owners,
            remap: arrays.remap,
            v3_part_dir_data: ptr::null_mut(),
        };
        Ok(())
    }
}
