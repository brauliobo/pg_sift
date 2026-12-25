//! Direct C-ABI entrypoints for `col_delta` compact, xlog, dir_cov, and dir_io
//! (replaces `src/table/f2/col_delta/dir_pg.c` `SIFT_RS_CALL` wrappers).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::flip4_table_f2::cd_dir_cov::{
    sift_cddir_cov_page_room, sift_rs_cddir_cov_can_widen_last, sift_rs_cddir_cov_page_append,
    sift_rs_cddir_cov_page_widen_last, sift_rs_par_cdview_append, sift_rs_par_cdview_decode,
};
use crate::flip4_table_f2::cd_disk_ffi::sift_rs_cddir_cov_page_init_payload;
use crate::flip4_table_f2::cd_maint_ffi::sift_rs_cddir_chain_read_full;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_tbl2_ffi::cd_compact::{
    CSiftColDeltaBatch, CSiftColDeltaChain, CSiftColDeltaCompactPlan, CSiftColDeltaHorizon,
    CSiftColDeltaPageSource, CSiftColDeltaRemap, SiftColDeltaCarryRs, sift_col_delta_carry_begin,
    sift_rs_col_delta_carry_end, sift_rs_col_delta_carry_feed, sift_rs_col_delta_compact_plan,
    sift_rs_col_delta_compact_stream,
};
use crate::r3_tbl2_ffi::cd_dir_cov::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune,
    CSiftExtent, sift_cddir_page_is_v2, sift_rs_cddir_read_entries, sift_rs_cddir_read_entries_cov,
    sift_rs_cddir_read_selected, sift_rs_col_delta_chain_extents,
};
use crate::r3_tbl2_ffi::cd_dir_io::{
    sift_rs_cddir_chain_walk, sift_rs_cddir_cov_batches_extract, sift_rs_cddir_cov_chunk_take,
    sift_rs_cddir_cov_promote_entries, sift_rs_cddir_read_dir_chain,
    sift_rs_col_delta_disk_append_in_place,
};
use crate::r3_tbl2_ffi::cd_xlog::{
    CSiftColDeltaAnchor, CSiftXlCddirAppend, CSiftXlCddirNewHdr, sift_rs_cddir_xlog_append,
    sift_rs_cddir_xlog_append_redo, sift_rs_col_delta_append_redo, sift_rs_col_delta_check,
    sift_rs_col_delta_sorted_gens, sift_rs_col_delta_xlog_append,
};
use crate::r3_tbl2_ffi::{rs_out, rs_void};

use crate::r3_tbl2_ffi::pg_leaf::cd_fold::{
    cd_cddir_cov_append_prep as sift_pg_cd_cddir_cov_append_prep,
    cd_cov_format_page_gen as sift_pg_cd_cov_format_page_gen,
    cd_invariant_fail as sift_pg_cd_invariant_fail, cd_page_init_seal as sift_pg_cd_page_init_seal,
    cd_par_cdview_attach_set as sift_pg_cd_par_cdview_attach_set,
    cd_par_cdview_read as sift_pg_cd_par_cdview_read,
};

/* =========================================================================
 * 1. Compact, Xlog, Dir-Cov, Dir-IO direct C-ABI exports
 * ========================================================================= */

/// # Safety
/// Pointers must match `sift_col_delta_compact_stream` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_compact_stream(
    src: *const CSiftColDeltaPageSource,
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: *const CSiftColDeltaHorizon,
    fold_limit: u32,
    plan: *mut CSiftColDeltaCompactPlan,
) {
    // SAFETY: delegates via `rs_void` to `sift_rs_col_delta_compact_stream`.
    unsafe {
        rs_void(ptr::null_mut(), |eb| {
            sift_rs_col_delta_compact_stream(
                src, gens, ngens, live, nlive, hz, fold_limit, false, plan, eb,
            )
        });
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_freeze_plan` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_freeze_plan(
    src: *const CSiftColDeltaPageSource,
    live: *const u64,
    nlive: c_int,
    hz: *const CSiftColDeltaHorizon,
    plan: *mut CSiftColDeltaCompactPlan,
) {
    // SAFETY: delegates via `rs_void` to `sift_rs_col_delta_compact_stream`.
    unsafe {
        rs_void(ptr::null_mut(), |eb| {
            sift_rs_col_delta_compact_stream(
                src,
                ptr::null(),
                0,
                live,
                nlive,
                hz,
                u32::MAX,
                true,
                plan,
                eb,
            )
        });
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_compact_plan` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_compact_plan(
    chain: *const CSiftColDeltaChain,
    gens: *const u64,
    ngens: c_int,
    live: *const u64,
    nlive: c_int,
    hz: *const CSiftColDeltaHorizon,
    fold_limit: u32,
    plan: *mut CSiftColDeltaCompactPlan,
) {
    // SAFETY: delegates via `rs_void` to `sift_rs_col_delta_compact_plan`.
    unsafe {
        rs_void(ptr::null_mut(), |eb| {
            sift_rs_col_delta_compact_plan(
                chain, gens, ngens, live, nlive, hz, fold_limit, plan, eb,
            )
        });
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_carry_feed` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_carry_feed(
    c: *mut SiftColDeltaCarryRs,
    p: *const CSiftColDeltaCompactPlan,
    s: *const CSiftColDeltaPageSource,
    next: CFullTransactionId,
    rm: *const CSiftColDeltaRemap,
) {
    // SAFETY: delegates via `rs_void` to `sift_rs_col_delta_carry_feed`.
    unsafe {
        rs_void(ptr::null_mut(), |eb| {
            sift_rs_col_delta_carry_feed(c, p, s, next.value, rm, eb)
        });
    }
}

/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_carry_end(c: *mut SiftColDeltaCarryRs) {
    // SAFETY: delegates via `rs_void` to `sift_rs_col_delta_carry_end`.
    unsafe { rs_void(ptr::null_mut(), |eb| sift_rs_col_delta_carry_end(c, eb)) };
}

/// # Safety
/// Pointers must match `sift_col_delta_compact_carry` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_compact_carry(
    p: *const CSiftColDeltaCompactPlan,
    s: *const CSiftColDeltaPageSource,
    next: CFullTransactionId,
    rm: *const CSiftColDeltaRemap,
    emit: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    ctx: *mut c_void,
) {
    // SAFETY: creates carry, feeds source, and finishes carry.
    unsafe {
        let c = sift_col_delta_carry_begin(emit, ctx);
        sift_col_delta_carry_feed(c, p, s, next, rm);
        sift_col_delta_carry_end(c);
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_xlog_append` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_xlog_append(
    r: *mut c_void,
    b: c_int,
    db: c_int,
    bt: *const CSiftColDeltaBatch,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(r, |eb| sift_rs_col_delta_xlog_append(r, b, db, bt, eb)) };
}

/// # Safety
/// `r` must be a valid `XLogReaderState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_append_redo(r: *mut c_void) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(ptr::null_mut(), |eb| sift_rs_col_delta_append_redo(r, eb)) };
}

/// # Safety
/// Pointers must match `sift_cddir_xlog_append` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cddir_xlog_append(
    r: *mut c_void,
    db: c_int,
    tb: c_int,
    rec: *const CSiftXlCddirAppend,
    nh: *const CSiftXlCddirNewHdr,
    e: *const c_void,
    c: *const c_void,
    nc: u32,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe {
        rs_void(r, |eb| {
            sift_rs_cddir_xlog_append(r, db, tb, rec, nh, e, c, nc, eb)
        })
    };
}

/// # Safety
/// `r` must be a valid `XLogReaderState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_xlog_append_redo(r: *mut c_void) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(ptr::null_mut(), |eb| sift_rs_cddir_xlog_append_redo(r, eb)) };
}

/// # Safety
/// `p` must be valid for `n` elements when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_sorted_gens(p: *const c_void, n: c_int) -> *mut u64 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null_mut(), |o, eb| {
            sift_rs_col_delta_sorted_gens(p, n, o, eb)
        })
    }
}

/// # Safety
/// `r` and `e` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_check(r: *mut c_void, e: *const c_void) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(r, |eb| sift_rs_col_delta_check(r, e, eb)) };
}

/// # Safety
/// Pointers must match `sift_cddir_read_selected` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_read_selected(
    e: *const CSiftColDeltaDirEntry,
    n: c_int,
    w: *const u8,
    k: c_int,
    r: *const CSiftColDeltaPageReader,
    o: *mut CSiftColDeltaChain,
) -> *const c_char {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_cddir_read_selected(e, n, w, k, r, o, why, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_cddir_read_entries` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_read_entries(
    e: *const CSiftColDeltaDirEntry,
    n: c_int,
    r: *const CSiftColDeltaPageReader,
    p: *const CSiftColDeltaPrune,
    o: *mut CSiftColDeltaChain,
) -> *const c_char {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_cddir_read_entries(e, n, r, p, o, why, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_cddir_read_entries_cov` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_read_entries_cov(
    e: *const CSiftColDeltaDirEntry,
    n: c_int,
    c: *const CSiftCdCoverage,
    nc: u32,
    r: *const CSiftColDeltaPageReader,
    p: *const CSiftColDeltaPrune,
    o: *mut CSiftColDeltaChain,
) -> *const c_char {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_cddir_read_entries_cov(e, n, c, nc, r, p, o, why, eb)
        })
    }
}

/// # Safety
/// `c` and `n` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_chain_extents(
    c: *const CSiftColDeltaChain,
    n: *mut c_int,
) -> *mut CSiftExtent {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null_mut(), |o, eb| {
            sift_rs_col_delta_chain_extents(c, n, o, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_cddir_cov_batches_extract` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_batches_extract(
    r: *mut c_void,
    b: *const u32,
    p: *const CSiftColDeltaBatch,
    n: c_int,
    fo: u32,
    nc: *mut u32,
) -> *mut CSiftCdCoverage {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(r, ptr::null_mut(), |o, eb| {
            sift_rs_cddir_cov_batches_extract(r, b, p, n, fo, nc, o, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_cddir_cov_chunk_take` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_chunk_take(
    r: *mut c_void,
    b: *const u32,
    p: *const CSiftColDeltaBatch,
    n: c_int,
    fo: u32,
    c: *mut *mut CSiftCdCoverage,
    nc: *mut u32,
) -> c_int {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(r, 1, |t, eb| {
            sift_rs_cddir_cov_chunk_take(r, b, p, n, fo, c, nc, t, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_cddir_cov_promote_entries` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cddir_cov_promote_entries(
    h: u32,
    n: c_int,
    r: *const CSiftColDeltaPageReader,
    e: *mut CSiftColDeltaDirEntry,
    c: *mut *mut CSiftCdCoverage,
    nc: *mut u32,
    lo: *mut CFullTransactionId,
    hi: *mut CFullTransactionId,
) -> *const c_char {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_cddir_cov_promote_entries(
                h,
                n,
                r,
                e,
                c,
                nc,
                lo.cast::<u64>(),
                hi.cast::<u64>(),
                why,
                eb,
            )
        })
    }
}

/// # Safety
/// Pointers must match `sift_cddir_chain_entries` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_chain_entries(
    a: *const CSiftColDeltaAnchor,
    r: *const CSiftColDeltaPageReader,
    e: *mut *mut CSiftColDeltaDirEntry,
    db: *mut *mut u32,
    nd: *mut c_int,
) -> *const c_char {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_cddir_read_dir_chain(
                a,
                r,
                0,
                db,
                nd,
                true,
                e,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                why,
                eb,
            )
        })
    }
}

/// # Safety
/// Pointers must match `sift_cddir_chain_entries_cov` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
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
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_cddir_read_dir_chain(a, r, 0, db, nd, true, e, c, nc, comp, why, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_cddir_chain_walk` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_chain_walk(
    a: *const CSiftColDeltaAnchor,
    r: *const CSiftColDeltaPageReader,
    s: c_int,
    db: *const u32,
    nd: c_int,
    v: unsafe extern "C" fn(*mut c_void, c_int, *const CSiftColDeltaDirEntry) -> *const c_char,
    arg: *mut c_void,
) -> *const c_char {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_cddir_chain_walk(a, r, s, db, nd, v, arg, why, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_cddir_chain_read` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_chain_read(
    a: *const CSiftColDeltaAnchor,
    r: *const CSiftColDeltaPageReader,
    p: *const CSiftColDeltaPrune,
    o: *mut CSiftColDeltaChain,
) -> *const c_char {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null(), |why, eb| {
            sift_rs_cddir_chain_read_full(a.cast(), r.cast(), p.cast(), o.cast(), why, eb)
        })
    }
}

/// # Safety
/// Pointers must match `sift_col_delta_disk_append_in_place` C signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_disk_append_in_place(
    d: *mut c_void,
    a: *const CSiftColDeltaAnchor,
    b: *mut CSiftColDeltaBatch,
    next: CFullTransactionId,
) -> bool {
    // SAFETY: `d` begins with `Relation rel` at offset 0.
    let rel = unsafe { *(d.cast::<*mut c_void>()) };
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(rel, false, |ok, eb| {
            sift_rs_col_delta_disk_append_in_place(d, a, b, next.value, ok, eb)
        })
    }
}

/// # Safety
/// `page` must be an 8192-byte writable page buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_page_init(
    page: *mut c_char,
    gen_id: u64,
    pid: u32,
    next: u32,
    pb: u32,
) {
    // SAFETY: initializes page header, CDDIR v2 payload, and seals page.
    unsafe {
        sift_pg_cd_page_init_seal(page, gen_id, pid, false);
        sift_rs_cddir_cov_page_init_payload(page, next, pb, pid);
        sift_pg_cd_page_init_seal(page, 0, 0, true);
    }
}

/// # Safety
/// Pointers must match `sift_cddir_cov_page_append` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cddir_cov_page_append(
    page: *mut c_char,
    ents: *const CSiftColDeltaDirEntry,
    n: c_int,
    cov: *const CSiftCdCoverage,
    ncov: u32,
    ep: u32,
    lo: CFullTransactionId,
    hi: CFullTransactionId,
) {
    // SAFETY: validates room/upgrade, appends v2 entries/cov, and seals page.
    unsafe {
        let _ = sift_cddir_cov_page_room;
        sift_pg_cd_cddir_cov_append_prep(page, ents, n, ncov, ep);
        if !sift_rs_cddir_cov_page_append(page, ents, n, cov, ncov, lo.value, hi.value) {
            sift_pg_cd_invariant_fail(c"CDDIR v2 append overflowed page".as_ptr());
        }
        sift_pg_cd_page_init_seal(page, 0, 0, true);
    }
}

/// # Safety
/// `p` and `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_can_widen_last(
    p: *const c_char,
    b: *const CSiftColDeltaBatch,
) -> bool {
    // SAFETY: reads `b->bytes` and `b->nbytes`.
    unsafe { sift_rs_cddir_cov_can_widen_last(p, (*b).bytes, (*b).nbytes) }
}

/// # Safety
/// `p` and `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_page_widen_last(
    p: *mut c_char,
    b: *const CSiftColDeltaBatch,
) {
    // SAFETY: widens v2 coverage if page is v2 and seals page.
    unsafe {
        if !sift_cddir_page_is_v2(p) || (*b).nbytes == 0 {
            return;
        }
        if !sift_rs_cddir_cov_page_widen_last(p, (*b).bytes, (*b).nbytes) {
            sift_pg_cd_invariant_fail(c"CDDIR v2 widen_last overflowed page".as_ptr());
        }
        sift_pg_cd_page_init_seal(p, 0, 0, true);
    }
}

/// # Safety
/// `s` and optional `tv` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_cdview_append(s: *mut c_void, tv: *const c_void) -> u32 {
    if tv.is_null() {
        return 0;
    }
    let mut e = ptr::null();
    let mut ne = 0;
    let mut c = ptr::null();
    let mut nc = 0;
    let mut comp = false;
    // SAFETY: reads CDDIR view fields from `tv`.
    unsafe {
        sift_pg_cd_par_cdview_read(tv, &mut e, &mut ne, &mut c, &mut nc, &mut comp);
        if ne <= 0 || e.is_null() {
            return 0;
        }
        sift_rs_par_cdview_append(s, e, ne, c, nc, comp)
    }
}

/// # Safety
/// `base` and `tv` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_cdview_attach(base: *const c_void, off: u32, tv: *mut c_void) {
    if base.is_null() {
        return;
    }
    let mut e = ptr::null();
    let mut c = ptr::null();
    let mut ne = 0;
    let mut nc = 0;
    let mut mg = 0;
    let mut comp = false;
    // SAFETY: decodes parallel CDDIR view and populates `tv`.
    unsafe {
        if !sift_rs_par_cdview_decode(
            base, off, &mut e, &mut ne, &mut c, &mut nc, &mut comp, &mut mg,
        ) {
            sift_pg_cd_invariant_fail(c"parallel CDDIR view has invalid magic".as_ptr());
        }
        sift_pg_cd_par_cdview_attach_set(tv, e, ne, c, nc, comp);
    }
}

/// # Safety
/// Pointers must match `sift_cddir_cov_format_page_gen` C signature.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cddir_cov_format_page_gen(
    rel: *mut c_void,
    blk: u32,
    gen_id: u64,
    pid: u32,
    next: u32,
    pb: u32,
    pfx: u32,
    f: *const CSiftColDeltaDirEntry,
    nf: c_int,
    c: *const CSiftCdCoverage,
    nc: u32,
    lo: CFullTransactionId,
    hi: CFullTransactionId,
) {
    // SAFETY: delegates to flat WAL page formatter primitive.
    unsafe {
        sift_pg_cd_cov_format_page_gen(rel, blk, gen_id, pid, next, pb, pfx, f, nf, c, nc, lo, hi)
    };
}
