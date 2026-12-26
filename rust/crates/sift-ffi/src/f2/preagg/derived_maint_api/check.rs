//! Direct Rust orchestration replacing `src/col/f2/derived/check.c`.

use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_check_interrupts;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_check_kind;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_check_run_steps;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_corrupt;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_corrupt_fmt;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_seg_corrupt;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
#[inline]
unsafe fn sift_host_derived_check_bind_base(
    heap: *mut c_void,
    index: *mut c_void,
    base_buf: *mut c_void,
    info_out: *mut CCheckBaseInfo,
) {
    unsafe {
        crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_check_bind_base(
            heap,
            index,
            base_buf.cast(),
            info_out.cast(),
        )
    }
}
use crate::f2::preagg::derived_host_ops::{
    sift_host_derived_check_base_manifest_ver, sift_host_derived_check_close_base,
    sift_host_derived_check_collect_base_parts, sift_host_derived_check_open_base_dir,
    sift_host_derived_check_packed_dv, sift_host_derived_check_part_blocks,
    sift_host_derived_check_part_open, sift_host_derived_check_preagg_part,
    sift_host_derived_check_proj_part, sift_host_derived_check_read_meta,
    sift_host_derived_check_route_sec, sift_host_derived_check_scope_cow_part,
    sift_host_derived_dir_offset,
};
use crate::f2::preagg::derived_host_ops_ext::sift_host_derived_check_proj_begin;
use crate::f2::preagg::derived_host_ops_ext::sift_host_derived_check_scope_part;
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use std::collections::HashMap;

use crate::r3_core_ffi::horizon::sift_horizon_read_unguard;
use sift_abi::HostMemCtx;
use sift_abi::format::SIFT_PART_FLAG_SCOPE;
use sift_f2_derived::record::is_lookup_route_gen;

use crate::c_host::sift_host_free;
use crate::f2::preagg::derived_abi::SiftDerivedLedger;
use crate::f2::preagg::derived_check::{
    sift_derived_dv_base_matches, sift_derived_granules_agree, sift_derived_is_packed_dv_root,
    sift_derived_missing_base_corrupt, sift_derived_packed_dv_src_gens,
    sift_derived_plan_dv_check_extent, sift_derived_source_extent, sift_derived_totals_agree,
};
use crate::f2::preagg::derived_ledger_api::dir::sift_derived_ledger_read;
use crate::f2::preagg::derived_ledger_api::{
    record_granule_span, record_slice_offset, sift_derived_record,
};
use crate::f2::preagg::derived_status::sift_derived_payload_reps;
use crate::f2::preagg::lookup_route::sift_lookup_route_validate;
use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};

use crate::f2::preagg::common::SIFT_AM_PREAGG;
use crate::f2::preagg::common::SIFT_AM_PROJ;
use crate::f2::preagg::common::SIFT_DERIVED_GRANULE_LINKS;
const SIFT_DERIVED_BATCH_DV: u32 = 1u32 << 8;
use crate::f2::preagg::common::SIFT_ROCOMPAT_SCOPE_BASE_ROWS;
const SEC_DELVEC: u16 = sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16;
const SEC_LOOKUP_ROUTE: u16 = sift_f2_wire::tags::SiftSectionTag::SecLookupRoute as u16;

#[repr(C)]
struct DerivedCheckCtx {
    heap: *mut c_void,
    index: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCheckBaseInfo {
    pub has_rel: bool,
    pub _pad0: [u8; 3],
    pub relnumber: u32,
    pub spc_oid: u32,
    pub _pad1: u32,
    pub rel: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCheckMetaTotals {
    pub total_rows: u64,
    pub total_bytes: u64,
    pub ro_compat_flags: u64,
    pub manifest_version: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct BasePartEntry {
    desc: SiftPartDesc,
    part_id: u32,
}

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_check_base_walks: c_int;
    #[cfg(feature = "testing")]
    static mut sift_test_check_base_dirs: c_int;

}

use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::common::MemoryContextReset;

#[inline]
unsafe fn sift_mem_allocset_create(
    parent: *mut c_void,
    name: *const core::ffi::c_char,
) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name.cast()) }
}

#[inline]
unsafe fn sift_horizon_read_guard(rel: *mut c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_horizon_read_guard(rel) }
}

unsafe extern "C" fn check_storage_cb(arg: *mut c_void) {
    // SAFETY: zero live `Drop` locals across PG calls (base part table is PG-allocated).
    unsafe {
        let ctx = &*arg.cast::<DerivedCheckCtx>();
        let index = ctx.index;
        let kind = sift_host_derived_check_kind(index);
        let mut proj_layout: *mut c_void = ptr::null_mut();
        if kind == SIFT_AM_PROJ {
            sift_host_derived_check_proj_begin(ctx.heap, index, &mut proj_layout);
        }
        let mut guarded = false;
        let mut meta_buf = [0u8; 512];
        let mut totals = CCheckMetaTotals::default();
        sift_host_derived_check_read_meta(
            index,
            &mut guarded,
            meta_buf.as_mut_ptr().cast(),
            &mut totals,
        );
        let mut ledger = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        sift_derived_ledger_read(index, meta_buf.as_ptr().cast(), &mut ledger, false);
        let check_dv =
            kind == SIFT_AM_PREAGG && ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let mut dv_base_buf = [0u8; 64];
        let mut dv_info = CCheckBaseInfo::default();
        let mut dv_base_matches = false;
        let mut base_guarded = false;
        if check_dv {
            sift_host_derived_check_bind_base(
                ctx.heap,
                index,
                dv_base_buf.as_mut_ptr().cast(),
                &mut dv_info,
            );
            dv_base_matches = sift_derived_dv_base_matches(
                dv_info.has_rel,
                dv_info.relnumber,
                dv_info.spc_oid,
                ledger.header.base_relnumber,
                ledger.header.base_spc_oid,
            );
            if dv_base_matches {
                base_guarded = sift_horizon_read_guard(dv_info.rel);
            }
        }
        // Lazy PG-allocated base-part lookup table (populated on first packed DV check).
        let mut bp_loaded = false;
        let mut bp_ngens: c_int = 0;
        let mut bp_gens: *mut u64 = ptr::null_mut();
        let mut bp_found: *mut bool = ptr::null_mut();
        let mut bp_descs: *mut SiftPartDesc = ptr::null_mut();
        let mut bp_pids: *mut u32 = ptr::null_mut();

        let part_cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx().cast(),
            c"sift check derived part".as_ptr(),
        );
        let reps = host_alloc_bytes((ledger.n.max(1) as usize) * size_of::<c_int>(), false)
            .cast::<c_int>();
        let nreps = sift_derived_payload_reps(ledger.records, ledger.n, true, reps);
        for k in 0..nreps {
            sift_host_derived_check_interrupts();
            let i = *reps.add(k as usize);
            let r = &*ledger.records.add(i as usize);
            let saved = MemoryContextSwitchTo(part_cx);
            let mut part_ng = 0u32;
            let mut part_nrows = 0u64;
            let mut has_dv_sec = false;
            let part = sift_host_derived_check_part_open(
                index,
                &r.part,
                &mut part_ng,
                &mut part_nrows,
                &mut has_dv_sec,
            );
            if (r.part.flags & (SIFT_PART_FLAG_SCOPE as u16)) != 0 {
                sift_host_derived_check_scope_part(ctx.heap, index, part);
            } else if is_lookup_route_gen(r.link.src_gen) {
                let mut rdata: *const c_void = ptr::null();
                let mut rlen = 0u64;
                sift_host_derived_check_route_sec(index, part, &mut rdata, &mut rlen);
                let rerr = sift_lookup_route_validate(rdata, rlen);
                if !rerr.is_null() {
                    sift_host_derived_corrupt_fmt(
                        index,
                        c"The lookup routing directory is damaged: %s.".as_ptr(),
                        rerr,
                    );
                }
            } else if kind == SIFT_AM_PREAGG {
                sift_host_derived_check_preagg_part(index, part);
                let is_batch_dv = (r.link.flags & SIFT_DERIVED_BATCH_DV) != 0;
                if check_dv
                    && (sift_derived_is_packed_dv_root(r.link.derived_gen, r.granule, r.link.flags)
                        || is_batch_dv)
                {
                    let mut rest = 0u32;
                    let mut rest_rows = 0u64;
                    let mut full_ng = 0u32;
                    let mut covered = 0u64;
                    if !is_batch_dv {
                        sift_derived_source_extent(
                            ledger.records,
                            ledger.n,
                            i + 1,
                            r.link.src_gen,
                            &mut rest,
                            &mut rest_rows,
                        );
                    } else if has_dv_sec && dv_base_matches {
                        let first = sift_derived_record(&ledger, r.link.src_gen);
                        let start_idx = if !first.is_null() {
                            first.offset_from(ledger.records) as c_int
                        } else {
                            ledger.n
                        };
                        sift_derived_source_extent(
                            ledger.records,
                            ledger.n,
                            start_idx,
                            r.link.src_gen,
                            &mut full_ng,
                            &mut covered,
                        );
                    }
                    let mut ngranules = 0u32;
                    let mut nrows = 0u64;
                    let mut base_ng = 0u32;
                    sift_derived_plan_dv_check_extent(
                        is_batch_dv,
                        has_dv_sec,
                        dv_base_matches,
                        part_ng,
                        part_nrows,
                        record_granule_span(r),
                        rest,
                        rest_rows,
                        full_ng,
                        &mut ngranules,
                        &mut nrows,
                        &mut base_ng,
                    );
                    let mut dir: *const c_void = ptr::null();
                    if has_dv_sec {
                        if !dv_info.has_rel {
                            sift_host_derived_seg_corrupt(
                                index,
                                r.part.part_gen,
                                c"The packed pre-aggregate deletion vector has no base index."
                                    .as_ptr(),
                            );
                        }
                        if dv_base_matches {
                            if !bp_loaded {
                                let old_cx = MemoryContextSwitchTo(saved);
                                bp_gens = host_alloc_bytes(
                                    (ledger.n.max(1) as usize) * size_of::<u64>(),
                                    false,
                                )
                                .cast::<u64>();
                                bp_ngens = sift_derived_packed_dv_src_gens(
                                    ledger.records,
                                    ledger.n,
                                    bp_gens,
                                );
                                let cap = bp_ngens.max(1) as usize;
                                bp_found = host_alloc_bytes(cap, true).cast::<bool>();
                                bp_descs = host_alloc_bytes(cap * size_of::<SiftPartDesc>(), true)
                                    .cast::<SiftPartDesc>();
                                bp_pids =
                                    host_alloc_bytes(cap * size_of::<u32>(), true).cast::<u32>();
                                sift_host_derived_check_collect_base_parts(
                                    dv_info.rel,
                                    bp_gens,
                                    bp_ngens,
                                    bp_found,
                                    bp_descs,
                                    bp_pids,
                                );
                                #[cfg(feature = "testing")]
                                {
                                    sift_test_check_base_walks += 1;
                                }
                                bp_loaded = true;
                                MemoryContextSwitchTo(old_cx);
                            }
                            let mut match_idx: Option<usize> = None;
                            for j in 0..(bp_ngens as usize) {
                                if *bp_gens.add(j) == r.link.src_gen && *bp_found.add(j) {
                                    match_idx = Some(j);
                                    break;
                                }
                            }
                            match match_idx {
                                None => {
                                    let bver =
                                        sift_host_derived_check_base_manifest_ver(dv_info.rel);
                                    if sift_derived_missing_base_corrupt(
                                        bver,
                                        ledger.header.synced_base_manifest_version,
                                    ) {
                                        sift_host_derived_seg_corrupt(
                                            index,
                                            r.link.src_gen,
                                            c"The packed pre-aggregate names a base part that is gone."
                                                .as_ptr(),
                                        );
                                    }
                                }
                                Some(j) => {
                                    let mut bng = 0u32;
                                    let mut bdir: *const c_void = ptr::null();
                                    sift_host_derived_check_open_base_dir(
                                        dv_info.rel,
                                        bp_descs.add(j),
                                        *bp_pids.add(j),
                                        &mut bng,
                                        &mut bdir,
                                    );
                                    if !sift_derived_granules_agree(
                                        bng,
                                        base_ng,
                                        r.link.src_gen,
                                        &ledger,
                                    ) {
                                        sift_host_derived_seg_corrupt(
                                            index,
                                            r.link.src_gen,
                                            c"The packed pre-aggregate granule count differs from its base part."
                                                .as_ptr(),
                                        );
                                    }
                                    #[cfg(feature = "testing")]
                                    {
                                        sift_test_check_base_dirs += 1;
                                    }
                                    dir = if is_batch_dv && !bdir.is_null() {
                                        let base_g = r.granule - record_slice_offset(r);
                                        sift_host_derived_dir_offset(bdir, base_g)
                                    } else {
                                        bdir
                                    };
                                }
                            }
                        }
                        sift_host_derived_check_packed_dv(index, r, part, ngranules, nrows, dir);
                    }
                }
            } else if kind == SIFT_AM_PROJ {
                sift_host_derived_check_proj_part(index, proj_layout, &r.part);
            } else {
                sift_host_derived_check_scope_cow_part(index, part);
            }
            sift_host_derived_check_part_blocks(part);
            MemoryContextSwitchTo(saved);
            MemoryContextReset(part_cx);
        }
        sift_host_free(reps.cast());
        MemoryContextDelete(part_cx);
        if check_dv {
            sift_host_derived_check_close_base(
                ctx.heap,
                dv_base_buf.as_mut_ptr().cast(),
                base_guarded,
            );
        }
        let scope_base_rows = (totals.ro_compat_flags & SIFT_ROCOMPAT_SCOPE_BASE_ROWS) != 0;
        if !sift_derived_totals_agree(
            &ledger,
            totals.total_rows,
            totals.total_bytes,
            scope_base_rows,
        ) {
            sift_host_derived_corrupt(
                index,
                c"The derived link ledger totals do not agree with its parts.".as_ptr(),
            );
        }
        sift_horizon_read_unguard(index, guarded);
        let _ = (
            SEC_DELVEC,
            SEC_LOOKUP_ROUTE,
            HashMap::<u64, BasePartEntry>::new,
        );
    }
}

/// Runs full integrity check on a derived index (`sift_derived_check`).
///
/// # Safety
/// `ck` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_check(ck: *mut c_void, indexoid: u32) {
    // SAFETY: delegates step framing to PG shim with `check_storage_cb`.
    unsafe { sift_host_derived_check_run_steps(ck, indexoid, check_storage_cb) };
}
