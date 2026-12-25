//! Preaggregate merging & dictionary union replacing `src/col/f2/preagg/merge.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::format::SIFT_PCUBE_NULL_GROUPS;
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_SKETCHES};

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2_derived_compact_ffi::{SiftPartBuf, SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartIn, CSecInput};
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2_pc_ffi::preagg_v2_wire::{CPreaggGran, CPreaggPart};

use super::super::derived_abi::{SiftDerivedLedger, SiftDerivedRecord};
use super::super::derived_ledger_api::{sift_derived_get, sift_derived_record};
use super::super::preagg_corr_ffi::sift_rs_preagg_combine_cell;
use super::super::preagg_distinct::SiftDictEnc;
use super::super::preagg_merge_ffi::{
    SiftPreaggMergeDictsC, sift_rs_preagg_merge_emit_groups, sift_rs_preagg_merge_granule,
    sift_rs_preagg_merge_groups_free, sift_rs_preagg_merge_groups_new,
};
use super::super::preagg_ops::{
    SiftPartDictC, sift_rs_preagg_merge_dictionary, sift_rs_preagg_sort_dictionary,
};
use super::super::preagg_soa_pack::{SiftPreaggSketchSpec, sift_preagg_v2_assemble};
use super::super::preagg_v2_join::{sift_preagg_same_cube, sift_preagg_v2_cells_fit};
use super::delta_merge::{
    MemoryContextDelete, MemoryContextRegisterResetCallback, MemoryContextReset,
    MemoryContextSwitchTo, MergeGuard, MergeIoCtx, PgMcxtCallback, SIFT_DERIVED_GLOBAL_MEMBER,
    SIFT_DERIVED_PART_ID, SIFT_DICT_KIND_STR, SIFT_DICT_PART_MAX, SIFT_PAG_AGG_CAP,
    SIFT_PAG_HAS_PACKED_DIST, SIFT_PREAGG_GRANULE, SIFT_STAT_PREAGG_DICT_MERGE_VALUES,
    SIFT_STAT_PREAGG_DICT_SORT_VALUES, sift_f2c_current_mem_ctx, sift_host_preagg_check_interrupts,
    sift_host_preagg_sketch_read_try, sift_manifest_new_gen, sift_mem_allocset_create,
    sift_part_dict_load, sift_part_in_memory, sift_part_open_desc, sift_part_read_section,
    sift_part_write, sift_preagg_contrib_patch_parts, sift_preagg_dist_read_try,
    sift_preagg_pfree_cb, sift_stat_add,
};
use super::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
use super::{CPreaggMergePart, CPreaggMergeRead, CPreaggSectionOpener};

/* ---- 2. Merge & dictionary union replacing col/f2/preagg/merge.c ---- */

/// Sorts a part dictionary (`sift_preagg_sort_dictionary`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_sort_dictionary(
    source: *const SiftPartDictC,
    out: *mut *mut SiftDictEnc,
) -> bool {
    // SAFETY: `source` and `out` are valid.
    unsafe {
        *out = ptr::null_mut();
        if (*source).n == 0 {
            return true;
        }
        let limit = SIFT_PAG_AGG_CAP / (24 + 4 + size_of::<*const c_char>() as u64 + 4);
        if u64::from((*source).n) > limit {
            return false;
        }
        sift_stat_add(SIFT_STAT_PREAGG_DICT_SORT_VALUES, i64::from((*source).n));
        let mut ok = false;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_sort_dictionary(source, SIFT_DICT_PART_MAX, out, &mut ok, eb)
        });
        ok
    }
}

/// Merges `n` part dictionaries (`sift_preagg_merge_dictionary`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_merge_dictionary(
    source: *const *const SiftPartDictC,
    n: c_int,
    out: *mut *mut SiftDictEnc,
) -> bool {
    // SAFETY: `source[..n]` and `out` are valid.
    unsafe {
        *out = ptr::null_mut();
        let mut total = 0u64;
        for p in 0..(n.max(0) as usize) {
            total += u64::from((**source.add(p)).n);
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_merge_dictionary(source, n, SIFT_DICT_PART_MAX, out, &mut ok, eb)
        });
        ok
    }
}

/// Unions dictionaries for `leaf` across `parts[..n]` (`sift_preagg_union_part_dicts`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_union_part_dicts(
    index: *mut c_void,
    leaf: c_int,
    parts: *const *const c_void,
    n: c_int,
    image: bool,
    out: *mut *mut SiftDictEnc,
    part_codes: *mut *const u32,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let nu = n.max(0) as usize;
        let source = host_alloc_bytes(nu.max(1) * size_of::<*const SiftPartDictC>(), false)
            .cast::<*const SiftPartDictC>();
        let empty = MaybeUninit::<SiftPartDictC>::zeroed().assume_init();
        for p in 0..nu {
            let d = sift_part_dict_load(index, *parts.add(p), leaf, SIFT_DICT_KIND_STR);
            if d.is_null() {
                if !image {
                    return false;
                }
                *source.add(p) = &empty;
            } else {
                *source.add(p) = d;
            }
        }
        if !sift_preagg_merge_dictionary(source, n, out) {
            return false;
        }
        if !(*out).is_null() {
            sift_stat_add(SIFT_STAT_PREAGG_DICT_MERGE_VALUES, i64::from((**out).nrows));
            let mut at = 0usize;
            for p in 0..nu {
                *part_codes.add(p) = (**out).row_codes.add(at);
                at += (**source.add(p)).n as usize;
            }
        }
        true
    }
}

/// Merges two preagg cells (`sift_preagg_cell_merge`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cell_merge(
    cd: *const SiftPreaggCubeDesc,
    out: *mut c_void,
    inp: *const c_void,
) -> bool {
    let mut ok = false;
    // SAFETY: delegates directly to `sift_rs_preagg_combine_cell`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_combine_cell(cd, out.cast(), inp.cast(), false, &mut ok, eb)
        });
    }
    ok
}

/// Subtracts `inp` from `out` preagg cell (`sift_preagg_cell_subtract`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cell_subtract(
    cd: *const SiftPreaggCubeDesc,
    out: *mut c_void,
    inp: *const c_void,
) -> bool {
    let mut ok = false;
    // SAFETY: delegates directly to `sift_rs_preagg_combine_cell`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_combine_cell(cd, out.cast(), inp.cast(), true, &mut ok, eb)
        });
    }
    ok
}

/// Opens an in-memory `(sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16)` section as a `SiftPreaggPart` (`sift_preagg_section_open`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_section_open(
    opener: *const CPreaggSectionOpener,
    data: *const c_void,
    len: u64,
    rows: u64,
    ngranules: u32,
) -> *mut CPreaggPart {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let op = &*opener;
        let sec = [CSecInput {
            tag: sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16,
            data,
            len,
            ..CSecInput::default()
        }];
        let mut pin = MaybeUninit::<CPartIn>::zeroed().assume_init();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = u16::from(op.level);
        pin.ncols = op.ncols as u16;
        pin.nrows = rows;
        pin.ngranules = ngranules;
        pin.granule_rows = op.granule_rows;
        pin.sections = sec.as_ptr();
        pin.nsections = 1;
        pin.inline_extent_cap = -1;
        let mut desc = MaybeUninit::<SiftPartDesc>::zeroed().assume_init();
        let part = sift_part_in_memory(op.index, &pin, &mut desc);
        sift_preagg_part_open(op.index, part)
    }
}

unsafe extern "C" fn merge_guard_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to `MergeGuard`.
    unsafe {
        let mg = &mut *arg.cast::<MergeGuard>();
        if !mg.rs.is_null() {
            sift_rs_preagg_merge_groups_free(mg.rs);
            mg.rs = ptr::null_mut();
        }
    }
}

/// Merges `n` preagg inputs provided by `read` (`sift_preagg_merge_inputs`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_merge_inputs(
    read: CPreaggMergeRead,
    arg: *const c_void,
    n: c_int,
    ng: u64,
    flags: u32,
    granularity: c_int,
    dicts: *const SiftPreaggMergeDictsC,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let by_granule = granularity == SIFT_PREAGG_GRANULE;
        *len = 0;
        if n <= 0 || (ng + 1) * 4 > SIFT_PAG_AGG_CAP {
            return ptr::null_mut();
        }
        let outer = sift_f2c_current_mem_ctx().cast::<c_void>();
        let cx = sift_mem_allocset_create(outer, c"sift merge preagg parts".as_ptr());
        let input_cx = sift_mem_allocset_create(cx, c"sift merge preagg input".as_ptr());
        MemoryContextSwitchTo(cx);
        let mg = host_alloc_bytes(size_of::<MergeGuard>(), true).cast::<MergeGuard>();
        (*mg).cb = PgMcxtCallback {
            func: Some(merge_guard_cb),
            arg: mg.cast(),
            next: ptr::null_mut(),
        };
        MemoryContextRegisterResetCallback(cx, &raw mut (*mg).cb);

        const EMPTY_BUF: SiftPartBuf = SiftPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let mut cube =
            MaybeUninit::<[SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES]>::zeroed().assume_init();
        let mut sketches = MaybeUninit::<
            [[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]; SIFT_PREAGG_MAX_CUBES],
        >::zeroed()
        .assume_init();
        let mut cells = [EMPTY_BUF; SIFT_PREAGG_MAX_CUBES];
        let mut dist = EMPTY_BUF;
        let mut first = [ptr::null_mut::<u32>(); SIFT_PREAGG_MAX_CUBES];
        let mut ncubes: c_int = 1;
        let mut result: *mut c_void = ptr::null_mut();

        'done: {
            let mut k: c_int = 0;
            while k < ncubes {
                let ku = k as usize;
                let mut gout = 0u32;
                let mut ngroups = 0u32;
                let mut covered = true;
                first[ku] =
                    host_alloc_bytes(((ng as usize) + 1) * size_of::<u32>(), true).cast::<u32>();
                if !(*mg).rs.is_null() {
                    sift_rs_preagg_merge_groups_free((*mg).rs);
                    (*mg).rs = ptr::null_mut();
                }
                for p in 0..n {
                    MemoryContextSwitchTo(input_cx);
                    let inp = read(arg, p);
                    let src = inp.part;
                    if src.is_null() || inp.cube < 0 || inp.cube >= (*src).hdr.ncubes as c_int {
                        break 'done;
                    }
                    if k == 0 && p == 0 {
                        ncubes = (*src).hdr.ncubes as c_int;
                        if ncubes < 1 || ncubes as usize > SIFT_PREAGG_MAX_CUBES {
                            break 'done;
                        }
                    } else if (*src).hdr.ncubes as c_int != ncubes {
                        break 'done;
                    }
                    let mut shape = (*src).cube[ku];
                    if p == 0 {
                        cube[ku] = shape;
                        sketches[ku] = (*src).sketches[ku];
                        pg_rs_call(ptr::null_mut(), |eb| {
                            sift_rs_preagg_merge_groups_new(
                                &cube[ku],
                                sketches[ku].as_ptr(),
                                (flags & SIFT_PAG_HAS_PACKED_DIST) != 0,
                                &raw mut (*mg).rs,
                                eb,
                            )
                        });
                    }
                    shape.max_groups_per_gran = cube[ku].max_groups_per_gran;
                    let sk_bytes =
                        (cube[ku].nsketches as usize) * size_of::<SiftPreaggSketchSpec>();
                    let sk_same = sk_bytes == 0
                        || core::slice::from_raw_parts(
                            sketches[ku].as_ptr().cast::<u8>(),
                            sk_bytes,
                        ) == core::slice::from_raw_parts(
                            (*src).sketches[ku].as_ptr().cast::<u8>(),
                            sk_bytes,
                        );
                    if !sift_preagg_same_cube(&cube[ku], &shape) || !sk_same {
                        break 'done;
                    }
                    cube[ku].flags |= shape.flags & SIFT_PCUBE_NULL_GROUPS;
                    MemoryContextSwitchTo(cx);
                    let g0 = inp.first_gran;
                    let gn = if inp.ngrans > 0 {
                        inp.ngrans
                    } else {
                        (*src).hdr.ngranules
                    };
                    if u64::from(g0) + u64::from(gn) > u64::from((*src).hdr.ngranules) {
                        break 'done;
                    }
                    for g in g0..(g0 + gn) {
                        let mut gran = MaybeUninit::<CPreaggGran>::zeroed().assume_init();
                        let mut ok = false;
                        sift_host_preagg_check_interrupts();
                        sift_preagg_gran_read(inp.rel, src, k, g, &mut gran);
                        if gran.ncells == 0 {
                            if !gran.cells.is_null() {
                                sift_host_free(gran.cells);
                            }
                            covered = false;
                            if by_granule {
                                *first[ku].add((gout + 1) as usize) = *first[ku].add(gout as usize);
                                gout += 1;
                            }
                            continue;
                        }
                        let mut io = MergeIoCtx {
                            rel: inp.rel,
                            gran: &gran,
                        };
                        pg_rs_call(inp.rel, |eb| {
                            sift_rs_preagg_merge_granule(
                                (*mg).rs,
                                gran.cells.cast(),
                                gran.ncells,
                                dicts,
                                inp.remap,
                                inp.remap_arg,
                                sift_host_preagg_sketch_read_try,
                                sift_preagg_dist_read_try,
                                sift_preagg_pfree_cb,
                                (&raw mut io).cast(),
                                &mut ngroups,
                                &mut ok,
                                eb,
                            )
                        });
                        sift_host_free(gran.cells);
                        if !ok {
                            break 'done;
                        }
                        if by_granule {
                            let mut emitted = false;
                            pg_rs_call(ptr::null_mut(), |eb| {
                                sift_rs_preagg_merge_emit_groups(
                                    (*mg).rs,
                                    dicts,
                                    &mut cells[ku],
                                    &mut dist,
                                    &mut emitted,
                                    eb,
                                )
                            });
                            if !emitted {
                                break 'done;
                            }
                            let nc = cells[ku].len / u64::from(cube[ku].cell_size());
                            if !sift_preagg_v2_cells_fit(
                                k + 1,
                                cube.as_ptr(),
                                ng as u32,
                                cells.as_ptr(),
                                &dist,
                                nc,
                            ) {
                                break 'done;
                            }
                            gout += 1;
                            *first[ku].add(gout as usize) = nc as u32;
                            ngroups = 0;
                        }
                    }
                    MemoryContextReset(input_cx);
                }
                if !by_granule {
                    let nc = if covered { ngroups } else { 0 };
                    let mut emitted = true;
                    if covered {
                        pg_rs_call(ptr::null_mut(), |eb| {
                            sift_rs_preagg_merge_emit_groups(
                                (*mg).rs,
                                dicts,
                                &mut cells[ku],
                                &mut dist,
                                &mut emitted,
                                eb,
                            )
                        });
                    }
                    if !emitted
                        || !sift_preagg_v2_cells_fit(
                            k + 1,
                            cube.as_ptr(),
                            1,
                            cells.as_ptr(),
                            &dist,
                            u64::from(nc),
                        )
                    {
                        break 'done;
                    }
                    *first[ku].add(1) = nc;
                    cube[ku].max_groups_per_gran = nc;
                }
                k += 1;
            }
            MemoryContextSwitchTo(outer);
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
        MemoryContextSwitchTo(outer);
        MemoryContextDelete(cx);
        result
    }
}

unsafe extern "C" fn read_part_cb(arg: *const c_void, at: c_int) -> CPreaggMergePart {
    // SAFETY: `arg` points to `CPreaggMergePart[..n]`.
    unsafe { *arg.cast::<CPreaggMergePart>().add(at as usize) }
}

/// Merges `parts[..n]` (`sift_preagg_merge_parts`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_merge_parts(
    parts: *const CPreaggMergePart,
    n: c_int,
    granularity: c_int,
    dicts: *const SiftPreaggMergeDictsC,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: `parts[..n]` and `len` are valid.
    unsafe {
        let by_granule = granularity == SIFT_PREAGG_GRANULE;
        let mut ng: u64 = if by_granule { 0 } else { 1 };
        let mut flags = 0u32;
        *len = 0;
        for p in 0..(n.max(0) as usize) {
            let mp = &*parts.add(p);
            let src = mp.part;
            if src.is_null()
                || u64::from(mp.first_gran) + u64::from(mp.ngrans) > u64::from((*src).hdr.ngranules)
            {
                return ptr::null_mut();
            }
            flags |= (*src).hdr.flags;
            if by_granule {
                ng += u64::from(if mp.ngrans > 0 {
                    mp.ngrans
                } else {
                    (*src).hdr.ngranules
                });
            }
        }
        sift_preagg_merge_inputs(
            read_part_cb,
            parts.cast(),
            n,
            ng,
            flags,
            granularity,
            dicts,
            len,
        )
    }
}

/// Subtracts retired global members from prior global rollup (`sift_preagg_global_subtract_ledger`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_global_subtract_ledger(
    index: *mut c_void,
    previous: *const SiftDerivedLedger,
    current: *const SiftDerivedLedger,
    prior: *const SiftDerivedRecord,
    nret: c_int,
    ncols: c_int,
    total_nrows: u64,
    write_direct: bool,
    out_record: *mut SiftDerivedRecord,
    out_desc: *mut SiftPartDesc,
) -> *const c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let retired = host_alloc_bytes((nret.max(1) as usize) * size_of::<*const c_void>(), false)
            .cast::<*const c_void>();
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
        let mut nr: c_int = 0;
        let pp = sift_part_open_desc(index, &(*prior).part, SIFT_DERIVED_PART_ID);
        for i in 0..(*previous).n {
            if nr >= nret {
                break;
            }
            let r = sift_derived_get(previous, i, &mut item);
            if ((*r).link.flags & SIFT_DERIVED_GLOBAL_MEMBER) == 0 {
                continue;
            }
            let cur = sift_derived_record(current, (*r).link.src_gen);
            if cur.is_null() || (*cur).link.derived_gen != (*r).link.derived_gen {
                *retired.add(nr as usize) =
                    sift_part_open_desc(index, &(*r).part, SIFT_DERIVED_PART_ID);
                nr += 1;
            }
        }
        if nr != nret {
            return ptr::null();
        }
        let mut sub_len = 0u64;
        let sub =
            sift_preagg_contrib_patch_parts(index, pp, retired, nr, ptr::null(), 0, &mut sub_len);
        if sub.is_null() {
            return ptr::null();
        }
        let mut sec = [CSecInput::default(); 2];
        sec[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
        sec[0].data = sub;
        sec[0].len = sub_len;
        let mut pin = MaybeUninit::<CPartIn>::zeroed().assume_init();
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
            let ddata = sift_part_read_section(
                index,
                pp,
                sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                &mut dlen,
            );
            if !ddata.is_null() && dlen > 0 {
                sec[1].tag = sift_f2_wire::tags::SiftSectionTag::SecDicts as u16;
                sec[1].data = ddata;
                sec[1].len = dlen;
                pin.nsections = 2;
            }
        }
        if write_direct {
            let pgen = sift_manifest_new_gen(index, 1);
            pin.part_gen = pgen;
            (*out_record).link.derived_gen = pgen;
            (*(&raw mut pin._pad3).cast::<bool>()) = true;
            (*out_record).part = sift_part_write(index, &pin);
            return pp;
        }
        sift_part_in_memory(index, &pin, out_desc)
    }
}
