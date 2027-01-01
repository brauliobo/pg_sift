use crate::analyze::RsAnalyzer;
use crate::analyze_api::validate_fields;
use crate::bm25::index_analyzer_options;
use crate::eval_abi::{SQ_ALL, SQ_NOTHING};
use crate::guard::opt_slice;
use crate::index_access::build::progress::{
    build_info_srf_rs, keyed_indexes_rs, outfn_call_rs, support_make_index_cond_rs, support_make_match_idx_rs,
    type_outfn_setup_rs,
};
use crate::index_access::host::system::{
    Bm25aSupportInfo, bm25a_cstring_to_text_try, bm25a_datum_detoast_text_try, bm25a_key_equal_try,
    bm25a_matchsel_extract_try, bm25a_mcxt_reset, bm25a_pfree, bm25a_query_deparse_try, bm25a_query_match_doc_try,
    bm25a_query_parse_analyze_try, bm25a_query_weigh_try, bm25a_rel_oid_name_try, bm25a_run_in_subxact_try,
    bm25a_support_inspect_try, bm25a_support_sel_try, bm25a_support_set_sel,
};
use crate::index_access::index_support::{QuietCheck, call_quiet_check_rs};
use crate::index_access::safe_requests::limit;
use crate::index_access::sqlstate::{INVALID_PARAMETER_VALUE, NULL_VALUE_NOT_ALLOWED};
use crate::index_access::{check_stack_depth, pg_call};
use crate::planner_maintenance::plan::ast::{PlanList, PlanNode, PlanQuery, PlanRoot, plan_live};
use crate::query_api::sift_query_leaf_match;
use crate::{SiftAnalyzerConfig, SiftQNode, SiftQuery};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::Varlena;
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
use sift_bm25::highlight::{HighlightSet, parse_field_weights};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SQ_AND, SQ_NOT, SQ_OR, SQ_PHRASE, SQ_REGEX, SQ_TERM};
use sift_pg_base::pg::{CallArgs, McxtOps, McxtRef, PgBox, PgError, PgOwned, SqlState};
use sift_pg_base::sys::pg::Query;
const LIMIT_BOOST: c_int = 3;
const SIFT_MAX_BOOST: f64 = 1e18;
pub(crate) const DEFAULT_MATCH_SEL: f64 = 0.05;
fn analyzer_config(indexoid: u32) -> Result<SiftAnalyzerConfig, SiftError> {
    if indexoid == 0 { Ok(SiftAnalyzerConfig::default()) } else { index_analyzer_options(indexoid) }
}
pub(crate) fn index_serves_impl(indexoid: u32, analyzer: u32) -> Result<bool, SiftError> {
    if indexoid == analyzer {
        return Ok(true);
    }
    Ok(analyzer_config(indexoid)?.agrees(&analyzer_config(analyzer)?))
}
fn bind_analyzer(indexes: &[u32]) -> Result<(u32, bool), SiftError> {
    let mut dflt = false;
    for &oid in indexes {
        if index_serves_impl(oid, 0)? {
            dflt = true;
        }
    }
    let analyzer = if !dflt && !indexes.is_empty() { indexes[0] } else { 0 };
    let mut contested = false;
    for &oid in indexes {
        if !index_serves_impl(oid, analyzer)? {
            contested = true;
        }
    }
    Ok((analyzer, contested))
}
enum DetoastedText<'a> {
    Borrowed(&'a Varlena),
    Copy(PgBox<'a, Varlena>),
}
impl DetoastedText<'_> {
    /// # Safety
    /// The text datum and its context must live for the borrow.
    unsafe fn from_datum(d: u64) -> Result<Self, SiftError> {
        let text = unsafe { bm25a_datum_detoast_text_try(d) }?;
        if text.addr() == d as usize {
            Ok(Self::Borrowed(unsafe { &*text }))
        } else {
            unsafe { PgBox::from_raw(text) }
                .map(Self::Copy)
                .ok_or_else(|| SiftError::invariant("missing detoasted text"))
        }
    }
    fn bytes(&self) -> &[u8] {
        let text = match self {
            Self::Borrowed(t) => *t,
            Self::Copy(t) => t,
        };
        unsafe { crate::dispatch::pos_text_slice(text) }
    }
}
struct MatchCache {
    index: u32,
    qtext: Vec<u8>,
    analyzer: RsAnalyzer,
    hl: Option<HighlightSet>,
    outfn: Option<sift_pg_sys::pg::FmgrInfo>,
}
struct MatchSlot<'a> {
    mcxt: McxtRef<'a>,
    state: PgOwned<'a, MatchCache>,
    query: Option<&'a SiftQuery>,
}
/// # Safety
/// The function manager reserves its extra slot for this match call.
unsafe fn with_match_cache<R>(
    fcinfo: &HostCallInfo,
    q_bytes: &[u8],
    index: u32,
    body: impl FnOnce(&mut MatchCache, &SiftQuery, McxtRef<'_>) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    let info = unsafe { &mut *(*fcinfo.as_ptr().cast::<sift_pg_sys::pg::FunctionCallInfoBaseData>()).flinfo };
    let parent = unsafe { McxtRef::from_raw(info.fn_mcxt.cast()) };
    let slot = match unsafe { info.fn_extra.cast::<MatchSlot<'_>>().as_mut() } {
        Some(slot) => slot,
        None => {
            let state = parent.own(MatchCache {
                index: 0,
                qtext: Vec::new(),
                analyzer: RsAnalyzer::open(SiftAnalyzerConfig::default())?,
                hl: None,
                outfn: None,
            })?;
            let child = super::create_child_mcxt(parent, c"sift match", false)?;
            let mcxt = unsafe { McxtRef::from_raw(child) };
            let slot = parent.boxed(MatchSlot { mcxt, state, query: None })?.leak();
            info.fn_extra = ptr::from_mut(slot).cast();
            slot
        }
    };
    let c = slot.state.get().ok_or_else(|| SiftError::invariant("match cache has ended"))?;
    let query = match slot.query {
        Some(q) if c.index == index && c.qtext == q_bytes => q,
        _ => {
            slot.query = None;
            c.hl = None;
            unsafe { bm25a_mcxt_reset(Some(slot.mcxt)) };
            let query = slot.mcxt.switch(|| {
                c.analyzer = RsAnalyzer::open(analyzer_config(index)?)?;
                bm25a_query_parse_analyze_try(q_bytes, &mut c.analyzer)
            })?;
            let query = unsafe { &*query };
            c.qtext.clear();
            c.qtext.extend_from_slice(q_bytes);
            c.index = index;
            slot.query = Some(query);
            query
        }
    };
    body(c, query, parent)
}
fn hl_populate(hl: &mut HighlightSet, node: Option<&SiftQNode>) -> Result<(), SiftError> {
    let Some(n) = node else {
        return Ok(());
    };
    check_stack_depth()?;
    // SAFETY: `n` is a live `SiftQNode` with valid child/term arrays.
    unsafe {
        match n.kind {
            SQ_AND | SQ_OR => {
                for &child in opt_slice(n.child, n.nchild.max(0) as usize) {
                    hl_populate(hl, child.as_ref())?;
                }
            }
            SQ_PHRASE => {
                let count = n.nterms.max(0) as usize;
                for (&tp, &tl) in opt_slice(n.terms, count).iter().zip(opt_slice(n.termlens, count)) {
                    hl.add_exact(opt_slice(tp.cast::<u8>(), tl.max(0) as usize));
                }
            }
            SQ_TERM => {
                hl.add_exact(opt_slice(n.text.cast::<u8>(), n.textlen.max(0) as usize));
            }
            SQ_NOT | SQ_NOTHING | SQ_ALL => {}
            _ => hl.add_wild(ptr::from_ref(n) as usize),
        }
    }
    Ok(())
}
fn has_regex_node(node: Option<&SiftQNode>) -> Result<bool, SiftError> {
    let Some(n) = node else {
        return Ok(false);
    };
    check_stack_depth()?;
    if n.kind == SQ_REGEX {
        return Ok(true);
    }
    // SAFETY: `n` is a live `SiftQNode` with valid child array.
    for &child in unsafe { opt_slice(n.child, n.nchild.max(0) as usize) } {
        if has_regex_node(unsafe { child.as_ref() })? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn parse_query_impl(fcinfo: &HostCallInfo) -> Result<Option<*mut Varlena>, SiftError> {
    let args = fcinfo.args();
    if args.is_null(0) {
        return Ok(None);
    }
    let idx = args.value::<u32>(1);
    let mut analyzer = RsAnalyzer::open(analyzer_config(idx)?)?;
    // SAFETY: argument 0 of `sift_parse_query` is a non-null text Datum.
    let q_text = unsafe { DetoastedText::from_datum(args.value::<i64>(0) as u64) }?;
    let q = bm25a_query_parse_analyze_try(q_text.bytes(), &mut analyzer)?;
    // SAFETY: `q` was just returned by `bm25a_query_parse_analyze_try`.
    let dep = bm25a_query_deparse_try(unsafe { &*q })?;
    bm25a_cstring_to_text_try(&dep).map(Some)
}
fn field_query_impl(fcinfo: &HostCallInfo) -> Result<Option<*mut Varlena>, SiftError> {
    let args = fcinfo.args();
    if args.is_null(0) {
        return Ok(None);
    }
    if args.is_null(1) {
        return Err(PgError::new(NULL_VALUE_NOT_ALLOWED, "the fields to weigh are required").into());
    }
    // SAFETY: argument 1 of `sift_field_query` is a non-null text Datum.
    let f_text = unsafe { DetoastedText::from_datum(args.value::<i64>(1) as u64) }?;
    let spec = core::str::from_utf8(f_text.bytes()).map_err(|_| {
        PgError::new(INVALID_PARAMETER_VALUE, "invalid UTF-8 in field weights")
            .hint("Write the fields with their weights: \"title^3, body\".")
    })?;
    let max_b = limit(LIMIT_BOOST, SIFT_MAX_BOOST as u64) as f64;
    let (names, weights, joined) = parse_field_weights(spec, max_b).map_err(|e| {
        let hint = if matches!(e.kind(), sift_host::SiftErrorKind::Range { .. }) {
            format!("A weight is a number above 0 and up to {max_b:}: \"title^3, body\".")
        } else {
            "Write the fields with their weights: \"title^3, body\".".to_owned()
        };
        PgError::new(INVALID_PARAMETER_VALUE, e.to_string()).hint(&hint)
    })?;
    validate_fields(joined.as_bytes())?;
    let name_cs: Vec<std::ffi::CString> =
        names.iter().map(|s| std::ffi::CString::new(s.as_str()).unwrap_or_default()).collect();
    // SAFETY: argument 0 of `sift_field_query` is a non-null text Datum.
    let q_text = unsafe { DetoastedText::from_datum(args.value::<i64>(0) as u64) }?;
    let dep_bytes = bm25a_query_weigh_try(q_text.bytes(), &name_cs, &weights)?;
    if !args.is_null(2) {
        let idx_oid = args.value::<u32>(2);
        let cfg = analyzer_config(idx_oid)?;
        if cfg.nfields == 0 {
            let rname_p = bm25a_rel_oid_name_try(idx_oid)?;
            // SAFETY: `get_rel_name` returns null or a palloc'd NUL-terminated C string.
            let rname = unsafe { sift_pg_base::guard::opt_cstr(rname_p) }.unwrap_or("");
            return Err(PgError::new(INVALID_PARAMETER_VALUE, format!("index \"{rname}\" has no fields"))
                .hint("Create it with WITH (fields = 'title,body') on a key made by sift.sections(title, body).")
                .into());
        }
        bm25a_query_parse_analyze_try(&dep_bytes, &mut RsAnalyzer::open(cfg)?)?;
    }
    bm25a_cstring_to_text_try(&dep_bytes).map(Some)
}
fn match_text_impl(fcinfo: &HostCallInfo, with_index: bool) -> Result<bool, SiftError> {
    let args = fcinfo.args();
    let idx = if with_index { args.value::<u32>(2) } else { 0 };
    // SAFETY: arguments 0 and 1 are non-null text Datums of `sift_match`.
    unsafe {
        let doc = DetoastedText::from_datum(args.value::<i64>(0) as u64)?;
        let q = DetoastedText::from_datum(args.value::<i64>(1) as u64)?;
        with_match_cache(fcinfo, q.bytes(), idx, |c, query, _| {
            let hit = bm25a_query_match_doc_try(query, &mut c.analyzer, doc.bytes())?;
            c.analyzer.reset();
            Ok(hit)
        })
    }
}
fn match_any_impl(fcinfo: &HostCallInfo) -> Result<bool, SiftError> {
    let args = fcinfo.args();
    // SAFETY: argument 1 is a non-null text Datum and the call supplies the type of argument 0.
    unsafe {
        let q = DetoastedText::from_datum(args.value::<i64>(1) as u64)?;
        with_match_cache(fcinfo, q.bytes(), 0, |c, query, parent| {
            let outfn = match &mut c.outfn {
                Some(f) => f,
                None => c.outfn.insert(type_outfn_setup_rs(args.arg_type(0)?, parent)?),
            };
            let cstr = outfn_call_rs(outfn, args.value::<i64>(0) as u64)?;
            let res = bm25a_query_match_doc_try(query, &mut c.analyzer, sift_pg_base::cstr::cstr_bytes(cstr));
            bm25a_pfree(cstr);
            c.analyzer.reset();
            res
        })
    }
}
fn highlight_impl(fcinfo: &HostCallInfo) -> Result<Option<*mut Varlena>, SiftError> {
    let args = fcinfo.args();
    if args.is_null(0) || args.is_null(1) {
        return Ok(None);
    }
    let idx = args.value::<u32>(4);
    // SAFETY: non-null arguments of `sift_highlight` are text Datums.
    unsafe {
        let tag_bytes = |i: usize, def: &[u8]| -> Result<Vec<u8>, SiftError> {
            if args.is_null(i) {
                Ok(def.to_vec())
            } else {
                Ok(DetoastedText::from_datum(args.value::<i64>(i) as u64)?.bytes().to_vec())
            }
        };
        let start_tag = tag_bytes(2, b"<b>")?;
        let stop_tag = tag_bytes(3, b"</b>")?;
        let q = DetoastedText::from_datum(args.value::<i64>(1) as u64)?;
        let rendered = with_match_cache(fcinfo, q.bytes(), idx, |c, query, _| {
            if c.hl.is_none() {
                let mut hl = HighlightSet::default();
                hl_populate(&mut hl, query.root.as_ref())?;
                c.hl = Some(hl);
            }
            let doc = DetoastedText::from_datum(args.value::<i64>(0) as u64)?;
            let dbytes = doc.bytes();
            let words = c.analyzer.tokens(dbytes)?;
            let toks: Vec<_> = words.iter().map(|word| (word.term.as_slice(), word.start, word.end)).collect();
            let rendered = c.hl.as_ref().map_or_else(
                || dbytes.to_vec(),
                |hl| {
                    hl.render(dbytes, &toks, &start_tag, &stop_tag, |node_id, tb| {
                        sift_query_leaf_match(
                            node_id as *const SiftQNode,
                            tb.as_ptr().cast::<c_char>(),
                            tb.len() as c_int,
                        )
                    })
                },
            );
            c.analyzer.reset();
            Ok(rendered)
        })?;
        bm25a_cstring_to_text_try(&rendered).map(Some)
    }
}
struct QuietSubxactCtx<'a> {
    q_text: &'a [u8],
    idx_oid: u32,
    quiet: bool,
}
unsafe extern "C" fn quiet_subxact_cb(arg: *mut c_void) {
    pg_call(None, || {
        // SAFETY: `call_quiet_impl` passes `&mut QuietSubxactCtx` with a detoasted `q_text`.
        unsafe {
            let ctx = &mut *arg.cast::<QuietSubxactCtx<'_>>();
            let mut analyzer = RsAnalyzer::open(analyzer_config(ctx.idx_oid)?)?;
            let q = bm25a_query_parse_analyze_try(ctx.q_text, &mut analyzer)?;
            ctx.quiet = !has_regex_node((*q).root.as_ref())?;
            Ok(())
        }
    });
}
fn call_quiet_impl(fid: u32, args: PlanList<'_>, query: Option<PlanQuery<'_>>) -> Result<bool, SiftError> {
    match call_quiet_check_rs(fid, args, query)? {
        QuietCheck::Known(quiet) => Ok(quiet),
        QuietCheck::Query(q_text, idx_oid) => {
            let mut ctx = QuietSubxactCtx { q_text, idx_oid, quiet: false };
            // SAFETY: `quiet_subxact_cb` receives `&mut ctx`.
            let had_err = sift_pg_base::guard::host_out(false, |output, eb| unsafe {
                bm25a_run_in_subxact_try(quiet_subxact_cb, (&raw mut ctx).cast(), output, eb)
            })?;
            Ok(!had_err && ctx.quiet)
        }
    }
}
fn match_support_impl<'a>(req: PlanNode<'a>) -> Result<Option<PlanNode<'a>>, SiftError> {
    let mut info = Bm25aSupportInfo::default();
    bm25a_support_inspect_try(req, &mut info)?;
    match info.kind {
        1 => {
            if !info.has_root || !info.is_match_func {
                return Ok(None);
            }
            // SAFETY: `info.root` and `info.arg0` are live planner nodes inside `req`.
            let root = unsafe { plan_live(info.root)? };
            let arg0 = unsafe { PlanNode::from_raw(info.arg0.cast()) };
            let mut oids = [0u32; 256];
            let n = keyed_indexes_rs(root, arg0, &mut oids)?;
            if n == 0 {
                return Ok(None);
            }
            let (analyzer, contested) = bind_analyzer(&oids[..n])?;
            if analyzer == 0 && !contested {
                return Ok(None);
            }
            support_make_match_idx_rs(req, analyzer).map(Some)
        }
        2 => {
            if !info.idx_matches_am_single {
                return Ok(None);
            }
            let serves = if info.is_match_idx_func {
                info.arg2_is_const && index_serves_impl(info.idx_oid, info.arg2_oid)?
            } else {
                info.is_match_func && index_serves_impl(info.idx_oid, 0)?
            };
            if !serves {
                return Ok(None);
            }
            support_make_index_cond_rs(req).map(Some)
        }
        3 => {
            if info.is_join || !info.is_match_idx_func || !info.arg1_is_nonnull_const || !info.arg2_is_const {
                return Ok(None);
            }
            let root = unsafe { plan_live(info.root)? };
            let Some(sel) = bm25a_support_sel_try(req, root, info.arg2_oid)? else {
                return Ok(None);
            };
            bm25a_support_set_sel(req, sel);
            Ok(Some(req))
        }
        _ => Ok(None),
    }
}
/* ---- C-ABI entrypoints called by bm25_pg_query.c trampolines ---- */
macro_rules! text_entry {
    ($entry:ident, $body:ident) => {
        pub unsafe extern "C" fn $entry(
            fcinfo: *mut HostCallInfo,
            out_text: *mut *mut Varlena,
            is_null_out: *mut bool,
            err: *mut SiftErrBuf,
        ) -> SiftStatus {
            sift_pg_base::ffi_guard!(err, {
                unsafe {
                    let result = $body(&*fcinfo)?;
                    *is_null_out = result.is_none();
                    if let Some(text) = result {
                        *out_text = text;
                    }
                }
                Ok(())
            })
        }
    };
}
text_entry!(sift_rs_bm25a_parse_query, parse_query_impl);
text_entry!(sift_rs_bm25a_field_query, field_query_impl);
text_entry!(sift_rs_bm25a_highlight, highlight_impl);
pub unsafe extern "C" fn sift_rs_bm25a_match(
    fcinfo: *mut HostCallInfo,
    with_index: bool,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        // SAFETY: `fcinfo` and `hit_out` are valid PostgreSQL call pointers.
        unsafe { *hit_out = match_text_impl(&*fcinfo, with_index)? };
        Ok(())
    })
}
pub unsafe extern "C" fn sift_rs_bm25a_match_any(
    fcinfo: *mut HostCallInfo,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        // SAFETY: `fcinfo` and `hit_out` are valid PostgreSQL call pointers.
        unsafe { *hit_out = match_any_impl(&*fcinfo)? };
        Ok(())
    })
}
pub unsafe extern "C" fn sift_rs_bm25a_key_equal(
    fcinfo: *mut HostCallInfo,
    eq_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::ffi_guard!(err, {
            let args = (*fcinfo).args();
            let arg_type = args.arg_type(0)?;
            if arg_type == 0 {
                return Err(PgError::new(SqlState::FEATURE_NOT_SUPPORTED, "sift.=== is the equality of a UNIQUE sift key, for INSERT ... ON CONFLICT: it is not a query operator").hint("Compare the column with =, or use INSERT ... ON CONFLICT on the UNIQUE index.").into());
            }
            *eq_out = bm25a_key_equal_try(
                arg_type,
                args.collation(),
                args.value::<i64>(0) as u64,
                args.value::<i64>(1) as u64,
            )?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_score_only(
    fcinfo: *mut HostCallInfo,
    is_max: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        use sift_pg_sys::pg::{FuncExpr, FunctionCallInfoBaseData, NodeTag};
        let expr = unsafe { PlanNode::from_raw((*(*fcinfo.cast::<FunctionCallInfoBaseData>()).flinfo).fn_expr.cast()) };
        if expr
            .and_then(|e| e.cast::<FuncExpr>())
            .and_then(|f| f.args().get(0))
            .is_some_and(|arg| arg.tag() == NodeTag::T_Const)
        {
            return Ok(());
        }
        let name = if is_max { "max_score" } else { "score" };
        Err(PgError::new(SqlState::FEATURE_NOT_SUPPORTED, format!("sift.{name}() must be computed by a sift scan of the same relation")).detail("The score exists only inside the scan of the relation the ctid belongs to: it is not computed above a join, in a sublink, or for the ctid of a subquery.").hint("Call it on the ctid of a table in the FROM clause of the query level that scans the table.").into())
    })
}
pub unsafe extern "C" fn sift_bm25_call_quiet(fid: u32, args: *mut sift_abi::PgList, query: *const Query) -> bool {
    // SAFETY: caller supplies live planner pointers.
    pg_call(None, || unsafe {
        call_quiet_impl(fid, PlanList::from_raw(args.cast()), PlanQuery::from_raw(query.cast()))
    })
}
pub fn sift_index_serves(indexoid: u32, analyzer: u32) -> bool {
    pg_call(None, || index_serves_impl(indexoid, analyzer))
}
pub unsafe extern "C" fn sift_rs_bm25a_match_support(
    req: *mut sift_abi::PgNode,
    out_node: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        // SAFETY: `req` and `out_node` are valid PostgreSQL planner pointers.
        unsafe {
            *out_node = match_support_impl(plan_live(req)?)?.map_or(ptr::null_mut(), |n| n.as_ptr().cast());
        }
        Ok(())
    })
}
pub unsafe extern "C" fn sift_rs_bm25a_matchsel(
    fcinfo: *mut HostCallInfo,
    sel_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        // SAFETY: `fcinfo` and `sel_out` are valid PostgreSQL call pointers.
        unsafe {
            let args = (*fcinfo).args();
            let root: PlanRoot<'_> = plan_live(sift_pg_sys::pg::DatumGetPointer::<sift_pg_sys::pg::PlannerInfo>(
                args.value::<i64>(0) as usize,
            ))?;
            let list = PlanList::from_raw(sift_pg_sys::pg::DatumGetPointer(args.value::<i64>(2) as usize));
            *sel_out = bm25a_matchsel_extract_try(root, list, args.value(3))?.unwrap_or(DEFAULT_MATCH_SEL);
        }
        Ok(())
    })
}
pub unsafe extern "C" fn sift_rs_bm25a_build_info(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `fcinfo` is the active PostgreSQL SRF call.
    sift_pg_base::ffi_guard!(err, { build_info_srf_rs(unsafe { &*fcinfo }) })
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_9_funcs: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    sift_rs_bm25a_match as *const (),
    sift_rs_bm25a_match_any as *const (),
    sift_rs_bm25a_key_equal as *const (),
    sift_rs_bm25a_score_only as *const (),
    sift_rs_bm25a_match_support as *const (),
    sift_rs_bm25a_matchsel as *const (),
    sift_rs_bm25a_build_info as *const (),
]);
