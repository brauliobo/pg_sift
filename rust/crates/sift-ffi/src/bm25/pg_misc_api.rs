//! Direct PostgreSQL-only C-ABI entrypoints for BM25 estimate cache, analyzer index config,
//! and amscan query scoping (replaces `src/bm25/estimate.c`, `src/bm25/analyze/index.c`,
//! and query scoping from `src/bm25/amscan.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::analyze::SIFT_FIELDS_BYTES;

use crate::bm25::eval_abi::{CSiftIndexState, r3_eval_max_expansions};
use crate::bm25::eval_api::{CSiftEstimate, CSiftQuerySrc};
use crate::bm25::host::{r3_host_alloc, r3_host_mcxt_current, r3_host_pfree};
use crate::bm25::pg_build_plan::{sift_rs_bm25_count_fields, sift_rs_bm25_derive_key_fields};
use crate::bm25::pg_helpers::{
    sift_rs_est_cache_bytes, sift_rs_est_cache_drop_prefix, sift_rs_est_cache_evict_all,
    sift_rs_est_cache_evict_one, sift_rs_est_cache_find, sift_rs_est_cache_oldest,
    sift_rs_est_cache_store,
};
use crate::bm25_engine::analyze_api::{
    sift_analyze_validate_fields, sift_analyzer_config_set_synthetic,
    sift_analyzer_config_with_fields, sift_analyzer_create,
};
use crate::bm25_engine::query_api::{check_r3, copy_c_field, sift_query_analyze, sift_query_parse};
use crate::bm25_engine::{SiftAnalyzerConfig, SiftQNode, SiftQuery};

const ESTIMATE_MEMO_MAX_KEY: usize = 8192;

#[allow(unused_imports)]
use crate::abi::consts::SQ_AND;
#[allow(unused_imports)]
use crate::abi::consts::SQ_FUZZY;
#[allow(unused_imports)]
use crate::abi::consts::SQ_NOT;
#[allow(unused_imports)]
use crate::abi::consts::SQ_OR;
#[allow(unused_imports)]
use crate::abi::consts::SQ_PHRASE;
#[allow(unused_imports)]
use crate::abi::consts::SQ_PREFIX;
#[allow(unused_imports)]
use crate::abi::consts::SQ_REGEX;
#[allow(unused_imports)]
use crate::abi::consts::SQ_TERM;
#[allow(unused_imports)]
use crate::abi::consts::SQ_WILDCARD;

#[repr(C)]
#[derive(Copy, Clone)]
struct EstimateKeyHead {
    locator: CRelFileLocator,
    dirver: u32,
    max_expansions: c_int,
}

use crate::bm25::host_ops::io_ops::{
    r3_host_cache_limit_bytes, r3_host_cache_stress, r3_host_cache_tick, r3_host_rel_locator,
};
use crate::bm25::host_ops::r3_pos_text_slice;

use crate::bm25::pg_cache_api::r3_pg_cache_register_extra;

#[inline]
unsafe fn r3_pg_dir_version(index: *mut c_void) -> u32 {
    unsafe { crate::r3_f1_ct_ffi::core_f1_store_abi::sift_dir_version(index) }
}
#[inline]
unsafe fn r3_pg_cache_room(bytes: usize) -> bool {
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_room(bytes) }
}
#[inline]
unsafe fn r3_pg_eval_estimate_with_errctx(
    index: *mut c_void,
    srcs: *const CSiftQuerySrc,
    nqueries: c_int,
    est: *mut CSiftEstimate,
) {
    let mut info = crate::bm25::pg_a::host_a::Bm25aIndexInfo::default();
    unsafe { crate::bm25::pg_a::host_a::bm25a_index_info(index, &mut info) };
    let mut ctx = [0u64; 25];
    unsafe {
        crate::r3_core_ffi::errctx_extlock::sift_errctx_push(ctx.as_mut_ptr().cast(), info.relid);
        crate::bm25::eval_api::sift_eval_estimate_src(index, srcs, nqueries, est);
        crate::r3_core_ffi::errctx_extlock::sift_errctx_pop(ctx.as_mut_ptr().cast());
    }
}
#[inline]
unsafe fn r3_pg_index_key_info(
    index: *mut c_void,
    opts_out: *mut *const c_void,
    explicit_fields_out: *mut *const c_char,
    relname_out: *mut *const c_char,
    attnames_out: *mut *const c_char,
    attnames_cap: c_int,
) -> c_int {
    let mut a = crate::bm25::pg_a::host_a::Bm25aCall::default();
    let mut eb = SiftErrBuf::zeroed();
    a.i[0] = 4;
    a.i[1] = i64::from(attnames_cap);
    a.p[0] = index;
    a.p[1] = attnames_out.cast();
    let st = unsafe { crate::bm25::pg_a::host_a::bm25a_leaf_sys(70, &mut a, &mut eb) };
    unsafe { check_r3(st, &eb) };
    unsafe {
        *opts_out = a.p[2];
        *explicit_fields_out = a.p[3].cast();
        *relname_out = a.p[4].cast();
    }
    a.i[2] as c_int
}

/* =========================================================================
 * 1. Estimate LRU Cache (`bm25/estimate.c`)
 * ========================================================================= */

static EST_REG: AtomicBool = AtomicBool::new(false);

fn build_estimate_key(
    index: *mut c_void,
    srcs: *const CSiftQuerySrc,
    nqueries: c_int,
) -> Option<Vec<u8>> {
    // SAFETY: reads index locator, dir version, and text slices from `srcs`.
    unsafe {
        let head = EstimateKeyHead {
            locator: *r3_host_rel_locator(index),
            dirver: r3_pg_dir_version(index),
            max_expansions: r3_eval_max_expansions(),
        };
        let mut buf = Vec::with_capacity(128);
        let hbytes = core::slice::from_raw_parts(
            (&raw const head).cast::<u8>(),
            size_of::<EstimateKeyHead>(),
        );
        if buf.len() + hbytes.len() > ESTIMATE_MEMO_MAX_KEY {
            return None;
        }
        buf.extend_from_slice(hbytes);
        for i in 0..(nqueries.max(0) as usize) {
            let src = &*srcs.add(i);
            if src.any {
                let marker: [c_int; 2] = [-1, src.ntexts];
                let mbytes = core::slice::from_raw_parts(
                    marker.as_ptr().cast::<u8>(),
                    size_of::<[c_int; 2]>(),
                );
                if buf.len() + mbytes.len() > ESTIMATE_MEMO_MAX_KEY {
                    return None;
                }
                buf.extend_from_slice(mbytes);
            }
            for j in 0..(src.ntexts.max(0) as usize) {
                let mut tptr: *const c_char = ptr::null();
                let mut tlen: c_int = 0;
                r3_pos_text_slice(*src.texts.add(j), &mut tptr, &mut tlen);
                let nbytes =
                    core::slice::from_raw_parts((&raw const tlen).cast::<u8>(), size_of::<c_int>());
                let need = nbytes.len() + (tlen.max(0) as usize);
                if buf.len() + need > ESTIMATE_MEMO_MAX_KEY {
                    return None;
                }
                buf.extend_from_slice(nbytes);
                if tlen > 0 {
                    buf.extend_from_slice(core::slice::from_raw_parts(
                        tptr.cast::<u8>(),
                        tlen as usize,
                    ));
                }
            }
        }
        Some(buf)
    }
}

/// Evaluates or fetches cached planner estimate for plain text queries (`sift_estimate_cached`).
///
/// # Safety
/// `index`, `queries`, and `est` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_estimate_cached(
    index: *mut c_void,
    queries: *mut *mut c_void,
    nqueries: c_int,
    est: *mut CSiftEstimate,
) {
    let mut srcs = [CSiftQuerySrc {
        texts: ptr::null_mut(),
        ntexts: 1,
        any: false,
    }; 16];
    let n = nqueries.max(0) as usize;
    if n <= srcs.len() {
        for (i, slot) in srcs.iter_mut().take(n).enumerate() {
            // SAFETY: `queries.add(i)` is valid.
            slot.texts = unsafe { queries.add(i) };
        }
        // SAFETY: delegates to `sift_estimate_cached_src`.
        unsafe { sift_estimate_cached_src(index, srcs.as_ptr(), nqueries, est) };
        return;
    }
    let mut raw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates temporary `CSiftQuerySrc` array in `CurrentMemoryContext`.
    let st = unsafe {
        r3_host_alloc(
            r3_host_mcxt_current(),
            n * size_of::<CSiftQuerySrc>(),
            false,
            false,
            &mut raw,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    let ptr_s = raw.cast::<CSiftQuerySrc>();
    // SAFETY: initializes `ptr_s[..n]`, computes estimate, and frees `ptr_s`.
    unsafe {
        for i in 0..n {
            *ptr_s.add(i) = CSiftQuerySrc {
                texts: queries.add(i),
                ntexts: 1,
                any: false,
            };
        }
        sift_estimate_cached_src(index, ptr_s, nqueries, est);
        r3_host_pfree(raw);
    }
}

/// Evaluates or fetches cached planner estimate for `SiftQuerySrc[]` (`sift_estimate_cached_src`).
///
/// # Safety
/// `index`, `srcs`, and `est` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_estimate_cached_src(
    index: *mut c_void,
    srcs: *const CSiftQuerySrc,
    nqueries: c_int,
    est: *mut CSiftEstimate,
) {
    let key_opt = build_estimate_key(index, srcs, nqueries);
    let hit = if let Some(ref k) = key_opt {
        // SAFETY: queries Rust estimate cache.
        unsafe { sift_rs_est_cache_find(k.as_ptr(), k.len(), r3_host_cache_tick(), est.cast()) }
    } else {
        false
    };
    if hit {
        return;
    }
    // Copy key into host memory or drop `Vec` BEFORE calling PG errctx/estimate (which may longjmp!).
    let key_len = key_opt.as_ref().map_or(0, Vec::len);
    let mut key_copy: *mut u8 = ptr::null_mut();
    if let Some(k) = key_opt {
        let mut raw: *mut c_void = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: copies key into `CurrentMemoryContext` so `Vec` drops before fallible call.
        let st = unsafe {
            r3_host_alloc(
                r3_host_mcxt_current(),
                key_len.max(1),
                false,
                false,
                &mut raw,
                &mut eb,
            )
        };
        if st == SiftStatus::Ok {
            key_copy = raw.cast::<u8>();
            // SAFETY: `key_copy` has `key_len` writable bytes.
            unsafe { ptr::copy_nonoverlapping(k.as_ptr(), key_copy, key_len) };
        }
        drop(k);
    }
    // SAFETY: zero live `Drop` locals; runs `sift_eval_estimate_src` inside PG `sift_errctx`.
    unsafe {
        r3_pg_eval_estimate_with_errctx(index, srcs, nqueries, est);
        if !key_copy.is_null() {
            let limit = r3_host_cache_limit_bytes();
            if limit > 0 && r3_pg_cache_room(key_len + 2048) {
                if !EST_REG.load(Ordering::Relaxed) {
                    r3_pg_cache_register_extra(
                        0,
                        c"bm25_estimate".as_ptr(),
                        sift_rs_est_cache_oldest,
                        sift_rs_est_cache_evict_one,
                        Some(sift_rs_est_cache_evict_all),
                        Some(sift_rs_est_cache_bytes),
                    );
                    EST_REG.store(true, Ordering::Relaxed);
                }
                sift_rs_est_cache_store(
                    key_copy,
                    key_len,
                    est.cast(),
                    limit,
                    r3_host_cache_tick(),
                    r3_host_cache_stress(),
                );
            }
            r3_host_pfree(key_copy.cast());
        }
    }
}

/// Drops cached estimates for `loc` (`sift_estimate_drop_file`).
///
/// # Safety
/// `loc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_estimate_drop_file(loc: *const CRelFileLocator) {
    // SAFETY: drops prefix matching `loc`.
    unsafe { sift_rs_est_cache_drop_prefix(loc.cast::<u8>(), size_of::<CRelFileLocator>()) };
}

/* =========================================================================
 * 2. Analyzer Config from PG Index (`bm25/analyze/index.c`)
 * ========================================================================= */

/// Builds `SiftAnalyzerConfig` for PG `Relation index` (`sift_analyzer_config_from_index`).
///
/// # Safety
/// `index` and `cfg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyzer_config_from_index(
    index: *mut c_void,
    cfg: *mut SiftAnalyzerConfig,
) {
    let mut opts: *const c_void = ptr::null();
    let mut explicit_fields: *const c_char = ptr::null();
    let mut relname: *const c_char = ptr::null();
    let mut attnames = [ptr::null::<c_char>(); 32];
    // SAFETY: reads PG index options, explicit fields, and key column names.
    unsafe {
        let nkey = r3_pg_index_key_info(
            index,
            &mut opts,
            &mut explicit_fields,
            &mut relname,
            attnames.as_mut_ptr(),
            attnames.len() as c_int,
        );
        if nkey <= 1 {
            sift_analyzer_config_with_fields(opts, explicit_fields, cfg);
            return;
        }
        let nnamed = sift_rs_bm25_count_fields(explicit_fields);
        if nnamed > 0 {
            if nnamed != nkey {
                let rname = core::ffi::CStr::from_ptr(relname)
                    .to_str()
                    .unwrap_or("sift");
                let mut eb = SiftErrBuf::zeroed();
                eb.status = SiftStatus::ErrHostPropagate as u32;
                eb.arg0 = 0x0308_0082; // ERRCODE_INVALID_PARAMETER_VALUE (22023)
                let msg = format!(
                    "sift index \"{rname}\": fields names {nnamed} sections, the index has {nkey} key columns"
                );
                copy_c_field(&mut eb.msg, &mut eb.msg_len, &msg);
                copy_c_field(
                    &mut eb.hint,
                    &mut eb.hint_len,
                    "Name one field for each key column, or leave fields out to take the column names.",
                );
                drop(msg);
                check_r3(SiftStatus::ErrHostPropagate, &eb);
            }
            sift_analyzer_config_with_fields(opts, explicit_fields, cfg);
            return;
        }
        let mut names = [0; SIFT_FIELDS_BYTES];
        sift_rs_bm25_derive_key_fields(attnames.as_ptr(), nkey, names.as_mut_ptr(), names.len());
        sift_analyze_validate_fields(names.as_ptr());
        sift_analyzer_config_with_fields(opts, names.as_ptr(), cfg);
    }
}

/* =========================================================================
 * 6. AmScan query field scoping (`bm25/amscan.c`)
 * ========================================================================= */

unsafe fn scope_to_field(n: *mut SiftQNode, field: u8) -> bool {
    // SAFETY: recursively scopes query AST leaves to `field`.
    unsafe {
        match (*n).kind {
            SQ_TERM | SQ_PREFIX | SQ_WILDCARD | SQ_FUZZY | SQ_PHRASE => {
                (*n).field = field;
                true
            }
            SQ_REGEX => false,
            SQ_AND | SQ_OR | SQ_NOT => {
                for i in 0..((*n).nchild.max(0) as usize) {
                    if !scope_to_field(*(*n).child.add(i), field) {
                        return false;
                    }
                }
                true
            }
            _ => true,
        }
    }
}

/// Parses and analyzes a single-column query scoped to `attno` (`sift_am_column_query`).
///
/// # Safety
/// `st` and `q[..len]` must be valid.
pub(crate) unsafe fn sift_am_column_query(
    st: *mut CSiftIndexState,
    attno: c_int,
    q: *const c_char,
    len: c_int,
) -> *mut SiftQuery {
    // SAFETY: derives single-section analyzer config, parses/analyzes query, scopes AST to `attno`.
    unsafe {
        let mut cfg = MaybeUninit::<SiftAnalyzerConfig>::zeroed().assume_init();
        sift_analyzer_config_from_index((*st).index, &mut cfg);
        sift_analyzer_config_set_synthetic(&mut cfg, c_int::from(cfg.prefix_len), c"".as_ptr());
        let parsed = sift_query_parse(q, len);
        let a = sift_analyzer_create(&cfg, r3_host_mcxt_current());
        let query = sift_query_analyze(parsed, a);
        if scope_to_field((*query).root, attno as u8) {
            query
        } else {
            ptr::null_mut()
        }
    }
}
