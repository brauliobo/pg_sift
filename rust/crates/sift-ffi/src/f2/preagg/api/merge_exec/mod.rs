//! Direct Rust orchestration replacing `merge_opened_parts`, `extend_dicts_with_corrs`,
//! and `sift_merge_lookup_part_build` from `src/host_pg/f2_preagg_pg_merge.c`.

use crate::f2::preagg::pdl_pg::derived_ops::sift_derived_predicate_begin;
use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_check_interrupts;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
#[inline]
unsafe fn sift_compact_lineage_dict_map(
    lin: *const CSiftCompactLineageView,
    src_idx: u32,
    leaf: u16,
    unmapped: *mut bool,
    ncodes: *mut u32,
) -> *const u32 {
    unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_compact_lineage_dict_map(
            lin.cast(),
            src_idx,
            leaf,
            unmapped,
            ncodes,
        )
    }
}

#[inline]
unsafe fn sift_part_view_section(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
) -> *const c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_view_section(rel, part, sec.cast()) }
}
#[inline]
unsafe fn sift_part_write(rel: *mut c_void, part_in: *const CPartIn) -> SiftPartDesc {
    unsafe {
        crate::f2::preagg::pod_cast(crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_write(
            rel,
            part_in.cast(),
        ))
    }
}
#[inline]
unsafe fn sift_dicts_section(
    dicts: *const *const SiftDictEnc,
    ncols: c_int,
    alg: c_int,
    remap: *const c_void,
) -> SiftPartBuf {
    unsafe {
        crate::f2::preagg::pod_cast(crate::f2d_storage_ffi::hybrid_exec_ffi::sift_dicts_section(
            dicts.cast(),
            ncols,
            alg,
            remap.cast(),
        ))
    }
}
use crate::f2::preagg::derived_v4_api::sift_derived_predicate_end;
use crate::f2::preagg::inline_compat::derived_list_link_flags as sift_derived_list_link_flags;
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::lookup_host_rs::sift_lookup_deps_note_written;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::finish::sift_derived_list_abort;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::finish::sift_derived_list_add;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::finish::sift_derived_list_finish;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::finish::sift_derived_list_set_deps_out;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_begin_on_view;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_copy_granule_remap;
use crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_derived_list_skip_granule;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::{SiftPartBuf, SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartIn, CSecInput};
use crate::r3_f2_pc_ffi::compact_lineage::CSiftCompactLineageView;
use crate::r3_f2_pc_ffi::lookup_deps_writer_ffi::{
    sift_deps_writer_close, sift_deps_writer_has_rdep,
};
use crate::r3_f2_pc_ffi::lookup_raw_map::sift_derived_list_matches_plan;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggPart;

use super::super::corr::{SiftPreaggCorrFilterC, sift_preagg_apply_corrections};
use super::super::derived_abi::{SiftDerivedBuildPrefix, SiftDerivedRecord, SiftDerivedSourcePart};
use super::super::derived_ledger_api::sift_derived_append;
use super::super::distinct::SiftDictEnc;
use super::super::merge::SiftPreaggMergeDictsC;
use super::super::ops::sift_rs_preagg_compose_dict_remap;
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::super::spec::{sift_rs_preagg_build_dict_remap, sift_rs_preagg_scan_corr_missing_dicts};
use super::CPreaggMergePart;
use super::abi::{
    CDerivedBase, CDerivedPredicate, CMergeLookupSources, CPart, CPreaggIndexSpec,
    CPreaggPartInput, CTransformPreaggCorrs, derived_build_guard_ptr, record_payload_slot,
};
use super::build_read::{
    sift_preagg_index_dictionary, sift_preagg_physical_columns, sift_preagg_read_granule,
};
use super::engine_v2::{sift_preagg_part_open, sift_preagg_part_open_section};
use super::merge_parts::{sift_preagg_merge_parts, sift_preagg_union_part_dicts};
use super::stream_img::{
    sift_preagg_image_add_dict, sift_preagg_image_intern, sift_preagg_images_begin,
    sift_preagg_images_finish,
};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_BATCH_DV;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_LEAF_BASE;
use crate::f2::preagg::common::SIFT_DERIVED_BASE_DICT_REF;
use crate::f2::preagg::common::SIFT_DERIVED_GRANULE_LINKS;
use crate::f2::preagg::common::SIFT_DERIVED_LOOKUP_REFS;
use crate::f2::preagg::common::SIFT_DERIVED_PART_ID;
use crate::f2::preagg::common::SIFT_DERIVED_PART_PARTIALS;
use crate::f2::preagg::common::SIFT_LDEP_HDR_HAS_RDEP;
use crate::f2::preagg::common::SIFT_MLU_DIRTY;
use crate::f2::preagg::common::SIFT_MLU_ROUTE_ONLY;
use crate::f2::preagg::common::SIFT_PREAGG_GRANULE;
use crate::f2::preagg::common::SIFT_PREAGG_PART;

#[repr(C)]
pub(super) struct PreaggMergeInput {
    pub part: *const CPart,
    pub codes: *mut *const u32,
    pub derived_codes: [*const u32; 2],
}

#[repr(C)]
struct CorrDictExtendCtx {
    spec: *const CPreaggIndexSpec,
    dicts: *mut *mut SiftDictEnc,
    grown: *mut c_void,
    images: *mut c_void,
    new_dicts: *mut *const SiftDictEnc,
}

#[repr(C)]
struct CorrInternCall {
    ctx: *mut CorrDictExtendCtx,
    leaf: c_int,
    s: *const c_char,
    len: u32,
    ok: bool,
}

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_merge_width: u64;

}

use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::common::MemoryContextReset;
use crate::f2::preagg::common::bms_add_member;
use crate::f2::preagg::common::bms_is_member;
use crate::f2::preagg::common::bms_next_member;
use crate::f2::preagg::common::sift_f2c_phase_visit;
#[allow(dead_code)]
#[inline]
unsafe fn sift_part_granule_dir(rel: *mut c_void, part: *const c_void) -> *const CSiftGranuleDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_granule_dir(rel, part.cast_mut().cast()) }.cast()
}
use crate::f2::preagg::common::sift_manifest_new_gen;
#[allow(dead_code)]
#[inline]
unsafe fn sift_uncommitted_guard_track_part(
    guard: *mut c_void,
    part: *const SiftPartDesc,
    pid: u32,
) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_uncommitted_guard_track_part(guard, part.cast(), pid) }
}

#[inline]
unsafe fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name) }
}

use crate::core_runtime::spool_ffi::sift_spool_write;

/// Remap callback used by `SiftPreaggMergePart` for compaction/relink merges.
pub(super) unsafe extern "C" fn merge_remap_code(arg: *const c_void, leaf: u16, code: u32) -> u32 {
    // SAFETY: `arg` points to a valid `PreaggMergeInput`.
    unsafe {
        let input = &*arg.cast::<PreaggMergeInput>();
        if leaf >= SIFT_DERIVED_LEAF_BASE {
            let idx = (leaf - SIFT_DERIVED_LEAF_BASE) as usize;
            if idx < 2 && !input.derived_codes[idx].is_null() {
                return *input.derived_codes[idx].add(code as usize);
            }
            return code;
        }
        let m = *input.codes.add(leaf as usize);
        if !m.is_null() {
            *m.add(code as usize)
        } else {
            code
        }
    }
}

unsafe fn has_dict_distinct(pp: *const CPreaggPart, dict_leaves: *const c_void) -> bool {
    // SAFETY: `pp` is a valid opened preagg part.
    unsafe {
        for k in 0..((*pp).hdr.ncubes as usize) {
            let cd = &(*pp).cube[k];
            for d in 0..(cd.ndistinct as usize) {
                if bms_is_member(c_int::from(cd.dist_leaf[d]), dict_leaves) {
                    return true;
                }
            }
        }
        false
    }
}

unsafe extern "C" fn corr_intern_thunk(raw: *mut c_void) {
    // SAFETY: zero live `Drop` locals; runs inside `SIFT_HOST_TRY`.
    unsafe {
        let call = &mut *raw.cast::<CorrInternCall>();
        let c = &mut *call.ctx;
        let mut code = 0u32;
        if c.images.is_null() {
            let ncols = (*c.spec).plan.ncols as usize;
            c.new_dicts = host_alloc_bytes(ncols.max(1) * size_of::<*const SiftDictEnc>(), true)
                .cast::<*const SiftDictEnc>();
            c.images =
                sift_preagg_images_begin((*c.spec).dict_leaves, (*c.spec).plan.ncols, c.new_dicts)
                    .cast();
        }
        if !bms_is_member(call.leaf, c.grown) {
            if sift_preagg_image_add_dict(
                c.images.cast(),
                call.leaf,
                (*c.dicts.add(call.leaf as usize)).cast(),
                ptr::null_mut(),
            ) {
                c.grown = bms_add_member(c.grown, call.leaf);
            }
        }
        if bms_is_member(call.leaf, c.grown) {
            call.ok =
                sift_preagg_image_intern(c.images.cast(), call.leaf, call.s, call.len, &mut code);
        }
    }
}

unsafe extern "C" fn corr_intern_cb(
    arg: *mut c_void,
    leaf: c_int,
    s: *const c_char,
    len: u32,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates PG-throwing work through `host_try`.
    unsafe {
        *ok = false;
        super::super::host_try::host_try_unit(err, || {
            let mut call = CorrInternCall {
                ctx: arg.cast(),
                leaf,
                s,
                len,
                ok: false,
            };
            corr_intern_thunk((&raw mut call).cast());
            *ok = call.ok;
        })
    }
}

pub(super) unsafe fn load_lineage_dict_for_leaf<F: FnMut(usize, *const u32)>(
    base_rel: *mut c_void,
    base_part: *const CPart,
    lin: *const CSiftCompactLineageView,
    leaf: c_int,
    nsrc: usize,
    dict_slot: *mut *const SiftDictEnc,
    mut set_codes: F,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let d = sift_preagg_index_dictionary(base_rel, base_part.cast(), leaf);
        *dict_slot = d;
        if d.is_null() {
            return false;
        }
        for i in 0..nsrc {
            let mut unmapped = false;
            let mut ncodes = 0u32;
            let cm = sift_compact_lineage_dict_map(
                lin,
                i as u32,
                leaf as u16,
                &mut unmapped,
                &mut ncodes,
            );
            set_codes(i, cm);
            if unmapped {
                return false;
            }
        }
        true
    }
}

unsafe fn union_dictionary(
    index: *mut c_void,
    leaf: c_int,
    inputs: *mut PreaggMergeInput,
    n: usize,
    image: bool,
    out: *mut *mut SiftDictEnc,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let parts =
            host_alloc_bytes(n.max(1) * size_of::<*const c_void>(), false).cast::<*const c_void>();
        let codes = host_alloc_bytes(n.max(1) * size_of::<*const u32>(), true).cast::<*const u32>();
        for p in 0..n {
            *parts.add(p) = (*inputs.add(p)).part.cast();
        }
        if !sift_preagg_union_part_dicts(index, leaf, parts, n as c_int, image, out, codes) {
            return false;
        }
        if !(*out).is_null() {
            for p in 0..n {
                *(*inputs.add(p)).codes.add(leaf as usize) = *codes.add(p);
            }
        }
        true
    }
}

unsafe fn extend_dicts_with_corrs(
    index: *mut c_void,
    spec: *const CPreaggIndexSpec,
    inputs: *mut PreaggMergeInput,
    n: usize,
    dicts: *mut *mut SiftDictEnc,
    corrs: *const CTransformPreaggCorrs,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if corrs.is_null() || (*corrs).ncorrs == 0 {
            return true;
        }
        let ncols = (*spec).plan.ncols as usize;
        let mut ctx = CorrDictExtendCtx {
            spec,
            dicts,
            grown: ptr::null_mut(),
            images: ptr::null_mut(),
            new_dicts: ptr::null_mut(),
        };
        let is_dict = host_alloc_bytes(ncols.max(1), true).cast::<bool>();
        let mut leaf = -1;
        loop {
            leaf = bms_next_member((*spec).dict_leaves, leaf);
            if leaf < 0 {
                break;
            }
            if (leaf as usize) < ncols {
                *is_dict.add(leaf as usize) = true;
            }
        }
        let mut ok = false;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_scan_corr_missing_dicts(
                (*corrs).corrs.cast(),
                (*corrs).ncorrs,
                (*corrs).payload,
                (*corrs).payload_bytes,
                dicts.cast(),
                is_dict,
                (*spec).plan.ncols,
                corr_intern_cb,
                (&raw mut ctx).cast(),
                &mut ok,
                eb,
            )
        });
        sift_host_free(is_dict.cast());
        if !ok {
            return false;
        }
        if ctx.images.is_null() {
            return true;
        }
        if !sift_preagg_images_finish(ctx.images.cast(), ctx.grown, ctx.new_dicts) {
            return false;
        }
        let mut g_leaf = -1;
        loop {
            g_leaf = bms_next_member(ctx.grown, g_leaf);
            if g_leaf < 0 {
                break;
            }
            let ul = g_leaf as usize;
            let old_d = *dicts.add(ul);
            let new_d = *ctx.new_dicts.add(ul);
            let remap = host_alloc_bytes(((*old_d).n.max(1) as usize) * size_of::<u32>(), false)
                .cast::<u32>();
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_build_dict_remap(old_d, new_d, remap, &mut ok, eb)
            });
            if !ok {
                return false;
            }
            for i in 0..n {
                let slot = (*inputs.add(i)).codes.add(ul);
                if (*slot).is_null() {
                    *slot = remap;
                } else {
                    let sd =
                        sift_preagg_index_dictionary(index, (*inputs.add(i)).part.cast(), g_leaf);
                    if sd.is_null() {
                        return false;
                    }
                    let composed =
                        host_alloc_bytes(((*sd).n.max(1) as usize) * size_of::<u32>(), false)
                            .cast::<u32>();
                    pg_rs_call(ptr::null_mut(), |eb| {
                        sift_rs_preagg_compose_dict_remap(
                            *slot,
                            (*sd).n,
                            remap,
                            (*old_d).n,
                            composed,
                            &mut ok,
                            eb,
                        )
                    });
                    if !ok {
                        return false;
                    }
                    *slot = composed;
                }
            }
            *dicts.add(ul) = new_d.cast_mut();
        }
        true
    }
}

/// Merges `n` already-opened preagg parts into a new part or spooled run.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn merge_opened_parts(
    index: *mut c_void,
    base: *const CDerivedBase,
    base_part: *const CPart,
    lin: *const CSiftCompactLineageView,
    base_dict_ref: bool,
    spec: *const CPreaggIndexSpec,
    src_parts: *const *const c_void,
    src_nrows: *const u64,
    n: c_int,
    corrs: *const CTransformPreaggCorrs,
    corr_filters: *const SiftPreaggCorrFilterC,
    ncorr_filters: c_int,
    rollup_tags: *const u16,
    out: *mut SiftDerivedRecord,
    build: *mut SiftDerivedBuildPrefix,
    runs: *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let nu = n as usize;
        let ncols = (*spec).plan.ncols as usize;
        let inputs = host_alloc_bytes(nu.max(1) * size_of::<PreaggMergeInput>(), false)
            .cast::<PreaggMergeInput>();
        let parts = host_alloc_bytes(nu.max(1) * size_of::<CPreaggMergePart>(), false)
            .cast::<CPreaggMergePart>();
        let dicts = host_alloc_bytes(ncols.max(1) * size_of::<*mut SiftDictEnc>(), true)
            .cast::<*mut SiftDictEnc>();
        let dictionaries = SiftPreaggMergeDictsC {
            base: dicts.cast(),
            derived: ptr::null(),
            ncols: (*spec).plan.ncols,
            nderived: 0,
        };
        let mut sec = [CSecInput::default(); 3];
        sec[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
        let mode = if (*spec).granularity == SIFT_PREAGG_GRANULE {
            SIFT_PREAGG_GRANULE
        } else {
            SIFT_PREAGG_PART
        };
        let mut pin = MaybeUninit::<CPartIn>::zeroed().assume_init();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = u16::from((*out).part.level.max(1));
        pin.ncols = ncols as u16;
        pin.sections = sec.as_ptr();
        pin.nsections = 1;
        pin.inline_extent_cap = -1;

        #[cfg(feature = "testing")]
        {
            if (n as u64) > sift_merge_width {
                sift_merge_width = n as u64;
            }
        }

        for i in 0..nu {
            let codes =
                host_alloc_bytes(ncols.max(1) * size_of::<*const u32>(), true).cast::<*const u32>();
            inputs.add(i).write(PreaggMergeInput {
                part: (*src_parts.add(i)).cast(),
                codes,
                derived_codes: [ptr::null(); 2],
            });
            parts.add(i).write(CPreaggMergePart {
                rel: index,
                part: sift_preagg_part_open(index, (*src_parts.add(i)).cast_mut()),
                cube: 0,
                first_gran: 0,
                ngrans: 0,
                _pad0: 0,
                remap: Some(merge_remap_code),
                remap_arg: inputs.add(i).cast(),
            });
            pin.nrows += *src_nrows.add(i);
        }
        let mut leaf = -1;
        loop {
            leaf = bms_next_member((*spec).dict_leaves, leaf);
            if leaf < 0 {
                break;
            }
            let ul = leaf as usize;
            if base_dict_ref {
                if base.is_null()
                    || base_part.is_null()
                    || lin.is_null()
                    || bms_is_member(leaf, (*spec).image_leaves)
                {
                    return false;
                }
                if !load_lineage_dict_for_leaf(
                    (*base).rel,
                    base_part,
                    lin,
                    leaf,
                    nu,
                    dicts.add(ul).cast(),
                    |i, cm| *(*inputs.add(i)).codes.add(ul) = cm,
                ) {
                    return false;
                }
            } else if !union_dictionary(
                index,
                leaf,
                inputs,
                nu,
                bms_is_member(leaf, (*spec).image_leaves),
                dicts.add(ul),
            ) {
                return false;
            }
        }
        if !base_dict_ref
            && ncorr_filters > 0
            && !corrs.is_null()
            && !extend_dicts_with_corrs(index, spec, inputs, nu, dicts, corrs)
        {
            return false;
        }
        sec[0].data = sift_preagg_merge_parts(parts, n, mode, &dictionaries, &mut sec[0].len);
        if sec[0].data.is_null() {
            return false;
        }
        // SiftPreaggSecHdr.ngranules is u32 at offset 12
        pin.ngranules = sec[0].data.cast::<u8>().add(8).cast::<u32>().read();
        if ncorr_filters > 0 && !corrs.is_null() {
            let mut corr_pa: *mut c_void = ptr::null_mut();
            let mut corr_len = 0u64;
            if !sift_preagg_apply_corrections(
                index,
                spec.cast(),
                sec[0].data,
                sec[0].len,
                dictionaries.base,
                (*spec).plan.ncols,
                pin.ngranules,
                false,
                corrs.cast(),
                corr_filters,
                ncorr_filters,
                &mut corr_pa,
                &mut corr_len,
            ) {
                return false;
            }
            sec[0].data = corr_pa;
            sec[0].len = corr_len;
        }
        if !rollup_tags.is_null() {
            let rparts = host_alloc_bytes(nu.max(1) * size_of::<CPreaggMergePart>(), false)
                .cast::<CPreaggMergePart>();
            for i in 0..nu {
                let p = sift_preagg_part_open_section(
                    index,
                    (*inputs.add(i)).part.cast_mut().cast(),
                    *rollup_tags.add(i),
                );
                if p.is_null() {
                    return false;
                }
                rparts.add(i).write(CPreaggMergePart {
                    rel: index,
                    part: p,
                    cube: 0,
                    first_gran: 0,
                    ngrans: 0,
                    _pad0: 0,
                    remap: Some(merge_remap_code),
                    remap_arg: inputs.add(i).cast(),
                });
            }
            let mut rlen = 0u64;
            let mut rdata =
                sift_preagg_merge_parts(rparts, n, SIFT_PREAGG_GRANULE, &dictionaries, &mut rlen);
            if rdata.is_null() {
                return false;
            }
            if ncorr_filters > 0 && !corrs.is_null() {
                let mut cr: *mut c_void = ptr::null_mut();
                let mut cl = 0u64;
                let rng = rdata.cast::<u8>().add(8).cast::<u32>().read();
                if !sift_preagg_apply_corrections(
                    index,
                    spec.cast(),
                    rdata,
                    rlen,
                    dictionaries.base,
                    (*spec).plan.ncols,
                    rng,
                    true,
                    corrs.cast(),
                    corr_filters,
                    ncorr_filters,
                    &mut cr,
                    &mut cl,
                ) {
                    return false;
                }
                rdata = cr;
                rlen = cl;
            }
            let ridx = pin.nsections as usize;
            sec[ridx] = CSecInput {
                tag: sift_f2_wire::tags::SiftSectionTag::SecPreaggRollup as u16,
                data: rdata,
                len: rlen,
                ..CSecInput::default()
            };
            pin.nsections += 1;
            (*out).link.flags |= SIFT_DERIVED_PART_PARTIALS;
            if (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
                pin.ngranules = rdata.cast::<u8>().add(8).cast::<u32>().read();
            }
        }
        if (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
            (*out).link.flags |= SIFT_DERIVED_BATCH_DV;
        }
        if base_dict_ref {
            (*out).link.flags |= SIFT_DERIVED_BASE_DICT_REF;
        } else {
            let dictsec = sift_dicts_section(dictionaries.base, (*spec).plan.ncols, 0, ptr::null());
            if dictsec.len > 0 {
                let didx = pin.nsections as usize;
                sec[didx] = CSecInput {
                    tag: sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                    data: dictsec.data.cast(),
                    len: dictsec.len,
                    ..CSecInput::default()
                };
                pin.nsections += 1;
            }
        }
        if !runs.is_null() {
            let header = [pin.nrows, sec[0].len, sec[1].len];
            sift_spool_write(runs, header.as_ptr().cast(), size_of::<[u64; 3]>());
            for i in 0..(pin.nsections as usize) {
                sift_spool_write(runs, sec[i].data, sec[i].len as usize);
            }
            return true;
        }
        let pgen = sift_manifest_new_gen(index, 1);
        pin.part_gen = pgen;
        (*out).link.derived_gen = pgen;
        (*(&raw mut pin._pad3).cast::<bool>()) = true;
        (*out).part = sift_part_write(index, &pin);
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.payload_bytes_written += (*out).part.nbytes as i64;
        }
        sift_uncommitted_guard_track_part(
            derived_build_guard_ptr(build),
            &(*out).part,
            SIFT_DERIVED_PART_ID,
        );
        true
    }
}

mod lookup;
pub(super) use lookup::*;
