use super::super::derived_ledger_api::{sift_derived_get, sift_derived_record};
use super::super::dict::merge_part_dicts;
use super::super::distinct::SiftDictEnc;
use super::super::merge::{SidecarReader, SiftPreaggMergeDictsC, emit_merged_groups};
use super::super::soa_pack::{SiftPreaggSketchSpec, sift_preagg_v2_assemble};
use super::super::v2_join::{sift_preagg_same_cube, sift_preagg_v2_cells_fit};
use super::delta_merge::{
    MemoryContextDelete, MemoryContextReset, PgMcxtCallback, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_PART_ID,
    SIFT_DICT_KIND_STR, SIFT_DICT_PART_MAX, SIFT_PAG_AGG_CAP, SIFT_PAG_HAS_PACKED_DIST, SIFT_PREAGG_GRANULE,
    SIFT_STAT_PREAGG_DICT_MERGE_VALUES, register_reset_callback, sift_f2c_current_mem_ctx,
    sift_host_preagg_check_interrupts, sift_manifest_new_gen, sift_mem_allocset_create, sift_part_dict_load,
    sift_part_in_memory, sift_part_open_desc, sift_part_read_section, sift_part_write, sift_preagg_contrib_patch_parts,
    sift_stat_add,
};
use super::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
use super::{CPreaggMergePart, CPreaggSectionOpener};
use crate::c::sift_host_free;
use crate::f2::preagg::common::host_alloc_array;
use crate::host::{host_alloc_bytes, sift_part_section};
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::shared::{CPartIn, CPreaggGran, CPreaggPart, CSecInput, SiftPartBuf, SiftPartDesc, SiftPreaggCubeDesc};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PCUBE_NULL_GROUPS;
use sift_f2_preagg::merge::merge_cell;
use sift_f2_preagg::merge_exec::MergeGroupsState;
use sift_f2_preagg::wire::{PreaggCell, WireLayout};
use sift_f2_preagg::wire::{PreaggSketchSpec, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_SKETCHES};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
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
        pg_global::result(|| {
            if let Some(merged) = merge_part_dicts(source_s, SIFT_DICT_PART_MAX as usize)? {
                *out = merged;
                ok = true;
            }
            Ok(())
        });
        ok
    }
}
pub(crate) unsafe fn sift_preagg_union_part_dicts(
    index: *mut sift_abi::HostRel,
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
            let d = sift_part_dict_load(index, parts_s[p], leaf, SIFT_DICT_KIND_STR as i32);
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
        crate::pg_result_val(ptr::null_mut(), || {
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
pub(crate) unsafe fn sift_preagg_section_open(
    opener: *const CPreaggSectionOpener,
    data: *const u8,
    len: u64,
    rows: u64,
    ngranules: u32,
) -> *mut CPreaggPart {
    unsafe {
        let op = &*opener;
        let sec = [CSecInput {
            tag: sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
            data,
            len,
            ..CSecInput::default()
        }];
        let mut pin = CPartIn::default();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = u16::from(op.level);
        pin.ncols = op.ncols as u16;
        pin.nrows = rows;
        pin.ngranules = ngranules;
        pin.granule_rows = op.granule_rows;
        pin.sections = sec.as_ptr();
        pin.nsections = 1;
        pin.inline_extent_cap = -1;
        let mut desc = <SiftPartDesc as FromZeros>::new_zeroed();
        let part = sift_part_in_memory(op.index, &pin, &mut desc);
        sift_preagg_part_open(op.index, part)
    }
}
/// Owns the merge state of one cube on behalf of a memory context, so that an error frees it with the context.
struct MergeGuard {
    cb: PgMcxtCallback,
    groups: *mut MergeGroupsState,
}
impl MergeGuard {
    unsafe fn register(cx: *mut sift_abi::HostMemCtx) -> *mut Self {
        unsafe {
            let guard = host_alloc_array::<Self>(1, true);
            (*guard).cb = PgMcxtCallback { func: Some(merge_guard_cb), arg: guard.cast(), next: ptr::null_mut() };
            register_reset_callback(cx, &raw mut (*guard).cb);
            guard
        }
    }
    unsafe fn start(&mut self, cube: SiftPreaggCubeDesc, sketches: &[SiftPreaggSketchSpec], packed: bool) {
        let used = sketches.iter().take(usize::from(cube.nsketches));
        let specs = used.map(|s| PreaggSketchSpec { leaf: s.leaf, kind: s.kind, k: s.k, pad: s.pad }).collect();
        unsafe { self.clear() };
        self.groups = Box::into_raw(Box::new(MergeGroupsState::new(cube, specs, packed)));
    }
    unsafe fn clear(&mut self) {
        unsafe { sift_pg_base::guard::drop_raw_box_opt(&mut self.groups) };
    }
}
unsafe extern "C" fn merge_guard_cb(arg: *mut c_void) {
    unsafe { (*arg.cast::<MergeGuard>()).clear() };
}
pub(crate) unsafe fn sift_preagg_merge_inputs(
    read: &mut dyn FnMut(usize) -> CPreaggMergePart,
    n: c_int,
    ng: u64,
    flags: u32,
    granularity: c_int,
    dicts: *const SiftPreaggMergeDictsC,
    len: *mut u64,
) -> *mut c_void {
    unsafe {
        let by_granule = granularity == SIFT_PREAGG_GRANULE as i32;
        *len = 0;
        if n <= 0 || (ng + 1) * 4 > SIFT_PAG_AGG_CAP {
            return ptr::null_mut();
        }
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let cx = sift_mem_allocset_create(outer.cast(), c"sift merge preagg parts".as_ptr());
        let input_cx = sift_mem_allocset_create(cx.cast(), c"sift merge preagg input".as_ptr());
        let mut cx_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()));
        let mg = MergeGuard::register(cx.cast());
        let dicts = dicts.as_ref();
        const EMPTY_BUF: SiftPartBuf = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
        let mut cube = <[SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES] as FromZeros>::new_zeroed();
        let mut sketches =
            <[[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]; SIFT_PREAGG_MAX_CUBES] as FromZeros>::new_zeroed();
        let mut cells = [EMPTY_BUF; SIFT_PREAGG_MAX_CUBES];
        let mut dist = EMPTY_BUF;
        let mut first = [ptr::null_mut::<u32>(); SIFT_PREAGG_MAX_CUBES];
        let mut ncubes: c_int = 1;
        let mut result: *mut c_void = ptr::null_mut();
        'done: {
            let mut k: c_int = 0;
            loop {
                if k >= ncubes {
                    break;
                }
                let ku = k as usize;
                let (mut gout, mut ngroups, mut covered) = (0u32, 0u32, true);
                first[ku] = host_alloc_bytes(((ng as usize) + 1) * size_of::<u32>(), true).cast::<u32>();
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
                        (*mg).start(shape, &sketches[ku], (flags & SIFT_PAG_HAS_PACKED_DIST) != 0);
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
                            let (groups, sidecars) = (&mut *(*mg).groups, SidecarReader::new(inp.rel, &gran));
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
                                emitted = emit_merged_groups(&mut *(*mg).groups, dicts, &mut cells[ku], &mut dist)?;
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
                            emitted = emit_merged_groups(&mut *(*mg).groups, dicts, &mut cells[ku], &mut dist)?;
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
            result = sift_preagg_v2_assemble(
                ncubes,
                cube.as_ptr(),
                sketches.as_ptr(),
                ng as u32,
                flags,
                first.as_ptr(),
                cells.as_ptr(),
                &dist,
                len,
            );
        }
        cx_mcxt.take();
        MemoryContextDelete(cx.cast());
        result
    }
}
pub unsafe extern "C" fn sift_preagg_merge_parts(
    parts: *const CPreaggMergePart,
    n: c_int,
    granularity: c_int,
    dicts: *const SiftPreaggMergeDictsC,
    len: *mut u64,
) -> *mut c_void {
    unsafe {
        let by_granule = granularity == SIFT_PREAGG_GRANULE as i32;
        let mut ng: u64 = if by_granule { 0 } else { 1 };
        let mut flags = 0u32;
        *len = 0;
        let parts_s = sift_pg_base::guard::opt_slice(parts, n.max(0) as usize);
        for mp in parts_s {
            let Some(src) = mp.part.as_ref() else {
                return ptr::null_mut();
            };
            if u64::from(mp.first_gran) + u64::from(mp.ngrans) > u64::from(src.hdr.ngranules) {
                return ptr::null_mut();
            }
            flags |= src.hdr.flags;
            if by_granule {
                ng += u64::from(if mp.ngrans > 0 { mp.ngrans } else { src.hdr.ngranules });
            }
        }
        sift_preagg_merge_inputs(&mut |at| parts_s[at], n, ng, flags, granularity, dicts, len)
    }
}
pub(crate) unsafe fn sift_preagg_global_subtract_ledger(
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    current: *const SiftDerivedLedger,
    prior: *const SiftDerivedRecord,
    nret: c_int,
    ncols: c_int,
    total_nrows: u64,
    write_direct: bool,
    out_record: &mut SiftDerivedRecord,
    out_desc: &mut SiftPartDesc,
) -> *const sift_pg_col::host::types::CSiftPart {
    unsafe {
        let retired = host_alloc_bytes((nret.max(1) as usize) * size_of::<*const c_void>(), false)
            .cast::<*const sift_pg_col::host::types::CSiftPart>();
        let mut item = SiftDerivedRecord::default();
        let mut nr: c_int = 0;
        let pp = sift_part_open_desc(index, &(*prior).part, SIFT_DERIVED_PART_ID);
        for i in 0..(*previous).n {
            if nr >= nret {
                break;
            }
            let r = &*(sift_derived_get(previous, i, &mut item));
            if (r.link.flags & SIFT_DERIVED_GLOBAL_MEMBER) == 0 {
                continue;
            }
            let cur = sift_derived_record(current, r.link.src_gen);
            if cur.is_null() || (*cur).link.derived_gen != r.link.derived_gen {
                *retired.add(nr as usize) = sift_part_open_desc(index, &r.part, SIFT_DERIVED_PART_ID);
                nr += 1;
            }
        }
        if nr != nret {
            return ptr::null();
        }
        let mut sub_len = 0u64;
        let sub = sift_preagg_contrib_patch_parts(index, pp, retired, nr, ptr::null(), 0, &mut sub_len);
        if sub.is_null() {
            return ptr::null();
        }
        let mut sec = [CSecInput::default(); 2];
        sec[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
        sec[0].data = sub.cast();
        sec[0].len = sub_len;
        let mut pin = CPartIn::default();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = 1;
        pin.ncols = ncols as u16;
        pin.nrows = total_nrows;
        pin.ngranules = 1;
        pin.sections = sec.as_ptr();
        pin.nsections = 1;
        pin.inline_extent_cap = -1;
        if !sift_part_section(pp, sift_f2_wire::tags::SiftSectionTag::SecDicts as u16).is_null() {
            let mut dlen = 0u64;
            let ddata =
                sift_part_read_section(index, pp, sift_f2_wire::tags::SiftSectionTag::SecDicts as u16, &mut dlen);
            if !ddata.is_null() && dlen > 0 {
                sec[1].tag = sift_f2_wire::tags::SiftSectionTag::SecDicts as u16;
                sec[1].data = ddata.cast();
                sec[1].len = dlen;
                pin.nsections = 2;
            }
        }
        pin.sections = sec.as_ptr();
        if write_direct {
            let pgen = sift_manifest_new_gen(index, 1);
            pin.part_gen = pgen;
            out_record.link.derived_gen = pgen;
            (*(&raw mut pin._pad3).cast::<bool>()) = true;
            out_record.part = sift_part_write(index, &pin);
            return pp;
        }
        sift_part_in_memory(index, &pin, out_desc)
    }
}
