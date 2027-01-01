use crate::f2::consts::SEC_DERIVED_LIST;
use crate::f2::storage::abi::base::CColIn;
use crate::f2::storage::abi::structs::{CSiftCompactCut, CSiftHybridCtx, CSiftHybridOutGran, CSiftPartDesc};
use crate::f2::storage::compact::hybrid::emit::HybridInput;
use crate::f2::storage::compact::plan::{sift_rs_compact_candidates, sift_rs_compact_plan_groups};
use crate::f2::storage::part::base::api::sift_part_read_section;

use crate::storage::compact::runner::pg_try::{CSiftCompactChain, CSiftCompactGroup};

use core::ffi::{c_char, c_int};
use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::{context, mcxt_current};
pub unsafe extern "C" fn sift_compact_candidates(
    parts: *const CSiftPartDesc,
    nparts: c_int,
    n: *mut c_int,
) -> *mut u64 {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let raw = sift_rs_compact_candidates(context(mcxt_current()), opt_slice(parts, nparts.max(0) as usize))?;
            n.write(raw.len() as c_int);
            *out = raw.into_raw().cast();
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
            let raw = sift_rs_compact_plan_groups(
                context(mcxt_current()),
                opt_slice(parts, nparts.max(0) as usize),
                None,
                budget,
                cut.as_ref(),
                None,
                None,
            )?;
            sift_pg_base::guard::write_opt(ngroups, raw.len() as c_int);
            *out = raw.into_raw().cast();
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
            let raw = sift_rs_compact_plan_groups(
                context(mcxt_current()),
                opt_slice(parts, nparts.max(0) as usize),
                None,
                budget,
                cut.as_ref(),
                chain.as_ref(),
                None,
            )?;
            sift_pg_base::guard::write_opt(ngroups, raw.len() as c_int);
            *out = raw.into_raw().cast();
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
            let raw = sift_rs_compact_plan_groups(
                context(mcxt_current()),
                opt_slice(parts, nparts.max(0) as usize),
                Some(opt_slice(before, nbefore.max(0) as usize)),
                budget,
                cut.as_ref(),
                None,
                None,
            )?;
            sift_pg_base::guard::write_opt(ngroups, raw.len() as c_int);
            *out = raw.into_raw().cast();
            Ok(())
        })
    }
}
pub unsafe fn sift_hybrid_lookup_open(h: &CSiftHybridCtx<'_>, inp: &mut HybridInput<'_>) {
    unsafe {
        let Some(view) = h.derived else { return };
        let part =
            (crate::host::bindings().preagg.sift_derived_list_open)(h.rel.as_ptr(), inp.part.open().raw().as_ptr());
        if part.is_null() {
            return;
        }

        if !(crate::host::bindings().preagg.sift_derived_list_matches_view)(
            part.cast(),
            ptr::from_ref(view).cast_mut().cast(),
        ) || !(crate::host::bindings().preagg.sift_derived_list_mvcc_ok)(part.cast(), view.snapshot)
        {
            (crate::host::bindings().preagg.sift_derived_list_close)(part);
            return;
        }
        (crate::host::bindings().preagg.sift_derived_list_unlock)(part);
        inp.derived = part.as_ref();
        let mut len = 0u64;
        let raw = sift_part_read_section(h.rel.as_ptr(), inp.part.open().raw().as_ptr(), SEC_DERIVED_LIST, &mut len)
            .cast::<c_char>();
        inp.derived_pa = &sift_pg_base::guard::opt_slice(raw.cast(), len as usize)[(*part).hdr.preagg_off as usize..]
            [..(*part).hdr.preagg_len as usize];
    }
}
pub unsafe fn sift_hybrid_lookup_encode(h: &CSiftHybridCtx<'_>, cols: &[CColIn], ogr: &mut CSiftHybridOutGran) {
    use crate::storage::lookup::build_read::{
        finish::{sift_derived_list_add, sift_derived_list_finish},
        sift_derived_list_begin, sift_derived_list_use_cubes,
    };
    use sift_pg_base::zero::FromZeros;
    let (Some(cubes), Some(view)) = (h.derived_cubes, h.derived) else { return };
    unsafe {
        let mut rows = crate::storage::abi::structs::CSiftRows::new_zeroed();
        rows.ncols = h.spec.ncols;
        rows.nrows = c_int::from(ogr.gd.nrows);
        rows.cols = cols.as_ptr().cast();
        rows.preagg_decl = h.spec.preagg_decl.cast();
        let build = sift_derived_list_begin(
            h.rel.as_ptr(),
            rows.ncols,
            rows.preagg_decl.cast(),
            ptr::from_ref(view).cast_mut().cast(),
            ptr::null(),
            ptr::from_ref(&rows).cast(),
        );
        sift_derived_list_use_cubes(build.as_mut(), cubes);
        let _ = sift_derived_list_add(
            build,
            0,
            cols.as_ptr().cast(),
            rows.nrows,
            h.dp.encoders().as_ptr().cast(),
            u64::from(ogr.gd.data_len),
            ptr::null(),
        );
        ogr.derived_sec = sift_derived_list_finish(build, 1, ptr::null(), &mut ogr.derived_len);
    }
}
