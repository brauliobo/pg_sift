//! Direct C-ABI entrypoints replacing `src/col/f2/compact/pg_bridge.c`
//! (`sift_compact_candidates`, `sift_compact_plan*`, `sift_r3_compact_group_joinable_try`,
//! `sift_hybrid_lookup_*`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_f2_wire::tags::SiftSectionTag;

use crate::f2d_storage_ffi::abi::CColIn;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactCut, CSiftHybridCtx, CSiftHybridOutGran, CSiftPartDesc,
};
use crate::f2d_storage_ffi::hybrid_emit_ffi::CSiftHybridIn;
use crate::f2d_storage_ffi::hybrid_splice_ffi::sift_rs_hyb_lookup_splice_full;
use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section;
use crate::r3_f2_pc_ffi::compact_plan::{
    sift_rs_compact_candidates, sift_rs_compact_plan_all_cut, sift_rs_compact_plan_groups,
};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

use super::pg_try::{CSiftCompactChain, CSiftCompactGroup};

const SEC_DERIVED_LIST: u16 = SiftSectionTag::SecDerivedList as u16;

/// Partial C-ABI mirror of `SiftDerivedListBuildView` (280 bytes; fields accessed here).
#[repr(C)]
struct CDerivedView {
    _head: [u8; 8],
    snapshot: *mut c_void,
    _mid: [u8; 64],
    header: [u8; 168],
    where_str: *const c_char,
    _tail: [u8; 24],
}

/// Partial C-ABI mirror of `SiftDerivedListPart` (408 bytes).
#[repr(C)]
struct CDerivedPart {
    _head: [u8; 24],
    hdr_raw: [u8; 168],
    _mid: [u8; 80],
    preagg: *mut c_void,
    _tail: [u8; 128],
}

const _: () = assert!(core::mem::size_of::<CDerivedView>() == 280);
const _: () = assert!(core::mem::size_of::<CDerivedPart>() == 408);

#[inline]
unsafe fn sift_derived_list_open(rel: *mut c_void, part: *const c_void) -> *mut CDerivedPart {
    (unsafe { crate::f2::preagg::lookup_read_api::sift_derived_list_open(rel, part.cast()) }).cast()
}

#[inline]
unsafe fn sift_derived_list_matches_view(part: *const CDerivedPart, view: *const c_void) -> bool {
    unsafe {
        crate::f2::preagg::lookup_read_api::sift_derived_list_matches_view(part.cast(), view.cast())
    }
}

#[inline]
unsafe fn sift_derived_list_mvcc_ok(part: *const CDerivedPart, snap: *mut c_void) -> bool {
    unsafe { crate::f2::preagg::lookup_host_rs::sift_derived_list_mvcc_ok(part.cast(), snap) }
}

#[inline]
unsafe fn sift_derived_list_close(part: *mut CDerivedPart) {
    unsafe { crate::f2::preagg::lookup_read_api::sift_derived_list_close(part.cast()) };
}

#[inline]
unsafe fn sift_derived_list_unlock(part: *mut CDerivedPart) {
    unsafe {
        crate::f2::preagg::lookup_host_rs::sift_derived_list_unlock(part.cast_const().cast())
    };
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2c_derived_cubes_fields, sift_f2c_derived_part_preagg_off, sift_f2c_derived_view_nout,
    sift_f2c_mem_budget,
};

use super::pg_leaves::sift_f2c_derived_encode_gran;

/// # Safety
/// `parts` holds `nparts` entries; `n` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_candidates(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    n: *mut c_int,
) -> *mut u64 {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_compact_candidates(parts.cast(), nparts, n, out, eb)
        })
    }
}

/// # Safety
/// `parts` holds `nparts` entries; `cut` and `ngroups` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_plan_cut(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_compact_plan_groups(
                parts.cast(),
                nparts,
                ptr::null(),
                0,
                false,
                budget,
                cut.cast(),
                ptr::null(),
                ngroups,
                ptr::from_mut(out).cast(),
                eb,
            )
        })
    }
}

/// # Safety
/// `parts` holds `nparts` entries; `ngroups` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_plan(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    budget: u64,
    hot_cut: i64,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup {
    let mut cut: CSiftCompactCut = unsafe { zeroed() };
    cut.at = hot_cut;
    // SAFETY: forwards to `sift_compact_plan_cut`.
    unsafe { sift_compact_plan_cut(parts, nparts, budget, &cut, ngroups) }
}

/// # Safety
/// `parts` holds `nparts` entries; `cut`, `chain`, `ngroups` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_plan_chained_cut(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    chain: *const CSiftCompactChain,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        let rel = if !chain.is_null() {
            (*chain).rel
        } else {
            ptr::null_mut()
        };
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            sift_rs_compact_plan_groups(
                parts.cast(),
                nparts,
                ptr::null(),
                0,
                false,
                budget,
                cut.cast(),
                chain.cast(),
                ngroups,
                ptr::from_mut(out).cast(),
                eb,
            )
        })
    }
}

/// # Safety
/// `parts` / `before` hold declared counts; `cut`, `ngroups` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_plan_rewrites_cut(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    before: *const CSiftPartDesc,
    nbefore: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_compact_plan_groups(
                parts.cast(),
                nparts,
                before.cast(),
                nbefore,
                true,
                budget,
                cut.cast(),
                ptr::null(),
                ngroups,
                ptr::from_mut(out).cast(),
                eb,
            )
        })
    }
}

/// # Safety
/// `parts` holds `nparts` entries; `cut`, `ngroups` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_plan_all_cut(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_compact_plan_all_cut(
                parts.cast(),
                nparts,
                budget,
                cut.cast(),
                ngroups,
                ptr::from_mut(out).cast(),
                eb,
            )
        })
    }
}

/// # Safety
/// `hx` and `in_part` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_lookup_open(
    hx: *mut CSiftHybridCtx,
    in_part: *mut CSiftHybridIn,
) {
    // SAFETY: opens derived list part and reads `SEC_DERIVED_LIST`.
    unsafe {
        let h = &*hx;
        if h.derived.is_null() {
            return;
        }
        let inp = &mut *in_part;
        let part = sift_derived_list_open(h.rel, inp.part.cast());
        if part.is_null() {
            return;
        }
        let view = &*h.derived.cast::<CDerivedView>();
        if !sift_derived_list_matches_view(part, h.derived)
            || !sift_derived_list_mvcc_ok(part, view.snapshot)
        {
            sift_derived_list_close(part);
            return;
        }
        sift_derived_list_unlock(part);
        inp.derived = part.cast();
        let mut len = 0u64;
        let raw = sift_part_read_section(h.rel, inp.part.cast(), SEC_DERIVED_LIST, &mut len)
            .cast::<c_char>();
        let off = sift_f2c_derived_part_preagg_off(part) as usize;
        inp.derived_pa = raw.add(off);
    }
}

/// # Safety
/// `hx`, `cols`, and `og` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_lookup_encode(
    hx: *const CSiftHybridCtx,
    cols: *const CColIn,
    og: *mut CSiftHybridOutGran,
) {
    // SAFETY: delegates derived-list granule encoding to thin C helper.
    unsafe {
        let h = &*hx;
        let sp = &*h.spec;
        let ogr = &mut *og;
        ogr.derived_sec = sift_f2c_derived_encode_gran(
            h.rel,
            sp.ncols,
            sp.preagg_decl,
            h.derived,
            h.derived_cubes,
            cols,
            ogr.gd.nrows,
            h.dp.dicts.cast(),
            ogr.gd.data_len,
            &mut ogr.derived_len,
        );
    }
}

/// # Safety
/// `hx`, `grans`, and `len` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_lookup_splice(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        let h = &*hx;
        let view = &*h.derived.cast::<CDerivedView>();
        let n_out = sift_f2c_derived_view_nout(h.derived);
        let (mut cube, mut sketches, mut ncubes) = (ptr::null(), ptr::null(), 0);
        sift_f2c_derived_cubes_fields(h.derived_cubes, &mut cube, &mut sketches, &mut ncubes);
        let budget = (sift_f2c_mem_budget(h.mem) / 4) as u64;
        pg_rs_call_out(h.rel, ptr::null_mut(), |res, eb| {
            sift_rs_hyb_lookup_splice_full(
                h.in_parts,
                h.ngens,
                &h.dp,
                view.header.as_ptr().cast(),
                n_out,
                view.where_str,
                cube.cast(),
                sketches.cast(),
                ncubes,
                grans,
                ng,
                budget,
                res,
                len,
                eb,
            )
        })
    }
}
