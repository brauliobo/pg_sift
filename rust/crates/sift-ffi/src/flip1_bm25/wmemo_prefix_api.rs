//! Direct C-ABI entrypoints for wide-leaf memo and prefix union cache
//! (split from `caches_api.rs`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::AtomicBool;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::query_api::check_r3;
use crate::flip1_bm25::SiftTermInfo;
use crate::flip1_bm25::caches_api::{
    ensure_cache_reg, r3_eval_mtab_count, r3_host_cache_limit_bytes, r3_host_cache_lock,
    r3_host_cache_stress, r3_host_cache_tick, r3_host_cache_unlock, r3_host_rel_locator,
    r3_seg_sr_release,
};
use crate::flip1_bm25::dict_api::CSiftTermMatcher;
use crate::flip1_bm25::prefix_cache::{
    PrefixProbe, sift_rs_prefix_bytes, sift_rs_prefix_cache_has, sift_rs_prefix_cache_pin,
    sift_rs_prefix_cache_put, sift_rs_prefix_cache_unpin, sift_rs_prefix_evict_all,
    sift_rs_prefix_evict_one, sift_rs_prefix_oldest,
};
use crate::flip1_bm25::wmemo::{
    SiftWideMemo, sift_rs_wmemo_bytes, sift_rs_wmemo_check, sift_rs_wmemo_evict_all,
    sift_rs_wmemo_evict_one, sift_rs_wmemo_find, sift_rs_wmemo_hint, sift_rs_wmemo_oldest,
    sift_rs_wmemo_store,
};
use crate::r3_bm25_ffi::eval_abi::{CEvalLeaf, CSiftPlan};
use crate::r3_bm25_ffi::host::{
    r3_host_alloc, r3_host_mcxt_current, r3_host_pfree, rs_register_drop,
};
use crate::r3_bm25_ffi::liveness::sift_rs_r3_seg_live_totals;
use crate::r3_bm25_ffi::prefix::sift_rs_r3_prefix_union_build;
use crate::r3_bm25_ffi::seg_abi::{CSiftScoreRef, CSiftSegment};

const SIFT_PREFIX_KEY_MAX: c_int = 257;

#[repr(C)]
#[derive(Copy, Clone)]
struct MemoPart {
    seg_gen: u64,
    live_ndocs: u64,
    header_blk: u64,
}

static WMEMO_REG: AtomicBool = AtomicBool::new(false);
static PREFIX_REG: AtomicBool = AtomicBool::new(false);

/* =========================================================================
 * 3. bm25/wmemo.h
 * ========================================================================= */

unsafe fn memo_eligible(p: *const CSiftPlan, l: *const CEvalLeaf) -> bool {
    // SAFETY: `p` and `l` are valid.
    unsafe {
        r3_host_cache_limit_bytes() > 0
            && (*l).deferred
            && !(*l).wide_key.is_null()
            && (*p).nsegs > 0
            && ((*l).mtab.is_null() || r3_eval_mtab_count((*l).mtab) == 0)
    }
}

unsafe fn memo_name_key(
    p: *const CSiftPlan,
    key: *const c_char,
    keylen: c_int,
    len_out: *mut usize,
    out_buf: *mut *mut u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: builds composite cache key bytes for `(rel, ndocs, nsegs, segs[], key)`.
    unsafe {
        let nsegs = (*p).nsegs as usize;
        let klen = keylen as usize;
        let total = size_of::<CRelFileLocator>()
            + size_of::<f64>()
            + 2 * size_of::<i32>()
            + nsegs * size_of::<MemoPart>()
            + klen;
        let mut raw: *mut c_void = ptr::null_mut();
        let st = r3_host_alloc(r3_host_mcxt_current(), total, true, false, &mut raw, eb);
        if st != SiftStatus::Ok {
            return st;
        }
        let b = raw.cast::<u8>();
        let mut w = b;
        let seg0 = (*(*p).seg).cast::<CSiftSegment>();
        let rel = *r3_host_rel_locator((*seg0).index);
        ptr::copy_nonoverlapping(
            (&raw const rel).cast::<u8>(),
            w,
            size_of::<CRelFileLocator>(),
        );
        w = w.add(size_of::<CRelFileLocator>());
        let ndocs = (*p).stats.ndocs;
        ptr::copy_nonoverlapping((&raw const ndocs).cast::<u8>(), w, size_of::<f64>());
        w = w.add(size_of::<f64>());
        let ns_i32 = (*p).nsegs;
        ptr::copy_nonoverlapping((&raw const ns_i32).cast::<u8>(), w, size_of::<i32>());
        w = w.add(size_of::<i32>());
        let kl_i32 = keylen;
        ptr::copy_nonoverlapping((&raw const kl_i32).cast::<u8>(), w, size_of::<i32>());
        w = w.add(size_of::<i32>());
        for s in 0..nsegs {
            let seg = (*(*p).seg.add(s)).cast::<CSiftSegment>();
            let mut live_ndocs: u64 = 0;
            let mut sum_dl: u64 = 0;
            let lst = sift_rs_r3_seg_live_totals(seg, &mut live_ndocs, &mut sum_dl, eb);
            r3_seg_sr_release(&raw mut (*seg).sr);
            if lst != SiftStatus::Ok {
                r3_host_pfree(b.cast());
                return lst;
            }
            let mp = MemoPart {
                seg_gen: (*seg).entry.seg_gen,
                live_ndocs,
                header_blk: u64::from((*seg).entry.header_blk),
            };
            ptr::copy_nonoverlapping((&raw const mp).cast::<u8>(), w, size_of::<MemoPart>());
            w = w.add(size_of::<MemoPart>());
        }
        ptr::copy_nonoverlapping(key.cast::<u8>(), w, klen);
        *len_out = total;
        *out_buf = b;
        SiftStatus::Ok
    }
}

/// Checks whether a wide-leaf memo entry exists (`sift_wide_memo_check`).
///
/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_memo_check(
    p: *const CSiftPlan,
    key: *const c_char,
    keylen: c_int,
    lim: c_int,
) -> bool {
    // SAFETY: checks preconditions, builds name key, queries Rust wmemo.
    unsafe {
        if r3_host_cache_limit_bytes() == 0
            || key.is_null()
            || keylen <= 0
            || (*p).nsegs == 0
            || (*p).nwbuf > 0
        {
            return false;
        }
        let mut len: usize = 0;
        let mut name: *mut u8 = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = memo_name_key(p, key, keylen, &mut len, &mut name, &mut eb);
        check_r3(st, &eb);
        let hit = sift_rs_wmemo_check(name, len, lim as u64);
        r3_host_pfree(name.cast());
        hit
    }
}

unsafe fn with_memo_name(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    f: impl FnOnce(*const u8, usize),
) {
    // SAFETY: builds composite key if eligible, invokes `f`, frees key.
    unsafe {
        if !memo_eligible(p, l) {
            return;
        }
        let mut len: usize = 0;
        let mut name: *mut u8 = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = memo_name_key(
            p,
            (*l).wide_key,
            (*l).wide_keylen,
            &mut len,
            &mut name,
            &mut eb,
        );
        check_r3(st, &eb);
        f(name, len);
        r3_host_pfree(name.cast());
    }
}

/// Stores wide-leaf memo stats (`sift_wide_memo_store`).
///
/// # Safety
/// `p`, `l`, and `all_mb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_memo_store(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    df_blend: f64,
    all_mb: *const u8,
    nterms: u64,
) {
    // SAFETY: builds name key, registers cache kind lazily, stores in Rust wmemo.
    unsafe {
        with_memo_name(p, l, |name, len| {
            r3_host_cache_lock();
            ensure_cache_reg(
                &WMEMO_REG,
                1,
                c"bm25_wide_memo",
                sift_rs_wmemo_oldest,
                sift_rs_wmemo_evict_one,
                sift_rs_wmemo_evict_all,
                sift_rs_wmemo_bytes,
            );
            sift_rs_wmemo_store(
                name,
                len,
                df_blend,
                all_mb,
                (*p).nsegs as usize,
                nterms,
                r3_host_cache_limit_bytes(),
                r3_host_cache_tick(),
                r3_host_cache_stress(),
            );
            r3_host_cache_unlock();
        });
    }
}

/// Updates theta hint in wide-leaf memo (`sift_wide_memo_hint`).
///
/// # Safety
/// `p` and `l` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_memo_hint(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    k: i64,
    theta: f32,
) {
    // SAFETY: builds name key and updates hint.
    unsafe {
        with_memo_name(p, l, |name, len| sift_rs_wmemo_hint(name, len, k, theta));
    }
}

/// Warms a deferred wide leaf from wmemo (`sift_wide_memo_warm`).
///
/// # Safety
/// `p`, `l`, and `df_blend` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_memo_warm(
    p: *mut CSiftPlan,
    l: *mut CEvalLeaf,
    df_blend: *mut f64,
) -> bool {
    // SAFETY: queries Rust wmemo and copies per-segment max bounds into `p->mcxt`.
    unsafe {
        if !memo_eligible(p, l) {
            return false;
        }
        let nsegs = (*p).nsegs as usize;
        let mut mb_raw: *mut c_void = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st0 = r3_host_alloc(
            r3_host_mcxt_current(),
            nsegs,
            false,
            false,
            &mut mb_raw,
            &mut eb,
        );
        check_r3(st0, &eb);
        let mb = mb_raw.cast::<u8>();
        let mut len: usize = 0;
        let mut name: *mut u8 = ptr::null_mut();
        let st1 = memo_name_key(
            p,
            (*l).wide_key,
            (*l).wide_keylen,
            &mut len,
            &mut name,
            &mut eb,
        );
        if st1 != SiftStatus::Ok {
            r3_host_pfree(mb_raw);
            check_r3(st1, &eb);
        }
        let mut m = MaybeUninit::<SiftWideMemo>::zeroed().assume_init();
        let hit = sift_rs_wmemo_find(name, len, nsegs, &mut m, mb, r3_host_cache_tick())
            && m.theta > f32::NEG_INFINITY;
        if hit {
            let mut t1: *mut c_void = ptr::null_mut();
            let mut t2: *mut c_void = ptr::null_mut();
            let s1 = r3_host_alloc((*p).mcxt, nsegs, false, false, &mut t1, &mut eb);
            let s2 = if s1 == SiftStatus::Ok {
                r3_host_alloc((*p).mcxt, nsegs, false, false, &mut t2, &mut eb)
            } else {
                s1
            };
            if s2 != SiftStatus::Ok {
                r3_host_pfree(name.cast());
                r3_host_pfree(mb_raw);
                check_r3(s2, &eb);
            }
            ptr::copy_nonoverlapping(mb, t1.cast::<u8>(), nsegs);
            ptr::copy_nonoverlapping(mb, t2.cast::<u8>(), nsegs);
            (*l).tail_mb = t1.cast::<u8>();
            (*l).all_mb = t2.cast::<u8>();
            (*l).warm = true;
            (*l).warm_theta = m.theta;
            (*l).warm_k = m.k;
            *df_blend = m.df_blend;
        }
        r3_host_pfree(name.cast());
        r3_host_pfree(mb_raw);
        hit
    }
}

/* =========================================================================
 * 4. bm25/prefix.h cache
 * ========================================================================= */

unsafe extern "C" fn prefix_unpin_void(id_ptr: *mut c_void) {
    let id = id_ptr as usize as u64;
    if id != 0 {
        // SAFETY: unpins entry in Rust prefix cache.
        unsafe { sift_rs_prefix_cache_unpin(id, r3_host_cache_tick()) };
    }
}

/// Checks whether prefix cache holds an entry for `(seg, key, ...)` (`sift_prefix_cache_has`).
///
/// # Safety
/// `seg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_cache_has(
    seg: *const CSiftSegment,
    key: *const c_char,
    keylen: c_int,
    scoring: bool,
    min_bound: c_int,
    mut sb_lo: u32,
    mut sb_hi: u32,
    lim: c_int,
) -> bool {
    // SAFETY: checks bounds, reads live totals, probes Rust prefix cache.
    unsafe {
        if key.is_null()
            || keylen <= 0
            || keylen > SIFT_PREFIX_KEY_MAX
            || r3_host_cache_limit_bytes() == 0
        {
            return false;
        }
        let h = (*seg).hdr;
        sb_lo = sb_lo.max((*h).sb_lo);
        sb_hi = sb_hi.min((*h).sb_hi);
        if sb_lo > sb_hi {
            return false;
        }
        let mut live_ndocs: u64 = 0;
        let mut eb = SiftErrBuf::zeroed();
        let st = seg_live_ndocs_status(seg.cast_mut(), &mut live_ndocs, &mut eb);
        check_r3(st, &eb);
        let probe = make_prefix_probe(
            seg, live_ndocs, sb_lo, sb_hi, scoring, min_bound, key, keylen,
        );
        sift_rs_prefix_cache_has(&probe, lim)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn make_prefix_probe(
    seg: *const CSiftSegment,
    live_ndocs: u64,
    sb_lo: u32,
    sb_hi: u32,
    scoring: bool,
    min_bound: c_int,
    key: *const c_char,
    keylen: c_int,
) -> PrefixProbe {
    // SAFETY: `seg` and `(*seg).hdr` are valid.
    unsafe {
        let h = (*seg).hdr;
        PrefixProbe {
            rel: r3_host_rel_locator((*seg).index),
            seg_gen: (*seg).entry.seg_gen,
            header_blk: (*seg).entry.header_blk,
            live_ndocs,
            seg_sb_lo: (*h).sb_lo,
            seg_sb_hi: (*h).sb_hi,
            sb_lo,
            sb_hi,
            scoring,
            min_bound,
            key,
            keylen,
        }
    }
}

unsafe fn seg_live_ndocs_status(
    seg: *mut CSiftSegment,
    out_ndocs: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sum_dl: u64 = 0;
    // SAFETY: reads segment live totals.
    unsafe { sift_rs_r3_seg_live_totals(seg, out_ndocs, &mut sum_dl, eb) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn prefix_union_status(
    seg: *mut CSiftSegment,
    m: *mut CSiftTermMatcher,
    key: *const c_char,
    keylen: c_int,
    ref_p: *const CSiftScoreRef,
    scoring: bool,
    min_bound: c_int,
    mut sb_lo: u32,
    mut sb_hi: u32,
    mcxt: *mut c_void,
    info: *mut SiftTermInfo,
    left_out: *mut u8,
    pinned: *mut bool,
    out_blob: *mut *const u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: looks up/pins in prefix cache, or builds union directly in Rust and caches it.
    unsafe {
        let h = (*seg).hdr;
        let cached =
            !key.is_null() && keylen <= SIFT_PREFIX_KEY_MAX && r3_host_cache_limit_bytes() > 0;
        *pinned = false;
        sb_lo = sb_lo.max((*h).sb_lo);
        sb_hi = sb_hi.min((*h).sb_hi);
        if sb_lo > sb_hi {
            ptr::write_bytes(info, 0, 1);
            (*info).slot = -1;
            if !left_out.is_null() {
                *left_out = 0;
            }
            *out_blob = ptr::null();
            return SiftStatus::Ok;
        }
        if cached {
            let mut live_ndocs: u64 = 0;
            let lst = seg_live_ndocs_status(seg, &mut live_ndocs, eb);
            if lst != SiftStatus::Ok {
                return lst;
            }
            let mut cached_blob: *const u8 = ptr::null();
            let probe = make_prefix_probe(
                seg, live_ndocs, sb_lo, sb_hi, scoring, min_bound, key, keylen,
            );
            let id = sift_rs_prefix_cache_pin(&probe, info, left_out, &mut cached_blob);
            if id != 0 {
                rs_register_drop(mcxt, id as usize as *mut c_void, prefix_unpin_void);
                *pinned = true;
                *out_blob = cached_blob;
                return SiftStatus::Ok;
            }
        }
        let mut left: u8 = 0;
        let mut nterms: u64 = 0;
        let mut blob: *const u8 = ptr::null();
        let bst = sift_rs_r3_prefix_union_build(
            seg.cast(),
            m.cast(),
            ref_p.cast(),
            scoring,
            min_bound,
            sb_lo,
            sb_hi,
            mcxt,
            info,
            &mut left,
            &mut nterms,
            &mut blob,
            eb,
        );
        if bst != SiftStatus::Ok {
            return bst;
        }
        if cached {
            let mut live_ndocs: u64 = 0;
            let lst = seg_live_ndocs_status(seg, &mut live_ndocs, eb);
            if lst != SiftStatus::Ok {
                return lst;
            }
            r3_host_cache_lock();
            ensure_cache_reg(
                &PREFIX_REG,
                2,
                c"bm25_prefix",
                sift_rs_prefix_oldest,
                sift_rs_prefix_evict_one,
                sift_rs_prefix_evict_all,
                sift_rs_prefix_bytes,
            );
            sift_rs_prefix_cache_put(
                r3_host_rel_locator((*seg).index),
                (*seg).entry.seg_gen,
                (*seg).entry.header_blk,
                live_ndocs,
                sb_lo,
                sb_hi,
                scoring,
                min_bound,
                key,
                keylen,
                info,
                blob,
                left,
                nterms,
                r3_host_cache_limit_bytes(),
                r3_host_cache_tick(),
                r3_host_cache_stress(),
            );
            r3_host_cache_unlock();
        }
        if !left_out.is_null() {
            *left_out = left;
        }
        *out_blob = blob;
        SiftStatus::Ok
    }
}

/// Builds or retrieves cached prefix-union posting blob (`sift_prefix_union`).
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_union(
    seg: *mut CSiftSegment,
    m: *mut CSiftTermMatcher,
    key: *const c_char,
    keylen: c_int,
    ref_p: *const CSiftScoreRef,
    scoring: bool,
    min_bound: c_int,
    sb_lo: u32,
    sb_hi: u32,
    mcxt: *mut c_void,
    info: *mut SiftTermInfo,
    left_out: *mut u8,
    pinned: *mut bool,
) -> *const u8 {
    let mut blob: *const u8 = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe {
        prefix_union_status(
            seg, m, key, keylen, ref_p, scoring, min_bound, sb_lo, sb_hi, mcxt, info, left_out,
            pinned, &mut blob, &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    blob
}
