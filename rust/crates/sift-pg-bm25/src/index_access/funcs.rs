use crate::analyze::RsAnalyzer;
use crate::analyze_api::validate_fields;
use crate::bm25::index_analyzer_options;
use crate::eval_abi::{SQ_ALL, SQ_NOTHING};
use crate::guard::opt_slice;
use crate::index_access::build::progress::{
    build_info_srf_rs, keyed_indexes_rs, match_selectivity_rs, outfn_call_rs, support_make_index_cond_rs,
    support_make_match_idx_rs, type_outfn_setup_rs,
};
use crate::index_access::host::system::{
    Bm25aFuncArgs, Bm25aSupportInfo, bm25a_cstring_to_text_try, bm25a_datum_detoast_text_try, bm25a_fcinfo_inspect,
    bm25a_fcinfo_set_extra, bm25a_key_equal_try, bm25a_matchsel_extract_try, bm25a_mcxt_reset, bm25a_pfree,
    bm25a_query_deparse_try, bm25a_query_match_doc_try, bm25a_query_parse_analyze_try, bm25a_query_weigh_try,
    bm25a_rel_oid_name_try, bm25a_release_varstats, bm25a_run_in_subxact_try, bm25a_support_inspect_try,
    bm25a_support_sel_try, bm25a_support_set_sel, bm25a_text_slice,
};
use crate::index_access::index_support::call_quiet_check_rs;
use crate::index_access::safe_requests::limit;
use crate::index_access::sqlstate::{INVALID_PARAMETER_VALUE, NULL_VALUE_NOT_ALLOWED};
use crate::index_access::{check_stack_depth, pg_call, status_from_err, with_mcxt};
use crate::query_api::sift_query_leaf_match;
use crate::{SiftAnalyzerConfig, SiftQNode, SiftQuery};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::Varlena;
use sift_abi::{HostCallInfo, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::highlight::{HighlightSet, parse_field_weights};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SQ_AND, SQ_NOT, SQ_OR, SQ_PHRASE, SQ_REGEX, SQ_TERM};
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, PgOwned, SqlState};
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
/// Detoasted PostgreSQL `text` datum that frees a copied buffer on drop when requested.
struct DetoastedText {
    ptr: *mut Varlena,
    free: bool,
}
impl DetoastedText {
    /// # Safety
    /// `d` must be a non-null PostgreSQL `text` Datum live for the current call.
    unsafe fn from_datum(d: u64, free_copy: bool) -> Result<Self, SiftError> {
        // SAFETY: `d` is a live `text` Datum.
        let ptr = unsafe { bm25a_datum_detoast_text_try(d) }?;
        Ok(Self { ptr, free: free_copy && ptr.addr() != d as usize })
    }
    fn bytes(&self) -> &[u8] {
        // SAFETY: `self.ptr` is an unpacked varlena that stays alive until `self` drops.
        unsafe {
            let (data, len) = crate::index_access::host::system::varlena_slice(self.ptr.cast());
            opt_slice(data, len)
        }
    }
}
impl Drop for DetoastedText {
    fn drop(&mut self) {
        if self.free {
            // SAFETY: `self.ptr` was allocated as a detoasted copy by `pg_detoast_datum_packed`.
            unsafe { bm25a_pfree(self.ptr.cast()) };
        }
    }
}
struct MatchCache {
    mcxt: *mut HostMemCtx,
    index: u32,
    qtext: Vec<u8>,
    analyzer: RsAnalyzer,
    query: *mut SiftQuery,
    hl: Option<HighlightSet>,
    outfn: *mut HostMemCtx,
}
/// # Safety
/// `args` must come from `bm25a_fcinfo_inspect(fcinfo, ...)`.
unsafe fn with_match_cache<R>(
    fcinfo: &HostCallInfo,
    args: &Bm25aFuncArgs,
    q_bytes: &[u8],
    index: u32,
    body: impl FnOnce(&mut MatchCache) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    // SAFETY: `args.fn_mcxt` outlives the function call; `fn_extra` is null or a `PgOwned<MatchCache>`.
    let mut owned = unsafe {
        if args.fn_extra.is_null() {
            let fn_cx = McxtRef::from_raw(args.fn_mcxt);
            let mcxt = super::create_child_mcxt(fn_cx.as_ptr(), c"sift match", false)?;
            let owned = fn_cx.own(MatchCache {
                mcxt,
                index: 0,
                qtext: Vec::new(),
                analyzer: RsAnalyzer::open(SiftAnalyzerConfig::default())?,
                query: ptr::null_mut(),
                hl: None,
                outfn: ptr::null_mut(),
            })?;
            bm25a_fcinfo_set_extra(fcinfo, owned.as_opaque());
            owned
        } else {
            PgOwned::<MatchCache>::from_opaque(args.fn_extra)?
        }
    };
    let c = owned.get().ok_or_else(|| SiftError::invariant("match cache has ended"))?;
    if c.query.is_null() || c.index != index || c.qtext.as_slice() != q_bytes {
        c.query = ptr::null_mut();
        c.hl = None;
        // SAFETY: `c.mcxt` is dedicated to `c`'s parsed query and nothing borrows it now.
        unsafe { bm25a_mcxt_reset(c.mcxt) };
        with_mcxt(c.mcxt, || {
            c.analyzer = RsAnalyzer::open(analyzer_config(index)?)?;
            let q = bm25a_query_parse_analyze_try(q_bytes, &mut c.analyzer)?;
            c.qtext.clear();
            c.qtext.extend_from_slice(q_bytes);
            c.index = index;
            c.query = q;
            Ok(())
        })?;
    }
    body(c)
}
/// # Safety
/// `node` must be null or a valid `SiftQNode` tree.
unsafe fn hl_populate(hl: &mut HighlightSet, node: *const SiftQNode) -> Result<(), SiftError> {
    // SAFETY: `node` is null or a live `SiftQNode` with valid child/term arrays.
    unsafe {
        let Some(n) = node.as_ref() else {
            return Ok(());
        };
        check_stack_depth()?;
        match n.kind {
            SQ_AND | SQ_OR => {
                for &child in opt_slice(n.child, n.nchild.max(0) as usize) {
                    hl_populate(hl, child)?;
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
            _ => hl.add_wild(node as usize),
        }
        Ok(())
    }
}
/// # Safety
/// `node` must be null or a valid `SiftQNode` tree.
unsafe fn has_regex_node(node: *const SiftQNode) -> Result<bool, SiftError> {
    // SAFETY: `node` is null or a live `SiftQNode` with valid child array.
    unsafe {
        let Some(n) = node.as_ref() else {
            return Ok(false);
        };
        check_stack_depth()?;
        if n.kind == SQ_REGEX {
            return Ok(true);
        }
        for &child in opt_slice(n.child, n.nchild.max(0) as usize) {
            if has_regex_node(child)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
fn parse_query_impl(fcinfo: &HostCallInfo) -> Result<Option<*mut Varlena>, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    bm25a_fcinfo_inspect(fcinfo, &mut args);
    if args.isnull[0] {
        return Ok(None);
    }
    let idx = if args.isnull[1] { 0 } else { args.vals[1] as u32 };
    let mut analyzer = RsAnalyzer::open(analyzer_config(idx)?)?;
    // SAFETY: argument 0 of `sift_parse_query` is a non-null text Datum.
    let q_text = unsafe { DetoastedText::from_datum(args.vals[0], false) }?;
    let q = bm25a_query_parse_analyze_try(q_text.bytes(), &mut analyzer)?;
    // SAFETY: `q` was just returned by `bm25a_query_parse_analyze_try`.
    let dep = unsafe { bm25a_query_deparse_try(q) }?;
    bm25a_cstring_to_text_try(&dep).map(Some)
}
fn field_query_impl(fcinfo: &HostCallInfo) -> Result<Option<*mut Varlena>, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    bm25a_fcinfo_inspect(fcinfo, &mut args);
    if args.isnull[0] {
        return Ok(None);
    }
    if args.isnull[1] {
        return Err(PgError::new(NULL_VALUE_NOT_ALLOWED, "the fields to weigh are required").into());
    }
    // SAFETY: argument 1 of `sift_field_query` is a non-null text Datum.
    let f_text = unsafe { DetoastedText::from_datum(args.vals[1], false) }?;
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
    let q_text = unsafe { DetoastedText::from_datum(args.vals[0], false) }?;
    let dep_bytes = bm25a_query_weigh_try(q_text.bytes(), &name_cs, &weights)?;
    if !args.isnull[2] {
        let idx_oid = args.vals[2] as u32;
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
    let mut args = Bm25aFuncArgs::default();
    bm25a_fcinfo_inspect(fcinfo, &mut args);
    let idx = if with_index { args.vals[2] as u32 } else { 0 };
    // SAFETY: arguments 0 and 1 are non-null text Datums of `sift_match`.
    unsafe {
        let doc = DetoastedText::from_datum(args.vals[0], false)?;
        let q = DetoastedText::from_datum(args.vals[1], false)?;
        with_match_cache(fcinfo, &args, q.bytes(), idx, |c| {
            let hit = bm25a_query_match_doc_try(c.query, &mut c.analyzer, doc.bytes())?;
            c.analyzer.reset();
            Ok(hit)
        })
    }
}
fn match_any_impl(fcinfo: &HostCallInfo) -> Result<bool, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    bm25a_fcinfo_inspect(fcinfo, &mut args);
    // SAFETY: argument 1 is a non-null text Datum and `args.arg0_type` matches argument 0.
    unsafe {
        let q = DetoastedText::from_datum(args.vals[1], false)?;
        with_match_cache(fcinfo, &args, q.bytes(), 0, |c| {
            if c.outfn.is_null() {
                type_outfn_setup_rs(args.arg0_type, args.fn_mcxt, &mut c.outfn)?;
            }
            let mut cstr = ptr::null_mut();
            outfn_call_rs(c.outfn.cast(), args.vals[0], &mut cstr)?;
            let res = bm25a_query_match_doc_try(c.query, &mut c.analyzer, sift_pg_base::cstr::cstr_bytes(cstr));
            bm25a_pfree(cstr.cast());
            c.analyzer.reset();
            res
        })
    }
}
fn highlight_impl(fcinfo: &HostCallInfo) -> Result<Option<*mut Varlena>, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    bm25a_fcinfo_inspect(fcinfo, &mut args);
    if args.isnull[0] || args.isnull[1] {
        return Ok(None);
    }
    let idx = if args.isnull[4] { 0 } else { args.vals[4] as u32 };
    // SAFETY: non-null arguments of `sift_highlight` are text Datums.
    unsafe {
        let tag_bytes = |i: usize, def: &[u8]| -> Result<Vec<u8>, SiftError> {
            if args.isnull[i] {
                Ok(def.to_vec())
            } else {
                Ok(DetoastedText::from_datum(args.vals[i], false)?.bytes().to_vec())
            }
        };
        let start_tag = tag_bytes(2, b"<b>")?;
        let stop_tag = tag_bytes(3, b"</b>")?;
        let q = DetoastedText::from_datum(args.vals[1], false)?;
        let rendered = with_match_cache(fcinfo, &args, q.bytes(), idx, |c| {
            if c.hl.is_none() {
                let mut hl = HighlightSet::default();
                hl_populate(&mut hl, (*c.query).root)?;
                c.hl = Some(hl);
            }
            let doc = DetoastedText::from_datum(args.vals[0], true)?;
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
struct QuietSubxactCtx {
    q_text: *mut c_void,
    idx_oid: u32,
    quiet: bool,
}
unsafe extern "C" fn quiet_subxact_cb(arg: *mut c_void) {
    pg_call(ptr::null_mut(), || {
        // SAFETY: `call_quiet_impl` passes `&mut QuietSubxactCtx` with a detoasted `q_text`.
        unsafe {
            let ctx = &mut *arg.cast::<QuietSubxactCtx>();
            let mut analyzer = RsAnalyzer::open(analyzer_config(ctx.idx_oid)?)?;
            let (mut p, mut l) = (ptr::null(), 0);
            bm25a_text_slice(ctx.q_text, &mut p, &mut l);
            let q = bm25a_query_parse_analyze_try(opt_slice(p, l.max(0) as usize), &mut analyzer)?;
            ctx.quiet = !has_regex_node((*q).root)?;
            Ok(())
        }
    });
}
/// # Safety
/// `args` and `query` must be live planner pointers.
unsafe fn call_quiet_impl(fid: u32, args: *mut c_void, query: *const Query) -> Result<bool, SiftError> {
    let (mut mode, mut q_text, mut idx_oid) = (0, ptr::null_mut(), 0);
    // SAFETY: caller supplies live planner pointers.
    unsafe { call_quiet_check_rs(fid, args, query, &mut mode, &mut q_text, &mut idx_oid) }?;
    match mode {
        1 => Ok(true),
        2 => {
            let mut ctx = QuietSubxactCtx { q_text, idx_oid, quiet: false };
            // SAFETY: `quiet_subxact_cb` receives `&mut ctx`.
            let had_err = sift_pg_base::guard::host_out(false, |output, eb| unsafe {
                bm25a_run_in_subxact_try(quiet_subxact_cb, (&raw mut ctx).cast(), output, eb)
            })?;
            Ok(!had_err && ctx.quiet)
        }
        _ => Ok(false),
    }
}
/// # Safety
/// `req` must be a live PostgreSQL planner support request node.
unsafe fn match_support_impl(req: *mut c_void) -> Result<*mut c_void, SiftError> {
    // SAFETY: `req` is a live support request node.
    unsafe {
        let mut info = Bm25aSupportInfo::default();
        bm25a_support_inspect_try(req, &mut info)?;
        match info.kind {
            1 => {
                if !info.has_root || !info.is_match_func {
                    return Ok(ptr::null_mut());
                }
                let (mut oids, mut n) = ([0u32; 256], 0);
                keyed_indexes_rs(info.root, info.arg0, oids.as_mut_ptr(), oids.len() as c_int, &mut n)?;
                let n = (n.max(0) as usize).min(oids.len());
                if n == 0 {
                    return Ok(ptr::null_mut());
                }
                let (analyzer, contested) = bind_analyzer(&oids[..n])?;
                if analyzer == 0 && !contested {
                    return Ok(ptr::null_mut());
                }
                let mut out = ptr::null_mut();
                support_make_match_idx_rs(req, analyzer, &mut out)?;
                Ok(out)
            }
            2 => {
                if !info.idx_matches_am_single {
                    return Ok(ptr::null_mut());
                }
                let serves = if info.is_match_idx_func {
                    info.arg2_is_const && index_serves_impl(info.idx_oid, info.arg2_oid)?
                } else {
                    info.is_match_func && index_serves_impl(info.idx_oid, 0)?
                };
                if !serves {
                    return Ok(ptr::null_mut());
                }
                let mut out = ptr::null_mut();
                support_make_index_cond_rs(req, &mut out)?;
                Ok(out)
            }
            3 => {
                if info.is_join || !info.is_match_idx_func || !info.arg1_is_nonnull_const || !info.arg2_is_const {
                    return Ok(ptr::null_mut());
                }
                let stats = bm25a_support_sel_try(req)?;
                let sel = if stats.rel.is_null() {
                    Ok(None)
                } else {
                    match_selectivity_rs(info.root, &stats, Some(info.arg2_oid)).map(Some)
                };
                bm25a_release_varstats(stats.vardata);
                let Some(sel) = sel? else {
                    return Ok(ptr::null_mut());
                };
                bm25a_support_set_sel(req, sel);
                Ok(req)
            }
            _ => Ok(ptr::null_mut()),
        }
    }
}
fn matchsel_impl(fcinfo: &HostCallInfo) -> Result<f64, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    bm25a_fcinfo_inspect(fcinfo, &mut args);
    // SAFETY: `sift_matchsel` receives `(PlannerInfo*, Oid, List*, int)`.
    unsafe {
        let root = core::ptr::with_exposed_provenance_mut(args.vals[0] as usize);
        let list_args = core::ptr::with_exposed_provenance_mut(args.vals[2] as usize);
        let var_relid = args.vals[3] as c_int;
        let Some(stats) = bm25a_matchsel_extract_try(root, list_args, var_relid)? else {
            return Ok(DEFAULT_MATCH_SEL);
        };
        let sel = if stats.rel.is_null() || stats.query.is_null() {
            Ok(DEFAULT_MATCH_SEL)
        } else {
            match_selectivity_rs(root.cast(), &stats, None)
        };
        bm25a_release_varstats(stats.vardata);
        sel
    }
}
/* ---- C-ABI entrypoints called by bm25_pg_query.c trampolines ---- */
/// # Safety
/// `fcinfo`, `out_text`, and `is_null_out` must be valid PostgreSQL call pointers.
unsafe fn opt_text_status(
    fcinfo: *mut HostCallInfo,
    out_text: *mut *mut Varlena,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
    f: impl FnOnce(&HostCallInfo) -> Result<Option<*mut Varlena>, SiftError>,
) -> SiftStatus {
    status_from_err(err, || {
        // SAFETY: caller supplies live `fcinfo`, `out_text`, and `is_null_out`.
        unsafe {
            match f(&*fcinfo)? {
                Some(t) => {
                    *out_text = t;
                    *is_null_out = false;
                }
                None => *is_null_out = true,
            }
        }
        Ok(())
    })
}
pub unsafe extern "C" fn sift_rs_bm25a_parse_query(
    fcinfo: *mut HostCallInfo,
    out_text: *mut *mut Varlena,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { opt_text_status(fcinfo, out_text, is_null_out, err, parse_query_impl) }
}
pub unsafe extern "C" fn sift_rs_bm25a_field_query(
    fcinfo: *mut HostCallInfo,
    out_text: *mut *mut Varlena,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { opt_text_status(fcinfo, out_text, is_null_out, err, field_query_impl) }
}
pub unsafe extern "C" fn sift_rs_bm25a_match(
    fcinfo: *mut HostCallInfo,
    with_index: bool,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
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
    status_from_err(err, || {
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
        status_from_err(err, || {
            let mut args = Bm25aFuncArgs::default();
            bm25a_fcinfo_inspect(&*fcinfo, &mut args);
            if args.arg0_type == 0 {
                return Err(PgError::new(SqlState::FEATURE_NOT_SUPPORTED, "sift.=== is the equality of a UNIQUE sift key, for INSERT ... ON CONFLICT: it is not a query operator").hint("Compare the column with =, or use INSERT ... ON CONFLICT on the UNIQUE index.").into());
            }
            *eq_out = bm25a_key_equal_try(args.arg0_type, args.collation, args.vals[0], args.vals[1])?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_highlight(
    fcinfo: *mut HostCallInfo,
    out_text: *mut *mut Varlena,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { opt_text_status(fcinfo, out_text, is_null_out, err, highlight_impl) }
}
pub unsafe extern "C" fn sift_rs_bm25a_score_only(
    fcinfo: *mut HostCallInfo,
    is_max: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let mut args = Bm25aFuncArgs::default();
        // SAFETY: `fcinfo` is the active PostgreSQL function call.
        bm25a_fcinfo_inspect(unsafe { &*fcinfo }, &mut args);
        if args.arg0_is_const {
            return Ok(());
        }
        let name = if is_max { "max_score" } else { "score" };
        Err(PgError::new(SqlState::FEATURE_NOT_SUPPORTED, format!("sift.{name}() must be computed by a sift scan of the same relation")).detail("The score exists only inside the scan of the relation the ctid belongs to: it is not computed above a join, in a sublink, or for the ctid of a subquery.").hint("Call it on the ctid of a table in the FROM clause of the query level that scans the table.").into())
    })
}
pub unsafe extern "C" fn sift_bm25_call_quiet(fid: u32, args: *mut sift_abi::PgList, query: *const Query) -> bool {
    // SAFETY: caller supplies live planner pointers.
    pg_call(ptr::null_mut(), || unsafe { call_quiet_impl(fid, args.cast(), query.cast()) })
}
pub fn sift_index_serves(indexoid: u32, analyzer: u32) -> bool {
    pg_call(ptr::null_mut(), || index_serves_impl(indexoid, analyzer))
}
pub unsafe extern "C" fn sift_rs_bm25a_match_support(
    req: *mut sift_abi::PgNode,
    out_node: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        // SAFETY: `req` and `out_node` are valid PostgreSQL planner pointers.
        unsafe { *out_node = match_support_impl(req.cast())?.cast() };
        Ok(())
    })
}
pub unsafe extern "C" fn sift_rs_bm25a_matchsel(
    fcinfo: *mut HostCallInfo,
    sel_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        // SAFETY: `fcinfo` and `sel_out` are valid PostgreSQL call pointers.
        unsafe { *sel_out = matchsel_impl(&*fcinfo)? };
        Ok(())
    })
}
pub unsafe extern "C" fn sift_rs_bm25a_build_info(fcinfo: *mut HostCallInfo, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `fcinfo` is the active PostgreSQL SRF call.
    status_from_err(err, || unsafe { build_info_srf_rs(fcinfo) })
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
