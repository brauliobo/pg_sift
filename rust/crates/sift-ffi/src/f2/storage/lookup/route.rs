//! Direct Rust orchestration replacing `src/col/f2/lookup/route.c`,
//! backed by `#![forbid(unsafe_code)]` `sift-f2-part::lookup_route_engine`.
//!
//! Zero `#[unsafe(no_mangle)]` exports — all callers are in Rust.

use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2c_preagg_derived_ffi::lookup_host_rs::sift_lookup_deps_note_written;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_derived::lookup::{
    SIFT_LDEP_HDR_BYPASS_ONLY, SIFT_LDEP_HDR_HAS_RDEP, make_lookup_spec,
};
use sift_f2_derived::record::{
    SIFT_DERIVED_PART_ID, SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN, SIFT_LOOKUP_ROUTE_MAX_LEAVES,
    SIFT_LOOKUP_ROUTE_SRC_GEN, is_lookup_route_gen, is_synthetic_gen,
};
use sift_f2_part::lookup::compute_route_view_hash;
use sift_f2_part::lookup_route_engine::{
    RouteHdrIdentity, RouteLeafData, RouteViewEngine, build_route_leaf_section,
    collect_unique_live_payloads, plan_route_finish,
};

use crate::f2_store::abi::SiftPartDesc;
use crate::f2c_preagg_derived_ffi::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord,
};
use crate::f2c_preagg_derived_ffi::derived_ledger_api::{
    sift_derived_append, sift_derived_append_carried, sift_derived_get, sift_derived_lower,
};
use crate::f2c_preagg_derived_ffi::format_24_ext_write_allowed;
use crate::f2c_preagg_derived_ffi::lookup_deps::{
    SiftLookupDepsHdr, SiftLookupDepsSlot, SiftLookupDirtyView, align8,
};
use crate::f2c_preagg_derived_ffi::lookup_deps_sec::sift_deps_sec_validate_header;
use crate::f2c_preagg_derived_ffi::lookup_route::sift_lookup_route_validate_header;
use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::guard::opt_slice;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartIn, CSecInput};

use crate::f2_store::lookup::raw_map::{CDerivedListHdr, route_view_fields_of};

const SEC_LOOKUP_ROUTE: u16 = sift_f2_wire::tags::SiftSectionTag::SecLookupRoute as u16;

/// C-ABI mirror of `SiftDerivedListBuildView` (`src/col/f2/lookup/build.h`, 280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedListBuildView {
    pub status: c_int,
    pub _pad0: u32,
    pub snapshot: *mut c_void,
    pub stamps_raw: [u8; 48],
    pub probe: *const c_void,
    pub probe_bytes: usize,
    pub header: CDerivedListHdr,
    pub where_str: *mut c_char,
    pub cx: *mut c_void,
    pub cache: *mut c_void,
    pub owns_snapshot: bool,
    pub cache_failed: bool,
    pub _pad1: [u8; 6],
}

const _: () = assert!(size_of::<CDerivedListBuildView>() == 280);

use crate::f2_store::abi::{
    PgMcxtCallback, SEC_LOOKUP_DEPS, mcxt_delete_raw as MemoryContextDelete,
    mcxt_register_cb as MemoryContextRegisterResetCallback,
};
use crate::f2_store::common::{
    part_open_desc, part_section_length, part_view_section, part_write, sift_f2c_current_mem_ctx,
};
use crate::r3_core_ffi::crt::io_meta::sift_meta_resolve_minor;
use crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create;

/// C-ABI prefix of `SiftDerivedOutput` (`src/col/f2/derived/ledger_dir.h`).
#[repr(C)]
struct DerivedOutputPrefix {
    records: *mut c_void,
}

/// Opaque PG-context-owned route view handle (`struct SiftLookupRouteView`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftLookupRouteView {
    cx: *mut c_void,
    cb: PgMcxtCallback,
    rs: *mut RouteViewEngine,
}

#[inline]
unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
) -> *mut CSiftPart {
    unsafe { part_open_desc(rel, desc, part_id) }
}

#[inline]
unsafe fn sift_part_section_length(
    rel: *mut c_void,
    part: *const CSiftPart,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
) -> u64 {
    unsafe { part_section_length(rel, part.cast(), sec) }
}

#[inline]
unsafe fn sift_part_view_section(
    rel: *mut c_void,
    part: *const CSiftPart,
    sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
) -> *const c_void {
    unsafe { part_view_section(rel, part.cast(), sec) }
}

#[inline]
unsafe fn sift_part_write(rel: *mut c_void, part_in: *const CPartIn) -> SiftPartDesc {
    unsafe { part_write(rel, part_in.cast()) }
}

unsafe extern "C" {}

#[inline]
unsafe fn sift_manifest_new_gen(rel: *mut c_void, level: u32) -> u64 {
    unsafe { crate::f2::storage::compact::exec_core::adopt_api::sift_manifest_new_gen(rel, level) }
}

use crate::core_runtime::spool_ffi::{
    sift_spool_len, sift_spool_rewind, sift_spool_seek, sift_spool_spilled,
};

unsafe extern "C" fn route_view_reset_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` is a `SiftLookupRouteView` registered in `lookup_route_open`.
    let rv = unsafe { &mut *arg.cast::<SiftLookupRouteView>() };
    if !rv.rs.is_null() {
        // SAFETY: `rv.rs` was created via `Box::into_raw`.
        unsafe { drop(Box::from_raw(rv.rs)) };
        rv.rs = ptr::null_mut();
    }
}

fn hdr_identity(h: &CDerivedListHdr, where_str: *const c_char) -> RouteHdrIdentity {
    let wbytes = if where_str.is_null() {
        None
    } else {
        // SAFETY: `where_str` is a valid NUL-terminated C string.
        Some(unsafe { CStr::from_ptr(where_str) }.to_bytes())
    };
    let vf = route_view_fields_of(h);
    let vh = compute_route_view_hash(&vf, wbytes);
    RouteHdrIdentity {
        spec64: make_lookup_spec(h.lk_attr_attnum, h.lk_key_attnum[0], h.lk_key_attnum[1]),
        entity_relid: h.entity_relid,
        entity_jrnl_oid: h.entity_jrnl_oid,
        lookup_relid: h.lookup_relid,
        lookup_jrnl_oid: h.lookup_jrnl_oid,
        entity_rel_loc: h.entity_rel_loc,
        entity_jrnl_loc: h.entity_jrnl_loc,
        lookup_rel_loc: h.lookup_rel_loc,
        lookup_jrnl_loc: h.lookup_jrnl_loc,
        view_hash: vh,
    }
}

unsafe fn route_first(ledger: *const SiftDerivedLedger) -> c_int {
    // SAFETY: `ledger` is valid.
    unsafe { sift_derived_lower(ledger, SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN) }
}

unsafe fn route_count(ledger: *const SiftDerivedLedger, first: c_int) -> c_int {
    let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
    let mut n = 0;
    // SAFETY: `ledger` is valid; reads records within `ledger.n`.
    let total = unsafe { (*ledger).n };
    while first + n < total {
        // SAFETY: `first + n < total`.
        let r = unsafe { &*sift_derived_get(ledger, first + n, item.as_mut_ptr()) };
        if !is_lookup_route_gen(r.link.src_gen) {
            break;
        }
        n += 1;
    }
    n
}

unsafe fn open_route_sec(
    index: *mut c_void,
    rec: *const SiftDerivedRecord,
) -> Option<(*const u8, u64)> {
    // SAFETY: `rec` is valid.
    let rr = unsafe { &*rec };
    if rr.link.derived_gen == 0 {
        return None;
    }
    // SAFETY: zero live `Drop` locals; opens route section in PG context.
    unsafe {
        let part = sift_part_open_desc(index, &rr.part, SIFT_DERIVED_PART_ID);
        let sec = sift_part_section(part.cast(), SEC_LOOKUP_ROUTE);
        if sec.is_null() {
            return None;
        }
        let len = sift_part_section_length(index, part, sec);
        let data = sift_part_view_section(index, part, sec);
        if !sift_lookup_route_validate_header(data, len).is_null() {
            return None;
        }
        Some((data.cast::<u8>(), len))
    }
}

/// Opens the index-wide `SEC_LOOKUP_ROUTE` view (`sift_lookup_route_open`).
///
/// # Safety
/// All pointers must be valid per caller contract.
pub(crate) unsafe fn lookup_route_open(
    index: *mut c_void,
    ledger: *const SiftDerivedLedger,
    view: *const CDerivedListBuildView,
    parent_cx: *mut c_void,
) -> *mut SiftLookupRouteView {
    if ledger.is_null() || view.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `view` is non-null.
    let vr = unsafe { &*view };
    if vr.snapshot.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `ledger` is valid.
    let first = unsafe { route_first(ledger) };
    // SAFETY: `ledger` is valid.
    let n = unsafe { route_count(ledger, first) };
    if n == 0 {
        return ptr::null_mut();
    }
    // SAFETY: zero live `Drop` locals while setting up PG context and reading sections.
    unsafe {
        let cx = sift_mem_allocset_create(parent_cx, c"sift lookup route view".as_ptr());
        let saved = MemoryContextSwitchTo(cx);
        let rv = crate::f2_store::common::host_alloc_bytes(size_of::<SiftLookupRouteView>(), true)
            .cast::<SiftLookupRouteView>();
        (*rv).cx = cx;
        (*rv).rs = Box::into_raw(Box::new(RouteViewEngine::default()));
        (*rv).cb = PgMcxtCallback {
            func: Some(route_view_reset_cb),
            arg: rv.cast(),
            next: ptr::null_mut(),
        };
        MemoryContextRegisterResetCallback(cx, &raw mut (*rv).cb);
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
        for i in 0..n {
            let rec = sift_derived_get(ledger, first + i, item.as_mut_ptr());
            let Some((data, len)) = open_route_sec(index, rec) else {
                MemoryContextSwitchTo(saved);
                MemoryContextDelete(cx);
                return ptr::null_mut();
            };
            let ok = {
                let bytes = opt_slice(data, len as usize);
                let id = hdr_identity(&vr.header, vr.where_str);
                match RouteLeafData::from_section(bytes, &id) {
                    Some(leaf) => {
                        (*(*rv).rs).push_leaf(leaf);
                        true
                    }
                    None => false,
                }
            };
            if !ok {
                MemoryContextSwitchTo(saved);
                MemoryContextDelete(cx);
                return ptr::null_mut();
            }
        }
        MemoryContextSwitchTo(saved);
        rv
    }
}

/// Closes a `SiftLookupRouteView` (`sift_lookup_route_close`).
///
/// # Safety
/// `rv` must be null or returned by `lookup_route_open`.
pub(crate) unsafe fn lookup_route_close(rv: *mut SiftLookupRouteView) {
    if !rv.is_null() {
        // SAFETY: `rv.cx` owns `rv` and triggers `route_view_reset_cb`.
        unsafe { MemoryContextDelete((*rv).cx) };
    }
}

/// Computes or fetches cached affected-payload bitmap (`sift_lookup_route_affected`).
///
/// # Safety
/// `rv`, `dirty`, and `exact_out` must be valid.
pub(crate) unsafe fn lookup_route_affected(
    rv: *mut SiftLookupRouteView,
    dirty: *const SiftLookupDirtyView,
    exact_out: *mut bool,
) -> *const u8 {
    // SAFETY: `exact_out` is writable.
    unsafe { exact_out.write(false) };
    if rv.is_null() || dirty.is_null() {
        return ptr::null();
    }
    // SAFETY: `rv` is valid.
    let eng_ptr = unsafe { (*rv).rs };
    if eng_ptr.is_null() {
        return ptr::null();
    }
    // SAFETY: `eng_ptr` and `dirty` are valid.
    let (eng, dr) = unsafe { (&mut *eng_ptr, &*dirty) };
    // SAFETY: `entity_ids.keys` and `map_hashes.keys` cover their counts.
    let eids = unsafe { opt_slice(dr.entity_ids.keys, dr.entity_ids.n as usize) };
    // SAFETY: `map_hashes.keys` covers `dr.map_hashes.n` elements.
    let mhs = unsafe { opt_slice(dr.map_hashes.keys, dr.map_hashes.n as usize) };
    let (exact, bm) = eng.affected_bitmap(
        &dr.key_raw,
        dr.entity_unchanged,
        dr.entity_exact,
        dr.entity_unkeyed_add,
        dr.lookup_unchanged,
        dr.lookup_exact,
        eids,
        mhs,
    );
    // SAFETY: `exact_out` is writable.
    unsafe { exact_out.write(exact) };
    bm.map_or(ptr::null(), |s| s.as_ptr())
}

/// Checks whether `payload_id` is provably unaffected in `affected_bm`.
///
/// # Safety
/// `rv` and `affected_bm` must be valid when non-null.
pub(crate) unsafe fn lookup_route_payload_clean(
    rv: *const SiftLookupRouteView,
    affected_bm: *const u8,
    payload_id: u64,
) -> bool {
    if rv.is_null() || affected_bm.is_null() || payload_id == 0 {
        return false;
    }
    // SAFETY: `rv` is valid.
    let eng_ptr = unsafe { (*rv).rs };
    if eng_ptr.is_null() {
        return false;
    }
    // SAFETY: `eng_ptr` is a live `RouteViewEngine`.
    let eng = unsafe { &*eng_ptr };
    let bm_len = (eng.bm_bits as usize) / 8 + 1;
    // SAFETY: `affected_bm` points to the bitmap owned by `eng`.
    let bm = unsafe { opt_slice(affected_bm, bm_len) };
    eng.payload_clean(bm, payload_id)
}

unsafe fn append_route_record(
    build: *mut SiftDerivedBuildPrefix,
    rec: *const SiftDerivedRecord,
    carried: bool,
) {
    // SAFETY: `build` and `rec` are valid; zero live `Drop` locals.
    unsafe {
        let out_p = (*build).ledger.output.cast::<DerivedOutputPrefix>();
        let sp = if out_p.is_null() {
            ptr::null_mut()
        } else {
            (*out_p).records
        };
        if !sp.is_null() && sift_spool_spilled(sp) {
            sift_spool_seek(sp, sift_spool_len(sp));
        }
        if carried {
            sift_derived_append_carried(build.cast(), rec);
        } else {
            sift_derived_append(build.cast(), rec);
        }
        if !sp.is_null() {
            sift_spool_rewind(sp);
        }
    }
}

unsafe fn carry_route(previous: *const SiftDerivedLedger, build: *mut SiftDerivedBuildPrefix) {
    if previous.is_null() {
        return;
    }
    // SAFETY: `previous` is valid.
    let first = unsafe { route_first(previous) };
    // SAFETY: `previous` is valid.
    let n = unsafe { route_count(previous, first) };
    let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
    for i in 0..n {
        // SAFETY: reads and appends prior route leaf record.
        unsafe {
            let r = sift_derived_get(previous, first + i, item.as_mut_ptr());
            append_route_record(build, r, true);
        }
    }
}

#[derive(Copy, Clone)]
struct FreshRdepDesc {
    ordinal: u32,
    mode: u32,
    data: *const u8,
    len: u64,
}

unsafe fn load_fresh_rdep(
    index: *mut c_void,
    part_desc: *const SiftPartDesc,
    spec64: u64,
    ord: u32,
) -> FreshRdepDesc {
    let mut out = FreshRdepDesc {
        ordinal: ord,
        mode: 0,
        data: ptr::null(),
        len: 0,
    };
    // SAFETY: zero live `Drop` locals; opens part and validates `SEC_LOOKUP_DEPS` header.
    unsafe {
        let part = sift_part_open_desc(index, part_desc, SIFT_DERIVED_PART_ID);
        let deps_sec = sift_part_section(part.cast(), SEC_LOOKUP_DEPS);
        if deps_sec.is_null() {
            return out;
        }
        let dlen = sift_part_section_length(index, part, deps_sec);
        let ddata = sift_part_view_section(index, part, deps_sec);
        let ng = (*part).hdr.ngranules;
        if !sift_deps_sec_validate_header(ddata, dlen, ng, spec64).is_null() {
            return out;
        }
        let mut dh = SiftLookupDepsHdr::default();
        ptr::copy_nonoverlapping(
            ddata.cast::<u8>(),
            (&raw mut dh).cast::<u8>(),
            size_of::<SiftLookupDepsHdr>(),
        );
        if (dh.flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0 {
            out.mode = 1;
            return out;
        }
        if (dh.flags & SIFT_LDEP_HDR_HAS_RDEP) != 0 {
            let rdep_off = align8(
                u64::from(dh.directory_off)
                    + u64::from(ng) * (size_of::<SiftLookupDepsSlot>() as u64)
                    + dh.data_bytes,
            );
            out.mode = 2;
            if rdep_off < dlen {
                out.data = ddata.cast::<u8>().add(rdep_off as usize);
                out.len = dlen - rdep_off;
            }
        }
    }
    out
}

unsafe fn publish_leaves(
    build: *mut SiftDerivedBuildPrefix,
    prior_recs: *mut SiftDerivedRecord,
    prior_valid: *const bool,
    prior_fold: *const bool,
    nprior: usize,
    fresh: *const SiftDerivedRecord,
) {
    let mut total: u64 = u64::from(!fresh.is_null());
    for i in 0..nprior {
        // SAFETY: `i < nprior`.
        if unsafe { *prior_valid.add(i) && !*prior_fold.add(i) } {
            total += 1;
        }
    }
    let mut src_gen = SIFT_LOOKUP_ROUTE_SRC_GEN - total;
    for i in 0..nprior {
        // SAFETY: `i < nprior`.
        if unsafe { *prior_valid.add(i) && !*prior_fold.add(i) } {
            src_gen += 1;
            // SAFETY: updates synthetic `src_gen` and appends carried leaf record.
            unsafe {
                (*prior_recs.add(i)).link.src_gen = src_gen;
                append_route_record(build, prior_recs.add(i), true);
            }
        }
    }
    if !fresh.is_null() {
        // SAFETY: copies fresh record and appends with final synthetic `src_gen`.
        unsafe {
            let mut rec = *fresh;
            src_gen += 1;
            rec.link.src_gen = src_gen;
            append_route_record(build, &rec, false);
        }
    }
}

/// Builds/maintains `SEC_LOOKUP_ROUTE` leaves at the end of a lookup preagg refresh.
///
/// # Safety
/// All pointers must be valid per caller contract.
pub(crate) unsafe fn lookup_route_finish(
    index: *mut c_void,
    spec: *const c_void,
    previous: *const SiftDerivedLedger,
    build_raw: *mut c_void,
) {
    if spec.is_null() || build_raw.is_null() {
        return;
    }
    let build = build_raw.cast::<SiftDerivedBuildPrefix>();
    // SAFETY: reads `build` fields with zero live `Drop` locals.
    unsafe {
        let current = &raw mut (*build).ledger;
        if (*current).n == 0
            || sift_meta_resolve_minor(index) < SIFT_F2_FMT_2_4
            || !format_24_ext_write_allowed()
        {
            return;
        }
        if (*build).partial_step {
            carry_route(previous, build);
            return;
        }
        let view_ptr = (*build).lookup_view.cast::<CDerivedListBuildView>();
        if view_ptr.is_null() || (*view_ptr).snapshot.is_null() {
            return;
        }
        let cur_n = (*current).n;
        if (cur_n as u64) > ((*build).budget / 128).max(4096) {
            return;
        }
        let out_p = (*current).output.cast::<DerivedOutputPrefix>();
        let sp = if out_p.is_null() {
            ptr::null_mut()
        } else {
            (*out_p).records
        };
        let cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx().cast(),
            c"sift lookup route build".as_ptr(),
        );
        let saved = MemoryContextSwitchTo(cx);
        if !sp.is_null() {
            sift_spool_rewind(sp);
        }
        // Collect live pairs into a PG-allocated buffer so no Rust Vec lives across PG calls.
        let pairs_pg = crate::f2_store::common::host_alloc_bytes(
            (cur_n as usize) * size_of::<(u64, u32)>(),
            false,
        )
        .cast::<(u64, u32)>();
        let mut npairs = 0usize;
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
        for i in 0..cur_n {
            let r = &*sift_derived_get(current, i, item.as_mut_ptr());
            if is_synthetic_gen(r.link.src_gen) || r.link.derived_gen == 0 {
                continue;
            }
            pairs_pg.add(npairs).write((r.link.derived_gen, i as u32));
            npairs += 1;
        }
        if !sp.is_null() {
            sift_spool_rewind(sp);
        }
        if npairs == 0 {
            MemoryContextSwitchTo(saved);
            MemoryContextDelete(cx);
            return;
        }
        let (pfirst, pn) = if !previous.is_null() {
            let f = route_first(previous);
            (f, route_count(previous, f) as usize)
        } else {
            (0, 0)
        };
        let alloc_pn = pn.max(1);
        let prior_recs = crate::f2_store::common::host_alloc_bytes(
            alloc_pn * size_of::<SiftDerivedRecord>(),
            true,
        )
        .cast::<SiftDerivedRecord>();
        let prior_secs = crate::f2_store::common::host_alloc_bytes(
            alloc_pn * size_of::<(*const u8, u64)>(),
            true,
        )
        .cast::<(*const u8, u64)>();
        let prior_valid = crate::f2_store::common::host_alloc_bytes(alloc_pn, true).cast::<bool>();
        let prior_fold = crate::f2_store::common::host_alloc_bytes(alloc_pn, true).cast::<bool>();
        for i in 0..pn {
            let r = sift_derived_get(previous, pfirst + (i as c_int), item.as_mut_ptr());
            prior_recs.add(i).write(*r);
            if let Some((d, l)) = open_route_sec(index, prior_recs.add(i)) {
                prior_secs.add(i).write((d, l));
            }
        }
        // Phase 1: Pure Rust planning (drops all Rust Vecs before any PG call).
        let (unowned_recs_pg, unowned_ords_pg, nunowned, new_size) = {
            let vr = &*view_ptr;
            let id = hdr_identity(&vr.header, vr.where_str);
            let raw_pairs = opt_slice(pairs_pg, npairs);
            let live_pairs = collect_unique_live_payloads(raw_pairs);
            let mut prior_leaves = Vec::new();
            let mut prior_map: Vec<Option<usize>> = Vec::with_capacity(pn);
            for i in 0..pn {
                let (d, l) = *prior_secs.add(i);
                let bytes = opt_slice(d, l as usize);
                match RouteLeafData::from_section(bytes, &id) {
                    Some(leaf) => {
                        prior_map.push(Some(prior_leaves.len()));
                        prior_leaves.push(leaf);
                    }
                    None => prior_map.push(None),
                }
            }
            let plan = plan_route_finish(
                &live_pairs,
                &prior_leaves,
                SIFT_LOOKUP_ROUTE_MAX_LEAVES as usize,
            );
            for (i, slot) in prior_map.iter().enumerate() {
                match slot {
                    Some(pi) => {
                        prior_valid.add(i).write(true);
                        prior_fold.add(i).write(plan.prior_fold[*pi]);
                    }
                    None => {
                        prior_valid.add(i).write(false);
                        prior_fold.add(i).write(true);
                    }
                }
            }
            let mut unowned_recs = Vec::new();
            let mut unowned_ords = Vec::new();
            for i in 0..plan.live_gens.len() {
                if plan.owner[i] < 0 {
                    unowned_recs.push(plan.live_rec_idx[i]);
                    unowned_ords.push(plan.ordinal[i] as u32);
                }
            }
            let nu = unowned_recs.len();
            let r_pg = crate::f2_store::common::copy_slice_to_pg(&unowned_recs, false)
                .unwrap_or(ptr::null_mut());
            let o_pg = crate::f2_store::common::copy_slice_to_pg(&unowned_ords, false)
                .unwrap_or(ptr::null_mut());
            (r_pg, o_pg, nu, plan.new_leaf_gens.len())
        };
        if new_size > 0 {
            let vr = &*view_ptr;
            let spec64 = make_lookup_spec(
                vr.header.lk_attr_attnum,
                vr.header.lk_key_attnum[0],
                vr.header.lk_key_attnum[1],
            );
            let rdep_budget = ((*build).budget / 2).max(256 * 1024).min(16 * 1024 * 1024);
            let fresh_pg = crate::f2_store::common::host_alloc_bytes(
                nunowned.max(1) * size_of::<FreshRdepDesc>(),
                true,
            )
            .cast::<FreshRdepDesc>();
            for i in 0..nunowned {
                let r = sift_derived_get(
                    current,
                    (*unowned_recs_pg.add(i)) as c_int,
                    item.as_mut_ptr(),
                );
                fresh_pg.add(i).write(load_fresh_rdep(
                    index,
                    &(*r).part,
                    spec64,
                    *unowned_ords_pg.add(i),
                ));
            }
            if !sp.is_null() {
                sift_spool_rewind(sp);
            }
            // Phase 2: Pure Rust section assembly (drops all Rust Vecs before `sift_part_write`).
            let built_sec: Option<(*mut u8, u64)> = {
                let id = hdr_identity(&vr.header, vr.where_str);
                let live_pairs = collect_unique_live_payloads(opt_slice(pairs_pg, npairs));
                let mut prior_leaves = Vec::new();
                for i in 0..pn {
                    let (d, l) = *prior_secs.add(i);
                    if let Some(leaf) = RouteLeafData::from_section(opt_slice(d, l as usize), &id) {
                        prior_leaves.push(leaf);
                    }
                }
                let plan = plan_route_finish(
                    &live_pairs,
                    &prior_leaves,
                    SIFT_LOOKUP_ROUTE_MAX_LEAVES as usize,
                );
                let fslice = opt_slice(fresh_pg, nunowned);
                let fresh_rdeps: Vec<(u32, Option<Option<&[u8]>>)> = fslice
                    .iter()
                    .map(|f| {
                        let s = match f.mode {
                            1 => Some(None),
                            2 => Some(Some(opt_slice(f.data, f.len as usize))),
                            _ => None,
                        };
                        (f.ordinal, s)
                    })
                    .collect();
                build_route_leaf_section(id, &plan, &prior_leaves, &fresh_rdeps, rdep_budget).map(
                    |sec| {
                        let len = sec.len() as u64;
                        let raw = crate::f2_store::common::host_alloc_bytes(sec.len(), false);
                        if !raw.is_null() {
                            ptr::copy_nonoverlapping(sec.as_ptr(), raw, sec.len());
                        }
                        (raw, len)
                    },
                )
            };
            if let Some((sec_buf, sec_len)) = built_sec
                && !sec_buf.is_null()
            {
                let sec_in = CSecInput {
                    tag: SEC_LOOKUP_ROUTE,
                    data: sec_buf.cast(),
                    len: sec_len,
                    ..CSecInput::default()
                };
                let mut part_in = MaybeUninit::<CPartIn>::zeroed().assume_init();
                part_in.part_id = SIFT_DERIVED_PART_ID;
                part_in.level = 1;
                part_in.ncols = 1;
                part_in.nrows = 0;
                part_in.ngranules = 1;
                part_in.sections = &sec_in;
                part_in.nsections = 1;
                part_in.inline_extent_cap = -1;
                // `_pad3` byte 0 is `bool compress_sections` in `SiftPartIn`.
                part_in._pad3 = 1;
                let mut fresh = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
                let new_gen = sift_manifest_new_gen(index, 1);
                part_in.part_gen = new_gen;
                fresh.link.derived_gen = new_gen;
                fresh.part = sift_part_write(index, &part_in);
                let guard_ptr = build
                    .cast::<u8>()
                    .add(size_of::<SiftDerivedBuildPrefix>())
                    .cast::<c_void>();
                sift_uncommitted_guard_track_part(guard_ptr, &fresh.part, SIFT_DERIVED_PART_ID);
                sift_lookup_deps_note_written(index, true);
                publish_leaves(build, prior_recs, prior_valid, prior_fold, pn, &fresh);
            } else {
                for i in 0..pn {
                    prior_fold.add(i).write(false);
                }
                publish_leaves(build, prior_recs, prior_valid, prior_fold, pn, ptr::null());
            }
        } else {
            publish_leaves(build, prior_recs, prior_valid, prior_fold, pn, ptr::null());
        }
        MemoryContextSwitchTo(saved);
        MemoryContextDelete(cx);
    }
}

#[inline]
unsafe fn sift_uncommitted_guard_track_part(
    guard: *mut c_void,
    part: *const SiftPartDesc,
    pid: u32,
) {
    unsafe {
        crate::f2::preagg::common::sift_uncommitted_guard_track_part(guard, part.cast(), pid)
    };
}
