use crate::host::{sift_derived_str_hash, sift_host_lookup_seg_corrupt};
use sift_abi::handles::SiftPreaggDecl;
use sift_pg_base::pg::frame::global as pg_global;
#[cfg(feature = "testing")]
#[inline]
pub unsafe fn sift_test_lookup_reverse_cubes(pa: *mut CPreaggBuild, ng: u32) {
    unsafe { crate::host::sift_test_lookup_reverse_cubes(pa.cast(), ng) }
}
#[inline]
pub unsafe fn sift_derived_cache_probe(
    c: *mut sift_abi::HostLookupCache,
    key: *const CDerivedLookupKey,
    scratch: *mut CDerivedLookupEntry,
) -> *mut CDerivedLookupEntry {
    unsafe { (crate::host::sift_derived_cache_probe(c.cast(), key.cast(), scratch.cast())).cast() }
}
#[inline]
unsafe fn sift_host_lookup_begin_for_index(
    index: *mut sift_abi::HostRel,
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
        (crate::host::sift_host_lookup_begin_for_index(
            index,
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
#[inline]
unsafe fn sift_host_lookup_unavailable_cache(source: *const c_void) -> ! {
    unsafe { crate::host::sift_host_lookup_unavailable_cache(source.cast()) }
}
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::mcxt_delete_raw as MemoryContextDelete;
use crate::f2::storage::abi::mcxt_register_cb as MemoryContextRegisterResetCallback;
use crate::f2::storage::abi::mcxt_reset_raw as MemoryContextReset;
use crate::f2::storage::abi::{
    DERIVED_DICT_BYTES, DerivedStrHdr, PgMcxtCallback, SEC_LOOKUP_RAW_CUBE, SIFT_PAG_BUDGET_SLACK,
};
use crate::f2::storage::common::{host_alloc_bytes, sift_f2c_current_mem_ctx};
use crate::f2::storage::granule::part::write_abi::CSecInput;
use crate::f2::storage::l0::rdep::{SiftRdepBuilder, sift_rdep_builder_init};
use crate::f2::storage::lookup::codecs::{
    SiftLookupRawCubeBuild, lookup_dicts_used_bytes, sift_lookup_raw_begin,
    sift_lookup_raw_copy_granule, sift_lookup_raw_skip_granule,
};
use crate::f2::storage::lookup::deps_writer::{
    SiftDepsWriterCopySlotArgs, SiftLookupDepsWriter, sift_deps_writer_add, sift_deps_writer_begin,
    sift_deps_writer_copy_slot, sift_deps_writer_mark_candidate,
};
use crate::f2::storage::lookup::raw_map::{CDerivedListHdr, sift_derived_list_matches_plan};
use crate::f2::storage::lookup::raw_remap::{
    CDerivedLookupKey, SiftLookupRawRemapGranuleArgs, sift_lookup_raw_remap_granule,
};
use crate::f2::storage::lookup::route::CDerivedListBuildView;
use crate::f2::storage::preagg::v2_add::sift_rs_preagg_v2_skip_granule;
use crate::f2::storage::preagg::v2_join::{
    SiftRsPreaggV2CopyGranuleArgs, sift_rs_preagg_v2_copy_granule,
};
use crate::f2::storage::preagg::v2_stage::{
    CPreaggBudget, CPreaggBuild, sift_preagg_v2_stage_granules,
};
use crate::f2::storage::preagg::v2_wire::CPreaggPart;
pub(super) use crate::host::pg_memctx_switch as MemoryContextSwitchTo;
use crate::host::sift_host_lookup_begin_open;
use crate::host::{
    SiftDerivedGranDeps, SiftDerivedListPart, SiftGranDepsBuf, SiftPreaggPlan, SiftRows,
    sift_derived_list_granule_dependent, sift_gran_deps_finish, sift_lookup_granule_current_rdep,
    sift_lookup_spec_sig, sift_mem_allocset_create,
};
pub(super) use crate::host::{
    sift_derived_cache_close, sift_derived_cache_entity, sift_derived_cache_prefetch_entities,
};
pub(super) use crate::host::{
    sift_host_lookup_cache_meta, sift_host_lookup_cache_reset_scratch,
    sift_host_lookup_schema_date_col,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_f2_derived::lookup::make_lookup_spec;
use sift_f2_part::lookup::SIFT_DERIVED_LEAF_BASE;
use sift_f2_part::lookup::cache::{GranuleRefDeduper, lookup_bloom_union};
use sift_f2_part::lookup::decl::remap_derived_cube_leaves;
use sift_f2_part::lookup::dict::LookupDictBuilder;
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
    dict_cb: PgMcxtCallback,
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
    deduper: *mut GranuleRefDeduper,
    cb: PgMcxtCallback,
    deps: SiftGranDepsBuf,
    complete: bool,
}
pub(super) use crate::host::sift_preagg_v2_begin;
#[cfg(feature = "testing")]
unsafe extern "C" {
    pub(super) static sift_test_lookup_reverse_dims: bool;
}
pub unsafe fn sift_rs_lookup_bloom_union(
    keys: &[i64],

    union_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    let ks = keys;
    unsafe { union_out.write(lookup_bloom_union(ks)) };
    Ok(())
}
#[inline]
pub(super) fn dep_bytes(ng: u32) -> u64 {
    (u64::from(ng) + 7) / 8
}
unsafe extern "C" fn build_dicts_reset_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    let b = unsafe { &mut *arg.cast::<SiftDerivedListBuild>() };
    for slot in &mut b.dict {
        if !slot.is_null() {
            unsafe { drop(Box::from_raw(*slot)) };
            *slot = ptr::null_mut();
        }
    }
}
pub(super) unsafe extern "C" fn refs_deduper_reset_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    let refs = unsafe { &mut *arg.cast::<LookupRefs>() };
    if !refs.deduper.is_null() {
        unsafe { drop(Box::from_raw(refs.deduper)) };
        refs.deduper = ptr::null_mut();
    }
}
unsafe fn init_build_struct(
    cx: *mut sift_abi::HostMemCtx,
    cache: *mut sift_abi::HostLookupCache,
    owns_cache: bool,
    schema: *const sift_abi::handles::SiftColSchema,
    ncols: c_int,
) -> *mut SiftDerivedListBuild {
    unsafe {
        let mut meta = MaybeUninit::<CLookupCacheMeta>::zeroed();
        sift_host_lookup_cache_meta(cache, meta.as_mut_ptr());
        let meta = meta.assume_init();
        let b = host_alloc_bytes(size_of::<SiftDerivedListBuild>(), true)
            .cast::<SiftDerivedListBuild>();
        (*b).cx = cx;
        (*b).granule = sift_mem_allocset_create(cx, c"sift derived list granule".as_ptr()).cast();
        (*b).cache = cache;
        (*b).owns_cache = owns_cache;
        *meta.next_part_id += 1;
        (*b).part_id = *meta.next_part_id;
        (*b).h = meta.h;
        (*b).spec_sig = sift_lookup_spec_sig(
            meta.h.lk_attr_attnum,
            meta.h.lk_key_attnum[0],
            meta.h.lk_key_attnum[1],
        );
        (*b).spec64 = make_lookup_spec(
            meta.h.lk_attr_attnum,
            meta.h.lk_key_attnum[0],
            meta.h.lk_key_attnum[1],
        );
        (*b).schema = schema.cast();
        (*b).ncols = ncols;
        (*b).dict_cb = PgMcxtCallback {
            func: Some(build_dicts_reset_cb),
            arg: b.cast(),
            next: ptr::null_mut(),
        };
        MemoryContextRegisterResetCallback(cx, &raw mut (*b).dict_cb);
        for i in 0..usize::from(meta.h.n_out) {
            (*b).dict[i] =
                Box::into_raw(Box::new(LookupDictBuilder::new(DERIVED_DICT_BYTES as u64)));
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
        let cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx(),
            c"sift derived list build".as_ptr(),
        );
        let old = MemoryContextSwitchTo(cx.cast());
        let mut owns_cache = false;
        let mut schema = ptr::null();
        let mut row_card = ptr::null_mut();
        let cache = sift_host_lookup_begin_for_index(
            index,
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
            MemoryContextSwitchTo(old);
            MemoryContextDelete(cx.cast());
            return ptr::null_mut();
        }
        let b = init_build_struct(cx.cast(), cache, owns_cache, schema.cast(), ncols);
        (*b).decl = decl.cast();
        (*b).row_card = row_card;
        MemoryContextSwitchTo(old);
        b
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
        let cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx(),
            c"sift derived list build".as_ptr(),
        );
        let old = MemoryContextSwitchTo(cx.cast());
        let mut owns_cache = false;
        let mut schema = ptr::null();
        let cache = sift_host_lookup_begin_open(
            source,
            ncols,
            view,
            cx.cast(),
            &mut owns_cache,
            &mut schema,
        );
        if cache.is_null() {
            MemoryContextSwitchTo(old);
            MemoryContextDelete(cx.cast());
            sift_host_lookup_unavailable_cache(source);
        }
        let b = init_build_struct(cx.cast(), cache, owns_cache, schema.cast(), ncols);
        MemoryContextSwitchTo(old);
        if track_granules {
            (*b).deps_writer = sift_deps_writer_begin(ng, &raw const (*b).h, cap);
        }
        let old2 = MemoryContextSwitchTo(cx.cast());
        let mut definition = *plan;
        definition.ncols += c_int::from((*b).h.n_out);
        (*b).explicit_plan = true;
        if track_granules {
            (*b).h.flags |= SIFT_DERIVED_LIST_BYPASS_ONLY;
            (*b).dependent = host_alloc_bytes(dep_bytes(ng) as usize, true);
            let rdep_cap = (8u64 << 20).min(cap / 4) * 2;
            sift_rdep_builder_init(&raw mut (*b).rdep, cx.cast(), rdep_cap);
            if emit_raw_cube {
                (*b).raw_plan = plan;
                (*b).raw_ng = ng;
                (*b).raw_cap = (cap / 4).min(4u64 << 20);
                (*b).raw_cube = sift_lookup_raw_begin(
                    cx.cast(),
                    plan,
                    &raw const (*b).h,
                    ng,
                    (*b).raw_cap,
                    false,
                );
            }
        }
        (*b).budget = CPreaggBudget {
            slack: SIFT_PAG_BUDGET_SLACK,
            ..CPreaggBudget::default()
        };
        (*b).pa = sift_preagg_v2_begin(&definition, ng, &raw mut (*b).budget);
        sift_preagg_v2_stage_granules((*b).pa);
        MemoryContextSwitchTo(old2);
        b
    }
}
mod derive;
use derive::{dict_intern, refs_init, remember_ref};
pub unsafe fn sift_derived_list_use_cubes(b: *mut SiftDerivedListBuild, pp: *const CPreaggPart) {
    if b.is_null() {
        return;
    }
    unsafe {
        let mut plan = MaybeUninit::<SiftPreaggPlan>::zeroed().assume_init();
        plan.ncubes = c_int::from((*pp).hdr.ncubes);
        plan.ncols = (*b).ncols + c_int::from((*b).h.n_out);
        plan.exempt = (1u64 << plan.ncubes) - 1;
        for k in 0..(plan.ncubes as usize) {
            plan.cube[k] = (*pp).cube[k];
            let nd = usize::from(plan.cube[k].ndims);
            remap_derived_cube_leaves(
                &mut plan.cube[k].dim_leaf[..nd],
                plan.cube[k].ndims,
                (*b).ncols,
            );
        }
        let old = MemoryContextSwitchTo((*b).cx);
        (*b).budget.slack = DERIVED_ROW_SLACK;
        (*b).pa = sift_preagg_v2_begin(&plan, 1, &raw mut (*b).budget);
        MemoryContextSwitchTo(old);
    }
}
pub(super) unsafe fn mark_dependent(b: *mut SiftDerivedListBuild, g: u32) {
    unsafe {
        (*b).h.flags &= !SIFT_DERIVED_LIST_BYPASS_ONLY;
        if !(*b).dependent.is_null() {
            *(*b).dependent.add((g / 8) as usize) |= 1u8 << (g % 8);
            (*b).ndependent += 1;
        }
    }
}
#[repr(C)]
struct LookupCopy {
    build: *mut SiftDerivedListBuild,
    src: *const SiftDerivedListPart,
    base_codes: *const *const u32,
}
unsafe fn copy_key(arg: *mut c_void, leaf: c_int, key: *mut i64) -> bool {
    unsafe {
        let copy = &*arg.cast::<LookupCopy>();
        if leaf < c_int::from(SIFT_DERIVED_LEAF_BASE) {
            if !copy.base_codes.is_null() {
                let col_map = *copy.base_codes.add(leaf as usize);
                if !col_map.is_null() {
                    *key = i64::from(*col_map.add(*key as usize));
                }
            }
            return true;
        }
        let dleaf = (leaf - c_int::from(SIFT_DERIVED_LEAF_BASE)) as usize;
        let dict = &(*copy.src).dict[dleaf];
        let k = *key as u64;
        if k >= u64::from(dict.n) {
            let pp = (*copy.src).preagg.cast::<CPreaggPart>();
            let pgen = (*(*pp)
                .part
                .cast::<crate::f2::storage::abi::structs::CSiftPart>())
            .hdr
            .part_gen;
            sift_host_lookup_seg_corrupt(
                (*copy.src).source.cast(),
                pgen,
                c"The derived list cell uses a code outside its dictionary.".as_ptr(),
                ptr::null(),
            );
        }
        let off = *dict.off.add(k as usize);
        let len = *dict.off.add((k as usize) + 1) - off;
        let mut code = 0u32;
        if !dict_intern(
            copy.build,
            dleaf,
            dict.bytes.add(off as usize),
            len,
            &mut code,
        ) {
            return false;
        }
        *key = i64::from(code);
        true
    }
}
pub unsafe fn sift_derived_list_build_granule_current(
    b: *mut SiftDerivedListBuild,
    src: *const SiftDerivedListPart,
    g: u32,
) -> bool {
    unsafe {
        let unchanged = sift_lookup_granule_current_rdep(src, g, (*b).cache);
        sift_host_lookup_cache_reset_scratch((*b).cache);
        unchanged
    }
}
pub unsafe fn sift_derived_list_used(b: &SiftDerivedListBuild) -> u64 {
    unsafe {
        b.budget.used_exempt
            + b.budget.used[0]
            + b.budget.used[1]
            + lookup_dicts_used_bytes(&b.dict)
    }
}
pub unsafe fn sift_derived_list_copy_granule_remap(
    b: *mut SiftDerivedListBuild,
    src: *const SiftDerivedListPart,
    section: *const c_char,
    g: u32,
    slot: u32,
    gd: *const CGranuleDesc,
    base_codes: *const *const u32,
    recompute_routes: bool,
) -> bool {
    unsafe {
        debug_assert!(sift_derived_list_matches_plan(
            src.cast(),
            &raw const (*(*b).pa).plan,
            (*b).ncols
        ));
        if sift_derived_list_granule_dependent(src, g) {
            mark_dependent(b, slot);
        }
        if !(*b).deps_writer.is_null() {
            sift_deps_writer_copy_slot(SiftDepsWriterCopySlotArgs {
                w: (*b).deps_writer,
                dst_g: slot,
                src,
                src_g: g,
                cache: (*b).cache,
                spec_sig: (*b).spec_sig,
                rdep: &raw mut (*b).rdep,
                recompute_routes,
            });
            if recompute_routes {
                sift_host_lookup_cache_reset_scratch((*b).cache);
            }
        }
        if slot == 0 && (*b).raw_cube.is_null() && (*src).has_raw_cube && !(*b).raw_plan.is_null() {
            (*b).raw_cube = sift_lookup_raw_begin(
                (*b).cx,
                (*b).raw_plan,
                &raw const (*b).h,
                (*b).raw_ng,
                (*b).raw_cap,
                true,
            );
        }
        if !(*b).raw_cube.is_null() {
            let _ = sift_lookup_raw_copy_granule((*b).raw_cube, src, g, slot, gd);
        }
        if (*b).skip {
            return false;
        }
        let mut copy = LookupCopy {
            build: b,
            src,
            base_codes,
        };
        let pa = (*b).pa;
        let rel = (*src).source;
        let pp = (*src).preagg.cast::<CPreaggPart>();
        copy_granule_with_key(
            (pa, rel, pp, section),
            (g, slot, gd),
            (Some(copy_key), (&raw mut copy).cast()),
        )
    }
}
pub(crate) unsafe fn copy_granule_with_key(
    dst: (
        *mut CPreaggBuild,
        *mut sift_abi::HostRel,
        *const CPreaggPart,
        *const core::ffi::c_char,
    ),
    pos: (u32, u32, *const CGranuleDesc),
    cb: (Option<crate::storage::preagg::v2_join::CopyKeyFn>, *mut u8),
) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::result(|| {
            sift_rs_preagg_v2_copy_granule(SiftRsPreaggV2CopyGranuleArgs {
                b: dst.0,
                _rel: dst.1.cast(),
                src: dst.2,
                sec: dst.3,
                from: pos.0,
                to: pos.1,
                gd: pos.2,
                map_key: cb.0,
                arg: cb.1.cast(),
                out_complete: &mut ok,
            })
        });
    }
    ok
}
pub(super) unsafe fn commit_granule_refs(
    b: *mut SiftDerivedListBuild,
    g: u32,
    refs: &mut LookupRefs,
    dependent: &mut bool,
) {
    unsafe {
        if (*b).deps_writer.is_null() {
            return;
        }
        if refs.deduper.is_null() || !(*refs.deduper).complete {
            if *dependent {
                sift_deps_writer_mark_candidate((*b).deps_writer, g);
            }
            return;
        }
        let buf = &(*refs.deduper).buf;
        if buf.is_empty() {
            *dependent = false;
        } else {
            let mut deps_hdr = SiftDerivedGranDeps::default();
            let _ = sift_gran_deps_finish(&raw mut refs.deps, &mut deps_hdr);
            *dependent = true;
            sift_deps_writer_add(
                (*b).deps_writer,
                g,
                &deps_hdr,
                refs.deps.fks,
                refs.deps.maps,
                buf.as_ptr().cast(),
                buf.len() as u32,
            );
        }
    }
}
#[repr(C)]
struct RemapRefCtx {
    b: *mut SiftDerivedListBuild,
    refs: *mut LookupRefs,
}
unsafe fn remap_intern_cb(
    arg: *mut c_void,
    out_idx: c_int,
    p: *const c_char,
    len: u32,
    _hash: u32,
    code_out: *mut u32,
) -> bool {
    let mut cval = 0u32;
    let ok = unsafe { dict_intern(arg.cast(), out_idx as usize, p, len, &mut cval) };
    if ok {
        unsafe { code_out.write(cval) };
    }
    ok
}
#[allow(clippy::too_many_arguments)]
unsafe fn remap_note_ref_cb(
    arg: *mut c_void,
    slot: u32,
    fk: i64,
    p0: *const c_char,
    len0: u32,
    p1: *const c_char,
    len1: u32,
    p2: *const c_char,
    len2: u32,
    o0: *const c_char,
    olen0: u32,
    o1: *const c_char,
    olen1: u32,
) {
    unsafe {
        let c = &*arg.cast::<RemapRefCtx>();
        let old = MemoryContextSwitchTo((*c.b).granule);
        let key = CDerivedLookupKey {
            attribute: p0,
            keys: [p1, p2],
            attribute_len: len0,
            lengths: [len1, len2],
            _pad: 0,
        };
        let mut ent = CDerivedLookupEntry::default();
        let make_str = |p: *const c_char, l: u32| -> *const DerivedStrHdr {
            if p.is_null() {
                return ptr::null();
            }
            let sz = size_of::<DerivedStrHdr>() + (l as usize) + 1;
            let raw = host_alloc_bytes(sz, false);
            let hdr = raw.cast::<DerivedStrHdr>();
            (*hdr).len = l;
            (*hdr).hash = sift_derived_str_hash(p, l);
            let dst = hdr.add(1).cast::<u8>();
            if l > 0 {
                ptr::copy_nonoverlapping(p.cast::<u8>(), dst, l as usize);
            }
            dst.add(l as usize).write(0);
            hdr
        };
        ent.out[0] = make_str(o0, olen0);
        ent.out[1] = make_str(o1, olen1);
        if (*c.refs).complete {
            let eptr = if !ent.out[0].is_null() || !ent.out[1].is_null() {
                &raw const ent
            } else {
                ptr::null()
            };
            remember_ref(c.b, slot, c.refs, fk, &key, eptr);
        }
        MemoryContextSwitchTo(old);
    }
}
pub unsafe fn sift_derived_list_remap_granule(
    b: *mut SiftDerivedListBuild,
    src: *const SiftDerivedListPart,
    g: u32,
    slot: u32,
    gd: *const CGranuleDesc,
) -> bool {
    unsafe {
        if b.is_null() || (*b).skip || (*b).pa.is_null() || src.is_null() || !(*src).has_raw_cube {
            return false;
        }
        if slot == 0 && (*b).raw_cube.is_null() && !(*b).raw_plan.is_null() {
            (*b).raw_cube = sift_lookup_raw_begin(
                (*b).cx,
                (*b).raw_plan,
                &raw const (*b).h,
                (*b).raw_ng,
                (*b).raw_cap,
                true,
            );
        }
        let old = MemoryContextSwitchTo((*b).granule);
        let mut refs = MaybeUninit::<LookupRefs>::zeroed().assume_init();
        if !(*b).deps_writer.is_null() {
            refs_init(&mut refs, (*b).granule);
        }
        let mut rctx = RemapRefCtx { b, refs: &mut refs };
        let mut dependent = false;
        let ok = sift_lookup_raw_remap_granule(SiftLookupRawRemapGranuleArgs {
            out_pa: (*b).pa,
            dst_raw: (*b).raw_cube.cast(),
            src: src.cast(),
            g: g,
            slot: slot,
            gd: gd,
            cache: (*b).cache,
            intern_fn: remap_intern_cb,
            intern_arg: b.cast(),
            note_ref: if !refs.deduper.is_null() {
                Some(remap_note_ref_cb)
            } else {
                None
            },
            ref_arg: (&raw mut rctx).cast(),
            dependent_out: &mut dependent,
        });
        if ok {
            commit_granule_refs(b, slot, &mut refs, &mut dependent);
            if dependent {
                mark_dependent(b, slot);
            }
        }
        MemoryContextSwitchTo(old);
        MemoryContextReset((*b).granule);
        sift_host_lookup_cache_reset_scratch((*b).cache);
        ok
    }
}
pub unsafe fn sift_derived_list_skip_granule(b: *mut SiftDerivedListBuild, g: u32) {
    unsafe {
        if !(*b).pa.is_null() {
            let pa = (*b).pa;
            pg_global::result(|| sift_rs_preagg_v2_skip_granule(&mut *pa, g));
        }
        if !(*b).raw_cube.is_null() {
            sift_lookup_raw_skip_granule((*b).raw_cube, g);
        }
    }
}
pub mod finish;

sift_pg_base::from_zeros!(CLookupCacheMeta);

sift_pg_base::from_zeros!(LookupRefs);
