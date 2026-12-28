use crate::f2::consts::SEC_DERIVED_LIST;
use crate::f2::storage::abi::base::CColIn;
use crate::f2::storage::abi::structs::{
    CSiftCompactCut, CSiftHybridCtx, CSiftHybridOutGran, CSiftPartDesc,
};
use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::compact::hybrid::emit::CSiftHybridIn;
use crate::f2::storage::compact::hybrid::splice::{
    SiftRsHybLookupSpliceFullArgs, sift_rs_hyb_lookup_splice_full,
};
use crate::f2::storage::compact::plan::{
    SiftRsCompactPlanGroupsArgs, sift_rs_compact_candidates, sift_rs_compact_plan_all_cut,
    sift_rs_compact_plan_groups,
};
use crate::f2::storage::part::base::api::sift_part_read_section;
use crate::storage::compact::runner::pg_try::{CSiftCompactChain, CSiftCompactGroup};
use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result_out;
/// Partial C-ABI mirror of `SiftDerivedListBuildView` (280 bytes; fields accessed here).
#[repr(C)]
struct CDerivedView {
    _head: [u8; 8],
    snapshot: *mut sift_abi::HostSnap,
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
unsafe fn sift_derived_list_open(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *mut CDerivedPart {
    (unsafe { crate::host::sift_derived_list_open(rel, part) }).cast()
}
#[inline]
unsafe fn sift_derived_list_matches_view(
    part: *const CDerivedPart,
    view: *const sift_abi::handles::SiftDerivedListBuildView,
) -> bool {
    unsafe { crate::host::sift_derived_list_matches_view(part.cast(), view.cast()) }
}
#[inline]
unsafe fn sift_derived_list_mvcc_ok(
    part: *const CDerivedPart,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    unsafe { crate::host::sift_derived_list_mvcc_ok(part.cast(), snap) }
}
#[inline]
unsafe fn sift_derived_list_close(part: *mut CDerivedPart) {
    unsafe { crate::host::sift_derived_list_close(part.cast()) };
}
#[inline]
unsafe fn sift_derived_list_unlock(part: *mut CDerivedPart) {
    unsafe { crate::host::sift_derived_list_unlock(part.cast_const().cast()) };
}
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_derived_cubes_fields, sift_f2c_derived_part_preagg_off, sift_f2c_derived_view_nout,
    sift_f2c_mem_budget,
};
use crate::storage::compact::runner::pg_leaves::sift_f2c_derived_encode_gran;
pub unsafe extern "C" fn sift_compact_candidates(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    n: *mut c_int,
) -> *mut u64 {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            sift_rs_compact_candidates(opt_slice(parts.cast(), nparts.max(0) as usize), n, out)
        })
    }
}
pub unsafe extern "C" fn sift_compact_plan_cut(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            sift_rs_compact_plan_groups(SiftRsCompactPlanGroupsArgs {
                parts: opt_slice(parts.cast(), nparts.max(0) as usize),
                before: ptr::null(),
                nbefore: 0,
                has_before: false,
                budget,
                cut: cut.cast(),
                chain: ptr::null(),
                ngroups,
                out_ptr: ptr::from_mut(out).cast(),
            })
        })
    }
}
pub unsafe extern "C" fn sift_compact_plan(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    budget: u64,
    hot_cut: i64,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup {
    unsafe {
        let mut cut: CSiftCompactCut = zeroed();
        cut.at = hot_cut;
        sift_compact_plan_cut(parts, nparts, budget, &cut, ngroups)
    }
}
pub unsafe extern "C" fn sift_compact_plan_chained_cut(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    chain: *const CSiftCompactChain,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup {
    unsafe {
        let rel = if !chain.is_null() {
            (*chain).rel
        } else {
            ptr::null_mut()
        };
        pg_result_out(rel, ptr::null_mut(), |out| {
            sift_rs_compact_plan_groups(SiftRsCompactPlanGroupsArgs {
                parts: opt_slice(parts.cast(), nparts.max(0) as usize),
                before: ptr::null(),
                nbefore: 0,
                has_before: false,
                budget,
                cut: cut.cast(),
                chain: chain.cast(),
                ngroups,
                out_ptr: ptr::from_mut(out).cast(),
            })
        })
    }
}
pub unsafe extern "C" fn sift_compact_plan_rewrites_cut(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    before: *const CSiftPartDesc,
    nbefore: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            sift_rs_compact_plan_groups(SiftRsCompactPlanGroupsArgs {
                parts: opt_slice(parts.cast(), nparts.max(0) as usize),
                before: before.cast(),
                nbefore,
                has_before: true,
                budget,
                cut: cut.cast(),
                chain: ptr::null(),
                ngroups,
                out_ptr: ptr::from_mut(out).cast(),
            })
        })
    }
}
pub unsafe fn sift_compact_plan_all_cut(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    ngroups: &mut c_int,
) -> *mut CSiftCompactGroup {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| {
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
pub unsafe fn sift_hybrid_lookup_open(hx: *mut CSiftHybridCtx, in_part: *mut CSiftHybridIn) {
    unsafe {
        let h = &*hx;
        if h.derived.is_null() {
            return;
        }
        let inp = &mut *in_part;
        let part = sift_derived_list_open(h.rel, inp.part);
        if part.is_null() {
            return;
        }
        let view = &*h.derived.cast::<CDerivedView>();
        if !sift_derived_list_matches_view(part, h.derived.cast())
            || !sift_derived_list_mvcc_ok(part, view.snapshot)
        {
            sift_derived_list_close(part);
            return;
        }
        sift_derived_list_unlock(part);
        inp.derived = part.cast();
        let mut len = 0u64;
        let raw =
            sift_part_read_section(h.rel, inp.part, SEC_DERIVED_LIST, &mut len).cast::<c_char>();
        let off = sift_f2c_derived_part_preagg_off(part.cast()) as usize;
        inp.derived_pa = raw.add(off);
    }
}
pub unsafe fn sift_hybrid_lookup_encode(
    h: &CSiftHybridCtx,
    cols: *const CColIn,
    ogr: &mut CSiftHybridOutGran,
) {
    unsafe {
        let sp = &*h.spec;
        ogr.derived_sec = sift_f2c_derived_encode_gran(
            h.rel,
            sp.ncols,
            sp.preagg_decl.cast(),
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
pub unsafe fn sift_hybrid_lookup_splice(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    len: &mut u64,
) -> *mut c_void {
    unsafe {
        let h = &*hx;
        let view = &*h.derived.cast::<CDerivedView>();
        let n_out = sift_f2c_derived_view_nout(h.derived.cast());
        let (mut cube, mut sketches, mut ncubes) = (ptr::null(), ptr::null(), 0);
        sift_f2c_derived_cubes_fields(
            h.derived_cubes.cast(),
            &mut cube,
            &mut sketches,
            &mut ncubes,
        );
        let budget = (sift_f2c_mem_budget(h.mem.cast()) / 4) as u64;
        pg_rs_call_out(h.rel, ptr::null_mut(), |res, eb| {
            sift_rs_hyb_lookup_splice_full(SiftRsHybLookupSpliceFullArgs {
                in_parts: h.in_parts,
                ngens: h.ngens,
                dp: &h.dp,
                derived_hdr: view.header.as_ptr().cast(),
                n_out,
                where_str: view.where_str,
                derived_cubes: cube.cast(),
                derived_sketches: sketches.cast(),
                ncubes,
                grans,
                ng,
                dict_budget: budget,
                out_ptr: res,
                len_out: len,
                err: eb,
            })
        })
    }
}
