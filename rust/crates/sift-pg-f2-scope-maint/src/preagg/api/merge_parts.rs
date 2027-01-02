use super::super::dict::{load_part_dict, merge_part_dicts};
use super::super::distinct::SiftDictEnc;
use super::super::merge::{SidecarReader, SiftPreaggMergeDictsC, emit_merged_groups};
use super::super::payload::{Payload, PayloadSection, PayloadShape, open_payload};
use super::super::soa_pack::{SiftPreaggSketchSpec, sift_preagg_v2_assemble};
use super::super::v2_join::{sift_preagg_same_cube, sift_preagg_v2_cells_fit};
use super::delta_merge::{
    MemoryContextDelete, MemoryContextReset, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DICT_PART_MAX, SIFT_PAG_AGG_CAP,
    SIFT_PAG_HAS_PACKED_DIST, SIFT_PREAGG_GRANULE, SIFT_STAT_PREAGG_DICT_MERGE_VALUES, sift_f2c_current_mem_ctx,
    sift_host_preagg_check_interrupts, sift_mem_allocset_create, sift_preagg_contrib_patch_parts, sift_stat_add,
};
use super::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
use super::{CPreaggMergePart, CPreaggSectionOpener};
use crate::c::sift_host_free;
use crate::f2::preagg::common::host_alloc_array;
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::shared::{CPreaggGran, CPreaggPart, SiftPartBuf, SiftPreaggCubeDesc};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PCUBE_NULL_GROUPS;
use sift_f2_preagg::merge::merge_cell;
use sift_f2_preagg::merge_exec::MergeGroupsState;
use sift_f2_preagg::wire::{PreaggCell, WireLayout};
use sift_f2_preagg::wire::{PreaggSketchSpec, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_SKETCHES};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::SiftPartDictC;
/* ---- 2. Merge & dictionary union replacing col/f2/preagg/merge.c ---- */
pub unsafe extern "C" fn sift_preagg_merge_dictionary(
    source: *const *const SiftPartDictC,
    n: c_int,
    out: *mut *mut SiftDictEnc,
) -> bool {
    unsafe {
        *out = ptr::null_mut();
        let mut total = 0u64;
        let source_s = sift_pg_base::guard::opt_slice(source, n.max(0) as usize);
        for p in 0..(n.max(0) as usize) {
            total += u64::from((*source_s[p]).n);
        }
        if total == 0 {
            return true;
        }
        let est = total * 4
            + total.min(u64::from(SIFT_DICT_PART_MAX)) * (size_of::<*const c_char>() as u64 + 4)
            + (n as u64) * (40 + size_of::<usize>() as u64);
        if est > SIFT_PAG_AGG_CAP {
            return false;
        }
        let mut ok = false;
        let source_refs: Vec<&SiftPartDictC> = source_s.iter().map(|&d| &*d).collect();
        pg_global::result(|| {
            if let Some(merged) = merge_part_dicts(&source_refs, SIFT_DICT_PART_MAX as usize)? {
                *out = merged;
                ok = true;
            }
            Ok(())
        });
        ok
    }
}
pub(crate) unsafe fn sift_preagg_union_part_dicts(
    index: Option<&sift_abi::HostRel>,
    leaf: c_int,
    parts: *const *const sift_pg_col::host::types::CSiftPart,
    n: c_int,
    image: bool,
    out: *mut *mut SiftDictEnc,
    part_codes: *mut *const u32,
) -> bool {
    unsafe {
        let nu = n.max(0) as usize;
        let source = host_alloc_array::<*const SiftPartDictC>(nu, false);
        let empty = SiftPartDictC::default();
        let source_s = sift_pg_base::guard::opt_slice_mut(source, nu);
        let parts_s = sift_pg_base::guard::opt_slice(parts, nu);
        for p in 0..nu {
            let d = load_part_dict(index, &*parts_s[p], leaf);
            if d.is_null() {
                if !image {
                    return false;
                }
                source_s[p] = &empty;
            } else {
                source_s[p] = d;
            }
        }
        if !sift_preagg_merge_dictionary(source, n, out) {
            return false;
        }
        if !(*out).is_null() {
            sift_stat_add(SIFT_STAT_PREAGG_DICT_MERGE_VALUES, i64::from((**out).nrows));
            let mut at = 0usize;
            let part_codes_s = sift_pg_base::guard::opt_slice_mut(part_codes, nu);
            let source_s = sift_pg_base::guard::opt_slice(source, nu);
            for p in 0..nu {
                part_codes_s[p] = (**out).row_codes.add(at);
                at += (*source_s[p]).n as usize;
            }
        }
        true
    }
}
pub unsafe fn sift_preagg_cell_merge(cd: *const SiftPreaggCubeDesc, out: *mut c_void, inp: *const c_void) -> bool {
    unsafe {
        let cd = &*cd;
        let out = opt_slice_mut(out.cast::<u8>(), cd.cell_size());
        crate::pg_result_val(None, || {
            let mut cell = PreaggCell::decode_aos(cd, WireLayout::LegacyRc8, out)?;
            let other = PreaggCell::decode_aos(cd, WireLayout::LegacyRc8, opt_slice(inp.cast::<u8>(), cd.cell_size()))?;
            let mut enc = Vec::with_capacity(out.len());
            if !merge_cell(cd, &mut cell, &other) {
                return Ok(false);
            }
            cell.encode_aos_into(cd, WireLayout::LegacyRc8, &mut enc);
            let fits = enc.len() == out.len();
            if fits {
                out.copy_from_slice(&enc);
            }
            Ok(fits)
        })
    }
}
/// Opens a section that is in no part yet, or returns null if it is not one of a preaggregate.
///
/// # Safety
/// The index of the opener is open, and the part lives in the current context.
pub(crate) fn sift_preagg_section_open(
    op: &CPreaggSectionOpener,
    section: &[u8],
    rows: u64,
    ngranules: u32,
) -> *mut CPreaggPart {
    let shape =
        PayloadShape { level: u16::from(op.level), ncols: op.ncols, rows, ngranules, granule_rows: op.granule_rows };
    let payload = Payload::new(PayloadSection::new(SiftSectionTag::SecPreagg, section));
    // SAFETY: the caller upholds the same contract.
    unsafe {
        let (part, _) = crate::pg_result_val(op.index.cast::<sift_abi::HostRel>().as_ref(), || {
            payload.in_memory(&*op.index, shape)
        });
        sift_preagg_part_open(op.index, part)
    }
}
fn merge_state(cube: SiftPreaggCubeDesc, sketches: &[SiftPreaggSketchSpec], packed: bool) -> MergeGroupsState {
    let used = sketches.iter().take(usize::from(cube.nsketches));
    let specs = used.map(|s| PreaggSketchSpec { leaf: s.leaf, kind: s.kind, k: s.k, pad: s.pad }).collect();
    MergeGroupsState::new(cube, specs, packed)
}
fn started(groups: &mut Option<MergeGroupsState>) -> Result<&mut MergeGroupsState, SiftError> {
    groups.as_mut().ok_or_else(|| SiftError::invariant("groups are merged before their cube is known"))
}
/// Merges the sections of `n` inputs. Returns `None` if they cannot be merged.
///
/// # Safety
/// The inputs are open, and the current context outlives `'a`.
pub(crate) fn sift_preagg_merge_inputs<'a>(
    read: &mut dyn FnMut(usize) -> CPreaggMergePart,
    n: c_int,
    ng: u64,
    flags: u32,
    granularity: c_int,
    dicts: Option<&SiftPreaggMergeDictsC>,
) -> Option<&'a [u8]> {
    unsafe {
        let by_granule = granularity == SIFT_PREAGG_GRANULE as i32;
        if n <= 0 || (ng + 1) * 4 > SIFT_PAG_AGG_CAP {
            return None;
        }
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let cx = sift_mem_allocset_create(outer.cast(), c"sift merge preagg parts".as_ptr());
        let input_cx = sift_mem_allocset_create(cx.cast(), c"sift merge preagg input".as_ptr());
        let mut cx_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()));
        // The state lives in the context, so that an error frees it with the context.
        let owned = crate::pg_result_val(None, || McxtRef::from_raw(cx.cast()).own(None::<MergeGroupsState>));
        let groups = owned.into_mut()?;
        const EMPTY_BUF: SiftPartBuf = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
        let mut cube = <[SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES] as FromZeros>::new_zeroed();
        let mut sketches =
            <[[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]; SIFT_PREAGG_MAX_CUBES] as FromZeros>::new_zeroed();
        let mut cells = [EMPTY_BUF; SIFT_PREAGG_MAX_CUBES];
        let mut dist = EMPTY_BUF;
        let mut first = [ptr::null_mut::<u32>(); SIFT_PREAGG_MAX_CUBES];
        let mut ncubes: c_int = 1;
        let (mut merged, mut len) = (ptr::null_mut(), 0u64);
        'done: {
            let mut k: c_int = 0;
            loop {
                if k >= ncubes {
                    break;
                }
                let ku = k as usize;
                let (mut gout, mut ngroups, mut covered) = (0u32, 0u32, true);
                first[ku] = sift_pg_base::pg::error::callback_result(alloc_typed::<u32>(ng as usize + 1, true));
                for p in 0..n {
                    let _input_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(input_cx.cast());
                    let inp = read(p as usize);
                    let Some(src) = inp.part.as_ref() else {
                        break 'done;
                    };
                    if k == 0 && p == 0 {
                        ncubes = i32::from(src.hdr.ncubes);
                        if ncubes < 1 || ncubes as usize > SIFT_PREAGG_MAX_CUBES {
                            break 'done;
                        }
                    } else if i32::from(src.hdr.ncubes) != ncubes {
                        break 'done;
                    }
                    let mut shape = src.cube[ku];
                    if p == 0 {
                        cube[ku] = shape;
                        sketches[ku] = src.sketches[ku];
                        *groups = Some(merge_state(shape, &sketches[ku], (flags & SIFT_PAG_HAS_PACKED_DIST) != 0));
                    }
                    shape.max_groups_per_gran = cube[ku].max_groups_per_gran;
                    let sk_bytes = (cube[ku].nsketches as usize) * size_of::<SiftPreaggSketchSpec>();
                    let sk_same = sk_bytes == 0
                        || sift_pg_base::guard::opt_slice(sketches[ku].as_ptr().cast::<u8>(), sk_bytes)
                            == sift_pg_base::guard::opt_slice(src.sketches[ku].as_ptr().cast::<u8>(), sk_bytes);
                    if !sift_preagg_same_cube(&cube[ku], &shape) || !sk_same {
                        break 'done;
                    }
                    cube[ku].flags |= shape.flags & SIFT_PCUBE_NULL_GROUPS;
                    drop(_input_mcxt);
                    let g0 = inp.first_gran;
                    let gn = if inp.ngrans > 0 { inp.ngrans } else { src.hdr.ngranules };
                    if u64::from(g0) + u64::from(gn) > u64::from(src.hdr.ngranules) {
                        break 'done;
                    }
                    for g in g0..(g0 + gn) {
                        let mut gran = CPreaggGran::default();
                        sift_host_preagg_check_interrupts();
                        sift_preagg_gran_read(inp.rel, src, k, g, &mut gran);
                        if gran.ncells == 0 {
                            sift_pg_base::guard::free_opt(gran.cells);
                            covered = false;
                            if by_granule {
                                *first[ku].add((gout + 1) as usize) = *first[ku].add(gout as usize);
                                gout += 1;
                            }
                            continue;
                        }
                        let mut ok = false;
                        crate::pg_result(inp.rel, || {
                            let (groups, sidecars) = (started(groups)?, SidecarReader::new(inp.rel, &gran));
                            ok = groups.merge_granule(
                                opt_slice(gran.cells.cast::<u8>(), gran.ncells as usize * cube[ku].cell_size()),
                                gran.ncells as usize,
                                &|leaf, code| inp.codes.as_ref().map_or(code, |codes| codes.map(leaf, code)),
                                &|leaf| dicts.and_then(|d| d.dict_len(leaf)),
                                &mut |off, len| sidecars.sketch(off, len),
                                &mut |dref| sidecars.distinct(dref),
                            )?;
                            ngroups = groups.ngroups();
                            Ok(())
                        });
                        sift_host_free(gran.cells);
                        if !ok {
                            break 'done;
                        }
                        if by_granule {
                            let mut emitted = false;
                            pg_global::result(|| {
                                emitted = emit_merged_groups(started(groups)?, dicts, &mut cells[ku], &mut dist)?;
                                Ok(())
                            });
                            if !emitted {
                                break 'done;
                            }
                            let nc = cells[ku].len / cube[ku].cell_size() as u64;
                            if !sift_preagg_v2_cells_fit(k + 1, cube.as_ptr(), ng as u32, cells.as_ptr(), &dist, nc) {
                                break 'done;
                            }
                            gout += 1;
                            *first[ku].add(gout as usize) = nc as u32;
                            ngroups = 0;
                        }
                    }
                    MemoryContextReset(input_cx.cast());
                }
                if !by_granule {
                    let nc = if covered { ngroups } else { 0 };
                    let mut emitted = true;
                    if covered {
                        pg_global::result(|| {
                            emitted = emit_merged_groups(started(groups)?, dicts, &mut cells[ku], &mut dist)?;
                            Ok(())
                        });
                    }
                    if !emitted
                        || !sift_preagg_v2_cells_fit(k + 1, cube.as_ptr(), 1, cells.as_ptr(), &dist, u64::from(nc))
                    {
                        break 'done;
                    }
                    *first[ku].add(1) = nc;
                    cube[ku].max_groups_per_gran = cube[ku].max_groups_per_gran.max(nc);
                }
                k += 1;
            }
            cx_mcxt.take();
            merged = sift_preagg_v2_assemble(
                ncubes,
                cube.as_ptr(),
                sketches.as_ptr(),
                ng as u32,
                flags,
                first.as_ptr(),
                cells.as_ptr(),
                &dist,
                &mut len,
            );
        }
        cx_mcxt.take();
        MemoryContextDelete(cx.cast());
        (!merged.is_null()).then(|| opt_slice(merged.cast::<u8>(), len as usize))
    }
}
/// Merges the sections of parts. Returns `None` if they cannot be merged.
///
/// # Safety
/// As for `sift_preagg_merge_inputs`.
pub(crate) fn merge_parts<'a>(
    parts: &[CPreaggMergePart],
    granularity: c_int,
    dicts: Option<&SiftPreaggMergeDictsC>,
) -> Option<&'a [u8]> {
    let by_granule = granularity == SIFT_PREAGG_GRANULE as i32;
    let (mut ng, mut flags) = (u64::from(!by_granule), 0);
    for input in parts {
        // SAFETY: the inputs are open.
        let source = unsafe { input.part.as_ref() }?;
        if u64::from(input.first_gran) + u64::from(input.ngrans) > u64::from(source.hdr.ngranules) {
            return None;
        }
        flags |= source.hdr.flags;
        if by_granule {
            ng += u64::from(if input.ngrans > 0 { input.ngrans } else { source.hdr.ngranules });
        }
    }
    // SAFETY: the caller upholds the same contract.
    sift_preagg_merge_inputs(&mut |at| parts[at], parts.len() as c_int, ng, flags, granularity, dicts)
}
pub unsafe extern "C" fn sift_preagg_merge_parts(
    parts: *const CPreaggMergePart,
    n: c_int,
    granularity: c_int,
    dicts: *const SiftPreaggMergeDictsC,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: the caller passes `n` open parts.
    unsafe {
        let merged = merge_parts(opt_slice(parts, n.max(0) as usize), granularity, dicts.as_ref());
        *len = merged.map_or(0, |section| section.len() as u64);
        merged.map_or(ptr::null_mut(), |section| section.as_ptr().cast_mut().cast())
    }
}
/// The payload of the whole index once the `nret` members that `current` no longer has have left `prior`.
/// Returns `None` if they cannot be taken out of it.
///
/// # Safety
/// The ledgers are those of `index`, and the current context outlives `'a`.
pub(crate) fn global_subtract_ledger<'a>(
    index: &HostRel,
    previous: &SiftDerivedLedger,
    current: &SiftDerivedLedger,
    prior: &SiftDerivedRecord,
    nret: usize,
) -> Result<Option<Payload<'a>>, SiftError> {
    // SAFETY: the caller upholds the same contract.
    let open = |record: &SiftDerivedRecord| open_payload(index, &record.part);
    let from = open(prior)?;
    let mut retired = Vec::with_capacity(nret);
    for at in 0..previous.len() {
        if retired.len() == nret {
            break;
        }
        let record = previous.record(at)?;
        if record.link.flags & SIFT_DERIVED_GLOBAL_MEMBER == 0 {
            continue;
        }
        let now = current.find(record.link.src_gen)?;
        if now.is_none_or(|(_, now)| now.link.derived_gen != record.link.derived_gen) {
            retired.push(open(&record)?);
        }
    }
    if retired.len() != nret {
        return Ok(None);
    }
    // SAFETY: as above.
    let left = guard(|| unsafe { sift_preagg_contrib_patch_parts(&*index.as_ptr(), from, &retired, &[]) })?;
    let Some(left) = left else {
        return Ok(None);
    };
    let mut payload = Payload::new(PayloadSection::new(SiftSectionTag::SecPreagg, left));
    // SAFETY: as above.
    unsafe { payload.push_copy(index, &*from, SiftSectionTag::SecDicts) }?;
    Ok(Some(payload))
}
