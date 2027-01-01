use sift_abi::handles::SiftPreaggDecl;
#[inline]
pub unsafe fn sift_derived_cache_probe(
    c: *mut sift_abi::HostLookupCache,
    key: *const CDerivedLookupKey,
    scratch: *mut CDerivedLookupEntry,
) -> *mut CDerivedLookupEntry {
    unsafe { ((crate::host::bindings().preagg.sift_derived_cache_probe)(c.cast(), key.cast(), scratch.cast())).cast() }
}
#[inline]
unsafe fn sift_host_lookup_begin_for_index(
    index: &sift_abi::HostRel,
    ncols: c_int,
    decl: *const c_void,
    view: *mut CDerivedListBuildView,
    int_card: *const u8,
    rows: *const SiftRows,
    cx: *mut sift_abi::HostMemCtx,
    owns_cache_out: *mut bool,
    schema_out: *mut *const c_void,
    row_card_out: *mut *mut u8,
) -> *mut sift_abi::HostLookupCache {
    unsafe {
        ((crate::host::bindings().preagg.sift_host_lookup_begin_for_index)(
            index.as_ptr(),
            ncols,
            decl,
            view,
            int_card,
            rows.cast(),
            cx,
            owns_cache_out,
            schema_out.cast(),
            row_card_out,
        ))
        .cast()
    }
}
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::mcxt_delete_raw as MemoryContextDelete;
use crate::f2::storage::abi::mcxt_reset_raw as MemoryContextReset;
use crate::f2::storage::abi::{DERIVED_DICT_BYTES, DerivedStrHdr, SEC_LOOKUP_RAW_CUBE};
use crate::f2::storage::common::host_alloc_bytes;
use crate::f2::storage::granule::part::write_abi::CSecInput;
use crate::f2::storage::l0::rdep::{SiftRdepBuilder, sift_rdep_builder_init};
use crate::f2::storage::lookup::codecs::{
    SiftLookupRawCubeBuild, lookup_dicts_used_bytes, sift_lookup_raw_begin, sift_lookup_raw_copy_granule,
    sift_lookup_raw_skip_granule,
};
use crate::f2::storage::lookup::deps_writer::{
    SiftDepsWriterCopySlotArgs, SiftLookupDepsWriter, sift_deps_writer_add, sift_deps_writer_begin,
    sift_deps_writer_copy_slot, sift_deps_writer_mark_candidate,
};
use crate::f2::storage::lookup::raw_map::{CDerivedListHdr, sift_derived_list_matches_plan};
use crate::f2::storage::lookup::raw_remap::{CDerivedLookupKey, sift_lookup_raw_remap_granule};
use crate::f2::storage::lookup::route::CDerivedListBuildView;
use crate::f2::storage::preagg::v2_add::sift_rs_preagg_v2_skip_granule;
use crate::f2::storage::preagg::v2_join::sift_preagg_v2_copy_granule;
use crate::f2::storage::preagg::v2_stage::{CPreaggBudget, CPreaggBuild, sift_preagg_v2_stage_granules};
use crate::f2::storage::preagg::v2_wire::CPreaggPart;
use crate::host::{SiftDerivedGranDeps, SiftDerivedListPart, SiftGranDepsBuf, SiftPreaggPlan, SiftRows};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_derived::lookup::make_lookup_spec;
use sift_f2_part::lookup::SIFT_DERIVED_LEAF_BASE;
use sift_f2_part::lookup::cache::{GranuleRefDeduper, lookup_bloom_union};
use sift_f2_part::lookup::decl::remap_derived_cube_leaves;
use sift_f2_part::lookup::dict::LookupDictBuilder;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
pub(super) const DERIVED_ELEMENT_BYTES: u64 = 128;
pub(super) const DERIVED_ROW_SLACK: u64 = 2u64 << 20;
pub(super) use crate::abi::{ACCESS_SHARE_LOCK, NO_LOCK};
use crate::f2::storage::abi::consts::SIFT_DERIVED_LIST_BYPASS_ONLY;
/// C-ABI mirror of `SiftDerivedLookupEntry` (`src/col/f2/journal.h`, 80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedLookupEntry {
    pub key: CDerivedLookupKey,
    pub charge: usize,
    pub out: [*const DerivedStrHdr; 2],
    pub dict_code: [u32; 2],
    pub dict_gen: u32,
    pub found: bool,
    pub invalid: bool,
    pub _pad: [u8; 2],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLookupCacheMeta {
    pub h: CDerivedListHdr,
    pub fk: c_int,
    pub group: c_int,
    pub bypass: c_int,
    pub raw: [c_int; 2],
    pub has_key1: bool,
    pub _pad0: [u8; 3],
    pub where_str: *const c_char,
    pub fact_pk: *const c_void,
    pub next_part_id: *mut u32,
    pub published: *mut bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftDerivedListBuild {
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) granule: *mut sift_abi::HostMemCtx,
    pub(super) cache: *mut sift_abi::HostLookupCache,
    pub(super) owns_cache: bool,
    pub(super) part_id: u32,
    pub(super) h: CDerivedListHdr,
    pub(super) schema: *const c_void,
    pub(super) row_card: *mut u8,
    pub(super) decl: *const c_void,
    pub(super) ncols: c_int,
    pub(super) dict: [*mut LookupDictBuilder; 2],
    pub(super) pa: *mut CPreaggBuild,
    pub(super) budget: CPreaggBudget,
    pub(super) skip: bool,
    pub(super) explicit_plan: bool,
    pub(super) dependent: *mut u8,
    pub(super) ndependent: u32,
    pub(super) deps_writer: *mut SiftLookupDepsWriter,
    pub(super) spec_sig: u32,
    pub(super) spec64: u64,
    pub(super) rdep: SiftRdepBuilder,
    pub(super) raw_cube: *mut SiftLookupRawCubeBuild,
    raw_plan: *const SiftPreaggPlan,
    raw_ng: u32,
    pub(super) raw_cap: u64,
    pub(super) base_bytes: u64,
    pub(super) deps_sec_out: *mut CSecInput,
    pub(super) raw_sec_out: *mut CSecInput,
    pub(super) deps_has_refs_out: *mut bool,
}
#[repr(C)]
pub(super) struct LookupRefs {
    pub(super) deduper: *mut GranuleRefDeduper,
    deps: SiftGranDepsBuf,
    pub(super) complete: bool,
}
#[cfg(feature = "testing")]
unsafe extern "C" {
    pub(super) static sift_test_lookup_reverse_dims: bool;
}
pub unsafe fn sift_rs_lookup_bloom_union(keys: &[i64], union_out: *mut u64) -> Result<(), SiftError> {
    let ks = keys;
    unsafe { union_out.write(lookup_bloom_union(ks)) };
    Ok(())
}
#[inline]
pub(super) fn dep_bytes(ng: u32) -> u64 {
    (u64::from(ng) + 7) / 8
}
unsafe fn init_build_struct(
    cx: sift_pg_base::pg::McxtRef<'_>,
    cache: *mut sift_abi::HostLookupCache,
    owns_cache: bool,
    schema: *const sift_abi::handles::SiftColSchema,
    ncols: c_int,
) -> *mut SiftDerivedListBuild {
    unsafe {
        let cx_ptr = cx.as_ptr();
        let mut meta = CLookupCacheMeta::new_zeroed();
        (crate::host::bindings().preagg.sift_host_lookup_cache_meta)(cache, &raw mut meta);
        let b = host_alloc_bytes(size_of::<SiftDerivedListBuild>(), true).cast::<SiftDerivedListBuild>();
        let b = &mut *b;
        b.cx = cx_ptr;
        b.granule =
            (crate::host::bindings().crt.sift_mem_allocset_create)(cx_ptr, c"sift derived list granule".as_ptr())
                .cast();
        b.cache = cache;
        b.owns_cache = owns_cache;
        *meta.next_part_id += 1;
        b.part_id = *meta.next_part_id;
        b.h = meta.h;
        b.spec_sig = (crate::host::bindings().preagg.sift_lookup_spec_sig)(
            meta.h.lk_attr_attnum,
            meta.h.lk_key_attnum[0],
            meta.h.lk_key_attnum[1],
        );
        b.spec64 = make_lookup_spec(meta.h.lk_attr_attnum, meta.h.lk_key_attnum[0], meta.h.lk_key_attnum[1]);
        b.schema = schema.cast();
        b.ncols = ncols;
        for i in 0..usize::from(meta.h.n_out) {
            let Ok((d, _)) =
                sift_pg_base::pg::mcxt::pg_own_box(cx_ptr, LookupDictBuilder::new(DERIVED_DICT_BYTES as u64))
            else {
                return ptr::null_mut();
            };
            b.dict[i] = d;
        }
        b
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_begin(
    index: *mut sift_abi::HostRel,
    ncols: c_int,
    decl: *const SiftPreaggDecl,
    view: *mut CDerivedListBuildView,
    int_card: *const u8,
    rows: *const SiftRows,
) -> *mut SiftDerivedListBuild {
    unsafe {
        let cx = (crate::host::bindings().crt.sift_mem_allocset_create)(
            (crate::host::bindings().preagg.sift_f2c_current_mem_ctx)(),
            c"sift derived list build".as_ptr(),
        );
        let _mcxt_old = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let mut owns_cache = false;
        let mut schema = ptr::null();
        let mut row_card = ptr::null_mut();
        let cache = sift_host_lookup_begin_for_index(
            sift_pg_base::pg::held(index),
            ncols,
            decl.cast(),
            view,
            int_card,
            rows,
            cx.cast(),
            &mut owns_cache,
            &mut schema,
            &mut row_card,
        );
        if cache.is_null() {
            drop(_mcxt_old);
            MemoryContextDelete(cx.cast());
            return ptr::null_mut();
        }
        let cx_ref = <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx.cast());
        let b_ptr = init_build_struct(cx_ref, cache, owns_cache, schema.cast(), ncols);
        let b = &mut *b_ptr;
        b.decl = decl.cast();
        b.row_card = row_card;
        drop(_mcxt_old);
        b_ptr
    }
}
pub unsafe fn sift_derived_list_begin_on_view(
    source: *const c_void,
    plan: *const SiftPreaggPlan,
    ng: u32,
    view: *mut CDerivedListBuildView,
    track_granules: bool,
    emit_raw_cube: bool,
    cap: u64,
) -> *mut SiftDerivedListBuild {
    unsafe {
        let ncols = (*plan).ncols;
        let cx = (crate::host::bindings().crt.sift_mem_allocset_create)(
            (crate::host::bindings().preagg.sift_f2c_current_mem_ctx)(),
            c"sift derived list build".as_ptr(),
        );
        let _mcxt_old = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let mut owns_cache = false;
        let mut schema = ptr::null();
        let cache = (crate::host::bindings().preagg.sift_host_lookup_begin_open)(
            source,
            ncols,
            view,
            cx.cast(),
            &mut owns_cache,
            &mut schema,
        );
        if cache.is_null() {
            drop(_mcxt_old);
            MemoryContextDelete(cx.cast());
            (crate::host::bindings().preagg.sift_host_lookup_unavailable_cache)(source.cast());
        }
        let cx_ref = <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx.cast());
        let b_ptr = init_build_struct(cx_ref, cache, owns_cache, schema.cast(), ncols);
        let b = &mut *b_ptr;
        drop(_mcxt_old);
        if track_granules {
            b.deps_writer = sift_deps_writer_begin(ng, &raw const b.h, cap);
        }
        let _mcxt_old2 = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let mut definition = *plan;
        definition.ncols += c_int::from(b.h.n_out);
        b.explicit_plan = true;
        if track_granules {
            b.h.flags |= SIFT_DERIVED_LIST_BYPASS_ONLY;
            b.dependent = host_alloc_bytes(dep_bytes(ng) as usize, true);
            let rdep_cap = (8u64 << 20).min(cap / 4) * 2;
            sift_rdep_builder_init(&raw mut b.rdep, cx.cast::<sift_abi::HostMemCtx>().as_ref(), rdep_cap);
            if emit_raw_cube {
                b.raw_plan = plan;
                b.raw_ng = ng;
                b.raw_cap = (cap / 4).min(4u64 << 20);
                b.raw_cube = sift_lookup_raw_begin(cx_ref, &*plan, &b.h, ng, b.raw_cap, false);
            }
        }
        b.budget = CPreaggBudget::capped(0);
        b.pa = (crate::host::bindings().preagg.sift_preagg_v2_begin)(&definition, ng, &raw mut b.budget);
        sift_preagg_v2_stage_granules(b.pa);
        drop(_mcxt_old2);
        b_ptr
    }
}
mod derive;
use derive::refs_init;
pub(super) use derive::{dict_intern, remember_ref};
pub unsafe fn sift_derived_list_use_cubes(b: Option<&mut SiftDerivedListBuild>, pp: &CPreaggPart) {
    let Some(b) = b else {
        return;
    };
    unsafe {
        let mut plan = SiftPreaggPlan::new_zeroed();
        plan.ncubes = c_int::from(pp.hdr.ncubes);
        plan.ncols = b.ncols + c_int::from(b.h.n_out);
        plan.exempt = (1u64 << plan.ncubes) - 1;
        for k in 0..(plan.ncubes as usize) {
            plan.cube[k] = pp.cube[k];
            let nd = usize::from(plan.cube[k].ndims);
            remap_derived_cube_leaves(&mut plan.cube[k].dim_leaf[..nd], plan.cube[k].ndims, b.ncols);
        }
        let _mcxt_old = sift_pg_base::pg::PgMcxtGuard::switch(b.cx);
        b.budget.slack = DERIVED_ROW_SLACK;
        b.pa = (crate::host::bindings().preagg.sift_preagg_v2_begin)(&plan, 1, &raw mut b.budget);
        drop(_mcxt_old);
    }
}
pub(super) unsafe fn mark_dependent(b: &mut SiftDerivedListBuild, g: u32) {
    unsafe {
        b.h.flags &= !SIFT_DERIVED_LIST_BYPASS_ONLY;
        if !b.dependent.is_null() {
            *b.dependent.add((g / 8) as usize) |= 1u8 << (g % 8);
            b.ndependent += 1;
        }
    }
}
/// Maps a code of a stored list to the dictionaries of the list that is built.
unsafe fn map_list_key(
    build: &mut SiftDerivedListBuild,
    source: &SiftDerivedListPart,
    base_codes: *const *const u32,
    leaf: c_int,
    key: i64,
) -> Result<Option<i64>, SiftError> {
    // SAFETY: the caller has both lists open. There is a map for each column, with an entry for each code of the source.
    unsafe {
        let Ok(at) = usize::try_from(leaf - c_int::from(SIFT_DERIVED_LEAF_BASE)) else {
            let map = if base_codes.is_null() { ptr::null() } else { *base_codes.add(leaf as usize) };
            return Ok(Some(if map.is_null() { key } else { i64::from(*map.add(key as usize)) }));
        };
        let dict = &source.dict[at];
        if key as u64 >= u64::from(dict.n) {
            let part = (*source.preagg.cast::<CPreaggPart>()).part;
            let part_gen = (*part.cast::<crate::f2::storage::abi::structs::CSiftPart>()).hdr().part_gen;
            let detail = c"The derived list cell uses a code outside its dictionary.".as_ptr();
            guard(|| {
                (crate::host::bindings().preagg.sift_host_lookup_seg_corrupt)(
                    source.source.cast(),
                    part_gen,
                    detail,
                    ptr::null(),
                )
            })?;
        }
        let off = *dict.off.add(key as usize);
        let len = *dict.off.add(key as usize + 1) - off;
        Ok(dict_intern(build, at, crate::guard::opt_slice(dict.bytes.add(off as usize).cast(), len as usize))
            .map(i64::from))
    }
}
pub unsafe fn sift_derived_list_build_granule_current(
    b: &SiftDerivedListBuild,
    src: &SiftDerivedListPart,
    g: u32,
) -> bool {
    unsafe {
        let unchanged = (crate::host::bindings().preagg.sift_lookup_granule_current_rdep)(src, g, b.cache);
        (crate::host::bindings().preagg.sift_host_lookup_cache_reset_scratch)(b.cache);
        unchanged
    }
}
pub unsafe fn sift_derived_list_used(b: &SiftDerivedListBuild) -> u64 {
    unsafe { b.budget.used_exempt + b.budget.used[0] + b.budget.used[1] + lookup_dicts_used_bytes(&b.dict) }
}
pub unsafe fn sift_derived_list_copy_granule_remap(
    b_ptr: *mut SiftDerivedListBuild,
    src_ptr: *const SiftDerivedListPart,
    section: *const c_char,
    g: u32,
    slot: u32,
    gd: *const CGranuleDesc,
    base_codes: *const *const u32,
    recompute_routes: bool,
) -> bool {
    unsafe {
        let (b, src) = (&mut *b_ptr, &*src_ptr);
        debug_assert!(sift_derived_list_matches_plan(src, &(*b.pa).plan, b.ncols));
        if (crate::host::bindings().preagg.sift_derived_list_granule_dependent)(src, g) {
            mark_dependent(b, slot);
        }
        if let Some(writer) = b.deps_writer.as_mut() {
            sift_deps_writer_copy_slot(SiftDepsWriterCopySlotArgs {
                w: writer,
                dst_g: slot,
                src,
                src_g: g,
                cache: b.cache.as_ref(),
                spec_sig: b.spec_sig,
                rdep: &mut b.rdep,
                recompute_routes,
            });
            if recompute_routes {
                (crate::host::bindings().preagg.sift_host_lookup_cache_reset_scratch)(b.cache);
            }
        }
        if slot == 0
            && b.raw_cube.is_null()
            && src.has_raw_cube
            && let Some(rp) = b.raw_plan.as_ref()
        {
            let cx_ref = <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(b.cx);
            b.raw_cube = sift_lookup_raw_begin(cx_ref, rp, &b.h, b.raw_ng, b.raw_cap, true);
        }
        if let Some(rc) = b.raw_cube.as_mut() {
            let _ = sift_lookup_raw_copy_granule(Some(rc), src, g, slot, gd);
        }
        if b.skip {
            return false;
        }
        let (pa, cells) = (b.pa, &*src.preagg.cast::<CPreaggPart>());
        let mut map_key = |leaf, key| map_list_key(b, src, base_codes, leaf, key);
        pg_global::result_out(false, |complete| {
            *complete = sift_preagg_v2_copy_granule(pa, cells, section, g, slot, &*gd, Some(&mut map_key))?;
            Ok(())
        })
    }
}
pub(super) unsafe fn commit_granule_refs(
    b: &mut SiftDerivedListBuild,
    g: u32,
    refs: &mut LookupRefs,
    dependent: &mut bool,
) {
    unsafe {
        if b.deps_writer.is_null() {
            return;
        }
        let Some(ded) = refs.deduper.as_ref().filter(|d| d.complete) else {
            if *dependent {
                sift_deps_writer_mark_candidate(b.deps_writer.as_mut(), g);
            }
            return;
        };
        let buf = &ded.buf;
        if buf.is_empty() {
            *dependent = false;
        } else {
            let mut deps_hdr = SiftDerivedGranDeps::default();
            let _ = (crate::host::bindings().preagg.sift_gran_deps_finish)(&raw mut refs.deps, &mut deps_hdr);
            *dependent = true;
            let (bytes, len) = (buf.as_ptr().cast(), buf.len() as u32);
            sift_deps_writer_add(b.deps_writer, g, &deps_hdr, refs.deps.fks, refs.deps.maps, bytes, len);
        }
    }
}
pub unsafe fn sift_derived_list_remap_granule(
    b: &mut SiftDerivedListBuild,
    src: &SiftDerivedListPart,
    g: u32,
    slot: u32,
    gd: &CGranuleDesc,
) -> bool {
    unsafe {
        if b.skip || b.pa.is_null() || !src.has_raw_cube {
            return false;
        }
        if slot == 0
            && b.raw_cube.is_null()
            && let Some(rp) = b.raw_plan.as_ref()
        {
            let cx_ref = <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(b.cx);
            b.raw_cube = sift_lookup_raw_begin(cx_ref, rp, &b.h, b.raw_ng, b.raw_cap, true);
        }
        let _mcxt_old = sift_pg_base::pg::PgMcxtGuard::switch(b.granule);
        let mut refs = LookupRefs::new_zeroed();
        if !b.deps_writer.is_null() {
            refs_init(&mut refs, <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(b.granule));
        }
        let mut dependent = false;
        let ok = sift_lookup_raw_remap_granule(b, src, g, slot, gd, &mut refs, &mut dependent);
        if ok {
            commit_granule_refs(b, slot, &mut refs, &mut dependent);
            if dependent {
                mark_dependent(b, slot);
            }
        }
        drop(_mcxt_old);
        MemoryContextReset(b.granule);
        (crate::host::bindings().preagg.sift_host_lookup_cache_reset_scratch)(b.cache);
        ok
    }
}
pub unsafe fn sift_derived_list_skip_granule(b: &SiftDerivedListBuild, g: u32) {
    unsafe {
        if !b.pa.is_null() {
            let pa = b.pa;
            pg_global::result(|| sift_rs_preagg_v2_skip_granule(&mut *pa, g));
        }
        if let Some(rc) = b.raw_cube.as_ref() {
            sift_lookup_raw_skip_granule(Some(rc), g);
        }
    }
}
pub mod finish;

sift_pg_base::from_zeros!(CLookupCacheMeta);

sift_pg_base::from_zeros!(LookupRefs);
