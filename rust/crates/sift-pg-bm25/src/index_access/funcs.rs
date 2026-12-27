//! SQL entrypoints for BM25 matching, query parsing/deparsing, highlighting,
//! selectivity estimation, planner support, and build info.

use crate::index_access::build::progress::build_info_srf_rs;
use crate::index_access::build::progress::keyed_indexes_rs;
use crate::index_access::build::progress::match_selectivity_rs;
use crate::index_access::build::progress::outfn_call_rs;
use crate::index_access::build::progress::support_make_index_cond_rs;
use crate::index_access::build::progress::support_make_match_idx_rs;
use crate::index_access::build::progress::type_outfn_setup_rs;
use crate::index_access::index_support::call_quiet_check_rs;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::highlight::{HighlightSet, parse_field_weights};
use sift_host::SiftError;

use crate::analyze::{
    sift_analyzer_config_agrees, sift_analyzer_config_default, sift_analyzer_reset,
};
use crate::guard::opt_slice;
use crate::index_access::host::system::Bm25aFuncArgs;
use crate::index_access::host::system::Bm25aSupportInfo;
use crate::index_access::host::system::bm25a_analyze_tokens_try;
use crate::index_access::host::system::bm25a_analyzer_cfg_lookup_try;
use crate::index_access::host::system::bm25a_analyzer_create_try;
use crate::index_access::host::system::bm25a_cstring_to_text_try;
use crate::index_access::host::system::bm25a_datum_detoast_text_try;
use crate::index_access::host::system::bm25a_fcinfo_inspect;
use crate::index_access::host::system::bm25a_fcinfo_set_extra;
use crate::index_access::host::system::bm25a_key_equal_try;
use crate::index_access::host::system::bm25a_limit;
use crate::index_access::host::system::bm25a_matchsel_extract_try;
use crate::index_access::host::system::bm25a_mcxt_current;
use crate::index_access::host::system::bm25a_mcxt_reset;
use crate::index_access::host::system::bm25a_pfree;
use crate::index_access::host::system::bm25a_query_deparse_try;
use crate::index_access::host::system::bm25a_query_match_doc_try;
use crate::index_access::host::system::bm25a_query_parse_analyze_try;
use crate::index_access::host::system::bm25a_query_weigh_try;
use crate::index_access::host::system::bm25a_rel_oid_name_try;
use crate::index_access::host::system::bm25a_release_varstats;
use crate::index_access::host::system::bm25a_run_in_subxact_try;
use crate::index_access::host::system::bm25a_support_inspect_try;
use crate::index_access::host::system::bm25a_support_sel_try;
use crate::index_access::host::system::bm25a_support_set_sel;
use crate::index_access::host::system::bm25a_text_slice;
use crate::index_access::host::system::bm25a_validate_fields_try;
use crate::index_access::{
    check_stack_depth, pg_call, pg_ereport, register_box_drop, status_from_err, with_mcxt,
};
use crate::query_api::sift_query_leaf_match;
use crate::{SiftAnalyzerConfig, SiftQNode, SiftQuery};

use crate::eval_abi::{SQ_ALL, SQ_NOTHING};
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SQ_AND;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SQ_NOT;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SQ_OR;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SQ_PHRASE;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SQ_REGEX;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SQ_TERM;

#[allow(unused_imports)]
use sift_pg_base::abi::consts::ERR_FEATURE_NOT_SUPPORTED;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::ERR_INVALID_PARAM;
const ERR_NULL_NOT_ALLOWED: c_int = 4;
const LIMIT_BOOST: c_int = 3;
const SIFT_MAX_BOOST: f64 = 1e18;
pub(crate) const DEFAULT_MATCH_SEL: f64 = 0.05;

fn analyzer_config(indexoid: u32) -> Result<SiftAnalyzerConfig, SiftError> {
    let mut cfg = crate::index_access::zeroed_analyzer_cfg();
    if indexoid == 0 {
        unsafe { sift_analyzer_config_default(&mut cfg) };
        return Ok(cfg);
    }
    unsafe { bm25a_analyzer_cfg_lookup_try(indexoid, &mut cfg) }?;
    Ok(cfg)
}

pub(crate) fn index_serves_impl(indexoid: u32, analyzer: u32) -> Result<bool, SiftError> {
    if indexoid == analyzer {
        return Ok(true);
    }
    let have = analyzer_config(indexoid)?;
    let want = analyzer_config(analyzer)?;
    Ok(unsafe { sift_analyzer_config_agrees(&have, &want) })
}

fn bind_analyzer(indexes: &[u32]) -> Result<(u32, bool), SiftError> {
    let mut dflt = false;
    for &oid in indexes {
        if index_serves_impl(oid, 0)? {
            dflt = true;
        }
    }
    let analyzer = if !dflt && !indexes.is_empty() {
        indexes[0]
    } else {
        0
    };
    let mut contested = false;
    for &oid in indexes {
        if !index_serves_impl(oid, analyzer)? {
            contested = true;
        }
    }
    Ok((analyzer, contested))
}

struct MatchCache {
    mcxt: *mut HostMemCtx,
    index: u32,
    qtext: Vec<u8>,
    analyzer: *mut crate::analyze::RsAnalyzer,
    query: *mut SiftQuery,
    hl: Option<HighlightSet>,
    outfn: *mut HostMemCtx,
}

fn get_match_cache<'a>(
    fcinfo: *mut HostCallInfo,
    args: &Bm25aFuncArgs,
    q_bytes: &[u8],
    index: u32,
) -> Result<&'a mut MatchCache, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let raw = if args.fn_extra.is_null() {
            let mcxt = super::create_child_mcxt(args.fn_mcxt, c"sift match", false)?;
            let p = register_box_drop(
                args.fn_mcxt,
                Box::new(MatchCache {
                    mcxt,
                    index: 0,
                    qtext: Vec::new(),
                    analyzer: ptr::null_mut(),
                    query: ptr::null_mut(),
                    hl: None,
                    outfn: ptr::null_mut(),
                }),
            )?;
            bm25a_fcinfo_set_extra(fcinfo, p.cast::<c_void>());
            p
        } else {
            args.fn_extra.cast::<MatchCache>()
        };
        let c = &mut *raw;
        if !c.query.is_null() && c.index == index && c.qtext.as_slice() == q_bytes {
            return Ok(c);
        }
        c.query = ptr::null_mut();
        c.hl = None;
        bm25a_mcxt_reset(c.mcxt);
        with_mcxt(c.mcxt, || {
            let cfg = analyzer_config(index)?;
            let an = bm25a_analyzer_create_try(&cfg, c.mcxt)?;
            let q = bm25a_query_parse_analyze_try(q_bytes.as_ptr(), q_bytes.len() as c_int, an)?;
            c.analyzer = an;
            c.qtext.clear();
            c.qtext.extend_from_slice(q_bytes);
            c.index = index;
            c.query = q;
            Ok(())
        })?;
        Ok(c)
    }
}

fn hl_populate(hl: &mut HighlightSet, node: *const SiftQNode) -> Result<(), SiftError> {
    if node.is_null() {
        return Ok(());
    }
    check_stack_depth()?;
    let n = unsafe { &*node };
    match n.kind {
        SQ_AND | SQ_OR => {
            for &child in unsafe { opt_slice(n.child, n.nchild.max(0) as usize) } {
                hl_populate(hl, child)?;
            }
        }
        SQ_PHRASE => {
            for (i, &tp) in unsafe { opt_slice(n.terms, n.nterms.max(0) as usize) }
                .iter()
                .enumerate()
            {
                let tl = unsafe { *n.termlens.add(i) }.max(0) as usize;
                hl.add_exact(unsafe { opt_slice(tp.cast::<u8>(), tl) });
            }
        }
        SQ_TERM => {
            let tl = n.textlen.max(0) as usize;
            hl.add_exact(unsafe { opt_slice(n.text.cast::<u8>(), tl) });
        }
        SQ_NOT | SQ_NOTHING | SQ_ALL => {}
        _ => hl.add_wild(node as usize),
    }
    Ok(())
}

fn has_regex_node(node: *const SiftQNode) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    check_stack_depth()?;
    let n = unsafe { &*node };
    if n.kind == SQ_REGEX {
        return Ok(true);
    }
    for i in 0..(n.nchild.max(0) as usize) {
        if has_regex_node(unsafe { *n.child.add(i) })? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn detoast_bytes(d: u64) -> Result<(*mut c_void, *const u8, usize), SiftError> {
    let t = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        bm25a_datum_detoast_text_try(d, output, eb)
    })?;
    let (mut p, mut l) = (ptr::null(), 0);
    unsafe { bm25a_text_slice(t, &mut p, &mut l) };
    Ok((t, p, l.max(0) as usize))
}

fn parse_query_impl(fcinfo: *mut HostCallInfo) -> Result<Option<*mut c_void>, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
    if args.isnull[0] {
        return Ok(None);
    }
    let idx = if args.isnull[1] {
        0
    } else {
        args.vals[1] as u32
    };
    let cfg = analyzer_config(idx)?;
    let cx = unsafe { bm25a_mcxt_current() };
    let an = unsafe { bm25a_analyzer_create_try(&cfg, cx) }?;
    let (_t, qp, qlen) = detoast_bytes(args.vals[0])?;
    let q = unsafe { bm25a_query_parse_analyze_try(qp, qlen as c_int, an) }?;
    let dep = unsafe { bm25a_query_deparse_try(q) }?;
    let s = unsafe { CStr::from_ptr(dep).to_bytes() };
    let out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        bm25a_cstring_to_text_try(s.as_ptr(), s.len() as c_int, output, eb)
    })?;
    Ok(Some(out))
}

fn field_query_impl(fcinfo: *mut HostCallInfo) -> Result<Option<*mut c_void>, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut args = Bm25aFuncArgs::default();
        bm25a_fcinfo_inspect(fcinfo, &mut args);
        if args.isnull[0] {
            return Ok(None);
        }
        if args.isnull[1] {
            return Err(pg_ereport(
                ERR_NULL_NOT_ALLOWED,
                "the fields to weigh are required",
                None,
                None,
            ));
        }
        let (_ft, fp, flen) = detoast_bytes(args.vals[1])?;
        let spec = core::str::from_utf8(opt_slice(fp, flen)).map_err(|_| {
            pg_ereport(
                ERR_INVALID_PARAM,
                "invalid UTF-8 in field weights",
                None,
                Some("Write the fields with their weights: \"title^3, body\"."),
            )
        })?;
        let max_b = bm25a_limit(LIMIT_BOOST, SIFT_MAX_BOOST as u64) as f64;
        let (names, weights, joined) = parse_field_weights(spec, max_b).map_err(|e| {
            let hint = if matches!(e, SiftError::Range { .. }) {
                format!("A weight is a number above 0 and up to {max_b:}: \"title^3, body\".")
            } else {
                "Write the fields with their weights: \"title^3, body\".".to_owned()
            };
            pg_ereport(ERR_INVALID_PARAM, &e.to_string(), None, Some(&hint))
        })?;
        let joined_c = std::ffi::CString::new(joined).map_err(|_| SiftError::InvalidParam {
            msg: "invalid field list".to_owned(),
        })?;
        bm25a_validate_fields_try(joined_c.as_ptr())?;
        let name_cs: Vec<std::ffi::CString> = names
            .iter()
            .map(|s| std::ffi::CString::new(s.as_str()).unwrap_or_default())
            .collect();
        let name_ptrs: Vec<*const c_char> = name_cs.iter().map(|s| s.as_ptr()).collect();
        let (_qt, qp, qlen) = detoast_bytes(args.vals[0])?;
        let dep = bm25a_query_weigh_try(
            qp,
            qlen as c_int,
            name_ptrs.len() as c_int,
            name_ptrs.as_ptr(),
            weights.as_ptr(),
        )?;
        let dep_bytes = CStr::from_ptr(dep).to_bytes();
        if !args.isnull[2] {
            let idx_oid = args.vals[2] as u32;
            let cfg = analyzer_config(idx_oid)?;
            if cfg.nfields == 0 {
                let rname_p = bm25a_rel_oid_name_try(idx_oid)?;
                let rname = if rname_p.is_null() {
                    ""
                } else {
                    CStr::from_ptr(rname_p).to_str().unwrap_or("")
                };
                return Err(pg_ereport(
                    ERR_INVALID_PARAM,
                    &format!("index \"{rname}\" has no fields"),
                    None,
                    Some(
                        "Create it with WITH (fields = 'title,body') on a key made by sift.sections(title, body).",
                    ),
                ));
            }
            let cx = bm25a_mcxt_current();
            let an = bm25a_analyzer_create_try(&cfg, cx)?;
            let _q =
                bm25a_query_parse_analyze_try(dep_bytes.as_ptr(), dep_bytes.len() as c_int, an)?;
        }
        let out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            bm25a_cstring_to_text_try(dep_bytes.as_ptr(), dep_bytes.len() as c_int, output, eb)
        })?;
        Ok(Some(out))
    }
}

fn match_text_impl(fcinfo: *mut HostCallInfo, with_index: bool) -> Result<bool, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
    let idx = if with_index { args.vals[2] as u32 } else { 0 };
    let (_dt, dp, dlen) = detoast_bytes(args.vals[0])?;
    let (_qt, qp, qlen) = detoast_bytes(args.vals[1])?;
    let qslice = unsafe { opt_slice(qp, qlen) };
    let c = get_match_cache(fcinfo, &args, qslice, idx)?;
    let hit = unsafe { bm25a_query_match_doc_try(c.query, c.analyzer, dp, dlen as c_int) }?;
    unsafe { sift_analyzer_reset(c.analyzer) };
    Ok(hit)
}

fn match_any_impl(fcinfo: *mut HostCallInfo) -> Result<bool, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
    let (_qt, qp, qlen) = detoast_bytes(args.vals[1])?;
    let qslice = unsafe { opt_slice(qp, qlen) };
    let c = get_match_cache(fcinfo, &args, qslice, 0)?;
    if c.outfn.is_null() {
        unsafe { type_outfn_setup_rs(args.arg0_type, args.fn_mcxt, &mut c.outfn) }?;
    }
    let mut doc_cstr = ptr::null_mut();
    unsafe { outfn_call_rs(c.outfn.cast(), args.vals[0], &mut doc_cstr) }?;
    let dbytes = unsafe { CStr::from_ptr(doc_cstr).to_bytes() };
    let res = unsafe {
        bm25a_query_match_doc_try(c.query, c.analyzer, dbytes.as_ptr(), dbytes.len() as c_int)
    };
    unsafe {
        sift_analyzer_reset(c.analyzer);
        bm25a_pfree(doc_cstr.cast());
    }
    res
}

fn highlight_impl(fcinfo: *mut HostCallInfo) -> Result<Option<*mut c_void>, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
    if args.isnull[0] || args.isnull[1] {
        return Ok(None);
    }
    let idx = if args.isnull[4] {
        0
    } else {
        args.vals[4] as u32
    };
    let tag_bytes = |i: usize, def: &[u8]| -> Result<Vec<u8>, SiftError> {
        if args.isnull[i] {
            Ok(def.to_vec())
        } else {
            let (_t, p, l) = detoast_bytes(args.vals[i])?;
            Ok(unsafe { opt_slice(p, l) }.to_vec())
        }
    };
    let start_tag = tag_bytes(2, b"<b>")?;
    let stop_tag = tag_bytes(3, b"</b>")?;
    let (_qt, qp, qlen) = detoast_bytes(args.vals[1])?;
    let qslice = unsafe { opt_slice(qp, qlen) };
    let c = get_match_cache(fcinfo, &args, qslice, idx)?;
    if c.hl.is_none() {
        let mut hl = HighlightSet::default();
        let root = unsafe { (*c.query).root };
        hl_populate(&mut hl, root)?;
        c.hl = Some(hl);
    }
    let (doc_t, dp, dlen) = detoast_bytes(args.vals[0])?;
    let mut toks_ptr = ptr::null();
    let mut ntok = 0;
    unsafe { bm25a_analyze_tokens_try(c.analyzer, dp, dlen as c_int, &mut toks_ptr, &mut ntok) }?;
    let nt = ntok.max(0) as usize;
    let tslice = unsafe { opt_slice(toks_ptr, nt) };
    let mut toks = Vec::with_capacity(nt);
    for t in tslice {
        let s = unsafe { opt_slice(t.str_ptr.cast::<u8>(), usize::from(t.len)) };
        toks.push((s, t.start as usize, t.end as usize));
    }
    let dbytes = unsafe { opt_slice(dp, dlen) };
    let rendered = c.hl.as_ref().map_or_else(
        || dbytes.to_vec(),
        |hl| {
            hl.render(dbytes, &toks, &start_tag, &stop_tag, |node_id, tb| unsafe {
                sift_query_leaf_match(
                    node_id as *const SiftQNode,
                    tb.as_ptr().cast::<c_char>(),
                    tb.len() as c_int,
                )
            })
        },
    );
    unsafe {
        sift_analyzer_reset(c.analyzer);
        if doc_t as usize != args.vals[0] as usize {
            bm25a_pfree(doc_t);
        }
    }
    let out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        bm25a_cstring_to_text_try(rendered.as_ptr(), rendered.len() as c_int, output, eb)
    })?;
    Ok(Some(out))
}

struct QuietSubxactCtx {
    q_text: *mut c_void,
    idx_oid: u32,
    cx: *mut HostMemCtx,
    quiet: bool,
}

unsafe extern "C" fn quiet_subxact_cb(arg: *mut c_void) {
    let ctx = unsafe { &mut *(arg.cast::<QuietSubxactCtx>()) };
    let mut eb = SiftErrBuf::zeroed();
    let st = status_from_err(&mut eb, || {
        let cfg = analyzer_config(ctx.idx_oid)?;
        let an = unsafe { bm25a_analyzer_create_try(&cfg, ctx.cx) }?;
        let (mut p, mut l) = (ptr::null(), 0);
        unsafe { bm25a_text_slice(ctx.q_text, &mut p, &mut l) };
        let q = unsafe { bm25a_query_parse_analyze_try(p, l, an) }?;
        ctx.quiet = !has_regex_node(unsafe { (*q).root })?;
        Ok(())
    });
    if st != SiftStatus::Ok {
        unsafe { crate::host::pg_raise_err(st, &eb) };
    }
}

fn call_quiet_impl(fid: u32, args: *mut c_void, query: *const c_void) -> Result<bool, SiftError> {
    let mut mode = 0;
    let mut q_text = ptr::null_mut();
    let mut idx_oid = 0u32;
    unsafe { call_quiet_check_rs(fid, args, query, &mut mode, &mut q_text, &mut idx_oid) }?;
    match mode {
        0 => Ok(false),
        1 => Ok(true),
        _ => {
            let mut ctx = QuietSubxactCtx {
                q_text,
                idx_oid,
                cx: unsafe { bm25a_mcxt_current() },
                quiet: false,
            };
            let had_err = sift_pg_base::guard::host_out(false, |output, eb| unsafe {
                bm25a_run_in_subxact_try(
                    quiet_subxact_cb,
                    (&raw mut ctx).cast::<c_void>(),
                    output,
                    eb,
                )
            })?;
            Ok(!had_err && ctx.quiet)
        }
    }
}

fn match_support_impl(req: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut info = Bm25aSupportInfo::default();
    unsafe { bm25a_support_inspect_try(req, &mut info) }?;
    match info.kind {
        1 => {
            // SupportRequestSimplify
            if !info.has_root || !info.is_match_func {
                return Ok(ptr::null_mut());
            }
            let mut oids = [0u32; 256];
            let mut n = 0;
            unsafe { keyed_indexes_rs(info.root, info.arg0, oids.as_mut_ptr(), 256, &mut n) }?;
            if n <= 0 {
                return Ok(ptr::null_mut());
            }
            let (analyzer, contested) = bind_analyzer(&oids[..(n as usize).min(256)])?;
            if analyzer == 0 && !contested {
                return Ok(ptr::null_mut());
            }
            let mut node = ptr::null_mut();
            unsafe { support_make_match_idx_rs(req, analyzer, &mut node) }?;
            Ok(node)
        }
        2 => {
            // SupportRequestIndexCondition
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
            let mut node = ptr::null_mut();
            unsafe { support_make_index_cond_rs(req, &mut node) }?;
            Ok(node)
        }
        3 => {
            // SupportRequestSelectivity
            if info.is_join
                || !info.is_match_idx_func
                || !info.arg1_is_nonnull_const
                || !info.arg2_is_const
            {
                return Ok(ptr::null_mut());
            }
            let stats = unsafe { bm25a_support_sel_try(req) }?;
            let sel = if stats.rel.is_null() {
                Ok(None)
            } else {
                unsafe { match_selectivity_rs(info.root, &stats, Some(info.arg2_oid)) }.map(Some)
            };
            unsafe { bm25a_release_varstats(stats.vardata) };
            let Some(sel) = sel? else {
                return Ok(ptr::null_mut());
            };
            unsafe { bm25a_support_set_sel(req, sel) };
            Ok(req)
        }
        _ => Ok(ptr::null_mut()),
    }
}

fn matchsel_impl(fcinfo: *mut HostCallInfo) -> Result<f64, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
    let root = args.vals[0] as usize as *mut c_void;
    let list_args = args.vals[2] as usize as *mut c_void;
    let var_relid = args.vals[3] as c_int;
    let Some(stats) = unsafe { bm25a_matchsel_extract_try(root, list_args, var_relid) }? else {
        return Ok(DEFAULT_MATCH_SEL);
    };
    let sel = if stats.rel.is_null() || stats.query.is_null() {
        Ok(DEFAULT_MATCH_SEL)
    } else {
        unsafe { match_selectivity_rs(root, &stats, None) }
    };
    unsafe { bm25a_release_varstats(stats.vardata) };
    sel
}

/* ---- C-ABI entrypoints called by bm25_pg_query.c trampolines ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_parse_query(
    fcinfo: *mut HostCallInfo,
    out_text: *mut *mut c_void,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        match parse_query_impl(fcinfo)? {
            Some(t) => unsafe {
                *out_text = t;
                *is_null_out = false;
            },
            None => unsafe { *is_null_out = true },
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_field_query(
    fcinfo: *mut HostCallInfo,
    out_text: *mut *mut c_void,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        match field_query_impl(fcinfo)? {
            Some(t) => unsafe {
                *out_text = t;
                *is_null_out = false;
            },
            None => unsafe { *is_null_out = true },
        }
        Ok(())
    })
}

pub unsafe extern "C" fn sift_rs_bm25a_match(
    fcinfo: *mut HostCallInfo,
    with_index: bool,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let h = match_text_impl(fcinfo, with_index)?;
        unsafe { *hit_out = h };
        Ok(())
    })
}

pub unsafe extern "C" fn sift_rs_bm25a_match_any(
    fcinfo: *mut HostCallInfo,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let h = match_any_impl(fcinfo)?;
        unsafe { *hit_out = h };
        Ok(())
    })
}

pub unsafe extern "C" fn sift_rs_bm25a_key_equal(
    fcinfo: *mut HostCallInfo,
    eq_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let mut args = Bm25aFuncArgs::default();
        unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
        if args.arg0_type == 0 {
            return Err(pg_ereport(
                ERR_FEATURE_NOT_SUPPORTED,
                "sift.=== is the equality of a UNIQUE sift key, for INSERT ... ON CONFLICT: it is not a query operator",
                None,
                Some(
                    "Compare the column with =, or use INSERT ... ON CONFLICT on the UNIQUE index.",
                ),
            ));
        }
        let eq = sift_pg_base::guard::host_out(false, |output, eb| unsafe {
            bm25a_key_equal_try(
                args.arg0_type,
                args.collation,
                args.vals[0],
                args.vals[1],
                output,
                eb,
            )
        })?;
        unsafe { *eq_out = eq };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_highlight(
    fcinfo: *mut HostCallInfo,
    out_text: *mut *mut c_void,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        match highlight_impl(fcinfo)? {
            Some(t) => unsafe {
                *out_text = t;
                *is_null_out = false;
            },
            None => unsafe { *is_null_out = true },
        }
        Ok(())
    })
}

pub unsafe extern "C" fn sift_rs_bm25a_score_only(
    fcinfo: *mut HostCallInfo,
    is_max: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let mut args = Bm25aFuncArgs::default();
        unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
        if args.arg0_is_const {
            return Ok(());
        }
        let name = if is_max { "max_score" } else { "score" };
        Err(pg_ereport(
            ERR_FEATURE_NOT_SUPPORTED,
            &format!("sift.{name}() must be computed by a sift scan of the same relation"),
            Some(
                "The score exists only inside the scan of the relation the ctid belongs to: it is not computed above a join, in a sublink, or for the ctid of a subquery.",
            ),
            Some(
                "Call it on the ctid of a table in the FROM clause of the query level that scans the table.",
            ),
        ))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_call_quiet(
    fid: u32,
    args: *mut c_void,
    query: *const c_void,
) -> bool {
    pg_call(ptr::null_mut(), || call_quiet_impl(fid, args, query))
}

pub unsafe fn sift_index_serves(indexoid: u32, analyzer: u32) -> bool {
    pg_call(ptr::null_mut(), || index_serves_impl(indexoid, analyzer))
}

pub unsafe extern "C" fn sift_rs_bm25a_match_support(
    req: *mut c_void,
    out_node: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let n = match_support_impl(req)?;
        unsafe { *out_node = n };
        Ok(())
    })
}

pub unsafe extern "C" fn sift_rs_bm25a_matchsel(
    fcinfo: *mut HostCallInfo,
    sel_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let sel = matchsel_impl(fcinfo)?;
        unsafe { *sel_out = sel };
        Ok(())
    })
}

pub unsafe extern "C" fn sift_rs_bm25a_build_info(
    fcinfo: *mut HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || unsafe {
        sift_pg_base::host_result!(build_info_srf_rs(fcinfo))
    })
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl9C([*const core::ffi::c_void; 7]);
unsafe impl Sync for SiftFnTbl9C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_9_funcs: SiftFnTbl9C = SiftFnTbl9C([
    sift_rs_bm25a_match as *const core::ffi::c_void,
    sift_rs_bm25a_match_any as *const core::ffi::c_void,
    sift_rs_bm25a_key_equal as *const core::ffi::c_void,
    sift_rs_bm25a_score_only as *const core::ffi::c_void,
    sift_rs_bm25a_match_support as *const core::ffi::c_void,
    sift_rs_bm25a_matchsel as *const core::ffi::c_void,
    sift_rs_bm25a_build_info as *const core::ffi::c_void,
]);
