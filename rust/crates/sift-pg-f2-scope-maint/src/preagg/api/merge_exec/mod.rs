use super::super::corr::{SiftPreaggCorrFilterC, sift_preagg_apply_corrections};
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
use crate::c::sift_host_free;
use crate::f2::consts::{SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_LEAF_BASE};
use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::api::build_cube::sift_part_view_section;
use crate::f2::preagg::api::build_idx::{sift_dicts_section, sift_part_write};
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::common::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_LOOKUP_REFS,
    SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS, SIFT_LDEP_HDR_HAS_RDEP, SIFT_MLU_DIRTY,
    SIFT_MLU_ROUTE_ONLY, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART,
};
use crate::f2::preagg::derived::v4_api::sift_derived_predicate_end;
use crate::f2::preagg::lookup::orch::sift_lookup_deps_note_written;
use crate::f2::preagg::part::derived_list_link_flags as sift_derived_list_link_flags;
use crate::f2::preagg::pdl::derived_run::sift_derived_predicate_begin;
use crate::f2::preagg::pdl::preagg::sift_host_preagg_check_interrupts;
pub(crate) use crate::host::sift_compact_lineage_dict_map;
use crate::host::{
    host_alloc_bytes, sift_deps_writer_close, sift_deps_writer_has_rdep, sift_derived_list_abort,
    sift_derived_list_add, sift_derived_list_begin_on_view, sift_derived_list_copy_granule_remap,
    sift_derived_list_finish, sift_derived_list_matches_plan, sift_derived_list_set_deps_out,
    sift_derived_list_skip_granule, sift_part_section,
};
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::shared::{CPartIn, CPreaggPart, CSecInput, CSiftCompactLineageView};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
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
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_merge_width: u64;
}
use crate::f2::preagg::api::build_cd::sift_part_granule_dir;
use crate::f2::preagg::api::build_idx::sift_uncommitted_guard_track_part;
use crate::f2::preagg::common::{
    MemoryContextDelete, MemoryContextReset, bms_add_member, bms_is_member, sift_f2c_phase_visit,
    sift_manifest_new_gen,
};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use sift_pg_core::sys::runtime::spool::sift_spool_write;
pub(super) unsafe extern "C" fn merge_remap_code(arg: *const c_void, leaf: u16, code: u32) -> u32 {
    sift_pg_base::ffi_catch_or!(0, {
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
    })
}
unsafe fn has_dict_distinct(
    pp: *const CPreaggPart,
    dict_leaves: *const sift_abi::PgBitmapset,
) -> bool {
    unsafe {
        let pp = &*pp;
        for k in 0..(pp.hdr.ncubes as usize) {
            let cd = &pp.cube[k];
            for d in 0..(cd.ndistinct as usize) {
                if bms_is_member(c_int::from(cd.dist_leaf[d]), dict_leaves.cast()) {
                    return true;
                }
            }
        }
        false
    }
}
unsafe fn corr_intern_one(c: &mut CorrDictExtendCtx, leaf: c_int, s: &[u8]) -> bool {
    unsafe {
        let mut code = 0u32;
        if c.images.is_null() {
            let ncols = (*c.spec).plan.ncols as usize;
            c.new_dicts = host_alloc_array::<*const SiftDictEnc>(ncols, true);
            c.images = sift_preagg_images_begin(
                (*c.spec).dict_leaves.cast(),
                (*c.spec).plan.ncols,
                c.new_dicts,
            )
            .cast();
        }
        if !bms_is_member(leaf, c.grown.cast())
            && sift_preagg_image_add_dict(
                c.images.cast(),
                leaf,
                *c.dicts.add(leaf as usize),
                ptr::null_mut(),
            )
        {
            c.grown = bms_add_member(c.grown.cast(), leaf).cast();
        }
        bms_is_member(leaf, c.grown.cast())
            && sift_preagg_image_intern(
                c.images.cast(),
                leaf,
                s.as_ptr().cast::<c_char>(),
                s.len() as u32,
                &mut code,
            )
    }
}
pub(super) unsafe fn load_lineage_dict_for_leaf<F: FnMut(usize, *const u32)>(
    base_rel: *mut sift_abi::HostRel,
    base_part: *const CPart,
    lin: &CSiftCompactLineageView,
    leaf: c_int,
    nsrc: usize,
    dict_slot: *mut *const SiftDictEnc,
    mut set_codes: F,
) -> bool {
    unsafe {
        let d = sift_preagg_index_dictionary(base_rel.cast(), base_part.cast(), leaf);
        *dict_slot = d;
        if d.is_null() {
            return false;
        }
        for i in 0..nsrc {
            let (mut unmapped, mut ncodes) = (false, 0u32);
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
    index: *mut HostRel,
    leaf: c_int,
    inputs: *mut PreaggMergeInput,
    n: usize,
    image: bool,
    out: *mut *mut SiftDictEnc,
) -> bool {
    unsafe {
        let parts = host_alloc_bytes(n.max(1) * size_of::<*const c_void>(), false)
            .cast::<*const sift_pg_col::host::types::CSiftPart>();
        let codes = host_alloc_array::<*const u32>(n, true);
        let parts_s = sift_pg_base::guard::opt_slice_mut(parts, n);
        let inputs_s = sift_pg_base::guard::opt_slice(inputs, n);
        for p in 0..n {
            parts_s[p] = inputs_s[p].part.cast();
        }
        if !sift_preagg_union_part_dicts(index, leaf, parts, n as c_int, image, out, codes) {
            return false;
        }
        if !(*out).is_null() {
            let inputs_s = sift_pg_base::guard::opt_slice(inputs, n);
            for p in 0..n {
                *inputs_s[p].codes.add(leaf as usize) = *codes.add(p);
            }
        }
        true
    }
}
unsafe fn extend_dicts_with_corrs(
    index: *mut HostRel,
    spec: *const CPreaggIndexSpec,
    inputs: *mut PreaggMergeInput,
    n: usize,
    dicts: *mut *mut SiftDictEnc,
    corrs: *const CTransformPreaggCorrs,
) -> bool {
    unsafe {
        let spec_ref = &*spec;
        if corrs.is_null() || (*corrs).ncorrs == 0 {
            return true;
        }
        let ncols = spec_ref.plan.ncols as usize;
        let mut ctx = CorrDictExtendCtx {
            spec,
            dicts,
            grown: ptr::null_mut(),
            images: ptr::null_mut(),
            new_dicts: ptr::null_mut(),
        };
        let is_dict = host_alloc_array::<bool>(ncols, true);
        for leaf in sift_pg_base::pg::ast::bms_iter(spec_ref.dict_leaves.cast()) {
            if (leaf as usize) < ncols {
                *is_dict.add(leaf as usize) = true;
            }
        }
        let mut ok = false;
        pg_global::result(|| {
            ok = sift_rs_preagg_scan_corr_missing_dicts(
                opt_slice((*corrs).corrs.cast(), (*corrs).ncorrs as usize),
                (*corrs).payload,
                (*corrs).payload_bytes,
                opt_slice(dicts.cast(), spec_ref.plan.ncols.max(0) as usize),
                opt_slice(is_dict, spec_ref.plan.ncols.max(0) as usize),
                spec_ref.plan.ncols,
                |leaf, s| sift_pg_base::pg::pg_try_call(|| corr_intern_one(&mut ctx, leaf, s)),
            )?;
            Ok(())
        });
        sift_host_free(is_dict);
        if !ok {
            return false;
        }
        if ctx.images.is_null() {
            return true;
        }
        if !sift_preagg_images_finish(ctx.images.cast(), ctx.grown.cast(), ctx.new_dicts) {
            return false;
        }
        for g_leaf in sift_pg_base::pg::ast::bms_iter(ctx.grown.cast()) {
            let ul = g_leaf as usize;
            let old_d = &*(*dicts.add(ul));
            let new_d = *ctx.new_dicts.add(ul);
            let remap =
                host_alloc_bytes((old_d.n.max(1) as usize) * size_of::<u32>(), false).cast::<u32>();
            pg_global::result(|| {
                ok = sift_rs_preagg_build_dict_remap(&*old_d, &*new_d, remap)?;
                Ok(())
            });
            if !ok {
                return false;
            }
            let inputs_s = sift_pg_base::guard::opt_slice(inputs, n);
            for i in 0..n {
                let slot = inputs_s[i].codes.add(ul);
                if (*slot).is_null() {
                    *slot = remap;
                } else {
                    let sd = sift_preagg_index_dictionary(index, inputs_s[i].part.cast(), g_leaf);
                    if sd.is_null() {
                        return false;
                    }
                    let sd = &*sd;
                    let composed =
                        host_alloc_bytes((sd.n.max(1) as usize) * size_of::<u32>(), false)
                            .cast::<u32>();
                    pg_global::result(|| {
                        sift_rs_preagg_compose_dict_remap(
                            opt_slice(*slot, sd.n as usize),
                            opt_slice(remap, old_d.n as usize),
                            opt_slice_mut(composed, sd.n as usize),
                            &mut ok,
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
pub(super) unsafe fn merge_opened_parts(
    index: *mut HostRel,
    base: *const CDerivedBase,
    base_part: *const CPart,
    lin: *const CSiftCompactLineageView,
    base_dict_ref: bool,
    spec: *const CPreaggIndexSpec,
    src_parts: *const *const sift_pg_col::host::types::CSiftPart,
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
    unsafe {
        let spec_ref = &*spec;
        let out = &mut *out;
        let (nu, ncols) = (n as usize, spec_ref.plan.ncols as usize);
        let inputs = host_alloc_array::<PreaggMergeInput>(nu, false);
        let parts = host_alloc_array::<CPreaggMergePart>(nu, false);
        let dicts = host_alloc_array::<*mut SiftDictEnc>(ncols, true);
        let dictionaries = SiftPreaggMergeDictsC {
            base: dicts.cast(),
            derived: ptr::null(),
            ncols: spec_ref.plan.ncols,
            nderived: 0,
        };
        let mut sec = [CSecInput::default(); 3];
        sec[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
        let mode = if spec_ref.granularity == SIFT_PREAGG_GRANULE as i32 {
            SIFT_PREAGG_GRANULE
        } else {
            SIFT_PREAGG_PART
        };
        let mut pin = CPartIn::default();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = u16::from(out.part.level.max(1));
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
        let src_parts_s = sift_pg_base::guard::opt_slice(src_parts, nu);
        let src_nrows_s = sift_pg_base::guard::opt_slice(src_nrows, nu);
        for i in 0..nu {
            let codes = host_alloc_array::<*const u32>(ncols, true);
            inputs.add(i).write(PreaggMergeInput {
                part: src_parts_s[i].cast(),
                codes,
                derived_codes: [ptr::null(); 2],
            });
            parts.add(i).write(CPreaggMergePart {
                rel: index,
                part: sift_preagg_part_open(index, src_parts_s[i].cast_mut()),
                cube: 0,
                first_gran: 0,
                ngrans: 0,
                _pad0: 0,
                remap: Some(merge_remap_code),
                remap_arg: inputs.add(i).cast(),
            });
            pin.nrows += src_nrows_s[i];
        }
        for leaf in sift_pg_base::pg::ast::bms_iter(spec_ref.dict_leaves.cast()) {
            let ul = leaf as usize;
            if base_dict_ref {
                if base.is_null()
                    || base_part.is_null()
                    || lin.is_null()
                    || bms_is_member(leaf, spec_ref.image_leaves.cast())
                {
                    return false;
                }
                if !load_lineage_dict_for_leaf(
                    (*base).rel.cast(),
                    base_part,
                    &*lin,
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
                bms_is_member(leaf, spec_ref.image_leaves.cast()),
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
        sec[0].data =
            (sift_preagg_merge_parts(parts, n, mode as c_int, &dictionaries, &mut sec[0].len))
                .cast();
        if sec[0].data.is_null() {
            return false;
        }
        #[repr(C)]
        struct PreaggSecHdr {
            _head: [u8; 8],
            ngranules: u32,
        }
        const _: () = assert!(core::mem::offset_of!(PreaggSecHdr, ngranules) == 8);
        pin.ngranules =
            core::ptr::read_unaligned(&raw const (*sec[0].data.cast::<PreaggSecHdr>()).ngranules);
        if ncorr_filters > 0 && !corrs.is_null() {
            let (mut corr_pa, mut corr_len) = (ptr::null_mut(), 0u64);
            if !sift_preagg_apply_corrections(
                index.cast(),
                spec.cast(),
                sec[0].data.cast(),
                sec[0].len,
                dictionaries.base,
                spec_ref.plan.ncols,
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
            sec[0].data = corr_pa.cast();
            sec[0].len = corr_len;
        }
        if !rollup_tags.is_null() {
            let rparts = host_alloc_array::<CPreaggMergePart>(nu, false);
            let rollup_tags_s = sift_pg_base::guard::opt_slice(rollup_tags, nu);
            for i in 0..nu {
                let p = sift_preagg_part_open_section(
                    index,
                    (*inputs.add(i)).part.cast_mut().cast(),
                    rollup_tags_s[i],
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
            let mut rdata = sift_preagg_merge_parts(
                rparts,
                n,
                SIFT_PREAGG_GRANULE as i32,
                &dictionaries,
                &mut rlen,
            );
            if rdata.is_null() {
                return false;
            }
            if ncorr_filters > 0 && !corrs.is_null() {
                let (mut cr, mut cl) = (ptr::null_mut(), 0u64);
                let rng =
                    core::ptr::read_unaligned(&raw const (*rdata.cast::<PreaggSecHdr>()).ngranules);
                if !sift_preagg_apply_corrections(
                    index.cast(),
                    spec.cast(),
                    rdata,
                    rlen,
                    dictionaries.base,
                    spec_ref.plan.ncols,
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
                data: rdata.cast(),
                len: rlen,
                ..CSecInput::default()
            };
            pin.nsections += 1;
            out.link.flags |= SIFT_DERIVED_PART_PARTIALS;
            if (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
                pin.ngranules =
                    core::ptr::read_unaligned(&raw const (*rdata.cast::<PreaggSecHdr>()).ngranules);
            }
        }
        if (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
            out.link.flags |= SIFT_DERIVED_BATCH_DV;
        }
        if base_dict_ref {
            out.link.flags |= SIFT_DERIVED_BASE_DICT_REF;
        } else {
            let dictsec =
                sift_dicts_section(dictionaries.base, spec_ref.plan.ncols, 0, ptr::null());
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
            sift_spool_write(runs.cast(), header.as_ptr().cast(), size_of::<[u64; 3]>());
            for i in 0..(pin.nsections as usize) {
                sift_spool_write(runs.cast(), sec[i].data.cast(), sec[i].len as usize);
            }
            return true;
        }
        let pgen = sift_manifest_new_gen(index, 1);
        pin.part_gen = pgen;
        out.link.derived_gen = pgen;
        (*(&raw mut pin._pad3).cast::<bool>()) = true;
        out.part = sift_part_write(index, &pin);
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.payload_bytes_written += out.part.nbytes as i64;
        }
        sift_uncommitted_guard_track_part(
            derived_build_guard_ptr(build),
            &out.part,
            SIFT_DERIVED_PART_ID,
        );
        true
    }
}
mod lookup;
pub(super) use lookup::*;
