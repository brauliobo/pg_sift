use crate::cd::compact::{
    CSiftColDeltaBatch, CSiftColDeltaChain, CSiftColDeltaCompactPlan, CSiftColDeltaHorizon, CSiftColDeltaPageSource,
    sift_rs_col_delta_compact_stream,
};
use crate::cd::dir_cov::{
    sift_rs_cddir_cov_page_append, sift_rs_cddir_cov_page_widen_last, sift_rs_par_cdview_append,
    sift_rs_par_cdview_decode,
};
use crate::cd::dir_cov_pg::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftExtent, sift_rs_col_delta_chain_extents,
};
use crate::cd::dir_io::sift_rs_cddir_read_dir_chain;

use crate::cd::xlog::{
    CSiftColDeltaAnchor, CSiftXlCddirAppend, CSiftXlCddirNewHdr, sift_rs_cddir_xlog_append,
    sift_rs_col_delta_xlog_append,
};
use crate::common::SIFT_PT_COL_DELTA_DIR;
use crate::leaf::cd_fold::{cd_cddir_cov_append_prep, cd_invariant_fail};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftPartTailView, SiftPartitionEntry};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::{page_init, page_seal};

use sift_pg_core::sys::common::CFullTransactionId;
/* =========================================================================
 * 1. Compact, Xlog, Dir-Cov, Dir-IO direct C-ABI exports
 * ========================================================================= */
pub unsafe fn sift_col_delta_compact_stream(
    src: &CSiftColDeltaPageSource,
    gens: &[u64],
    live: &[u64],
    hz: &CSiftColDeltaHorizon,
    fold_limit: u32,
    freeze: bool,
    plan: &mut CSiftColDeltaCompactPlan,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            sift_rs_col_delta_compact_stream(src, gens, live, hz, fold_limit, freeze, plan)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_xlog_append(
    r: *mut c_void,
    b: c_int,
    db: c_int,
    bt: *const CSiftColDeltaBatch,
) {
    unsafe { crate::common::tbl_pg_void(r.cast(), || sift_rs_col_delta_xlog_append(&*r.cast(), b, db, &*bt)) };
}
pub unsafe fn sift_cddir_xlog_append(
    r: *mut c_void,
    bufs: (c_int, c_int),
    rec: *const CSiftXlCddirAppend,
    nh: *const CSiftXlCddirNewHdr,
    e: *const c_void,
    cov_slice: (*const c_void, u32),
) {
    unsafe {
        crate::common::tbl_pg_void(r.cast(), || sift_rs_cddir_xlog_append(r.cast(), bufs, rec, nh, e, cov_slice))
    };
}
pub fn sift_col_delta_sorted_gens(parts: impl Iterator<Item = u64>) -> Vec<u64> {
    let mut gens: Vec<_> = parts.collect();
    gens.sort_unstable();
    gens
}
pub unsafe extern "C" fn sift_partition_check(r: *mut sift_abi::HostRel, e: *const SiftPartitionEntry) {
    unsafe {
        crate::common::tbl_pg_void(r.cast(), || {
            crate::leaf::cd_disk::cdxl_check_try(&*r, &*e.cast())?;
            let rel = sift_pg_base::pg::vacuum::VacuumRel::new(r);
            Ok(crate::leaf::vac::oldest::check_partition_oldest(rel, &*e.cast())?)
        })
    };
}
pub unsafe extern "C" fn sift_col_delta_chain_extents(c: *const CSiftColDeltaChain, n: *mut c_int) -> *mut CSiftExtent {
    unsafe {
        crate::common::tbl_pg_val(ptr::null_mut(), || {
            let extents = sift_rs_col_delta_chain_extents(&*sift_pg_base::pg::mcxt_current(), &*c)?;
            *n = extents.len() as c_int;
            Ok(extents.into_raw().cast())
        })
    }
}
pub unsafe extern "C" fn sift_cddir_chain_entries(
    a: *const CSiftColDeltaAnchor,
    r: *const CSiftColDeltaPageReader,
    e: *mut *mut CSiftColDeltaDirEntry,
    db: *mut *mut u32,
    nd: *mut c_int,
) -> *const c_char {
    unsafe {
        crate::common::tbl_pg_val(ptr::null_mut(), || {
            let res = sift_rs_cddir_read_dir_chain(&*a, &*r, false)?;
            *db = res.dir_blks;
            *nd = res.ndir;
            if res.why.is_null() && !e.is_null() {
                *e = res.entries;
            }
            Ok(res.why)
        })
    }
}
pub unsafe extern "C" fn sift_cddir_chain_entries_cov(
    a: *const CSiftColDeltaAnchor,
    r: *const CSiftColDeltaPageReader,
    e: *mut *mut CSiftColDeltaDirEntry,
    c: *mut *mut CSiftCdCoverage,
    nc: *mut u32,
    comp: *mut bool,
    db: *mut *mut u32,
    nd: *mut c_int,
) -> *const c_char {
    unsafe {
        crate::common::tbl_pg_val(ptr::null_mut(), || {
            let res = sift_rs_cddir_read_dir_chain(&*a, &*r, !c.is_null())?;
            *db = res.dir_blks;
            *nd = res.ndir;
            if !c.is_null() {
                *c = res.cov;
                *nc = res.ncov;
                *comp = res.cov_complete;
            }
            if res.why.is_null() && !e.is_null() {
                *e = res.entries;
            }
            Ok(res.why)
        })
    }
}
pub fn sift_cddir_cov_page_init(page: &mut [u8; sift_abi::SIFT_RS_BLCKSZ], gen_id: u64, pid: u32, next: u32, pb: u32) {
    page_init(page, SIFT_PT_COL_DELTA_DIR, gen_id, pid);
    sift_table_f2::col_delta::disk::init_v2_dir_page_payload(page, next, pb, pid);
    page_seal(page);
}
pub fn sift_cddir_cov_page_append(
    page: &mut [u8; sift_abi::SIFT_RS_BLCKSZ],
    ents: &[CSiftColDeltaDirEntry],
    cov: &[CSiftCdCoverage],
    ep: u32,
    xids: (CFullTransactionId, CFullTransactionId),
) {
    let (lo, hi) = xids;
    cd_cddir_cov_append_prep(page, ents, cov.len() as u32, ep);
    if !sift_rs_cddir_cov_page_append(page, ents, cov, lo.value, hi.value) {
        unsafe { cd_invariant_fail(c"CDDIR v2 append overflowed page") };
    }
    page_seal(page);
}
pub unsafe fn sift_cddir_cov_page_widen_last(page: &mut [u8; sift_abi::SIFT_RS_BLCKSZ], batch: &[u8]) {
    if batch.is_empty() {
        return;
    }
    if !sift_rs_cddir_cov_page_widen_last(page, batch) {
        unsafe { cd_invariant_fail(c"CDDIR v2 widen_last overflowed page") };
    }
    page_seal(page);
}
pub unsafe extern "C" fn sift_rs_cdview_append(
    s: *mut sift_abi::ffi::CStringInfoData,
    tv: *const SiftPartTailView,
    off: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let append = || {
            let mut at = 0;
            if let Some(tail) = tv.cast::<crate::types::CSiftPartTailView>().as_ref() {
                at = sift_rs_par_cdview_append(
                    s.cast(),
                    tail.cd_entries.cast(),
                    tail.ncd_entries,
                    tail.cd_cov.cast(),
                    tail.ncd_cov,
                    tail.cd_cov_complete,
                )?;
            }
            sift_pg_base::guard::write_opt(off, at);
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, append)
    }
}
pub unsafe fn sift_par_cdview_attach(base: *const u8, off: u32, tv: *mut c_void) {
    if base.is_null() {
        return;
    }
    unsafe {
        match sift_rs_par_cdview_decode(base.cast(), off) {
            Err(_) => cd_invariant_fail(c"parallel CDDIR view has invalid magic"),
            Ok(Some(v)) => {
                let tail = &mut *tv.cast::<crate::types::CSiftPartTailView>();
                tail.cd_entries = v.entries.cast_mut().cast();
                tail.ncd_entries = v.nentries;
                tail.cd_cov = v.cov.cast_mut().cast();
                tail.ncd_cov = v.ncov;
                tail.cd_cov_complete = v.cov_complete;
                crate::leaf::cd_test_cddir_dsm_hit();
            }
            Ok(None) => {}
        }
    }
}
