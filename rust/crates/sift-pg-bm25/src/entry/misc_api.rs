use crate::analyze::RsAnalyzer;
use crate::analyze_api::{analyzer_in, config_of_options, invalid_option, validate_fields};
use crate::c_str_bytes;
use crate::consts::INDEX_MAX_KEYS;
use crate::entry::helpers::{
    sift_rs_est_cache_bytes, sift_rs_est_cache_drop_prefix, sift_rs_est_cache_evict_all, sift_rs_est_cache_evict_one,
    sift_rs_est_cache_find, sift_rs_est_cache_oldest, sift_rs_est_cache_store,
};
use crate::eval_abi::eval_max_expansions;
use crate::eval_api::QuerySource;
use crate::host::pg_mcxt_current;
use crate::host::unwrap_or_raise;
use crate::index_access::requests::{CacheAction, Request};
use crate::query_api::{sift_query_analyze, sift_query_parse};
use crate::{SiftAnalyzerConfig, SiftQNode, SiftQuery};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_bm25::analyze::SIFT_FIELDS_BYTES;
use sift_bm25::build_plan::{count_explicit_fields, derive_key_field_names};
use sift_bm25::estimate_cache::EstimateVal;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields;
const ESTIMATE_MEMO_MAX_KEY: usize = 8192;
use sift_pg_base::abi::consts::{
    SQ_AND, SQ_FUZZY, SQ_NOT, SQ_OR, SQ_PHRASE, SQ_PREFIX, SQ_REGEX, SQ_TERM, SQ_WILDCARD,
};
fn locator_key(loc: &CRelFileLocator) -> [u8; 12] {
    let mut key = [0; 12];
    for (word, value) in key.as_chunks_mut::<4>().0.iter_mut().zip([loc.spc_oid, loc.db_oid, loc.rel_number]) {
        *word = value.to_ne_bytes();
    }
    key
}
use crate::caches_api::CacheRegistration;
use crate::dispatch::io::{pg_cache_limit_bytes, pg_cache_stress, pg_cache_tick, pg_rel_locator};
fn build_estimate_key(index: &HostRel, sources: &[QuerySource<'_>]) -> Option<Vec<u8>> {
    let mut buf = Vec::with_capacity(128);
    unsafe {
        buf.extend_from_slice(&locator_key(&*pg_rel_locator(index)));
        buf.extend_from_slice(&crate::bm25::sift_dir_version(index).to_ne_bytes());
        buf.extend_from_slice(&eval_max_expansions().to_ne_bytes());
    }
    for src in sources {
        let texts = match src {
            QuerySource::One(text) => core::slice::from_ref(text),
            QuerySource::Any(texts) => {
                buf.extend_from_slice(&(-1i32).to_ne_bytes());
                buf.extend_from_slice(&(texts.len() as i32).to_ne_bytes());
                texts.as_slice()
            }
        };
        for text in texts {
            if buf.len() + size_of::<i32>() + text.len() > ESTIMATE_MEMO_MAX_KEY {
                return None;
            }
            buf.extend_from_slice(&(text.len() as i32).to_ne_bytes());
            buf.extend_from_slice(text);
        }
    }
    Some(buf)
}
pub(crate) unsafe fn sift_estimate_cached_src(
    index: &HostRel,
    sources: &[QuerySource<'_>],
) -> Result<EstimateVal, SiftError> {
    let key = build_estimate_key(index, sources);
    if let Some(hit) = key.as_ref().and_then(|k| sift_rs_est_cache_find(k, pg_cache_tick())) {
        return Ok(hit);
    }
    crate::host::guarded(|| unsafe {
        let mut ctx = [0u64; 25];
        crate::bm25::sift_errctx_push(ctx.as_mut_ptr().cast(), index.oid());
        let est = crate::eval_api::sift_eval_estimate_src(index, sources);
        crate::bm25::sift_errctx_pop(ctx.as_mut_ptr().cast());
        if let Some(key) = &key {
            let limit = pg_cache_limit_bytes();
            if limit > 0 && crate::bm25::sift_cache_room(key.len() + 2048) {
                static KIND: CacheRegistration = CacheRegistration::new(
                    c"bm25_estimate",
                    crate::caches_api::CacheCallbacks {
                        oldest: sift_rs_est_cache_oldest,
                        evict_one: sift_rs_est_cache_evict_one,
                        evict_all: Some(sift_rs_est_cache_evict_all),
                        bytes: Some(sift_rs_est_cache_bytes),
                    },
                );
                KIND.register();
                sift_rs_est_cache_store(key, est, limit, pg_cache_tick(), pg_cache_stress());
            }
        }
        Ok(est)
    })
}
pub fn sift_estimate_drop_file(loc: &CRelFileLocator) {
    sift_rs_est_cache_drop_prefix(&locator_key(loc));
}
/// The analyzer options of `index`. An index of several columns has a section for each.
///
/// # Safety
/// `index` must be a text index that is open.
pub unsafe fn index_analyzer_config(index: &HostRel) -> Result<SiftAnalyzerConfig, SiftError> {
    let mut names = [ptr::null::<c_char>(); INDEX_MAX_KEYS];
    // SAFETY: the caller holds the index open, and the request writes at most `names.len()` names.
    let info = unsafe {
        CacheAction::run_ok(|request| {
            request.action = 4;
            request.kind = names.len() as i64;
            request.context = index.as_ptr().cast();
            request.name = names.as_mut_ptr().cast();
        })
    }?;
    let (options, columns) = (info.options, info.count as usize);
    // SAFETY: the options and the names belong to the index.
    let (named, derived) = unsafe {
        let columns: Vec<_> = names[..columns.min(names.len())].iter().map(|&name| c_str_bytes(name)).collect();
        (count_explicit_fields(c_str_bytes(info.fields)), derive_key_field_names(&columns, SIFT_FIELDS_BYTES))
    };
    if columns > 1 && named > 0 && named != columns {
        // SAFETY: as above.
        let name = String::from_utf8_lossy(unsafe { c_str_bytes(info.index_name) });
        return Err(invalid_option(
            format!("sift index \"{name}\": fields names {named} sections, the index has {columns} key columns"),
            "Name one field for each key column, or leave fields out to take the column names.",
        ));
    }
    let derived = (columns > 1 && named == 0).then_some(&derived[..]);
    derived.map_or(Ok(()), validate_fields)?;
    // SAFETY: as above.
    unsafe { config_of_options(options.cast::<sift_abi::handles::SiftOptions>().as_ref(), derived) }
}
/* =========================================================================
 * 6. AmScan query field scoping (`bm25/amscan.c`)
 * ========================================================================= */
unsafe fn scope_to_field(n: &mut SiftQNode, field: u8) -> bool {
    unsafe {
        match n.kind {
            SQ_TERM | SQ_PREFIX | SQ_WILDCARD | SQ_FUZZY | SQ_PHRASE => {
                n.field = field;
                true
            }
            SQ_REGEX => false,
            SQ_AND | SQ_OR | SQ_NOT => n.children_mut().all(|child| scope_to_field(child, field)),
            _ => true,
        }
    }
}
pub(crate) unsafe fn sift_am_column_query<'a>(
    state: &'a mut crate::eval_abi::CSiftIndexState,
    attno: c_int,
    q: &[u8],
) -> Option<&'a mut SiftQuery> {
    unsafe {
        let mut config = state.analyzer().config;
        config.clear_fields();
        let parsed = sift_query_parse(q.as_ptr().cast(), q.len() as c_int);
        let analyzer = analyzer_in(unwrap_or_raise(RsAnalyzer::open(config)), pg_mcxt_current().as_ref());
        let query = sift_query_analyze(parsed, core::ptr::from_mut(analyzer));
        let query = &mut *query;
        scope_to_field(query.root_mut(), attno as u8).then_some(query)
    }
}
