//! Pure-Rust port of all 4 `SIFT_TESTING` SQL test files:
//! `f2_derived_pg_test.c`, `f2_lookup_pg_test.c`, `f2_preagg_pg_stats_test.c`,
//! and `f2_preagg_pg_test.c` (compiled only under `#[cfg(feature = "testing")]`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use crate::f2::preagg::derived::abi::SiftDerivedLedger;
use crate::f2::preagg::derived_ledger_api::dir::sift_derived_cursor_open;
use crate::f2::preagg::derived_ledger_api::epochs::{
    sift_derived_ledger_read, sift_derived_ledger_write,
};

use crate::f2::preagg::api::abi::{CColMetaPageData, CPart};
use crate::f2::preagg::api::test_oracle::{
    sift_rs_test_preagg_check_part, sift_rs_test_preagg_excl_part, sift_rs_test_preagg_index_part,
};
use crate::f2::preagg::api::test_stats::{
    sift_rs_test_derived_granule_coverage, sift_rs_test_derived_list_report_cubes,
    sift_rs_test_derived_list_report_part, sift_rs_test_f2_order_scan,
    sift_rs_test_f2_part_digest_one, sift_rs_test_f2_preagg_run, sift_rs_test_f2_tstride_verify,
    sift_rs_test_preagg_contrib_tree_state, sift_rs_test_preagg_soa_info,
    sift_rs_test_preagg_storage_breakdown,
};
use crate::f2::preagg::lookup::deps::SiftDerivedListHdr;
use crate::f2::preagg::sift_preagg_refresh_stats;
use crate::preagg::pdl::derived_bind::sift_am_oid_is_derived;
use crate::preagg::pdl::*;

mod cases;
mod dispatch;
pub use crate::preagg::pdl::test_sql::cases::*;
use crate::preagg::pdl::test_sql::dispatch::*;

pub(super) use crate::f2::consts::SEC_DERIVED_LIST;
pub(super) use crate::f2::preagg::common::{SIFT_DERIVED_CONTRIB_GEN_BASE, SIFT_PAG_NBINS};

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

pub(super) use crate::shared::CSiftCompactGroup as CCompactGroup;
pub(super) use crate::shared::CSiftCompactResult as CCompactResult;

pub(super) fn fc_args(fcinfo: *mut sift_abi::HostCallInfo) -> (usize, [u64; 8], [bool; 8]) {
    let mut o = [0u64; 17];
    sift_pdl_arguments(fcinfo.cast(), o.as_mut_ptr().cast());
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
    let a = sift_pdl_pg_test_text(-1, cs.as_ptr().cast_mut().cast())?;
    Ok(a)
}

pub(super) fn result_row_op(
    fcinfo: *mut sift_abi::HostCallInfo,
    op: i64,
    vals: &[u64],
    nulls: &[bool],
) -> Result<u64, SiftError> {
    let ps = [
        fcinfo,
        vals.as_ptr().cast_mut().cast(),
        nulls.as_ptr().cast_mut().cast(),
    ];
    if op == 1 {
        let a = sift_pdl_pg_result_row(ps[0].cast(), ps[1].cast(), ps[2].cast())?;
        Ok(a)
    } else {
        let a = sift_pdl_pg_tuple_result(ps[0].cast(), ps[1].cast(), ps[2].cast())?;
        Ok(a)
    }
}

pub(super) fn result_row(
    fcinfo: *mut sift_abi::HostCallInfo,
    vals: &[u64],
    nulls: &[bool],
) -> Result<u64, SiftError> {
    result_row_op(fcinfo, 1, vals, nulls)
}

pub(super) fn return_i64_row_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    vals: &[i64],
) -> Result<u64, SiftError> {
    let mut dvals = [0u64; 16];
    let nulls = [false; 16];
    for (i, &v) in vals.iter().enumerate() {
        dvals[i] = v as u64;
    }
    result_row_op(fcinfo, 2, &dvals, &nulls)
}

pub(super) fn return_stats_ptrs(
    fcinfo: *mut sift_abi::HostCallInfo,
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

pub(super) fn f2t_open_index_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    lock: u64,
) -> Result<*mut c_void, SiftError> {
    let a = sift_pdl_pg_f2t_open_index(fcinfo.cast(), lock)?;
    Ok(a as *mut c_void)
}

pub(super) fn f2t_srf_begin_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<*mut c_void, SiftError> {
    let a = sift_pdl_pg_f2t_srf_begin(fcinfo.cast())?;
    Ok(a as *mut c_void)
}

pub(super) fn f2t_srf_put_rs(
    rsi: *mut c_void,
    vals: &[u64],
    nulls: &[bool],
) -> Result<(), SiftError> {
    sift_pdl_pg_f2t_srf_put(
        rsi,
        vals.as_ptr().cast_mut().cast(),
        nulls.as_ptr().cast_mut().cast(),
    )
}

pub(super) fn f2t_find_parts_rs(
    rel: *mut sift_abi::HostRel,
    fcinfo: *mut sift_abi::HostCallInfo,
    entry: &mut [u8; 192],
) -> Result<(*mut crate::shared::SiftPartDesc, i32), SiftError> {
    let a = sift_pdl_pg_f2t_find_parts(1, 2, fcinfo.cast(), rel.cast(), entry.as_mut_ptr().cast())?;
    Ok((a.1.cast(), a.0 as i32))
}

pub(super) fn read_derived_state(
    relid: u32,
    ledger: &mut SiftDerivedLedger,
    levels_out: &mut i32,
    nleaves_out: &mut i32,
) -> Result<(), SiftError> {
    let index = sift_pdl_pg_index_open(u64::from(relid), PDL_ACCESS_SHARE_LOCK, u64::from(true))?;
    let hg = sift_pdl_pg_horizon_read_guard(index)?;
    let guarded = hg != 0;
    let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
    sift_pdl_pg_col_meta_read(index, (&raw mut meta).cast())?;
    *levels_out = 0;
    *nleaves_out = 0;
    let ledger_p = ledger as *mut SiftDerivedLedger;
    let lv_p = levels_out as *mut i32;
    let nl_p = nleaves_out as *mut i32;
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    let st = unsafe {
        sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
            if sift_derived_meta_has_dir_rs(meta.compat_flags) {
                let cursor =
                    sift_derived_cursor_open(index.cast(), (&raw const meta).cast(), ledger_p);
                *lv_p = (*cursor).shape.levels;
                *nl_p = (*cursor).shape.count[0];
                crate::c::sift_host_free(cursor);
            } else {
                sift_derived_ledger_read(index.cast(), (&raw const meta).cast(), ledger_p, true);
            }
        })
    };
    let _ = sift_pdl_pg_horizon_read_unguard(index, u64::from(guarded));
    let _ = sift_pdl_pg_index_close(index, PDL_ACCESS_SHARE_LOCK);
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
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    desc: *const crate::shared::SiftPartDesc,
    arg: *mut c_void,
) {
    pg_call(|| {
        let v = unsafe { &*arg.cast::<ListVisitCtx>() };
        let part = unsafe {
            crate::host::sift_part_open_desc(rel, desc.cast(), part_id as u32).cast::<CPart>()
        };
        if v.mode == 0 {
            let sn = sift_pdl_pg_get_active_snapshot()?;
            unsafe { sift_rs_test_derived_list_report_part(rel, part, v.rsi, sn, v.paired) };
        } else if v.mode == 1 {
            unsafe { sift_rs_test_derived_list_report_cubes(rel, part, v.rsi) };
        } else {
            let mut len = 0u64;
            let data = unsafe {
                crate::host::sift_part_read_section(rel, part.cast(), SEC_DERIVED_LIST, &mut len)
            };
            if data.is_null() {
                return Ok(());
            }
            let hdr_sz = size_of::<SiftDerivedListHdr>() as u64;
            let pay_len = len - hdr_sz;
            let mk = sift_pdl_pg_palloc(
                unsafe { data.cast::<u8>().add(hdr_sz as usize) }.cast(),
                pay_len,
            )?;
            let vals = [unsafe { (*part).hdr.part_gen }, mk];
            let nulls = [false, false];
            f2t_srf_put_rs(v.rsi, &vals, &nulls)?;
            pfree_pg(mk as *mut c_void)?;
            pfree_pg(data)?;
        }
        Ok(())
    });
}
