use crate::f2::consts::SEC_LOOKUP_ROUTE;
use crate::f2::storage::abi::SiftPartDesc;
use crate::f2::storage::abi::granule::maxalign64 as align8;
use crate::f2::storage::granule::part::write_abi::{CPartIn, CSecInput};
use crate::f2::storage::lookup::raw_map::{CDerivedListHdr, route_view_fields_of};
use crate::f2::storage::part::base::read::sift_part_section;
use crate::guard::opt_slice;
use crate::host::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftLookupDepsHdr,
    SiftLookupDepsSlot, SiftLookupDirtyView, format_24_ext_write_allowed, pg_memctx_switch,
    sift_deps_sec_validate_header, sift_derived_append, sift_derived_append_carried,
    sift_derived_get, sift_derived_lower, sift_lookup_deps_note_written,
    sift_lookup_route_validate_header,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_derived::lookup::{
    SIFT_LDEP_HDR_BYPASS_ONLY, SIFT_LDEP_HDR_HAS_RDEP, lookup_route_rdep_budget,
    lookup_route_record_cap, make_lookup_spec,
};
use sift_f2_derived::record::{
    SIFT_DERIVED_PART_ID, SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN, SIFT_LOOKUP_ROUTE_MAX_LEAVES,
    SIFT_LOOKUP_ROUTE_SRC_GEN, is_lookup_route_gen, is_synthetic_gen,
};
use sift_f2_part::lookup::compute_route_view_hash;
use sift_f2_part::lookup::route_engine::{
    RouteHdrIdentity, RouteLeafData, RouteViewEngine, SIFT_LOOKUP_ROUTE_V2_AUTO_THRESHOLD,
    SIFT_LOOKUP_ROUTE_V2_DEFAULT_SHARDS, SIFT_LOOKUP_ROUTE_VERSION, SIFT_LOOKUP_ROUTE_VERSION_V2,
    build_route_leaf_section_with_version, collect_unique_live_payloads, plan_route_finish,
    validate_route_leaf_header,
};
/// C-ABI mirror of `SiftDerivedListBuildView` (`src/col/f2/journal.h`, 280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedListBuildView {
    pub status: c_int,
    pub _pad0: u32,
    pub snapshot: *mut sift_abi::HostSnap,
    pub stamps_raw: [u8; 48],
    pub probe: *const c_void,
    pub probe_bytes: usize,
    pub header: CDerivedListHdr,
    pub where_str: *mut c_char,
    pub cx: *mut sift_abi::HostMemCtx,
    pub cache: *mut c_void,
    pub owns_snapshot: bool,
    pub cache_failed: bool,
    pub _pad1: [u8; 6],
}
sift_pg_base::from_zeros!(CDerivedListBuildView);
const _: () = assert!(size_of::<CDerivedListBuildView>() == 280);
use crate::f2::storage::abi::mcxt_delete_raw as MemoryContextDelete;
use crate::f2::storage::abi::mcxt_register_cb as MemoryContextRegisterResetCallback;
use crate::f2::storage::abi::{PgMcxtCallback, SEC_LOOKUP_DEPS};
use crate::f2::storage::common::{
    part_section_length, part_view_section, part_write, sift_f2c_current_mem_ctx,
};
use crate::host::{DerivedOutputPrefix, sift_mem_allocset_create, sift_meta_resolve_minor};
#[repr(C)]
#[derive(Debug)]
pub struct SiftLookupRouteView {
    cx: *mut sift_abi::HostMemCtx,
    cb: PgMcxtCallback,
    rs: *mut RouteViewEngine,
}
use self::part_section_length as sift_part_section_length;
use self::part_view_section as sift_part_view_section;
use crate::f2::storage::lookup::impact::sift_part_open_desc;
#[inline]
unsafe fn sift_part_write(rel: *mut sift_abi::HostRel, part_in: *const CPartIn) -> SiftPartDesc {
    unsafe { part_write(rel, part_in.cast()) }
}
use crate::f2::storage::compact::runner::adopt_api::sift_manifest_new_gen;
use sift_pg_core::sys::runtime::spool::{
    sift_spool_len, sift_spool_rewind, sift_spool_seek, sift_spool_spilled,
};
unsafe extern "C" fn route_view_reset_cb(arg: *mut c_void) {
    unsafe {
        if arg.is_null() {
            return;
        }
        let rv = &mut *arg.cast::<SiftLookupRouteView>();
        if !rv.rs.is_null() {
            drop(Box::from_raw(rv.rs));
            rv.rs = ptr::null_mut();
        }
    }
}
fn hdr_identity(h: &CDerivedListHdr, where_str: *const c_char) -> RouteHdrIdentity {
    let wbytes = if where_str.is_null() {
        None
    } else {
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
    unsafe { sift_derived_lower(ledger, SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN) }
}
unsafe fn route_count(ledger: *const SiftDerivedLedger, first: c_int) -> c_int {
    unsafe {
        let mut item = SiftDerivedRecord::default();
        let mut n = 0;
        let total = (*ledger).n;
        while first + n < total {
            let r = &*sift_derived_get(ledger, first + n, &raw mut item);
            if !is_lookup_route_gen(r.link.src_gen) {
                break;
            }
            n += 1;
        }
        n
    }
}
unsafe fn open_route_sec(
    index: *mut sift_abi::HostRel,
    rr: &SiftDerivedRecord,
) -> Option<(*const u8, u64)> {
    unsafe {
        if rr.link.derived_gen == 0 {
            return None;
        }
        let part = sift_part_open_desc(index, &rr.part, SIFT_DERIVED_PART_ID);
        let sec = sift_part_section(part, SEC_LOOKUP_ROUTE);
        if sec.is_null() {
            return None;
        }
        let len = sift_part_section_length(index, part, sec);
        let data = sift_part_view_section(index, part, sec);
        let bytes = opt_slice(data.cast::<u8>(), len as usize);
        let is_v2 = bytes.len() >= 6
            && u16::from_le_bytes([bytes[4], bytes[5]]) == SIFT_LOOKUP_ROUTE_VERSION_V2;
        if is_v2 {
            if validate_route_leaf_header(bytes).is_err() {
                return None;
            }
        } else if !sift_lookup_route_validate_header(data, len).is_null() {
            return None;
        }
        Some((data.cast::<u8>(), len))
    }
}
pub(crate) unsafe fn lookup_route_open(
    index: *mut sift_abi::HostRel,
    ledger: *const SiftDerivedLedger,
    view: *const CDerivedListBuildView,
    parent_cx: *mut sift_abi::HostMemCtx,
) -> *mut SiftLookupRouteView {
    unsafe {
        if ledger.is_null() || view.is_null() {
            return ptr::null_mut();
        }
        let vr = &*view;
        if vr.snapshot.is_null() {
            return ptr::null_mut();
        }
        let first = route_first(ledger);
        let n = route_count(ledger, first);
        if n == 0 {
            return ptr::null_mut();
        }
        {
            let cx = sift_mem_allocset_create(parent_cx, c"sift lookup route view".as_ptr());
            let saved = pg_memctx_switch(cx.cast());
            let rv = crate::f2::storage::common::host_alloc_bytes(
                size_of::<SiftLookupRouteView>(),
                true,
            )
            .cast::<SiftLookupRouteView>();
            (*rv).cx = cx.cast();
            (*rv).rs = Box::into_raw(Box::new(RouteViewEngine::default()));
            (*rv).cb = PgMcxtCallback {
                func: Some(route_view_reset_cb),
                arg: rv.cast(),
                next: ptr::null_mut(),
            };
            MemoryContextRegisterResetCallback(cx.cast(), &raw mut (*rv).cb);
            let mut item = SiftDerivedRecord::default();
            for i in 0..n {
                let rec = sift_derived_get(ledger, first + i, &raw mut item);
                let Some((data, len)) = open_route_sec(index, &*rec) else {
                    pg_memctx_switch(saved);
                    MemoryContextDelete(cx.cast());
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
                    pg_memctx_switch(saved);
                    MemoryContextDelete(cx.cast());
                    return ptr::null_mut();
                }
            }
            pg_memctx_switch(saved);
            rv
        }
    }
}
pub(crate) unsafe fn lookup_route_close(rv: *mut SiftLookupRouteView) {
    if !rv.is_null() {
        unsafe { MemoryContextDelete((*rv).cx) };
    }
}
pub(crate) unsafe fn lookup_route_affected(
    rv: *mut SiftLookupRouteView,
    dirty: *const SiftLookupDirtyView,
    exact_out: *mut bool,
) -> *const u8 {
    unsafe {
        exact_out.write(false);
        if rv.is_null() || dirty.is_null() {
            return ptr::null();
        }
        let eng_ptr = (*rv).rs;
        if eng_ptr.is_null() {
            return ptr::null();
        }
        let (eng, dr) = (&mut *eng_ptr, &*dirty);
        let (eids, mhs) = (
            opt_slice(dr.entity_ids.keys, dr.entity_ids.n as usize),
            opt_slice(dr.map_hashes.keys, dr.map_hashes.n as usize),
        );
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
        exact_out.write(exact);
        bm.map_or(ptr::null(), |s| s.as_ptr())
    }
}
pub(crate) unsafe fn lookup_route_payload_clean(
    rv: *const SiftLookupRouteView,
    affected_bm: *const u8,
    payload_id: u64,
) -> bool {
    unsafe {
        if rv.is_null() || affected_bm.is_null() || payload_id == 0 {
            return false;
        }
        let eng_ptr = (*rv).rs;
        if eng_ptr.is_null() {
            return false;
        }
        let eng = &*eng_ptr;
        let bm_len = (eng.bm_bits as usize) / 8 + 1;
        let bm = opt_slice(affected_bm, bm_len);
        eng.payload_clean(bm, payload_id)
    }
}
unsafe fn append_route_record(
    build: *mut SiftDerivedBuildPrefix,
    rec: *const SiftDerivedRecord,
    carried: bool,
) {
    unsafe {
        let out_p = (*build).ledger.output.cast::<DerivedOutputPrefix>();
        let sp = if out_p.is_null() {
            ptr::null_mut()
        } else {
            (*out_p).records
        };
        if !sp.is_null() && sift_spool_spilled(sp.cast()) {
            sift_spool_seek(sp.cast(), sift_spool_len(sp.cast()));
        }
        if carried {
            sift_derived_append_carried(build.cast(), rec);
        } else {
            sift_derived_append(build.cast(), rec);
        }
        if !sp.is_null() {
            sift_spool_rewind(sp.cast());
        }
    }
}
unsafe fn carry_route(previous: *const SiftDerivedLedger, build: *mut SiftDerivedBuildPrefix) {
    unsafe {
        if previous.is_null() {
            return;
        }
        let first = route_first(previous);
        let n = route_count(previous, first);
        let mut item = SiftDerivedRecord::default();
        for i in 0..n {
            let r = sift_derived_get(previous, first + i, &raw mut item);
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
    index: *mut sift_abi::HostRel,
    part_desc: &SiftPartDesc,
    spec64: u64,
    ord: u32,
) -> FreshRdepDesc {
    let mut out = FreshRdepDesc {
        ordinal: ord,
        mode: 0,
        data: ptr::null(),
        len: 0,
    };
    unsafe {
        let part = sift_part_open_desc(index, part_desc, SIFT_DERIVED_PART_ID);
        let deps_sec = sift_part_section(part, SEC_LOOKUP_DEPS);
        if deps_sec.is_null() {
            return out;
        }
        let dlen = sift_part_section_length(index, part, deps_sec);
        let ddata = sift_part_view_section(index, part, deps_sec);
        let ng = (*part).hdr.ngranules;
        if !sift_deps_sec_validate_header(ddata, dlen, ng, spec64).is_null() {
            return out;
        }
        let dh = ptr::read_unaligned(ddata.cast::<SiftLookupDepsHdr>());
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
    unsafe {
        let mut total: u64 = u64::from(!fresh.is_null());
        for i in 0..nprior {
            if *prior_valid.add(i) && !*prior_fold.add(i) {
                total += 1;
            }
        }
        let mut src_gen = SIFT_LOOKUP_ROUTE_SRC_GEN - total;
        for i in 0..nprior {
            if *prior_valid.add(i) && !*prior_fold.add(i) {
                src_gen += 1;
                (*prior_recs.add(i)).link.src_gen = src_gen;
                append_route_record(build, prior_recs.add(i), true);
            }
        }
        if !fresh.is_null() {
            let mut rec = *fresh;
            src_gen += 1;
            rec.link.src_gen = src_gen;
            append_route_record(build, &rec, false);
        }
    }
}
pub unsafe fn lookup_route_finish(
    index: *mut sift_abi::HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    previous: *const SiftDerivedLedger,
    build_raw: *mut SiftDerivedBuildPrefix,
) {
    if spec.is_null() || build_raw.is_null() {
        return;
    }
    let build = build_raw;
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
        if (cur_n as u64) > lookup_route_record_cap((*build).budget) {
            return;
        }
        let out_p = (*current).output.cast::<DerivedOutputPrefix>();
        let sp = if out_p.is_null() {
            ptr::null_mut()
        } else {
            (*out_p).records
        };
        let cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx(),
            c"sift lookup route build".as_ptr(),
        );
        let saved = pg_memctx_switch(cx.cast());
        if !sp.is_null() {
            sift_spool_rewind(sp.cast());
        }
        let pairs_pg = crate::f2::storage::common::host_alloc_bytes(
            (cur_n as usize) * size_of::<(u64, u32)>(),
            false,
        )
        .cast::<(u64, u32)>();
        let mut npairs = 0usize;
        let mut item = SiftDerivedRecord::default();
        for i in 0..cur_n {
            let r = &*sift_derived_get(current, i, &raw mut item);
            if is_synthetic_gen(r.link.src_gen) || r.link.derived_gen == 0 {
                continue;
            }
            pairs_pg.add(npairs).write((r.link.derived_gen, i as u32));
            npairs += 1;
        }
        if !sp.is_null() {
            sift_spool_rewind(sp.cast());
        }
        if npairs == 0 {
            pg_memctx_switch(saved);
            MemoryContextDelete(cx.cast());
            return;
        }
        let (pfirst, pn) = if !previous.is_null() {
            let f = route_first(previous);
            (f, route_count(previous, f) as usize)
        } else {
            (0, 0)
        };
        let alloc_pn = pn.max(1);
        let prior_recs = crate::f2::storage::common::host_alloc_bytes(
            alloc_pn * size_of::<SiftDerivedRecord>(),
            true,
        )
        .cast::<SiftDerivedRecord>();
        let prior_secs = crate::f2::storage::common::host_alloc_bytes(
            alloc_pn * size_of::<(*const u8, u64)>(),
            true,
        )
        .cast::<(*const u8, u64)>();
        let prior_valid =
            crate::f2::storage::common::host_alloc_bytes(alloc_pn, true).cast::<bool>();
        let prior_fold =
            crate::f2::storage::common::host_alloc_bytes(alloc_pn, true).cast::<bool>();
        for i in 0..pn {
            let r = sift_derived_get(previous, pfirst + (i as i32), &raw mut item);
            prior_recs.add(i).write(*r);
            if let Some((d, l)) = open_route_sec(index, &*prior_recs.add(i)) {
                prior_secs.add(i).write((d, l));
            }
        }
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
            let r_pg = crate::f2::storage::common::copy_slice_to_pg(&unowned_recs, false)
                .unwrap_or(ptr::null_mut());
            let o_pg = crate::f2::storage::common::copy_slice_to_pg(&unowned_ords, false)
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
            let rdep_budget = lookup_route_rdep_budget((*build).budget, new_size);
            let fresh_pg = crate::f2::storage::common::host_alloc_bytes(
                nunowned.max(1) * size_of::<FreshRdepDesc>(),
                true,
            )
            .cast::<FreshRdepDesc>();
            for i in 0..nunowned {
                let r = sift_derived_get(current, (*unowned_recs_pg.add(i)) as i32, &raw mut item);
                fresh_pg.add(i).write(load_fresh_rdep(
                    index,
                    &(*r).part,
                    spec64,
                    *unowned_ords_pg.add(i),
                ));
            }
            if !sp.is_null() {
                sift_spool_rewind(sp.cast());
            }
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
                let (ver, nshards) = if plan.new_leaf_gens.len() > SIFT_LOOKUP_ROUTE_V2_AUTO_THRESHOLD
                {
                    (
                        SIFT_LOOKUP_ROUTE_VERSION_V2,
                        SIFT_LOOKUP_ROUTE_V2_DEFAULT_SHARDS,
                    )
                } else {
                    (SIFT_LOOKUP_ROUTE_VERSION, 1)
                };
                build_route_leaf_section_with_version(
                    id,
                    &plan,
                    &prior_leaves,
                    &fresh_rdeps,
                    rdep_budget,
                    ver,
                    nshards,
                )
                .map(|sec| {
                        let len = sec.len() as u64;
                        let raw = crate::f2::storage::common::host_alloc_bytes(sec.len(), false);
                        if !raw.is_null() {
                            sift_pg_base::guard::write_slice(raw, sec.as_ref());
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
                let mut part_in = CPartIn::default();
                part_in.part_id = SIFT_DERIVED_PART_ID;
                part_in.level = 1;
                part_in.ncols = 1;
                part_in.nrows = 0;
                part_in.ngranules = 1;
                part_in.sections = &sec_in;
                part_in.nsections = 1;
                part_in.inline_extent_cap = -1;
                part_in._pad3 = 1;
                let mut fresh = SiftDerivedRecord::default();
                let new_gen = sift_manifest_new_gen(index, 1);
                part_in.part_gen = new_gen;
                fresh.link.derived_gen = new_gen;
                fresh.part = sift_part_write(index, &part_in);
                let guard_ptr = build.byte_add(size_of::<SiftDerivedBuildPrefix>());
                sift_uncommitted_guard_track_part(
                    guard_ptr.cast(),
                    &fresh.part,
                    SIFT_DERIVED_PART_ID,
                );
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
        pg_memctx_switch(saved);
        MemoryContextDelete(cx.cast());
    }
}
#[inline]
unsafe fn sift_uncommitted_guard_track_part(
    guard: *mut sift_abi::HostBuildGuard,
    part: *const SiftPartDesc,
    pid: u32,
) {
    unsafe { crate::host::sift_uncommitted_guard_track_part(guard, part.cast(), pid) };
}
