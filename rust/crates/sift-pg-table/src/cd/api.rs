use crate::cd::compact::{
    CSiftColDeltaBatch, CSiftColDeltaChain, CSiftColDeltaCompactPlan, CSiftColDeltaHorizon,
    CSiftColDeltaPageSource, CSiftColDeltaRemap, SiftColDeltaCarryRs,
    SiftRsColDeltaCompactStreamArgs, sift_col_delta_carry_begin, sift_rs_col_delta_carry_end,
    sift_rs_col_delta_carry_feed, sift_rs_col_delta_compact_stream,
};
use crate::cd::dir_cov::{
    SiftRsParCdviewDecodeArgs, sift_cddir_cov_page_room, sift_rs_cddir_cov_page_append,
    sift_rs_cddir_cov_page_widen_last, sift_rs_par_cdview_append, sift_rs_par_cdview_decode,
};
use crate::cd::dir_cov_pg::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune,
    CSiftExtent, SiftRsCddirReadEntriesCovArgs, sift_cddir_page_is_v2, sift_rs_cddir_read_entries,
    sift_rs_cddir_read_entries_cov, sift_rs_col_delta_chain_extents,
};
use crate::cd::dir_io::{
    SiftRsCddirCovPromoteEntriesArgs, SiftRsCddirReadDirChainArgs,
    sift_rs_cddir_cov_promote_entries, sift_rs_cddir_read_dir_chain,
    sift_rs_col_delta_disk_append_in_place,
};
use crate::cd::disk::sift_rs_cddir_cov_page_init_payload;
use crate::cd::maint::sift_rs_cddir_chain_read_full;
use crate::cd::xlog::{
    CSiftColDeltaAnchor, CSiftXlCddirAppend, CSiftXlCddirNewHdr, SiftRsCddirXlogAppendArgs,
    sift_rs_cddir_xlog_append, sift_rs_cddir_xlog_append_redo, sift_rs_col_delta_append_redo,
    sift_rs_col_delta_sorted_gens, sift_rs_col_delta_xlog_append,
};
use crate::common::rs_out;
use crate::leaf::cd_fold::{
    CdCovFormatPageGenArgs, cd_cddir_cov_append_prep, cd_cov_format_page_gen, cd_invariant_fail,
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
#[derive(Debug)]
pub struct SiftColDeltaCompactStreamArgs<'a0> {
    pub fold_limit: u32,
    pub plan: &'a0 mut CSiftColDeltaCompactPlan,
}
pub unsafe fn sift_col_delta_compact_stream(
    src: &CSiftColDeltaPageSource,
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: &CSiftColDeltaHorizon,
    SiftColDeltaCompactStreamArgs { fold_limit, plan }: SiftColDeltaCompactStreamArgs<'_>,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            sift_rs_col_delta_compact_stream(SiftRsColDeltaCompactStreamArgs {
                src,
                gens,
                ngens,
                live,
                nlive,
                hz,
                fold_limit,
                freeze: false,
                plan,
            })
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
            sift_rs_col_delta_compact_stream(SiftRsColDeltaCompactStreamArgs {
                src,
                gens: ptr::null(),
                ngens: 0,
                live,
                nlive,
                hz,
                fold_limit: u32::MAX,
                freeze: true,
                plan: &mut *plan,
            })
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
#[derive(Debug)]
pub struct SiftCddirXlogAppendArgs {
    pub r: *mut c_void,
    pub db: c_int,
    pub tb: c_int,
    pub rec: *const CSiftXlCddirAppend,
    pub nh: *const CSiftXlCddirNewHdr,
    pub e: *const c_void,
    pub c: *const c_void,
    pub nc: u32,
}
pub unsafe fn sift_cddir_xlog_append(
    SiftCddirXlogAppendArgs {
        r,
        db,
        tb,
        rec,
        nh,
        e,
        c,
        nc,
    }: SiftCddirXlogAppendArgs,
) {
    unsafe {
        crate::common::tbl_pg_void(r.cast(), || {
            sift_rs_cddir_xlog_append(SiftRsCddirXlogAppendArgs {
                rel: r.cast(),
                dbuf: db,
                tbuf: tb,
                rec,
                newhdr: nh,
                ents: e,
                cov: c,
                ncov: nc,
            })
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
            sift_rs_cddir_read_entries_cov(SiftRsCddirReadEntriesCovArgs {
                ent: e,
                n,
                cov: c,
                ncov: nc,
                reader: r,
                prune: p,
                out: o,
                why_out: why,
                err: eb,
            })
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
#[derive(Debug)]
pub struct SiftCddirCovPromoteEntriesArgs<'a0, 'a1, 'a2> {
    pub h: u32,
    pub n: c_int,
    pub r: &'a0 CSiftColDeltaPageReader,
    pub e: *mut CSiftColDeltaDirEntry,
    pub c: &'a1 mut *mut CSiftCdCoverage,
    pub nc: &'a2 mut u32,
    pub lo: *mut CFullTransactionId,
    pub hi: *mut CFullTransactionId,
}
pub unsafe fn sift_cddir_cov_promote_entries(
    SiftCddirCovPromoteEntriesArgs {
        h,
        n,
        r,
        e,
        c,
        nc,
        lo,
        hi,
    }: SiftCddirCovPromoteEntriesArgs<'_, '_, '_>,
) -> *const c_char {
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), ptr::null(), |why| {
            sift_rs_cddir_cov_promote_entries(SiftRsCddirCovPromoteEntriesArgs {
                head: h,
                n,
                reader: r,
                entries: e,
                cov_out: c,
                ncov_out: nc,
                min_xid: lo.cast::<u64>(),
                max_xid: hi.cast::<u64>(),
                why_out: why,
            })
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
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_cddir_read_dir_chain(
                    a,
                    r,
                    0,
                    db,
                    nd,
                    true,
                    SiftRsCddirReadDirChainArgs::new(
                        e,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        why,
                    ),
                )
            })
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
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_cddir_read_dir_chain(
                    a,
                    r,
                    0,
                    db,
                    nd,
                    true,
                    SiftRsCddirReadDirChainArgs::new(e, c, nc, comp, why),
                )
            })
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
#[derive(Debug)]
pub struct SiftCddirCovPageAppendArgs {
    pub page: *mut c_char,
    pub ents: *const CSiftColDeltaDirEntry,
    pub n: c_int,
    pub cov: *const CSiftCdCoverage,
    pub ncov: u32,
    pub ep: u32,
    pub lo: CFullTransactionId,
    pub hi: CFullTransactionId,
}
pub unsafe fn sift_cddir_cov_page_append(
    SiftCddirCovPageAppendArgs {
        page,
        ents,
        n,
        cov,
        ncov,
        ep,
        lo,
        hi,
    }: SiftCddirCovPageAppendArgs,
) {
    unsafe {
        let _ = sift_cddir_cov_page_room;
        cd_cddir_cov_append_prep(page, ents, n, ncov, ep);
        if !sift_rs_cddir_cov_page_append(page, ents, n, cov, ncov, lo.value, hi.value) {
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
    let (mut e, mut c, mut ne, mut nc) = (ptr::null(), ptr::null(), 0, 0);
    let (mut mg, mut comp) = (0, false);
    unsafe {
        if !sift_rs_par_cdview_decode(SiftRsParCdviewDecodeArgs {
            base: base.cast(),
            off,
            entries_out: &mut e,
            nentries_out: &mut ne,
            cov_out: &mut c,
            ncov_out: &mut nc,
            cov_complete_out: &mut comp,
            magic_out: &mut mg,
        }) {
            cd_invariant_fail(c"parallel CDDIR view has invalid magic".as_ptr());
        }
        cd_par_cdview_attach_set(tv.cast(), e, ne, c, nc, comp);
    }
}
#[derive(Debug)]
pub struct SiftCddirCovFormatPageGenArgs {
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
    SiftCddirCovFormatPageGenArgs {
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
    }: SiftCddirCovFormatPageGenArgs,
) {
    unsafe {
        cd_cov_format_page_gen(CdCovFormatPageGenArgs {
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
