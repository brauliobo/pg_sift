//! Thin C-ABI FFI adapter for full compaction lineage handoff execution
//! (`src/col/f2/scope/lineage_handoff.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::lineage_handoff::{HandoffEventInput, HandoffGranMap, V3GenRun};
use sift_f2_scope_store::lineage_handoff_exec::{
    V3AffPart, V3ExtraSource, V3HandoffHost, V3PartDirEntry, V3RemapFallback, V3RootHeader,
    execute_plan_handoff_map, execute_plan_handoff_v3,
};
use sift_host::SiftError;

use super::lineage_remap_ffi::{
    CScopeGenerationRunV3, CSiftHandoffRemap, CSiftLineageGranMap, CSiftScopeGenSwap,
};
use super::prebuilt_lineage_ffi::{CSiftLineageEvent, CSiftLineageLog};
use super::refresh_budget::{CSiftF2PartDiff, CSiftScopeNewPart};
use super::scope_state_ffi::{
    CScopePartitionV3, CSiftScopePartMapEntry, alloc_copy_host as copy_to_host,
};
use super::{CSiftScopeSection, host_palloc};
use crate::c_host::sift_host_free;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// Exact C ABI layout of `ScopeRootV3` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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

/// Exact C ABI layout of `SiftHandoffAffPart` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftHandoffAffPart {
    pub part_id: u64,
    pub pidx: u64,
    pub pdir: CScopePartitionV3,
    pub r0: u32,
    pub rcnt: u32,
    pub local_off: u32,
    pub out_off: u32,
    pub out_cnt: u32,
    pub pad: u32,
}

/// Output structure written by `sift_rs_f2b_lineage_plan_v3_exec` and
/// `sift_rs_f2b_lineage_plan_map_exec` into C `SiftScopeHandoffPlan`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
    pub extra_added: *mut CSiftScopeNewPart,
    pub extra_added_bytes: *mut u64,
    pub rem_retired: *mut u64,
    pub gen_swaps: *mut CSiftScopeGenSwap,
    pub new_parts: *mut CSiftScopePartMapEntry,
    pub owners: *mut u64,
    pub remap: *mut u32,
    pub v3_part_dir_data: *mut u8,
}

pub type LhMapHoldsFn = unsafe extern "C" fn(
    ev: *const CSiftLineageEvent,
    gm: *const CSiftLineageGranMap,
    absorbed: *const c_void,
    read_bloom: u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type LhV3FindPartFn = unsafe extern "C" fn(
    old: *const c_void,
    part_id: u64,
    found_out: *mut bool,
    pidx_out: *mut u64,
    pdir_out: *mut CScopePartitionV3,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type LhV3RemapFn = unsafe extern "C" fn(
    old: *const c_void,
    diff: *const CSiftF2PartDiff,
    log: *const CSiftLineageLog,
    aff: *mut CSiftHandoffAffPart,
    naff: u32,
    naff_runs: u32,
    runs: *mut CScopeGenerationRunV3,
    read_bloom: u64,
    ok_out: *mut bool,
    out: *mut CSiftHandoffRemap,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type LhV3CrcFn = unsafe extern "C" fn(buf: *const u8, len: u64) -> u32;

use super::pg_leaf::sift_f2b_hook_bytes_read;

unsafe fn build_event_inputs(
    log: &CSiftLineageLog,
    absorbed: *const c_void,
    read_bloom: u64,
    map_holds_cb: LhMapHoldsFn,
) -> Result<Vec<HandoffEventInput>, SiftError> {
    // SAFETY: `log.events` covers `log.nevents` entries.
    let evs = unsafe { opt_slice(log.events, log.nevents as usize) };
    let mut out = Vec::with_capacity(evs.len());
    for ev in evs {
        // SAFETY: `ev.old_parts` covers `ev.hdr.nold` entries.
        let old_parts = unsafe { opt_slice(ev.old_parts, usize::from(ev.hdr.nold)) };
        let old_gens: Vec<u64> = old_parts.iter().map(|p| p.part_gen).collect();
        // SAFETY: `ev.new_parts` covers `ev.hdr.nnew` entries.
        let new_parts = unsafe { opt_slice(ev.new_parts, usize::from(ev.hdr.nnew)) };
        let (new_gen, new_ngranules) = new_parts
            .first()
            .map_or((0, 0), |p| (p.part_gen, p.ngranules));
        let (gran_maps, maps_hold) = if ev.gran_map.is_null() {
            (Vec::new(), false)
        } else {
            // SAFETY: `ev.gran_map` covers `ev.hdr.nmap` entries.
            let raw_gms = unsafe { opt_slice(ev.gran_map, usize::from(ev.hdr.nmap)) };
            let mut holds = true;
            let mut gms = Vec::with_capacity(raw_gms.len());
            for (idx, g) in raw_gms.iter().enumerate() {
                if holds {
                    let mut ok = false;
                    crate::guard::host_try(|eb| {
                        // SAFETY: invokes SIFT_HOST_TRY-guarded C callback.
                        unsafe {
                            map_holds_cb(
                                ev as *const CSiftLineageEvent,
                                ev.gran_map.add(idx),
                                absorbed,
                                read_bloom,
                                &mut ok,
                                eb,
                            )
                        }
                    })?;
                    if !ok {
                        holds = false;
                    }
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
        let has_folded_bloom = (ev.extra_fields[2] & 0xff) != 0;
        let folded_att_bloom = ev.extra_fields[1];
        out.push(HandoffEventInput {
            part_id: ev.hdr.part_id,
            flags: ev.hdr.flags,
            has_folded_bloom,
            folded_att_bloom,
            nnew: ev.hdr.nnew,
            new_gen,
            new_ngranules,
            old_gens,
            gran_maps,
            maps_hold,
        });
    }
    Ok(out)
}

unsafe fn materialize_extra_parts(
    diff: &CSiftF2PartDiff,
    indices: &[usize],
) -> Result<(*mut CSiftScopeNewPart, *mut u64), SiftError> {
    if indices.is_empty() {
        return Ok((ptr::null_mut(), ptr::null_mut()));
    }
    // SAFETY: `diff.added` / `diff.added_bytes` cover `diff.nadded` elements.
    let added = unsafe { opt_slice(diff.added, diff.nadded as usize) };
    let added_bytes = if diff.added_bytes.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        unsafe { opt_slice(diff.added_bytes, diff.nadded as usize) }
    };
    let mut parts = Vec::with_capacity(indices.len());
    let mut bytes = if added_bytes.is_empty() {
        Vec::new()
    } else {
        Vec::with_capacity(indices.len())
    };
    for &idx in indices {
        parts.push(added[idx]);
        if !added_bytes.is_empty() {
            bytes.push(added_bytes[idx]);
        }
    }
    let parts_ptr = copy_to_host(&parts)?;
    let bytes_ptr = if bytes.is_empty() {
        ptr::null_mut()
    } else {
        copy_to_host(&bytes)?
    };
    Ok((parts_ptr, bytes_ptr))
}

fn free_remap_allocs(rm: &mut CSiftHandoffRemap) {
    let ptrs: [*mut c_void; 6] = [
        rm.extra.parts.cast(),
        rm.extra.bytes.cast(),
        rm.gen_swaps.cast(),
        rm.rem_retired.cast(),
        rm.emit_runs.cast(),
        rm.emit_cnts.cast(),
    ];
    for p in ptrs {
        if !p.is_null() {
            // SAFETY: pointer was allocated via host palloc.
            unsafe { sift_host_free(p) };
        }
    }
    rm.extra.parts = ptr::null_mut();
    rm.extra.bytes = ptr::null_mut();
    rm.gen_swaps = ptr::null_mut();
    rm.rem_retired = ptr::null_mut();
    rm.emit_runs = ptr::null_mut();
    rm.emit_cnts = ptr::null_mut();
}

struct PgV3Host {
    old: *const c_void,
    part_dir: *const CSiftScopeSection,
    diff: *const CSiftF2PartDiff,
    log: *const CSiftLineageLog,
    read_bloom: u64,
    find_part_cb: LhV3FindPartFn,
    remap_cb: LhV3RemapFn,
    crc_cb: LhV3CrcFn,
    remap_out: Option<CSiftHandoffRemap>,
}

impl V3HandoffHost for PgV3Host {
    type Error = SiftError;

    fn find_part_dir(&mut self, part_id: u64) -> Result<Option<(u64, V3PartDirEntry)>, SiftError> {
        let mut found = false;
        let mut pidx = 0u64;
        let mut pdir = CScopePartitionV3::default();
        crate::guard::host_try(|eb| {
            // SAFETY: invokes SIFT_HOST_TRY-guarded C callback.
            unsafe { (self.find_part_cb)(self.old, part_id, &mut found, &mut pidx, &mut pdir, eb) }
        })?;
        if !found {
            return Ok(None);
        }
        Ok(Some((
            pidx,
            V3PartDirEntry {
                partition_id: pdir.partition_id,
                generation_runs_off: pdir.generation_runs_off,
                generation_runs_count: pdir.generation_runs_count,
                key_directory_off: pdir.key_directory_off,
                key_count: pdir.key_count,
            },
        )))
    }

    fn read_part_dir(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: reads `dst.len()` bytes from `self.part_dir` into `dst`.
            unsafe {
                sift_f2b_hook_bytes_read(
                    self.part_dir,
                    off,
                    dst.len() as u64,
                    dst.as_mut_ptr().cast(),
                    eb,
                )
            }
        })
    }

    fn plan_remap_fallback(
        &mut self,
        aff: &[V3AffPart],
        runs: &[V3GenRun],
    ) -> Result<Option<V3RemapFallback>, SiftError> {
        let mut c_aff: Vec<CSiftHandoffAffPart> = aff
            .iter()
            .map(|a| CSiftHandoffAffPart {
                part_id: a.part_id,
                pidx: a.pidx,
                pdir: CScopePartitionV3 {
                    partition_id: a.pdir.partition_id,
                    generation_runs_off: a.pdir.generation_runs_off,
                    generation_runs_count: a.pdir.generation_runs_count,
                    key_directory_off: a.pdir.key_directory_off,
                    key_count: a.pdir.key_count,
                },
                r0: a.r0,
                rcnt: a.rcnt,
                local_off: a.local_off,
                out_off: a.out_off,
                out_cnt: a.out_cnt,
                pad: 0,
            })
            .collect();
        let mut c_runs: Vec<CScopeGenerationRunV3> = runs
            .iter()
            .map(|r| CScopeGenerationRunV3 {
                local_base: r.local_base,
                part_gen: r.part_gen,
                physical_first: r.physical_first,
                granule_count: r.granule_count,
            })
            .collect();
        let mut ok = false;
        let mut rm = CSiftHandoffRemap {
            extra: super::lineage_remap_ffi::CSiftHandoffExtra {
                parts: ptr::null_mut(),
                bytes: ptr::null_mut(),
                n: 0,
                min_added: 0,
                nprod: 0,
                pad: 0,
            },
            gen_swaps: ptr::null_mut(),
            ngen_swaps: 0,
            pad0: 0,
            max_gen: 0,
            rem_retired: ptr::null_mut(),
            nrem_retired: 0,
            pad1: 0,
            emit_runs: ptr::null_mut(),
            emit_cnts: ptr::null_mut(),
        };
        crate::guard::host_try(|eb| {
            // SAFETY: invokes SIFT_HOST_TRY-guarded C remap wrapper.
            unsafe {
                (self.remap_cb)(
                    self.old,
                    self.diff,
                    self.log,
                    c_aff.as_mut_ptr(),
                    c_aff.len() as u32,
                    c_runs.len() as u32,
                    c_runs.as_mut_ptr(),
                    self.read_bloom,
                    &mut ok,
                    &mut rm,
                    eb,
                )
            }
        })?;
        if !ok {
            return Ok(None);
        }
        // SAFETY: `rm.emit_cnts` covers `aff.len()` entries.
        let emit_cnts = unsafe { opt_slice(rm.emit_cnts, aff.len()) }.to_vec();
        let local_offs: Vec<u32> = c_aff.iter().map(|a| a.local_off).collect();
        let mut emit_total = 0usize;
        for (lo, cnt) in local_offs.iter().zip(emit_cnts.iter()) {
            emit_total = emit_total.max((*lo as usize) + (*cnt as usize));
        }
        // SAFETY: `rm.emit_runs` covers `emit_total` entries.
        let emit_runs: Vec<V3GenRun> = unsafe { opt_slice(rm.emit_runs, emit_total) }
            .iter()
            .map(|r| V3GenRun {
                local_base: r.local_base,
                part_gen: r.part_gen,
                physical_first: r.physical_first,
                granule_count: r.granule_count,
            })
            .collect();
        let has_extra_or_rem = rm.extra.n > 0 || rm.nrem_retired > 0;
        let nprod = rm.extra.nprod;
        let new_max_gen = rm.max_gen;
        // Free the temporary run buffers from remap now that Rust owns copies.
        if !rm.emit_runs.is_null() {
            // SAFETY: host-allocated by remap.
            unsafe { sift_host_free(rm.emit_runs.cast()) };
            rm.emit_runs = ptr::null_mut();
        }
        if !rm.emit_cnts.is_null() {
            // SAFETY: host-allocated by remap.
            unsafe { sift_host_free(rm.emit_cnts.cast()) };
            rm.emit_cnts = ptr::null_mut();
        }
        self.remap_out = Some(rm);
        Ok(Some(V3RemapFallback {
            has_extra_or_rem,
            nprod,
            new_max_gen,
            emit_runs,
            emit_cnts,
            local_offs,
        }))
    }

    fn discard_remap_fallback(&mut self) {
        if let Some(mut rm) = self.remap_out.take() {
            free_remap_allocs(&mut rm);
        }
    }

    fn crc32c(&self, buf: &[u8]) -> u32 {
        // SAFETY: pure CRC function over valid byte slice.
        unsafe { (self.crc_cb)(buf.as_ptr(), buf.len() as u64) }
    }
}

/// Executes full V3 compaction handoff planning and binary `v3_part_dir` assembly.
///
/// # Safety
/// All non-null pointers must be valid for their respective counts.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_lineage_plan_v3_exec(
    old: *const c_void,
    part_dir: *const CSiftScopeSection,
    root_v3: *const CScopeRootV3,
    old_nparts: u32,
    old_total_g: u64,
    old_max_gen: u64,
    diff: *const CSiftF2PartDiff,
    log: *const CSiftLineageLog,
    absorbed: *const c_void,
    read_bloom: u64,
    allow_extra: bool,
    map_holds_cb: LhMapHoldsFn,
    find_part_cb: LhV3FindPartFn,
    remap_cb: LhV3RemapFn,
    crc_cb: LhV3CrcFn,
    out: *mut CLineageHandoffOut,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid pointers to `root_v3`, `diff`, `log`, `out`.
        let (r_in, d_in, l_in) = unsafe { (&*root_v3, &*diff, &*log) };
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let events = unsafe { build_event_inputs(l_in, absorbed, read_bloom, map_holds_cb) }?;
        // SAFETY: `diff.retired` / `diff.added` cover their lengths.
        let retired = unsafe { opt_slice(d_in.retired, d_in.nretired as usize) };
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let added = unsafe { opt_slice(d_in.added, d_in.nadded as usize) };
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
        let mut host = PgV3Host {
            old,
            part_dir,
            diff,
            log,
            read_bloom,
            find_part_cb,
            remap_cb,
            crc_cb,
            remap_out: None,
        };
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
            // SAFETY: writes zeroed false result.
            unsafe { (*out).ok = false };
            return Ok(());
        };
        let dir_buf = host_palloc(plan.v3_part_dir.len() + 1, false)?.cast::<u8>();
        // SAFETY: `dir_buf` holds `plan.v3_part_dir.len() + 1` bytes.
        unsafe {
            let dst = opt_slice_mut(dir_buf, plan.v3_part_dir.len() + 1);
            dst[..plan.v3_part_dir.len()].copy_from_slice(&plan.v3_part_dir);
            dst[plan.v3_part_dir.len()] = 0;
        }
        let (ex_parts, ex_bytes, nextra, min_extra, nprod, swaps_ptr, nswaps, rem_ptr, nrem) =
            match plan.extra {
                V3ExtraSource::Pure {
                    extra_indices,
                    nprod,
                    gen_swaps,
                } => {
                    // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
                    let (ep, eb) = unsafe { materialize_extra_parts(d_in, &extra_indices) }?;
                    let c_swaps: Vec<CSiftScopeGenSwap> = gen_swaps
                        .iter()
                        .map(|&(old_gen, new_gen)| CSiftScopeGenSwap { old_gen, new_gen })
                        .collect();
                    let sp = if c_swaps.is_empty() {
                        ptr::null_mut()
                    } else {
                        copy_to_host(&c_swaps)?
                    };
                    (
                        ep,
                        eb,
                        extra_indices.len() as u32,
                        0u32,
                        nprod,
                        sp,
                        c_swaps.len() as u32,
                        ptr::null_mut(),
                        0u32,
                    )
                }
                V3ExtraSource::RemapFallback { nprod } => {
                    let rm = host.remap_out.take().unwrap_or(CSiftHandoffRemap {
                        extra: super::lineage_remap_ffi::CSiftHandoffExtra {
                            parts: ptr::null_mut(),
                            bytes: ptr::null_mut(),
                            n: 0,
                            min_added: 0,
                            nprod,
                            pad: 0,
                        },
                        gen_swaps: ptr::null_mut(),
                        ngen_swaps: 0,
                        pad0: 0,
                        max_gen: plan.new_max_gen,
                        rem_retired: ptr::null_mut(),
                        nrem_retired: 0,
                        pad1: 0,
                        emit_runs: ptr::null_mut(),
                        emit_cnts: ptr::null_mut(),
                    });
                    (
                        rm.extra.parts,
                        rm.extra.bytes,
                        rm.extra.n,
                        rm.extra.min_added,
                        rm.extra.nprod,
                        rm.gen_swaps,
                        rm.ngen_swaps,
                        rm.rem_retired,
                        rm.nrem_retired,
                    )
                }
            };
        // SAFETY: `out` is valid and writable.
        unsafe {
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
        }
        Ok(())
    })
}

/// Executes full legacy (non-V3) partmap compaction handoff planning.
///
/// # Safety
/// All non-null pointers must be valid for their respective counts.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_lineage_plan_map_exec(
    partmap: *const CSiftScopeSection,
    part_owner: *const CSiftScopeSection,
    old_nparts: u32,
    old_total_g: u64,
    old_max_gen: u64,
    diff: *const CSiftF2PartDiff,
    log: *const CSiftLineageLog,
    absorbed: *const c_void,
    read_bloom: u64,
    allow_extra: bool,
    map_holds_cb: LhMapHoldsFn,
    out: *mut CLineageHandoffOut,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let (pm_sec, ow_sec, d_in, l_in) = unsafe { (&*partmap, &*part_owner, &*diff, &*log) };
        let np = old_nparts as usize;
        let mut pm_bytes = vec![0u8; np * size_of::<CSiftScopePartMapEntry>()];
        if !pm_bytes.is_empty() {
            crate::guard::host_try(|eb| {
                // SAFETY: reads `pm_bytes.len()` bytes from `partmap`.
                unsafe {
                    sift_f2b_hook_bytes_read(
                        pm_sec,
                        0,
                        pm_bytes.len() as u64,
                        pm_bytes.as_mut_ptr().cast(),
                        eb,
                    )
                }
            })?;
        }
        let ow_bytes = if ow_sec.len > 0 {
            let mut buf = vec![0u8; np * size_of::<u64>()];
            if !buf.is_empty() {
                crate::guard::host_try(|eb| {
                    // SAFETY: reads `buf.len()` bytes from `part_owner`.
                    unsafe {
                        sift_f2b_hook_bytes_read(
                            ow_sec,
                            0,
                            buf.len() as u64,
                            buf.as_mut_ptr().cast(),
                            eb,
                        )
                    }
                })?;
            }
            Some(buf)
        } else {
            None
        };
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let events = unsafe { build_event_inputs(l_in, absorbed, read_bloom, map_holds_cb) }?;
        // SAFETY: `diff.retired` / `diff.added` cover their lengths.
        let retired = unsafe { opt_slice(d_in.retired, d_in.nretired as usize) };
        // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
        let added = unsafe { opt_slice(d_in.added, d_in.nadded as usize) };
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
            // SAFETY: writes false output.
            unsafe { (*out).ok = false };
            return Ok(());
        };
        let arrays = super::scope_state_ffi::alloc_handoff_map_arrays(&plan)?;
        let (extra_added, extra_added_bytes) =
            // SAFETY: caller guarantees valid FFI pointers for their declared lengths.
            unsafe { materialize_extra_parts(d_in, &plan.extra_indices) }?;
        // SAFETY: `out` is valid and writable.
        unsafe {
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
        }
        Ok(())
    })
}
