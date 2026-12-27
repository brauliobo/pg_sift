//! SQL funcs leaf wrappers over `bm25a_leaf_funcs` in `host_pg/bm25_pg_query.c`.

use crate::index_access::guarded_call;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::SiftQuery;
use crate::entry::highlight::SiftTokenC;
use crate::index_access::host::system::Bm25aCall;
use crate::index_access::host::system::Bm25aFuncArgs;
use crate::index_access::host::system::Bm25aSupportInfo;

unsafe extern "C" {
    pub(crate) fn bm25a_leaf_funcs(
        op: c_int,
        a: *mut Bm25aCall,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn bm25a_run_in_subxact_try(
        cb: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        had_err_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) unsafe fn bm25a_fcinfo_inspect(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut Bm25aFuncArgs,
) {
    let mut a = Bm25aCall::new((fcinfo, out));
    let _ = unsafe { bm25a_leaf_funcs(0, &mut a, ptr::null_mut()) };
}
pub(crate) unsafe fn bm25a_fcinfo_set_extra(
    fcinfo: *mut sift_abi::HostCallInfo,
    extra: *mut c_void,
) {
    let mut a = Bm25aCall::new((fcinfo, extra));
    let _ = unsafe { bm25a_leaf_funcs(1, &mut a, ptr::null_mut()) };
}
pub(crate) unsafe fn bm25a_query_parse_analyze_try(
    text: *const u8,
    len: c_int,
    analyzer: *mut crate::analyze::RsAnalyzer,
) -> Result<*mut SiftQuery, SiftError> {
    unsafe {
        guarded_call(|| {
            let raw = crate::query_api::sift_query_parse(text.cast(), len);
            crate::query_api::sift_query_analyze(raw, analyzer)
        })
    }
}
pub(crate) unsafe fn bm25a_query_deparse_try(
    q: *const SiftQuery,
) -> Result<*mut c_char, SiftError> {
    guarded_call(|| unsafe { crate::query_api::sift_query_deparse(q) })
}
pub(crate) unsafe fn bm25a_query_weigh_try(
    text: *const u8,
    len: c_int,
    n: c_int,
    names: *const *const c_char,
    weights: *const f64,
) -> Result<*mut c_char, SiftError> {
    unsafe {
        guarded_call(|| {
            let raw = crate::query_api::sift_query_parse(text.cast(), len);
            let w = crate::query_api::sift_query_weigh(raw, n, names, weights);
            crate::query_api::sift_query_deparse(w)
        })
    }
}
pub(crate) unsafe fn bm25a_validate_fields_try(joined: *const c_char) -> Result<(), SiftError> {
    guarded_call(|| unsafe { crate::analyze_api::sift_analyze_validate_fields(joined) })
}
pub(crate) unsafe fn bm25a_query_match_doc_try(
    q: *const SiftQuery,
    an: *mut crate::analyze::RsAnalyzer,
    doc: *const u8,
    len: c_int,
) -> Result<bool, SiftError> {
    guarded_call(|| unsafe { crate::query_api::sift_query_match_doc(q, an, doc.cast(), len) })
}
pub(crate) unsafe fn bm25a_analyze_tokens_try(
    an: *mut crate::analyze::RsAnalyzer,
    doc: *const u8,
    len: c_int,
    toks_out: &mut *const SiftTokenC,
    ntok_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut toks = ptr::null_mut();
            *ntok_out = crate::analyze_api::sift_analyze_tokens(an, doc.cast(), len, &mut toks);
            *toks_out = toks.cast();
        })
    }
}
pub(crate) unsafe fn bm25a_key_equal_try(
    typid: u32,
    collation: u32,
    va: u64,
    vb: u64,
    out_eq: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.u = [u64::from(typid), u64::from(collation), va, vb, 0, 0];
    let st = unsafe { bm25a_leaf_funcs(10, &mut a, err) };
    if st == SiftStatus::Ok {
        *out_eq = a.b[0];
    }
    st
}
pub(crate) struct MatchStats {
    pub rel: *mut HostRel,
    pub expr: *mut c_void,
    pub query: *mut c_void,
    pub vardata: *mut c_void,
}

pub(crate) unsafe fn bm25a_matchsel_extract_try(
    root: *mut c_void,
    args: *mut c_void,
    var_relid: c_int,
) -> Result<Option<MatchStats>, SiftError> {
    let a = unsafe {
        Bm25aCall::new((root, args))
            .ints([i64::from(var_relid)])
            .invoke(bm25a_leaf_funcs, 13)
    }?;
    let [_, _, rel, expr, query, vardata, ..] = a.p;
    Ok(a.b[0].then_some(MatchStats {
        rel: rel.cast(),
        expr,
        query,
        vardata,
    }))
}
pub(crate) unsafe fn bm25a_release_varstats(vardata: *mut c_void) {
    let mut a = Bm25aCall::new((vardata,));
    let _ = unsafe { bm25a_leaf_funcs(14, &mut a, ptr::null_mut()) };
}
pub(crate) unsafe fn bm25a_support_inspect_try(
    req: *mut c_void,
    out: *mut Bm25aSupportInfo,
) -> Result<(), SiftError> {
    unsafe { Bm25aCall::new((req, out)).invoke(bm25a_leaf_funcs, 15) }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_support_sel_try(req: *mut c_void) -> Result<MatchStats, SiftError> {
    let a = unsafe { Bm25aCall::new((req,)).invoke(bm25a_leaf_funcs, 19) }?;
    let [_, rel, expr, query, vardata, ..] = a.p;
    Ok(MatchStats {
        rel: rel.cast(),
        expr,
        query,
        vardata,
    })
}
pub(crate) unsafe fn bm25a_support_set_sel(req: *mut c_void, sel: f64) {
    let mut a = Bm25aCall::new((req,)).floats([sel]);
    let _ = unsafe { bm25a_leaf_funcs(20, &mut a, ptr::null_mut()) };
}
