use crate::f2::consts::SEC_DERIVED_LIST;
use crate::f2::storage::abi::base::CColIn;
use crate::f2::storage::abi::structs::{CSiftCompactCut, CSiftHybridCtx, CSiftHybridOutGran, CSiftPartDesc};
use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::compact::hybrid::emit::CSiftHybridIn;
use crate::f2::storage::compact::hybrid::splice::sift_rs_hyb_lookup_splice_full;
use crate::f2::storage::compact::plan::{
    sift_rs_compact_candidates, sift_rs_compact_plan_all_cut, sift_rs_compact_plan_groups,
};
use crate::f2::storage::part::base::api::sift_part_read_section;
use crate::host::{
    sift_derived_list_close, sift_derived_list_matches_view, sift_derived_list_mvcc_ok, sift_derived_list_open,
    sift_derived_list_unlock,
};
use crate::storage::compact::runner::pg_try::{CSiftCompactChain, CSiftCompactGroup};
use core::ffi::{c_char, c_int, c_void};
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
const _: () = assert!(core::mem::size_of::<CDerivedView>() == 280);
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_derived_cubes_fields, sift_f2c_derived_view_nout, sift_f2c_mem_budget,
};
use crate::storage::compact::runner::pg_leaves::sift_f2c_derived_encode_gran;
pub unsafe extern "C" fn sift_compact_candidates(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    n: *mut c_int,
) -> *mut u64 {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let (raw, count) = sift_rs_compact_candidates(opt_slice(parts.cast(), nparts.max(0) as usize))?;
            n.write(count);
            *out = raw;
            Ok(())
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
            let (raw, count) = sift_rs_compact_plan_groups(
                opt_slice(parts.cast(), nparts.max(0) as usize),
                None,
                budget,
                cut.cast(),
                ptr::null(),
            )?;
            sift_pg_base::guard::write_opt(ngroups, count);
            *out = raw.cast();
            Ok(())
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
        let mut cut: CSiftCompactCut = sift_pg_base::zero::FromZeros::new_zeroed();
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
        let rel = if !chain.is_null() { (*chain).rel } else { ptr::null_mut() };
        pg_result_out(rel, ptr::null_mut(), |out| {
            let (raw, count) = sift_rs_compact_plan_groups(
                opt_slice(parts.cast(), nparts.max(0) as usize),
                None,
                budget,
                cut.cast(),
                chain.cast(),
            )?;
            sift_pg_base::guard::write_opt(ngroups, count);
            *out = raw.cast();
            Ok(())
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
            let (raw, count) = sift_rs_compact_plan_groups(
                opt_slice(parts.cast(), nparts.max(0) as usize),
                Some(opt_slice(before.cast(), nbefore.max(0) as usize)),
                budget,
                cut.cast(),
                ptr::null(),
            )?;
            sift_pg_base::guard::write_opt(ngroups, count);
            *out = raw.cast();
            Ok(())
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
        pg_global::result_out(ptr::null_mut(), |out| {
            let (raw, count) =
                sift_rs_compact_plan_all_cut(opt_slice(parts.cast(), nparts.max(0) as usize), budget, cut.cast())?;
            *ngroups = count;
            *out = raw.cast();
            Ok(())
        })
    }
}
pub unsafe fn sift_hybrid_lookup_open(h: &CSiftHybridCtx<'_>, inp: &mut CSiftHybridIn) {
    unsafe {
        if h.derived.is_null() {
            return;
        }
        let part = sift_derived_list_open(h.rel.as_ptr(), inp.part);
        if part.is_null() {
            return;
        }
        let view = &*h.derived.cast::<CDerivedView>();
        if !sift_derived_list_matches_view(part.cast(), h.derived.cast())
            || !sift_derived_list_mvcc_ok(part.cast(), view.snapshot)
        {
            sift_derived_list_close(part);
            return;
        }
        sift_derived_list_unlock(part);
        inp.derived = part;
        let mut len = 0u64;
        let raw = sift_part_read_section(h.rel.as_ptr(), inp.part, SEC_DERIVED_LIST, &mut len).cast::<c_char>();
        inp.derived_pa = raw.add((*part).hdr.preagg_off as usize);
    }
}
pub unsafe fn sift_hybrid_lookup_encode(h: &CSiftHybridCtx<'_>, cols: *const CColIn, ogr: &mut CSiftHybridOutGran) {
    unsafe {
        let sp = h.spec;
        ogr.derived_sec = sift_f2c_derived_encode_gran(
            h.rel.as_ptr(),
            sp.ncols,
            sp.preagg_decl.cast(),
            h.derived,
            h.derived_cubes,
            cols,
            ogr.gd.nrows,
            h.dp.encoders().as_ptr().cast(),
            ogr.gd.data_len,
            &mut ogr.derived_len,
        );
    }
}
pub unsafe fn sift_hybrid_lookup_splice(
    h: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    len: &mut u64,
) -> *mut c_void {
    unsafe {
        let view = &*h.derived.cast::<CDerivedView>();
        let n_out = sift_f2c_derived_view_nout(h.derived.cast());
        let (mut cube, mut sketches, mut ncubes) = (ptr::null(), ptr::null(), 0);
        sift_f2c_derived_cubes_fields(h.derived_cubes.cast(), &mut cube, &mut sketches, &mut ncubes);
        let budget = (sift_f2c_mem_budget(h.mem.cast()) / 4) as u64;
        pg_rs_call_out(h.rel.as_ptr(), ptr::null_mut(), |res, eb| {
            sift_rs_hyb_lookup_splice_full(
                &h.in_parts,
                &h.dp,
                view.header.as_ptr().cast(),
                n_out,
                view.where_str,
                cube.cast(),
                sketches.cast(),
                ncubes,
                grans,
                budget,
                res,
                len,
                eb,
            )
        })
    }
}
