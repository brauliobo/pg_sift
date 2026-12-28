use super::super::corr::{
    SiftPreaggApplyCorrectionsArgs, SiftPreaggCorrFilterC, sift_preagg_apply_corrections,
};
use super::super::derived_ledger_api::sift_derived_append;
use super::super::distinct::SiftDictEnc;
use super::super::merge::SiftPreaggMergeDictsC;
use super::super::ops::sift_rs_preagg_compose_dict_remap;
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::super::spec::{
    SiftRsPreaggScanCorrMissingDictsArgs, sift_rs_preagg_build_dict_remap,
    sift_rs_preagg_scan_corr_missing_dicts,
};
use super::CPreaggMergePart;
use super::abi::{
    CDerivedBase, CDerivedPredicate, CMergeLookupSources, CPart, CPreaggIndexSpec,
    CPreaggPartInput, CTransformPreaggCorrs, derived_build_guard_ptr, record_payload_slot,
};
use super::build_read::{
    SiftPreaggReadGranuleArgs, sift_preagg_index_dictionary, sift_preagg_physical_columns,
    sift_preagg_read_granule,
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
use crate::f2::preagg::common::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_LOOKUP_REFS,
    SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS, SIFT_LDEP_HDR_HAS_RDEP, SIFT_MLU_DIRTY,
    SIFT_MLU_ROUTE_ONLY, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART,
};
use crate::f2::preagg::derived::v4_api::sift_derived_predicate_end;
use crate::f2::preagg::lookup::orch::sift_lookup_deps_note_written;
use crate::f2::preagg::part::derived_list_link_flags as sift_derived_list_link_flags;
use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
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
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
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
use crate::f2::preagg::api::build_cd::sift_part_granule_dir;
use crate::f2::preagg::api::build_idx::sift_uncommitted_guard_track_part;
use crate::f2::preagg::common::{
    MemoryContextDelete, MemoryContextReset, bms_add_member, bms_is_member, bms_next_member,
    sift_f2c_phase_visit, sift_manifest_new_gen,
};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use sift_pg_core::sys::runtime::spool::sift_spool_write;
pub(super) unsafe extern "C" fn merge_remap_code(arg: *const c_void, leaf: u16, code: u32) -> u32 {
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
unsafe fn has_dict_distinct(
    pp: *const CPreaggPart,
    dict_leaves: *const sift_abi::PgBitmapset,
) -> bool {
    unsafe {
        for k in 0..((*pp).hdr.ncubes as usize) {
            let cd = &(*pp).cube[k];
            for d in 0..(cd.ndistinct as usize) {
                if bms_is_member(c_int::from(cd.dist_leaf[d]), dict_leaves.cast()) {
                    return true;
                }
            }
        }
        false
    }
}
fn corr_intern_thunk(call: &mut CorrInternCall) {
    unsafe {
        let c = &mut *call.ctx;
        let mut code = 0u32;
        if c.images.is_null() {
            let ncols = (*c.spec).plan.ncols as usize;
            c.new_dicts = host_alloc_bytes(ncols.max(1) * size_of::<*const SiftDictEnc>(), true)
                .cast::<*const SiftDictEnc>();
            c.images = sift_preagg_images_begin(
                (*c.spec).dict_leaves.cast(),
                (*c.spec).plan.ncols,
                c.new_dicts,
            )
            .cast();
        }
        if !bms_is_member(call.leaf, c.grown.cast()) {
            if sift_preagg_image_add_dict(
                c.images.cast(),
                call.leaf,
                *c.dicts.add(call.leaf as usize),
                ptr::null_mut(),
            ) {
                c.grown = bms_add_member(c.grown.cast(), call.leaf).cast();
            }
        }
        if bms_is_member(call.leaf, c.grown.cast()) {
            call.ok =
                sift_preagg_image_intern(c.images.cast(), call.leaf, call.s, call.len, &mut code);
        }
    }
}
unsafe fn corr_intern_cb(
    arg: *mut c_void,
    leaf: c_int,
    s: *const c_char,
    len: u32,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok = false;
        sift_pg_f2_storage::host::host_try_unit(&mut *err, || {
            let mut call = CorrInternCall {
                ctx: arg.cast(),
                leaf,
                s,
                len,
                ok: false,
            };
            corr_intern_thunk(&mut call);
            *ok = call.ok;
        })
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
    index: *mut HostRel,
    spec: *const CPreaggIndexSpec,
    inputs: *mut PreaggMergeInput,
    n: usize,
    dicts: *mut *mut SiftDictEnc,
    corrs: *const CTransformPreaggCorrs,
) -> bool {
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
            leaf = bms_next_member((*spec).dict_leaves.cast(), leaf);
            if leaf < 0 {
                break;
            }
            if (leaf as usize) < ncols {
                *is_dict.add(leaf as usize) = true;
            }
        }
        let mut ok = false;
        pg_global::result(|| {
            sift_rs_preagg_scan_corr_missing_dicts(SiftRsPreaggScanCorrMissingDictsArgs {
                corrs: opt_slice((*corrs).corrs.cast(), (*corrs).ncorrs as usize),
                payload: (*corrs).payload,
                payload_bytes: (*corrs).payload_bytes,
                dicts: opt_slice(dicts.cast(), (*spec).plan.ncols.max(0) as usize),
                is_dict_leaf: opt_slice(is_dict, (*spec).plan.ncols.max(0) as usize),
                ncols: (*spec).plan.ncols,
                intern_cb: corr_intern_cb,
                cb_ctx: (&raw mut ctx).cast(),
                out_ok: &mut ok,
            })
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
        let mut g_leaf = -1;
        loop {
            g_leaf = bms_next_member(ctx.grown.cast(), g_leaf);
            if g_leaf < 0 {
                break;
            }
            let ul = g_leaf as usize;
            let old_d = *dicts.add(ul);
            let new_d = *ctx.new_dicts.add(ul);
            let remap = host_alloc_bytes(((*old_d).n.max(1) as usize) * size_of::<u32>(), false)
                .cast::<u32>();
            pg_global::result(|| sift_rs_preagg_build_dict_remap(&*old_d, &*new_d, remap, &mut ok));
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
                    pg_global::result(|| {
                        sift_rs_preagg_compose_dict_remap(
                            opt_slice(*slot, (*sd).n as usize),
                            opt_slice(remap, (*old_d).n as usize),
                            opt_slice_mut(composed, (*sd).n as usize),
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
pub(crate) struct MergeOpenedPartsArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) base: *const CDerivedBase,
    pub(crate) base_part: *const CPart,
    pub(crate) lin: *const CSiftCompactLineageView,
    pub(crate) base_dict_ref: bool,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) src_parts: *const *const sift_pg_col::host::types::CSiftPart,
    pub(crate) src_nrows: *const u64,
    pub(crate) n: c_int,
    pub(crate) corrs: *const CTransformPreaggCorrs,
    pub(crate) corr_filters: *const SiftPreaggCorrFilterC,
    pub(crate) ncorr_filters: c_int,
    pub(crate) rollup_tags: *const u16,
    pub(crate) out: *mut SiftDerivedRecord,
    pub(crate) build: *mut SiftDerivedBuildPrefix,
    pub(crate) runs: *mut c_void,
}
pub(super) unsafe fn merge_opened_parts(
    MergeOpenedPartsArgs {
        index,
        base,
        base_part,
        lin,
        base_dict_ref,
        spec,
        src_parts,
        src_nrows,
        n,
        corrs,
        corr_filters,
        ncorr_filters,
        rollup_tags,
        out,
        build,
        runs,
    }: MergeOpenedPartsArgs,
) -> bool {
    unsafe {
        let (nu, ncols) = (n as usize, (*spec).plan.ncols as usize);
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
        let mode = if (*spec).granularity == SIFT_PREAGG_GRANULE as i32 {
            SIFT_PREAGG_GRANULE
        } else {
            SIFT_PREAGG_PART
        };
        let mut pin = CPartIn::default();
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
            leaf = bms_next_member((*spec).dict_leaves.cast(), leaf);
            if leaf < 0 {
                break;
            }
            let ul = leaf as usize;
            if base_dict_ref {
                if base.is_null()
                    || base_part.is_null()
                    || lin.is_null()
                    || bms_is_member(leaf, (*spec).image_leaves.cast())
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
                bms_is_member(leaf, (*spec).image_leaves.cast()),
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
        pin.ngranules = sec[0].data.byte_add(8).cast::<u32>().read();
        if ncorr_filters > 0 && !corrs.is_null() {
            let (mut corr_pa, mut corr_len) = (ptr::null_mut(), 0u64);
            if !sift_preagg_apply_corrections(SiftPreaggApplyCorrectionsArgs {
                _index: index.cast(),
                spec: spec.cast(),
                pa_data: sec[0].data.cast(),
                pa_len: sec[0].len,
                dicts: dictionaries.base,
                ncols: (*spec).plan.ncols,
                ngranules: pin.ngranules,
                by_granule: false,
                corrs: corrs.cast(),
                filters: corr_filters,
                nfilters: ncorr_filters,
                out_data: &mut corr_pa,
                out_len: &mut corr_len,
            }) {
                return false;
            }
            sec[0].data = corr_pa.cast();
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
                let rng = rdata.byte_add(8).cast::<u32>().read();
                if !sift_preagg_apply_corrections(SiftPreaggApplyCorrectionsArgs {
                    _index: index.cast(),
                    spec: spec.cast(),
                    pa_data: rdata,
                    pa_len: rlen,
                    dicts: dictionaries.base,
                    ncols: (*spec).plan.ncols,
                    ngranules: rng,
                    by_granule: true,
                    corrs: corrs.cast(),
                    filters: corr_filters,
                    nfilters: ncorr_filters,
                    out_data: &mut cr,
                    out_len: &mut cl,
                }) {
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
            (*out).link.flags |= SIFT_DERIVED_PART_PARTIALS;
            if (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
                pin.ngranules = rdata.byte_add(8).cast::<u32>().read();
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
            sift_spool_write(runs.cast(), header.as_ptr().cast(), size_of::<[u64; 3]>());
            for i in 0..(pin.nsections as usize) {
                sift_spool_write(runs.cast(), sec[i].data.cast(), sec[i].len as usize);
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
