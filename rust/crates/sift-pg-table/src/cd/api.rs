use crate::cd::compact::{
    CSiftColDeltaBatch, CSiftColDeltaChain, CSiftColDeltaCompactPlan, CSiftColDeltaHorizon,
    CSiftColDeltaPageSource, CSiftColDeltaRemap, SiftColDeltaCarryRs, sift_col_delta_carry_begin,
    sift_rs_col_delta_carry_end, sift_rs_col_delta_carry_feed, sift_rs_col_delta_compact_stream,
};
use crate::cd::dir_cov::{
    sift_cddir_cov_page_room, sift_rs_cddir_cov_page_append, sift_rs_cddir_cov_page_widen_last,
    sift_rs_par_cdview_append, sift_rs_par_cdview_decode,
};
use crate::cd::dir_cov_pg::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune,
    CSiftExtent, sift_cddir_page_is_v2, sift_rs_cddir_read_entries, sift_rs_cddir_read_entries_cov,
    sift_rs_col_delta_chain_extents,
};
use crate::cd::dir_io::{
    sift_rs_cddir_cov_promote_entries, sift_rs_cddir_read_dir_chain,
    sift_rs_col_delta_disk_append_in_place,
};
use crate::cd::disk::sift_rs_cddir_cov_page_init_payload;
use crate::cd::maint::sift_rs_cddir_chain_read_full;
use crate::cd::xlog::{
    CSiftColDeltaAnchor, CSiftXlCddirAppend, CSiftXlCddirNewHdr, sift_rs_cddir_xlog_append,
    sift_rs_cddir_xlog_append_redo, sift_rs_col_delta_append_redo, sift_rs_col_delta_sorted_gens,
    sift_rs_col_delta_xlog_append,
};
use crate::common::rs_out;
use crate::leaf::cd_fold::{
    CdCovPageGenSpec, cd_cddir_cov_append_prep, cd_cov_format_page_gen, cd_invariant_fail,
    cd_page_init_seal, cd_par_cdview_attach_set, cd_par_cdview_read,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftPartTailView, SiftPartitionEntry};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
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
    plan: &mut CSiftColDeltaCompactPlan,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            sift_rs_col_delta_compact_stream(src, gens, live, hz, fold_limit, false, plan)
        });
    }
}
pub unsafe fn sift_col_delta_freeze_plan(
    src: &CSiftColDeltaPageSource,
    live: *const u64,
    nlive: c_int,
    hz: &CSiftColDeltaHorizon,
    plan: *mut CSiftColDeltaCompactPlan,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            sift_rs_col_delta_compact_stream(
                src,
                &[],
                opt_slice(live, nlive.max(0) as usize),
                hz,
                u32::MAX,
                true,
                &mut *plan,
            )
        });
    }
}
pub unsafe fn sift_col_delta_carry_feed(
    c: *mut SiftColDeltaCarryRs,
    p: &CSiftColDeltaCompactPlan,
    s: &CSiftColDeltaPageSource,
    next: CFullTransactionId,
    rm: *const CSiftColDeltaRemap,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            sift_rs_col_delta_carry_feed(&mut *c, p, s, next.value, rm)
        });
    }
}
pub unsafe fn sift_col_delta_carry_end(c: *mut SiftColDeltaCarryRs) {
    unsafe { crate::common::tbl_pg_void(ptr::null_mut(), || sift_rs_col_delta_carry_end(c)) };
}
pub unsafe fn sift_col_delta_compact_carry(
    p: &CSiftColDeltaCompactPlan,
    s: &CSiftColDeltaPageSource,
    next: CFullTransactionId,
    rm: *const CSiftColDeltaRemap,
    emit: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    ctx: *mut c_void,
) {
    unsafe {
        let c = sift_col_delta_carry_begin(emit, ctx);
        sift_col_delta_carry_feed(c, p, s, next, rm);
        sift_col_delta_carry_end(c);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_xlog_append(
    r: *mut c_void,
    b: c_int,
    db: c_int,
    bt: *const CSiftColDeltaBatch,
) {
    unsafe {
        crate::common::tbl_pg_void(r.cast(), || {
            sift_rs_col_delta_xlog_append(r.cast(), b, db, bt)
        })
    };
}
pub unsafe extern "C" fn sift_col_delta_append_redo(r: *mut sift_abi::handles::XLogReaderState) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || sift_rs_col_delta_append_redo(r.cast()))
    };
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
        crate::common::tbl_pg_void(r.cast(), || {
            sift_rs_cddir_xlog_append(r.cast(), bufs, rec, nh, e, cov_slice)
        })
    };
}
pub unsafe extern "C" fn sift_cddir_xlog_append_redo(r: *mut sift_abi::handles::XLogReaderState) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || sift_rs_cddir_xlog_append_redo(r.cast()))
    };
}
pub unsafe fn sift_col_delta_sorted_gens(p: *const c_void, n: c_int) -> *mut u64 {
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), ptr::null_mut(), |o| {
            sift_rs_col_delta_sorted_gens(p, n, o)
        })
    }
}
pub unsafe extern "C" fn sift_col_delta_check(
    r: *mut sift_abi::HostRel,
    e: *const SiftPartitionEntry,
) {
    unsafe {
        crate::common::tbl_pg_void(r.cast(), || {
            crate::leaf::cd_disk::cdxl_check_try(r, e.cast())
        })
    };
}
pub unsafe fn sift_cddir_read_entries(
    e: *const CSiftColDeltaDirEntry,
    n: c_int,
    r: *const CSiftColDeltaPageReader,
    p: *const CSiftColDeltaPrune,
    o: *mut CSiftColDeltaChain,
) -> *const c_char {
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_cddir_read_entries(e, n, r, p, o, why, eb)
        })
    }
}
pub unsafe fn sift_cddir_read_entries_cov(
    e: *const CSiftColDeltaDirEntry,
    n: c_int,
    c: *const CSiftCdCoverage,
    nc: u32,
    r: *const CSiftColDeltaPageReader,
    p: *const CSiftColDeltaPrune,
    o: *mut CSiftColDeltaChain,
) -> *const c_char {
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_cddir_read_entries_cov((e, n), (c, nc), r, p, o, why, eb)
        })
    }
}
pub unsafe extern "C" fn sift_col_delta_chain_extents(
    c: *const CSiftColDeltaChain,
    n: *mut c_int,
) -> *mut CSiftExtent {
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), ptr::null_mut(), |o| {
            sift_rs_col_delta_chain_extents(&*c, n, o)
        })
    }
}
pub unsafe fn sift_cddir_cov_promote_entries(
    h: u32,
    n: c_int,
    r: &CSiftColDeltaPageReader,
    e: *mut CSiftColDeltaDirEntry,
    cov_out: (&mut *mut CSiftCdCoverage, &mut u32),
    xid_bounds: (*mut CFullTransactionId, *mut CFullTransactionId),
) -> *const c_char {
    unsafe {
        crate::common::tbl_pg_val(ptr::null_mut(), || {
            let (cov, ncov, why) = sift_rs_cddir_cov_promote_entries(
                h,
                n,
                r,
                e,
                (xid_bounds.0.cast::<u64>(), xid_bounds.1.cast::<u64>()),
            )?;
            *cov_out.0 = cov;
            *cov_out.1 = ncov;
            Ok(why)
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
            let res = sift_rs_cddir_read_dir_chain(a, r, 0, true, false)?;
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
            let res = sift_rs_cddir_read_dir_chain(a, r, 0, true, !c.is_null())?;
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
pub unsafe extern "C" fn sift_cddir_chain_read(
    a: *const CSiftColDeltaAnchor,
    r: *const CSiftColDeltaPageReader,
    p: *const CSiftColDeltaPrune,
    o: *mut CSiftColDeltaChain,
) -> *const c_char {
    unsafe {
        pg_global::result_out(ptr::null(), |why| {
            sift_rs_cddir_chain_read_full(a, r, p, o, why)
        })
    }
}
pub unsafe fn sift_col_delta_disk_append_in_place(
    d: *mut c_void,
    a: *const CSiftColDeltaAnchor,
    b: *mut CSiftColDeltaBatch,
    next: CFullTransactionId,
) -> bool {
    unsafe {
        let rel = *(d.cast::<*mut c_void>());
        crate::common::tbl_pg_out(rel.cast(), false, |ok| {
            sift_rs_col_delta_disk_append_in_place(d, a, b, next.value, ok)
        })
    }
}
pub unsafe fn sift_cddir_cov_page_init(
    page: *mut c_char,
    gen_id: u64,
    pid: u32,
    next: u32,
    pb: u32,
) {
    unsafe {
        cd_page_init_seal(page, gen_id, pid, false);
        sift_rs_cddir_cov_page_init_payload(page, next, pb, pid);
        cd_page_init_seal(page, 0, 0, true);
    }
}
pub unsafe fn sift_cddir_cov_page_append(
    page: *mut c_char,
    ents: &[CSiftColDeltaDirEntry],
    cov: &[CSiftCdCoverage],
    ep: u32,
    xids: (CFullTransactionId, CFullTransactionId),
) {
    let (lo, hi) = xids;
    unsafe {
        let _ = sift_cddir_cov_page_room;
        cd_cddir_cov_append_prep(
            page,
            ents.as_ptr(),
            ents.len() as c_int,
            cov.len() as u32,
            ep,
        );
        if !sift_rs_cddir_cov_page_append(
            page,
            ents.as_ptr(),
            ents.len() as c_int,
            cov.as_ptr(),
            cov.len() as u32,
            lo.value,
            hi.value,
        ) {
            cd_invariant_fail(c"CDDIR v2 append overflowed page".as_ptr());
        }
        cd_page_init_seal(page, 0, 0, true);
    }
}
pub unsafe fn sift_cddir_cov_page_widen_last(p: *mut c_char, b: *const CSiftColDeltaBatch) {
    unsafe {
        if !sift_cddir_page_is_v2(p) || (*b).nbytes == 0 {
            return;
        }
        if !sift_rs_cddir_cov_page_widen_last(p, opt_slice((*b).bytes, (*b).nbytes as usize)) {
            cd_invariant_fail(c"CDDIR v2 widen_last overflowed page".as_ptr());
        }
        cd_page_init_seal(p, 0, 0, true);
    }
}
pub unsafe extern "C" fn sift_par_cdview_append(
    s: *mut sift_abi::ffi::CStringInfoData,
    tv: *const SiftPartTailView,
) -> u32 {
    if tv.is_null() {
        return 0;
    }
    let (mut e, mut ne, mut c, mut nc) = (ptr::null(), 0, ptr::null(), 0);
    let mut comp = false;
    unsafe {
        cd_par_cdview_read(tv.cast(), &mut e, &mut ne, &mut c, &mut nc, &mut comp);
        if ne <= 0 || e.is_null() {
            return 0;
        }
        sift_rs_par_cdview_append(s.cast(), e, ne, c, nc, comp)
    }
}
pub unsafe fn sift_par_cdview_attach(base: *const u8, off: u32, tv: *mut c_void) {
    if base.is_null() {
        return;
    }
    unsafe {
        match sift_rs_par_cdview_decode(base.cast(), off) {
            Err(_) => cd_invariant_fail(c"parallel CDDIR view has invalid magic".as_ptr()),
            Ok(Some(v)) => {
                cd_par_cdview_attach_set(
                    tv.cast(),
                    v.entries,
                    v.nentries,
                    v.cov,
                    v.ncov,
                    v.cov_complete,
                );
            }
            Ok(None) => {}
        }
    }
}
#[derive(Debug)]
pub struct CddirCovPageGenSpec {
    pub rel: *mut sift_abi::HostRel,
    pub blk: u32,
    pub gen_id: u64,
    pub pid: u32,
    pub next: u32,
    pub pb: u32,
    pub pfx: u32,
    pub f: *const CSiftColDeltaDirEntry,
    pub nf: c_int,
    pub c: *const CSiftCdCoverage,
    pub nc: u32,
    pub lo: CFullTransactionId,
    pub hi: CFullTransactionId,
}
pub unsafe fn sift_cddir_cov_format_page_gen(
    CddirCovPageGenSpec {
        rel,
        blk,
        gen_id,
        pid,
        next,
        pb,
        pfx,
        f,
        nf,
        c,
        nc,
        lo,
        hi,
    }: CddirCovPageGenSpec,
) {
    unsafe {
        cd_cov_format_page_gen(CdCovPageGenSpec {
            rel,
            blk,
            gen_id,
            pid,
            next,
            pb,
            pfx,
            f,
            nf,
            c,
            nc,
            lo,
            hi,
        })
    };
}
