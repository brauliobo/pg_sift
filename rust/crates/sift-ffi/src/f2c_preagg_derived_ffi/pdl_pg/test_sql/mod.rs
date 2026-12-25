//! Pure-Rust port of all 4 `SIFT_TESTING` SQL test files:
//! `f2_derived_pg_test.c`, `f2_lookup_pg_test.c`, `f2_preagg_pg_stats_test.c`,
//! and `f2_preagg_pg_test.c` (compiled only under `#[cfg(feature = "testing")]`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedLedger;
use crate::f2c_preagg_derived_ffi::derived_ledger_api::dir::sift_derived_cursor_open;
use crate::f2c_preagg_derived_ffi::derived_ledger_api::epochs::{
    sift_derived_ledger_read, sift_derived_ledger_write,
};

use super::derived_bind::sift_am_oid_is_derived;
use super::*;
use crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr;
use crate::f2c_preagg_derived_ffi::preagg_api::abi::{CColMetaPageData, CPart};
use crate::f2c_preagg_derived_ffi::preagg_api::test_oracle::{
    sift_rs_test_preagg_check_part, sift_rs_test_preagg_excl_part, sift_rs_test_preagg_index_part,
};
use crate::f2c_preagg_derived_ffi::preagg_api::test_stats::{
    sift_rs_test_derived_granule_coverage, sift_rs_test_derived_list_report_cubes,
    sift_rs_test_derived_list_report_part, sift_rs_test_preagg_contrib_tree_state,
    sift_rs_test_preagg_soa_info, sift_rs_test_preagg_storage_breakdown,
};
use crate::f2c_preagg_derived_ffi::preagg_api::test_stats::{
    sift_rs_test_f2_order_scan, sift_rs_test_f2_part_digest_one, sift_rs_test_f2_preagg_run,
    sift_rs_test_f2_tstride_verify,
};
use crate::f2c_preagg_derived_ffi::sift_preagg_refresh_stats;

mod part1;
#[allow(unused_imports)]
pub use self::part1::*;
mod part2;
#[allow(unused_imports)]
pub use self::part2::*;

pub(super) const SIFT_PAG_NBINS: usize = 5;
pub(super) const SEC_DERIVED_LIST: u16 = 0x0210;
pub(super) const SIFT_DERIVED_CONTRIB_GEN_BASE: u64 = 1u64 << 62;

unsafe extern "C" {
    static mut sift_merge_width: u64;
    static mut sift_link_reused: u64;
    static mut sift_link_streamed: u64;
    static mut sift_retired_peak: u64;
    static mut sift_test_dirty_plan_builds: u64;
    static mut sift_test_full_ledger_walks: u64;
    static mut sift_test_epoch_pages_read: u64;
    static mut sift_derived_request_keys: u64;
    static mut sift_test_derived_plan_hydrations: u64;
    static mut sift_test_derived_l1_parts_walked: u64;
    static mut sift_preagg_engine_probes: i64;
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct CCompactResult {
    new_gen: u64,
    rows_in: u64,
    rows_out: u64,
    dead_dropped: u64,
    aborted_dropped: u64,
    frozen: u64,
    granules_copied: u64,
    granules_written: u64,
    bytes_out: u64,
    dict_cols_remapped: u64,
    dict_codes_remapped: u64,
    writer_bytes: u64,
    _pad: [u64; 3],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CCompactGroup {
    gens: *mut u64,
    n: c_int,
    _pad: u32,
    _rest: u64,
}
pub(super) const _: () = assert!(size_of::<CCompactGroup>() == 24);

pub(super) fn fc_args(fcinfo: *mut c_void) -> (usize, [u64; 8], [bool; 8]) {
    let mut o = [0u64; 17];
    qc(0, fcinfo, o.as_mut_ptr().cast(), 8);
    let mut vals = [0u64; 8];
    let mut nulls = [false; 8];
    for k in 0..8 {
        vals[k] = o[1 + k];
        nulls[k] = o[9 + k] != 0;
    }
    (o[0] as usize, vals, nulls)
}

pub(super) fn cstr_text_datum(s: &str) -> Result<u64, SiftError> {
    let cs = CString::new(s).unwrap_or_default();
    let a = call_c(9, &[cs.as_ptr().cast_mut().cast()], &[], &[17, -1])?;
    Ok(a.u[0])
}

pub(super) fn result_row_op(
    fcinfo: *mut c_void,
    op: i64,
    vals: &[u64],
    nulls: &[bool],
) -> Result<u64, SiftError> {
    let ps = [fcinfo, vals.as_ptr().cast_mut().cast(), nulls.as_ptr().cast_mut().cast()];
    Ok(call_c(9, &ps, &[], &[op])?.u[0])
}

pub(super) fn result_row(
    fcinfo: *mut c_void,
    vals: &[u64],
    nulls: &[bool],
) -> Result<u64, SiftError> {
    result_row_op(fcinfo, 1, vals, nulls)
}

pub(super) fn return_i64_row_rs(fcinfo: *mut c_void, vals: &[i64]) -> Result<u64, SiftError> {
    let mut dvals = [0u64; 16];
    let nulls = [false; 16];
    for (i, &v) in vals.iter().enumerate() {
        dvals[i] = v as u64;
    }
    result_row_op(fcinfo, 2, &dvals, &nulls)
}

pub(super) fn return_stats_ptrs(
    fcinfo: *mut c_void,
    ptrs: &[*mut i64],
    reset: bool,
) -> Result<u64, SiftError> {
    let mut vals = [0i64; 16];
    for (i, &p) in ptrs.iter().enumerate() {
        vals[i] = unsafe { *p };
        if reset {
            unsafe { *p = 0 };
        }
    }
    return_i64_row_rs(fcinfo, &vals[..ptrs.len()])
}

pub(super) fn f2t_open_index_rs(fcinfo: *mut c_void, lock: u64) -> Result<*mut c_void, SiftError> {
    let a = call_c(9, &[fcinfo], &[lock], &[3])?;
    Ok(a.u[0] as *mut c_void)
}

pub(super) fn f2t_srf_begin_rs(fcinfo: *mut c_void) -> Result<*mut c_void, SiftError> {
    let a = call_c(9, &[fcinfo], &[], &[5])?;
    Ok(a.u[0] as *mut c_void)
}

pub(super) fn f2t_srf_put_rs(
    rsi: *mut c_void,
    vals: &[u64],
    nulls: &[bool],
) -> Result<(), SiftError> {
    let mut a = SiftPdlArgs::default();
    a.i[0] = 6;
    a.p[0] = rsi;
    a.p[1] = vals.as_ptr().cast_mut().cast();
    a.p[2] = nulls.as_ptr().cast_mut().cast();
    leaf_c(9, &mut a)
}

pub(super) fn f2t_find_parts_rs(
    rel: *mut c_void,
    fcinfo: *mut c_void,
    entry: &mut [u8; 192],
) -> Result<(*mut crate::f2_derived_compact_ffi::SiftPartDesc, i32), SiftError> {
    let a = call_c(
        9,
        &[fcinfo, rel, entry.as_mut_ptr().cast()],
        &[],
        &[8, 1, 2],
    )?;
    Ok((a.p[3].cast(), a.i[3] as i32))
}

pub(super) fn read_derived_state(
    relid: u32,
    ledger: &mut SiftDerivedLedger,
    levels_out: &mut i32,
    nleaves_out: &mut i32,
) -> Result<(), SiftError> {
    let index = rel_open_op(2, relid, PDL_ACCESS_SHARE_LOCK, true)?;
    let hg = call_a(6, &[index], &[], &[16, 0])?;
    let guarded = hg.u[0] != 0;
    let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
    let ma = call_a(6, &[index, (&raw mut meta).cast()], &[], &[7])?;
    *levels_out = 0;
    *nleaves_out = 0;
    let ledger_p = ledger as *mut SiftDerivedLedger;
    let lv_p = levels_out as *mut i32;
    let nl_p = nleaves_out as *mut i32;
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    let st = unsafe {
        crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
            if sift_derived_meta_has_dir_rs(meta.compat_flags) {
                let cursor = sift_derived_cursor_open(index, (&raw const meta).cast(), ledger_p);
                *lv_p = (*cursor).shape.levels;
                *nl_p = (*cursor).shape.count[0];
                crate::c_host::sift_host_free(cursor.cast());
            } else {
                sift_derived_ledger_read(index, (&raw const meta).cast(), ledger_p, true);
            }
        })
    };
    let _ = call_a(6, &[index], &[u64::from(guarded)], &[16, 1]);
    let _ = rel_close_op(3, index, PDL_ACCESS_SHARE_LOCK);
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    Ok(())
}

#[repr(C)]
pub(super) struct ListVisitCtx {
    mode: i32,
    rsi: *mut c_void,
    paired: bool,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_test_list_visit_desc(
    rel: *mut c_void,
    part_id: u64,
    desc: *const crate::f2_derived_compact_ffi::SiftPartDesc,
    arg: *mut c_void,
) {
    pg_call(|| {
        let v = unsafe { &*arg.cast::<ListVisitCtx>() };
        let part = unsafe {
            crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(
                rel,
                desc.cast(),
                part_id as u32,
            )
            .cast::<CPart>()
        };
        if v.mode == 0 {
            let sn = call_b(2, &[], &[], &[2, 3])?;
            unsafe {
                sift_rs_test_derived_list_report_part(
                    rel,
                    part,
                    v.rsi,
                    sn.u[0] as *mut c_void,
                    v.paired,
                );
            }
        } else if v.mode == 1 {
            unsafe { sift_rs_test_derived_list_report_cubes(rel, part, v.rsi) };
        } else {
            let mut len = 0u64;
            let data = unsafe {
                crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section(
                    rel,
                    part.cast(),
                    SEC_DERIVED_LIST,
                    &mut len,
                )
            };
            if data.is_null() {
                return Ok(());
            }
            let hdr_sz = size_of::<SiftDerivedListHdr>() as u64;
            let pay_len = len - hdr_sz;
            let mk = call_c(
                9,
                &[unsafe { data.cast::<u8>().add(hdr_sz as usize) }.cast()],
                &[pay_len],
                &[19],
            )?;
            let vals = [unsafe { (*part).hdr.part_gen }, mk.u[1]];
            let nulls = [false, false];
            f2t_srf_put_rs(v.rsi, &vals, &nulls)?;
            pfree_pg(mk.u[1] as *mut c_void)?;
            pfree_pg(data)?;
        }
        Ok(())
    });
}
