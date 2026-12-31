use crate::analyze::RsAnalyzer;
use crate::analyze_api::{analyzer_in, config_of_options, invalid_option, validate_fields};
use crate::c_str_bytes;
use crate::consts::INDEX_MAX_KEYS;
use crate::entry::helpers::{
    sift_rs_est_cache_bytes, sift_rs_est_cache_drop_prefix, sift_rs_est_cache_evict_all, sift_rs_est_cache_evict_one,
    sift_rs_est_cache_find, sift_rs_est_cache_oldest, sift_rs_est_cache_store,
};
use crate::eval_abi::{CSiftIndexState, eval_max_expansions};
use crate::eval_api::{CSiftEstimate, CSiftQuerySrc};
use crate::host::unwrap_or_raise;
use crate::host::{pg_alloc, pg_mcxt_current, pg_pfree};
use crate::index_access::requests::{CacheAction, Request};
use crate::query_api::{checked_call, sift_query_analyze, sift_query_parse};
use crate::{SiftAnalyzerConfig, SiftQNode, SiftQuery};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_bm25::analyze::SIFT_FIELDS_BYTES;
use sift_bm25::build_plan::{count_explicit_fields, derive_key_field_names};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
const ESTIMATE_MEMO_MAX_KEY: usize = 8192;
use sift_pg_base::abi::consts::{
    SQ_AND, SQ_FUZZY, SQ_NOT, SQ_OR, SQ_PHRASE, SQ_PREFIX, SQ_REGEX, SQ_TERM, SQ_WILDCARD,
};
#[repr(C)]
#[derive(Copy, Clone)]
struct EstimateKeyHead {
    locator: CRelFileLocator,
    dirver: u32,
    max_expansions: c_int,
}
use crate::dispatch::io::{pg_cache_limit_bytes, pg_cache_stress, pg_cache_tick, pg_rel_locator};
use crate::dispatch::pos_text_slice;
use crate::entry::cache_api::pg_cache_register_extra;
unsafe fn pg_eval_estimate_with_errctx(
    index: *mut HostRel,
    srcs: *const CSiftQuerySrc,
    nqueries: c_int,
    est: *mut CSiftEstimate,
) {
    let mut info = crate::index_access::host::system::Bm25aIndexInfo::default();
    unsafe { crate::index_access::host::system::bm25a_index_info(index, &mut info) };
    let mut ctx = [0u64; 25];
    unsafe {
        crate::bm25::sift_errctx_push(ctx.as_mut_ptr().cast(), info.relid);
        crate::eval_api::sift_eval_estimate_src(index, srcs, nqueries, est);
        crate::bm25::sift_errctx_pop(ctx.as_mut_ptr().cast());
    }
}
static EST_REG: AtomicBool = AtomicBool::new(false);
fn build_estimate_key(index: *mut HostRel, srcs: *const CSiftQuerySrc, nqueries: c_int) -> Option<Vec<u8>> {
    unsafe {
        let head = EstimateKeyHead {
            locator: *pg_rel_locator(index),
            dirver: crate::bm25::sift_dir_version(index),
            max_expansions: eval_max_expansions(),
        };
        let mut buf = Vec::with_capacity(128);
        let hbytes = sift_pg_base::guard::opt_slice((&raw const head).cast::<u8>(), size_of::<EstimateKeyHead>());
        if buf.len() + hbytes.len() > ESTIMATE_MEMO_MAX_KEY {
            return None;
        }
        buf.extend_from_slice(hbytes);
        for i in 0..(nqueries.max(0) as usize) {
            let src = &*srcs.add(i);
            if src.any {
                let marker: [c_int; 2] = [-1, src.ntexts];
                let mbytes = sift_pg_base::guard::opt_slice(marker.as_ptr().cast::<u8>(), size_of::<[c_int; 2]>());
                if buf.len() + mbytes.len() > ESTIMATE_MEMO_MAX_KEY {
                    return None;
                }
                buf.extend_from_slice(mbytes);
            }
            for j in 0..(src.ntexts.max(0) as usize) {
                let mut tptr = ptr::null();
                let mut tlen: c_int = 0;
                pos_text_slice(*src.texts.add(j), &mut tptr, &mut tlen);
                let nbytes = tlen.to_ne_bytes();
                let need = nbytes.len() + (tlen.max(0) as usize);
                if buf.len() + need > ESTIMATE_MEMO_MAX_KEY {
                    return None;
                }
                buf.extend_from_slice(&nbytes);
                if tlen > 0 {
                    buf.extend_from_slice(sift_pg_base::guard::opt_slice(tptr.cast::<u8>(), tlen.max(0) as usize));
                }
            }
        }
        Some(buf)
    }
}
pub unsafe fn sift_estimate_cached(
    index: *mut HostRel,
    queries: *mut *mut sift_abi::handles::Varlena,
    nqueries: c_int,
    est: &mut CSiftEstimate,
) {
    unsafe {
        let mut srcs = [CSiftQuerySrc { texts: ptr::null_mut(), ntexts: 1, any: false }; 16];
        let n = nqueries.max(0) as usize;
        if n <= srcs.len() {
            for (i, slot) in srcs.iter_mut().take(n).enumerate() {
                slot.texts = queries.add(i);
            }
            {
                sift_estimate_cached_src(index, srcs.as_ptr(), nqueries, est)
            };
            return;
        }
        let mut raw = ptr::null_mut();

        checked_call(|eb| pg_alloc(pg_mcxt_current(), n * size_of::<CSiftQuerySrc>(), false, false, &mut raw, eb));
        let ptr_s = raw.cast::<CSiftQuerySrc>();

        for i in 0..n {
            *ptr_s.add(i) = CSiftQuerySrc { texts: queries.add(i), ntexts: 1, any: false };
        }
        sift_estimate_cached_src(index, ptr_s, nqueries, est);
        pg_pfree(raw);
    }
}
pub unsafe fn sift_estimate_cached_src(
    index: *mut HostRel,
    srcs: *const CSiftQuerySrc,
    nqueries: c_int,
    est: *mut CSiftEstimate,
) {
    unsafe {
        let key_opt = build_estimate_key(index, srcs, nqueries);
        let hit =
            if let Some(ref k) = key_opt { sift_rs_est_cache_find(&k, pg_cache_tick(), est.cast()) } else { false };
        if hit {
            return;
        }
        let key_len = key_opt.as_ref().map_or(0, Vec::len);
        let mut key_copy: *mut u8 = ptr::null_mut();
        if let Some(k) = key_opt {
            let mut raw = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            let st = { pg_alloc(pg_mcxt_current(), key_len.max(1), false, false, &mut raw, &mut eb) };
            if st == SiftStatus::Ok {
                key_copy = raw.cast::<u8>();

                sift_pg_base::guard::copy_opt(k.as_ptr(), key_copy, key_len);
            }
            drop(k);
        }
        {
            pg_eval_estimate_with_errctx(index, srcs, nqueries, est);
            if !key_copy.is_null() {
                let limit = pg_cache_limit_bytes();
                if limit > 0 && crate::bm25::sift_cache_room(key_len + 2048) {
                    if !EST_REG.load(Ordering::Relaxed) {
                        pg_cache_register_extra(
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
                        opt_slice(key_copy, key_len),
                        est.cast(),
                        limit,
                        pg_cache_tick(),
                        pg_cache_stress(),
                    );
                }
            }
        }
    }
}
pub unsafe fn sift_estimate_drop_file(loc: *const CRelFileLocator) {
    unsafe { sift_rs_est_cache_drop_prefix(opt_slice(loc.cast::<u8>(), size_of::<CRelFileLocator>())) };
}
/* =========================================================================
 * 2. Analyzer Config from PG Index (`bm25/analyze/index.c`)
 * ========================================================================= */

/// The analyzer options of `index`. An index of several columns has a section for each.
///
/// # Safety
/// `index` must be a text index that is open.
pub unsafe fn index_analyzer_config(index: *mut HostRel) -> Result<SiftAnalyzerConfig, SiftError> {
    let mut names = [ptr::null::<c_char>(); INDEX_MAX_KEYS];
    // SAFETY: the caller holds the index open, and the request writes at most `names.len()` names.
    let info = unsafe {
        CacheAction::run_ok(|request| {
            request.action = 4;
            request.kind = names.len() as i64;
            request.context = index.cast();
            request.name = names.as_mut_ptr().cast();
        })
    }?;
    let (options, columns) = (info.callback.cast_const(), info.count as usize);
    // SAFETY: the options and the names belong to the index.
    let (named, derived) = unsafe {
        let columns: Vec<_> = names[..columns.min(names.len())].iter().map(|&name| c_str_bytes(name)).collect();
        (count_explicit_fields(c_str_bytes(info.release.cast())), derive_key_field_names(&columns, SIFT_FIELDS_BYTES))
    };
    if columns > 1 && named > 0 && named != columns {
        // SAFETY: as above.
        let name = String::from_utf8_lossy(unsafe { c_str_bytes(info.reset.cast()) });
        return Err(invalid_option(
            format!("sift index \"{name}\": fields names {named} sections, the index has {columns} key columns"),
            "Name one field for each key column, or leave fields out to take the column names.",
        ));
    }
    let derived = (columns > 1 && named == 0).then_some(&derived[..]);
    derived.map_or(Ok(()), validate_fields)?;
    // SAFETY: as above.
    unsafe { config_of_options(options.cast(), derived) }
}
/* =========================================================================
 * 6. AmScan query field scoping (`bm25/amscan.c`)
 * ========================================================================= */
unsafe fn scope_to_field(n: *mut SiftQNode, field: u8) -> bool {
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
pub(crate) unsafe fn sift_am_column_query(
    st: *mut CSiftIndexState,
    attno: c_int,
    q: *const c_char,
    len: c_int,
) -> *mut SiftQuery {
    unsafe {
        let mut config = unwrap_or_raise(index_analyzer_config((*st).index));
        config.clear_fields();
        let parsed = sift_query_parse(q, len);
        let analyzer = analyzer_in(unwrap_or_raise(RsAnalyzer::open(config)), pg_mcxt_current());
        let query = sift_query_analyze(parsed, analyzer);
        if scope_to_field((*query).root, attno as u8) { query } else { ptr::null_mut() }
    }
}
