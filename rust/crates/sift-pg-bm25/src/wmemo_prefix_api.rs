//! Direct C-ABI entrypoints for wide-leaf memo and prefix union cache
use crate::SiftTermInfo;
use crate::caches_api::{
    ensure_cache_reg, eval_mtab_count, pg_cache_limit_bytes, pg_cache_lock, pg_cache_stress,
    pg_cache_tick, pg_cache_unlock, pg_rel_locator, seg_sr_release,
};
use crate::consts::SIFT_PREFIX_KEY_MAX;
use crate::dict_api::CSiftTermMatcher;
use crate::eval_abi::{CEvalLeaf, CSiftPlan};
use crate::host::{pg_alloc, pg_mcxt_current, pg_pfree, rs_register_drop};
use crate::liveness::sift_rs_r3_seg_live_totals;
use crate::prefix::{SiftRsR3PrefixUnionBuildArgs, sift_rs_r3_prefix_union_build};
use crate::prefix_cache::{
    PrefixProbe, SiftRsPrefixCachePutArgs, sift_rs_prefix_bytes, sift_rs_prefix_cache_has,
    sift_rs_prefix_cache_pin, sift_rs_prefix_cache_put, sift_rs_prefix_cache_unpin,
    sift_rs_prefix_evict_all, sift_rs_prefix_evict_one, sift_rs_prefix_oldest,
};
use crate::query_api::check_r3;
use crate::seg_abi::{CSiftScoreRef, CSiftSegment};
use crate::wmemo::{
    SiftRsWmemoStoreArgs, SiftWideMemo, sift_rs_wmemo_bytes, sift_rs_wmemo_check,
    sift_rs_wmemo_evict_all, sift_rs_wmemo_evict_one, sift_rs_wmemo_find, sift_rs_wmemo_hint,
    sift_rs_wmemo_oldest, sift_rs_wmemo_store,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::AtomicBool;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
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
    unsafe {
        pg_cache_limit_bytes() > 0
            && (*l).deferred
            && !(*l).wide_key.is_null()
            && (*p).nsegs > 0
            && ((*l).mtab.is_null() || eval_mtab_count((*l).mtab.cast()) == 0)
    }
}
unsafe fn memo_name_key(
    p: &CSiftPlan,
    key: *const c_char,
    keylen: c_int,
    len_out: &mut usize,
    out_buf: &mut *mut u8,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (nsegs, klen) = (p.nsegs as usize, keylen as usize);
        let total = size_of::<CRelFileLocator>()
            + size_of::<f64>()
            + 2 * size_of::<i32>()
            + nsegs * size_of::<MemoPart>()
            + klen;
        let mut raw = ptr::null_mut();
        crate::try_status!(pg_alloc(
            pg_mcxt_current(),
            total,
            true,
            false,
            &mut raw,
            eb
        ));
        let b = raw.cast::<u8>();
        let (mut w, seg0) = (b, *p.seg);
        let rel = *pg_rel_locator((*seg0).index);
        ptr::copy_nonoverlapping(
            (&raw const rel).cast::<u8>(),
            w,
            size_of::<CRelFileLocator>(),
        );
        w = w.add(size_of::<CRelFileLocator>());
        let ndocs = p.stats.ndocs;
        ptr::copy_nonoverlapping((&raw const ndocs).cast::<u8>(), w, size_of::<f64>());
        w = w.add(size_of::<f64>());
        let ns_i32 = p.nsegs;
        ptr::copy_nonoverlapping((&raw const ns_i32).cast::<u8>(), w, size_of::<i32>());
        w = w.add(size_of::<i32>());
        let kl_i32 = keylen;
        ptr::copy_nonoverlapping((&raw const kl_i32).cast::<u8>(), w, size_of::<i32>());
        w = w.add(size_of::<i32>());
        for s in 0..nsegs {
            let seg = *p.seg.add(s);
            let (mut live_ndocs, mut sum_dl) = (0u64, 0u64);
            let lst = sift_rs_r3_seg_live_totals(&mut *seg, &mut live_ndocs, &mut sum_dl, eb);
            seg_sr_release(&raw mut (*seg).sr);
            if lst != SiftStatus::Ok {
                pg_pfree(b);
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
pub(crate) unsafe fn sift_wide_memo_check(
    p: *const CSiftPlan,
    key: *const c_char,
    keylen: c_int,
    lim: c_int,
) -> bool {
    unsafe {
        if pg_cache_limit_bytes() == 0
            || key.is_null()
            || keylen <= 0
            || (*p).nsegs == 0
            || (*p).nwbuf > 0
        {
            return false;
        }
        let (mut len, mut name) = (0usize, ptr::null_mut());
        let mut eb = SiftErrBuf::default();
        let st = memo_name_key(&*(p), key, keylen, &mut len, &mut name, &mut eb);
        check_r3(st, &eb);
        let hit = sift_rs_wmemo_check(opt_slice(name, len), lim as u64);
        pg_pfree(name);
        hit
    }
}
unsafe fn with_memo_name(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    f: impl FnOnce(*const u8, usize),
) {
    unsafe {
        if !memo_eligible(p, l) {
            return;
        }
        let (mut len, mut name) = (0usize, ptr::null_mut());
        let mut eb = SiftErrBuf::default();
        let st = memo_name_key(
            &*(p),
            (*l).wide_key,
            (*l).wide_keylen,
            &mut len,
            &mut name,
            &mut eb,
        );
        check_r3(st, &eb);
        f(name, len);
        pg_pfree(name);
    }
}
pub(crate) unsafe fn sift_wide_memo_store(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    df_blend: f64,
    all_mb: *const u8,
    nterms: u64,
) {
    unsafe {
        with_memo_name(p, l, |name, len| {
            pg_cache_lock();
            ensure_cache_reg(
                &WMEMO_REG,
                1,
                c"bm25_wide_memo",
                sift_rs_wmemo_oldest,
                sift_rs_wmemo_evict_one,
                sift_rs_wmemo_evict_all,
                sift_rs_wmemo_bytes,
            );
            sift_rs_wmemo_store(SiftRsWmemoStoreArgs {
                name,
                len,
                df_blend,
                all_mb,
                nsegs: (*p).nsegs as usize,
                nterms,
                limit_bytes: pg_cache_limit_bytes(),
                tick: pg_cache_tick(),
                stress: pg_cache_stress(),
            });
            pg_cache_unlock();
        });
    }
}
pub(crate) unsafe fn sift_wide_memo_hint(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    k: i64,
    theta: f32,
) {
    unsafe {
        with_memo_name(p, l, |name, len| {
            sift_rs_wmemo_hint(opt_slice(name, len), k, theta)
        })
    };
}
pub(crate) unsafe fn sift_wide_memo_warm(
    p: *mut CSiftPlan,
    l: *mut CEvalLeaf,
    df_blend: *mut f64,
) -> bool {
    unsafe {
        if !memo_eligible(p, l) {
            return false;
        }
        let (nsegs, mut mb_raw) = ((*p).nsegs as usize, ptr::null_mut());
        let mut eb = SiftErrBuf::default();
        let st0 = pg_alloc(pg_mcxt_current(), nsegs, false, false, &mut mb_raw, &mut eb);
        check_r3(st0, &eb);
        let mb = mb_raw.cast::<u8>();
        let (mut len, mut name) = (0usize, ptr::null_mut());
        let st1 = memo_name_key(
            &*(p),
            (*l).wide_key,
            (*l).wide_keylen,
            &mut len,
            &mut name,
            &mut eb,
        );
        if st1 != SiftStatus::Ok {
            pg_pfree(mb_raw);
            check_r3(st1, &eb);
        }
        let mut m = SiftWideMemo::default();
        let hit = sift_rs_wmemo_find(opt_slice(name, len), nsegs, &mut m, mb, pg_cache_tick())
            && m.theta > f32::NEG_INFINITY;
        if hit {
            let (mut t1, mut t2) = (ptr::null_mut(), ptr::null_mut());
            let s1 = pg_alloc((*p).mcxt, nsegs, false, false, &mut t1, &mut eb);
            let s2 = if s1 == SiftStatus::Ok {
                pg_alloc((*p).mcxt, nsegs, false, false, &mut t2, &mut eb)
            } else {
                s1
            };
            if s2 != SiftStatus::Ok {
                pg_pfree(name);
                pg_pfree(mb_raw);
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
        pg_pfree(name);
        pg_pfree(mb_raw);
        hit
    }
}
/* =========================================================================
 * 4. bm25/prefix.h cache
 * ========================================================================= */
unsafe extern "C" fn prefix_unpin_void(id_ptr: *mut c_void) {
    let id = id_ptr as usize as u64;
    if id != 0 {
        sift_rs_prefix_cache_unpin(id, pg_cache_tick());
    }
}
pub(crate) struct SiftPrefixCacheHasArgs {
    pub(crate) seg: *const CSiftSegment,
    pub(crate) key: *const c_char,
    pub(crate) keylen: c_int,
    pub(crate) scoring: bool,
    pub(crate) min_bound: c_int,
    pub(crate) sb_lo: u32,
    pub(crate) sb_hi: u32,
    pub(crate) lim: c_int,
}
pub(crate) unsafe fn sift_prefix_cache_has(
    SiftPrefixCacheHasArgs {
        seg,
        key,
        keylen,
        scoring,
        min_bound,
        mut sb_lo,
        mut sb_hi,
        lim,
    }: SiftPrefixCacheHasArgs,
) -> bool {
    unsafe {
        if key.is_null()
            || keylen <= 0
            || keylen > SIFT_PREFIX_KEY_MAX as i32
            || pg_cache_limit_bytes() == 0
        {
            return false;
        }
        let h = (*seg).hdr;
        sb_lo = sb_lo.max((*h).sb_lo);
        sb_hi = sb_hi.min((*h).sb_hi);
        if sb_lo > sb_hi {
            return false;
        }
        let mut live_ndocs = 0u64;
        let mut eb = SiftErrBuf::default();
        let st = seg_live_ndocs_status(&mut *seg.cast_mut(), &mut live_ndocs, &mut eb);
        check_r3(st, &eb);
        let probe = make_prefix_probe(MakePrefixProbeArgs {
            seg: &*(seg),
            live_ndocs,
            sb_lo,
            sb_hi,
            scoring,
            min_bound,
            key,
            keylen,
        });
        sift_rs_prefix_cache_has(&probe, lim)
    }
}
struct MakePrefixProbeArgs<'a0> {
    seg: &'a0 CSiftSegment,
    live_ndocs: u64,
    sb_lo: u32,
    sb_hi: u32,
    scoring: bool,
    min_bound: c_int,
    key: *const c_char,
    keylen: c_int,
}
unsafe fn make_prefix_probe(
    MakePrefixProbeArgs {
        seg,
        live_ndocs,
        sb_lo,
        sb_hi,
        scoring,
        min_bound,
        key,
        keylen,
    }: MakePrefixProbeArgs<'_>,
) -> PrefixProbe {
    unsafe {
        let h = seg.hdr;
        PrefixProbe {
            rel: pg_rel_locator(seg.index),
            seg_gen: seg.entry.seg_gen,
            header_blk: seg.entry.header_blk,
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
    seg: &mut CSiftSegment,
    out_ndocs: &mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sum_dl = 0u64;
    unsafe { sift_rs_r3_seg_live_totals(&mut *seg, out_ndocs, &mut sum_dl, eb) }
}
pub(crate) struct PrefixUnionStatusArgs {
    pub(crate) seg: *mut CSiftSegment,
    pub(crate) m: *mut CSiftTermMatcher,
    pub(crate) key: *const c_char,
    pub(crate) keylen: c_int,
    pub(crate) ref_p: *const CSiftScoreRef,
    pub(crate) scoring: bool,
    pub(crate) min_bound: c_int,
    pub(crate) sb_lo: u32,
    pub(crate) sb_hi: u32,
    pub(crate) mcxt: *mut sift_abi::HostMemCtx,
    pub(crate) info: *mut SiftTermInfo,
    pub(crate) left_out: *mut u8,
    pub(crate) pinned: *mut bool,
    pub(crate) out_blob: *mut *const u8,
    pub(crate) eb: *mut SiftErrBuf,
}
pub(crate) unsafe fn prefix_union_status(
    PrefixUnionStatusArgs {
        seg,
        m,
        key,
        keylen,
        ref_p,
        scoring,
        min_bound,
        mut sb_lo,
        mut sb_hi,
        mcxt,
        info,
        left_out,
        pinned,
        out_blob,
        eb,
    }: PrefixUnionStatusArgs,
) -> SiftStatus {
    unsafe {
        let h = (*seg).hdr;
        let cached =
            !key.is_null() && keylen <= SIFT_PREFIX_KEY_MAX as i32 && pg_cache_limit_bytes() > 0;
        *pinned = false;
        sb_lo = sb_lo.max((*h).sb_lo);
        sb_hi = sb_hi.min((*h).sb_hi);
        if sb_lo > sb_hi {
            ptr::write_bytes(info, 0, 1);
            (*info).slot = -1;
            sift_pg_base::guard::write_opt(left_out, 0);
            *out_blob = ptr::null();
            return SiftStatus::Ok;
        }
        if cached {
            let mut live_ndocs = 0u64;
            crate::try_status!(seg_live_ndocs_status(&mut *seg, &mut live_ndocs, eb));
            let mut cached_blob = ptr::null();
            let probe = make_prefix_probe(MakePrefixProbeArgs {
                seg: &*(seg),
                live_ndocs,
                sb_lo,
                sb_hi,
                scoring,
                min_bound,
                key,
                keylen,
            });
            let id = sift_rs_prefix_cache_pin(&probe, info, left_out, &mut cached_blob);
            if id != 0 {
                rs_register_drop(
                    mcxt,
                    core::ptr::with_exposed_provenance_mut(id as usize),
                    prefix_unpin_void,
                );
                *pinned = true;
                *out_blob = cached_blob;
                return SiftStatus::Ok;
            }
        }
        let (mut left, mut nterms, mut blob) = (0u8, 0u64, ptr::null());
        crate::try_status!(sift_rs_r3_prefix_union_build(
            SiftRsR3PrefixUnionBuildArgs {
                seg,
                m: m.cast(),
                rf: ref_p,
                scoring,
                min_bound,
                sb_lo,
                sb_hi,
                mcxt,
                info,
                left_out: &mut left,
                nterms_out: &mut nterms,
                out_blob: &mut blob,
                err: eb
            }
        ));
        if cached {
            let mut live_ndocs = 0u64;
            crate::try_status!(seg_live_ndocs_status(&mut *seg, &mut live_ndocs, eb));
            pg_cache_lock();
            ensure_cache_reg(
                &PREFIX_REG,
                2,
                c"bm25_prefix",
                sift_rs_prefix_oldest,
                sift_rs_prefix_evict_one,
                sift_rs_prefix_evict_all,
                sift_rs_prefix_bytes,
            );
            sift_rs_prefix_cache_put(SiftRsPrefixCachePutArgs {
                rel: pg_rel_locator((*seg).index),
                seg_gen: (*seg).entry.seg_gen,
                header_blk: (*seg).entry.header_blk,
                live_ndocs,
                sb_lo,
                sb_hi,
                scoring,
                min_bound,
                key,
                keylen,
                info,
                blob,
                left_out: left,
                nterms,
                limit_bytes: pg_cache_limit_bytes(),
                tick: pg_cache_tick(),
                stress: pg_cache_stress(),
            });
            pg_cache_unlock();
        }
        sift_pg_base::guard::write_opt(left_out, left);
        *out_blob = blob;
        SiftStatus::Ok
    }
}
