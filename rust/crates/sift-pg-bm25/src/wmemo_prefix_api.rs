//! Direct C-ABI entrypoints for wide-leaf memo and prefix union cache
use crate::SiftTermInfo;
use crate::caches_api::{
    ensure_cache_reg, eval_mtab_count, pg_cache_limit_bytes, pg_cache_lock, pg_cache_stress,
    pg_cache_tick, pg_cache_unlock, pg_rel_locator, seg_sr_release,
};
use crate::consts::SIFT_PREFIX_KEY_MAX;
use crate::dict_api::CSiftTermMatcher;
use crate::eval_abi::{CEvalLeaf, CSiftPlan};
use crate::host::{
    call_host, pg_alloc_res, pg_mcxt_current, pg_pfree, rs_register_drop, unwrap_or_raise,
};
use crate::liveness::seg_live_totals_rs;
use crate::prefix::sift_rs_r3_prefix_union_build;
use crate::prefix_cache::{
    PrefixProbe, sift_rs_prefix_bytes, sift_rs_prefix_cache_has, sift_rs_prefix_cache_pin,
    sift_rs_prefix_cache_put, sift_rs_prefix_cache_unpin, sift_rs_prefix_evict_all,
    sift_rs_prefix_evict_one, sift_rs_prefix_oldest,
};
use crate::seg_abi::{CSiftScoreRef, CSiftSegment};
use crate::wmemo::{
    SiftWideMemo, sift_rs_wmemo_bytes, sift_rs_wmemo_check, sift_rs_wmemo_evict_all,
    sift_rs_wmemo_evict_one, sift_rs_wmemo_find, sift_rs_wmemo_hint, sift_rs_wmemo_oldest,
    sift_rs_wmemo_store,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::AtomicBool;
use sift_abi::ffi::CRelFileLocator;
use sift_host::SiftError;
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
) -> Result<(*mut u8, usize), SiftError> {
    unsafe {
        let (nsegs, klen) = (p.nsegs as usize, keylen as usize);
        let total = size_of::<CRelFileLocator>()
            + size_of::<f64>()
            + 2 * size_of::<i32>()
            + nsegs * size_of::<MemoPart>()
            + klen;
        let b = pg_alloc_res::<u8>(pg_mcxt_current(), total, true, false)?;
        let out = sift_pg_base::guard::opt_slice_mut(b, total);
        let mut pos = 0usize;
        let mut put = |src: &[u8]| {
            out[pos..pos + src.len()].copy_from_slice(src);
            pos += src.len();
        };
        let rel = *pg_rel_locator((**p.seg).index);
        put(&rel.spc_oid.to_ne_bytes());
        put(&rel.db_oid.to_ne_bytes());
        put(&rel.rel_number.to_ne_bytes());
        put(&p.stats.ndocs.to_ne_bytes());
        put(&p.nsegs.to_ne_bytes());
        put(&keylen.to_ne_bytes());
        for s in 0..nsegs {
            let seg = *p.seg.add(s);
            let live_ndocs = match seg_live_ndocs(&mut *seg) {
                Ok(n) => {
                    seg_sr_release(&raw mut (*seg).sr);
                    n
                }
                Err(e) => {
                    seg_sr_release(&raw mut (*seg).sr);
                    pg_pfree(b);
                    return Err(e);
                }
            };
            put(&(*seg).entry.seg_gen.to_ne_bytes());
            put(&live_ndocs.to_ne_bytes());
            put(&u64::from((*seg).entry.header_blk).to_ne_bytes());
        }
        put(opt_slice(key.cast::<u8>(), klen));
        Ok((b, total))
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
        let (name, len) = unwrap_or_raise(memo_name_key(&*p, key, keylen));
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
        let (name, len) = unwrap_or_raise(memo_name_key(&*p, (*l).wide_key, (*l).wide_keylen));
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
            sift_rs_wmemo_store(
                name,
                len,
                df_blend,
                all_mb,
                (*p).nsegs as usize,
                nterms,
                pg_cache_limit_bytes(),
                pg_cache_tick(),
                pg_cache_stress(),
            );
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
        let nsegs = (*p).nsegs as usize;
        let mb = unwrap_or_raise(pg_alloc_res::<u8>(pg_mcxt_current(), nsegs, false, false));
        let (name, len) = match memo_name_key(&*p, (*l).wide_key, (*l).wide_keylen) {
            Ok(v) => v,
            Err(e) => {
                pg_pfree(mb);
                crate::host::raise_sift_err(e);
            }
        };
        let mut m = SiftWideMemo::default();
        let hit = sift_rs_wmemo_find(opt_slice(name, len), nsegs, &mut m, mb, pg_cache_tick())
            && m.theta > f32::NEG_INFINITY;
        if hit {
            let allocs = pg_alloc_res::<u8>((*p).mcxt, nsegs, false, false)
                .and_then(|t1| Ok((t1, pg_alloc_res::<u8>((*p).mcxt, nsegs, false, false)?)));
            let (t1, t2) = match allocs {
                Ok(pair) => pair,
                Err(e) => {
                    pg_pfree(name);
                    pg_pfree(mb);
                    crate::host::raise_sift_err(e);
                }
            };
            sift_pg_base::guard::copy_opt(mb, t1, nsegs);
            sift_pg_base::guard::copy_opt(mb, t2, nsegs);
            (*l).tail_mb = t1;
            (*l).all_mb = t2;
            (*l).warm = true;
            (*l).warm_theta = m.theta;
            (*l).warm_k = m.k;
            *df_blend = m.df_blend;
        }
        pg_pfree(name);
        pg_pfree(mb);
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_prefix_cache_has(
    seg: *const CSiftSegment,
    key: *const c_char,
    keylen: c_int,
    scoring: bool,
    min_bound: c_int,
    mut sb_lo: u32,
    mut sb_hi: u32,
    lim: c_int,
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
        let live_ndocs = unwrap_or_raise(seg_live_ndocs(&mut *seg.cast_mut()));
        let probe = make_prefix_probe(
            &*seg, live_ndocs, sb_lo, sb_hi, scoring, min_bound, key, keylen,
        );
        sift_rs_prefix_cache_has(&probe, lim)
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn make_prefix_probe(
    seg: &CSiftSegment,
    live_ndocs: u64,
    sb_lo: u32,
    sb_hi: u32,
    scoring: bool,
    min_bound: c_int,
    key: *const c_char,
    keylen: c_int,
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
unsafe fn seg_live_ndocs(seg: &mut CSiftSegment) -> Result<u64, SiftError> {
    let (mut ndocs, mut sum_dl) = (0u64, 0u64);
    call_host(|eb| unsafe {
        seg_live_totals_rs(seg, &mut ndocs, &mut sum_dl, eb)
            .err()
            .unwrap_or(sift_abi::SiftStatus::Ok)
    })?;
    Ok(ndocs)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn prefix_union(
    seg: *mut CSiftSegment,
    m: *mut CSiftTermMatcher,
    key: *const c_char,
    keylen: c_int,
    ref_p: *const CSiftScoreRef,
    scoring: bool,
    min_bound: c_int,
    mut sb_lo: u32,
    mut sb_hi: u32,
    mcxt: *mut sift_abi::HostMemCtx,
    info: *mut SiftTermInfo,
    left_out: *mut u8,
) -> Result<(*const u8, bool), SiftError> {
    unsafe {
        let h = (*seg).hdr;
        let cached =
            !key.is_null() && keylen <= SIFT_PREFIX_KEY_MAX as i32 && pg_cache_limit_bytes() > 0;
        sb_lo = sb_lo.max((*h).sb_lo);
        sb_hi = sb_hi.min((*h).sb_hi);
        if sb_lo > sb_hi {
            *info = sift_pg_base::zero::FromZeros::new_zeroed();
            (*info).slot = -1;
            sift_pg_base::guard::write_opt(left_out, 0);
            return Ok((ptr::null(), false));
        }
        if cached {
            let live_ndocs = seg_live_ndocs(&mut *seg)?;
            let mut cached_blob = ptr::null();
            let probe = make_prefix_probe(
                &*seg, live_ndocs, sb_lo, sb_hi, scoring, min_bound, key, keylen,
            );
            let id = sift_rs_prefix_cache_pin(&probe, info, left_out, &mut cached_blob);
            if id != 0 {
                rs_register_drop(
                    mcxt,
                    core::ptr::with_exposed_provenance_mut(id as usize),
                    prefix_unpin_void,
                );
                return Ok((cached_blob, true));
            }
        }
        let (mut left, mut nterms, mut blob) = (0u8, 0u64, ptr::null());
        call_host(|eb| {
            sift_rs_r3_prefix_union_build(
                seg,
                m.cast(),
                ref_p,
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
            )
        })?;
        if cached {
            let live_ndocs = seg_live_ndocs(&mut *seg)?;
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
            sift_rs_prefix_cache_put(
                pg_rel_locator((*seg).index),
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
                pg_cache_limit_bytes(),
                pg_cache_tick(),
                pg_cache_stress(),
            );
            pg_cache_unlock();
        }
        sift_pg_base::guard::write_opt(left_out, left);
        Ok((blob, false))
    }
}
