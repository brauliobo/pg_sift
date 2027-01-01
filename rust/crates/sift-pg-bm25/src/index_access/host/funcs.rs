use crate::SiftQuery;
use crate::analyze::RsAnalyzer;
use crate::index_access::host::system::{Bm25aFuncArgs, Bm25aSupportInfo};
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use crate::planner_maintenance::plan::ast::{PlanList, PlanNode, PlanRoot};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
unsafe extern "C" {
    pub(crate) fn bm25a_run_in_subxact_try(
        cb: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        had_err_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub(crate) fn bm25a_fcinfo_inspect(fcinfo: &sift_abi::HostCallInfo, out: &mut Bm25aFuncArgs) {
    let a = requests::FunctionArgs { call: fcinfo.as_ptr().cast(), args: core::ptr::from_mut(out).cast() };
    // SAFETY: `fcinfo` is the active PostgreSQL function call and `out` is writable.
    crate::host::unwrap_or_raise(unsafe { a.invoke() });
}
pub(crate) unsafe fn bm25a_fcinfo_set_extra(fcinfo: &sift_abi::HostCallInfo, extra: *mut c_void) {
    let a = requests::FunctionExtra { call: fcinfo.as_ptr().cast(), extra: extra.cast() };
    // SAFETY: `fcinfo` is active and caller ensures `extra` lives as long as `fn_mcxt`.
    crate::host::unwrap_or_raise(unsafe { a.invoke() });
}
/// The query of `text`, in the current context.
pub(crate) fn bm25a_query_parse_analyze_try(
    text: &[u8],
    analyzer: &mut RsAnalyzer,
) -> Result<*mut SiftQuery, SiftError> {
    // SAFETY: the parser reads the text, and the query it returns is the one that is analyzed.
    guarded_call(|| unsafe {
        let raw = crate::query_api::sift_query_parse(text.as_ptr().cast(), text.len() as c_int);
        crate::query_api::sift_query_analyze(raw, analyzer)
    })
}
pub(crate) fn bm25a_query_deparse_try(q: &SiftQuery) -> Result<Vec<u8>, SiftError> {
    // SAFETY: `q` is live; `sift_query_deparse` returns a NUL-terminated C string in the current context.
    unsafe {
        let dep = guarded_call(|| crate::query_api::sift_query_deparse(q))?;
        Ok(sift_pg_base::cstr::cstr_bytes(dep).to_vec())
    }
}
pub(crate) fn bm25a_query_weigh_try(
    text: &[u8],
    names: &[std::ffi::CString],
    weights: &[f64],
) -> Result<Vec<u8>, SiftError> {
    let n = names.len().min(weights.len());
    let name_ptrs: Vec<*const c_char> = names[..n].iter().map(|s| s.as_ptr()).collect();
    // SAFETY: `text`, `name_ptrs`, and `weights` all stay live for the guarded C-ABI calls.
    unsafe {
        let dep = guarded_call(|| {
            let raw = crate::query_api::sift_query_parse(text.as_ptr().cast(), text.len() as c_int);
            let w = crate::query_api::sift_query_weigh(raw, n as c_int, name_ptrs.as_ptr(), weights.as_ptr());
            crate::query_api::sift_query_deparse(w)
        })?;
        Ok(sift_pg_base::cstr::cstr_bytes(dep).to_vec())
    }
}
pub(crate) fn bm25a_query_match_doc_try(
    query: &SiftQuery,
    analyzer: &mut RsAnalyzer,
    document: &[u8],
) -> Result<bool, SiftError> {
    let (text, length) = (document.as_ptr().cast(), document.len() as c_int);
    // SAFETY: `query` is a live analyzed query.
    guarded_call(|| unsafe { crate::query_api::sift_query_match_doc(query, analyzer, text, length) })
}
pub(crate) unsafe fn bm25a_key_equal_try(typid: u32, collation: u32, va: u64, vb: u64) -> Result<bool, SiftError> {
    let a = unsafe {
        requests::KeyEqual {
            type_id: typid.into(),
            collation: collation.into(),
            left: va,
            right: vb,
            ..Default::default()
        }
        .invoke()
    }?;
    Ok(a.equal)
}
pub(crate) struct MatchStats {
    pub rel: *mut HostRel,
    pub expr: *mut sift_abi::PgNode,
    pub query: *mut sift_abi::handles::Varlena,
    pub vardata: *mut c_void,
}
pub(crate) fn bm25a_matchsel_extract_try(
    root: PlanRoot<'_>,
    args: PlanList<'_>,
    var_relid: c_int,
) -> Result<Option<MatchStats>, SiftError> {
    let a = unsafe {
        requests::Restriction {
            relid: i64::from(var_relid),
            root: root.as_ptr().cast(),
            args: args.as_ptr().cast(),
            ..Default::default()
        }
        .invoke()
    }?;
    let requests::Restriction { rel, expr, query, vardata, .. } = a;
    Ok(a.valid.then_some(MatchStats { rel: rel.cast(), expr: expr.cast(), query: query.cast(), vardata }))
}
pub(crate) unsafe fn bm25a_release_varstats(vardata: *mut c_void) {
    let a = requests::ReleaseStats { stats: vardata.cast() };
    crate::host::unwrap_or_raise(unsafe { a.invoke() });
}
pub(crate) fn bm25a_support_inspect_try(req: PlanNode<'_>, out: &mut Bm25aSupportInfo) -> Result<(), SiftError> {
    // SAFETY: `req` is a live planner support request node and `out` is writable.
    unsafe { requests::InspectSupport { request: req.as_ptr().cast(), info: ptr::from_mut(out).cast() }.invoke() }?;
    Ok(())
}
pub(crate) fn bm25a_support_sel_try(req: PlanNode<'_>) -> Result<MatchStats, SiftError> {
    // SAFETY: `req` is a live planner support request node.
    let a = unsafe { requests::SupportStats { request: req.as_ptr().cast(), ..Default::default() }.invoke() }?;
    let requests::SupportStats { rel, expr, query, vardata, .. } = a;
    Ok(MatchStats { rel: rel.cast(), expr: expr.cast(), query: query.cast(), vardata })
}
pub(crate) fn bm25a_support_set_sel(req: PlanNode<'_>, sel: f64) {
    let a = requests::SetSelectivity { selectivity: sel, request: req.as_ptr().cast() };
    // SAFETY: `req` is a live planner support request node.
    crate::host::unwrap_or_raise(unsafe { a.invoke() });
}
