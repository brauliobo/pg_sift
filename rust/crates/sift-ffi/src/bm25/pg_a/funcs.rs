//! SQL entrypoints for BM25 matching, query parsing/deparsing, highlighting,
//! selectivity estimation, planner support, and build info (`bm25_funcs.c` cutover).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::highlight::{HighlightSet, parse_field_weights};
use sift_host::SiftError;

use crate::bm25::pg_a::host_a::{
    Bm25aFuncArgs, Bm25aSupportInfo, bm25a_analyze_tokens_try, bm25a_analyzer_cfg_lookup_try,
    bm25a_analyzer_create_try, bm25a_build_info_srf_try, bm25a_call_quiet_check_try,
    bm25a_cstring_to_text_try, bm25a_datum_detoast_text_try, bm25a_fcinfo_inspect,
    bm25a_fcinfo_set_extra, bm25a_key_equal_try, bm25a_keyed_indexes_try, bm25a_limit,
    bm25a_match_selectivity_try, bm25a_matchsel_extract_try, bm25a_mcxt_create_try,
    bm25a_mcxt_current, bm25a_mcxt_reset_try, bm25a_outfn_call_try, bm25a_pfree,
    bm25a_query_deparse_try, bm25a_query_match_doc_try, bm25a_query_parse_analyze_try,
    bm25a_query_weigh_try, bm25a_rel_oid_name_try, bm25a_release_varstats,
    bm25a_run_in_subxact_try, bm25a_support_inspect_try, bm25a_support_make_index_cond_try,
    bm25a_support_make_match_idx_try, bm25a_support_sel_try, bm25a_support_set_sel,
    bm25a_text_slice, bm25a_type_outfn_setup_try, bm25a_validate_fields_try,
};
use crate::bm25::pg_a::{
    check_stack_depth, pg_call, pg_ereport, register_box_drop, status_from_err, with_mcxt,
};
use crate::bm25_engine::analyze::{
    sift_analyzer_config_agrees, sift_analyzer_config_default, sift_analyzer_reset,
};
use crate::bm25_engine::query_api::sift_query_leaf_match;
use crate::bm25_engine::{SiftAnalyzerConfig, SiftQNode, SiftQuery};
use crate::guard::{host_try, opt_slice};

#[allow(unused_imports)]
use crate::abi::consts::SQ_PHRASE;
#[allow(unused_imports)]
use crate::abi::consts::SQ_REGEX;
#[allow(unused_imports)]
use crate::abi::consts::SQ_TERM;
const SQ_ALL: u32 = 6;
#[allow(unused_imports)]
use crate::abi::consts::SQ_AND;
#[allow(unused_imports)]
use crate::abi::consts::SQ_NOT;
#[allow(unused_imports)]
use crate::abi::consts::SQ_OR;
const SQ_NOTHING: u32 = 10;

#[allow(unused_imports)]
use crate::abi::consts::ERR_FEATURE_NOT_SUPPORTED;
#[allow(unused_imports)]
use crate::abi::consts::ERR_INVALID_PARAM;
const ERR_NULL_NOT_ALLOWED: c_int = 4;
const LIMIT_BOOST: c_int = 3;
const SIFT_MAX_BOOST: f64 = 1e18;
const DEFAULT_MATCH_SEL: f64 = 0.05;

fn analyzer_config(indexoid: u32) -> Result<SiftAnalyzerConfig, SiftError> {
    let mut cfg = crate::bm25::pg_a::zeroed_analyzer_cfg();
    if indexoid == 0 {
        unsafe { sift_analyzer_config_default(&mut cfg) };
        return Ok(cfg);
    }
    host_try(|eb| unsafe { bm25a_analyzer_cfg_lookup_try(indexoid, &mut cfg, eb) })?;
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
    mcxt: *mut c_void,
    index: u32,
    qtext: Vec<u8>,
    analyzer: *mut c_void,
    query: *mut SiftQuery,
    hl: Option<HighlightSet>,
    outfn: *mut c_void,
}

fn get_match_cache<'a>(
    fcinfo: *mut c_void,
    args: &Bm25aFuncArgs,
    q_bytes: &[u8],
    index: u32,
) -> Result<&'a mut MatchCache, SiftError> {
    let raw = if args.fn_extra.is_null() {
        let mut mcxt = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_mcxt_create_try(args.fn_mcxt, c"sift match".as_ptr(), false, &mut mcxt, eb)
        })?;
        let p = unsafe {
            register_box_drop(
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
            )
        }?;
        unsafe { bm25a_fcinfo_set_extra(fcinfo, p.cast::<c_void>()) };
        p
    } else {
        args.fn_extra.cast::<MatchCache>()
    };
    let c = unsafe { &mut *raw };
    if !c.query.is_null() && c.index == index && c.qtext.as_slice() == q_bytes {
        return Ok(c);
    }
    c.query = ptr::null_mut();
    c.hl = None;
    host_try(|eb| unsafe { bm25a_mcxt_reset_try(c.mcxt, eb) })?;
    with_mcxt(c.mcxt, || {
        let cfg = analyzer_config(index)?;
        let mut an = ptr::null_mut();
        host_try(|eb| unsafe { bm25a_analyzer_create_try(&cfg, c.mcxt, &mut an, eb) })?;
        let mut q = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_query_parse_analyze_try(q_bytes.as_ptr(), q_bytes.len() as c_int, an, &mut q, eb)
        })?;
        c.analyzer = an;
        c.qtext.clear();
        c.qtext.extend_from_slice(q_bytes);
        c.index = index;
        c.query = q;
        Ok(())
    })?;
    Ok(c)
}

fn hl_populate(hl: &mut HighlightSet, node: *const SiftQNode) -> Result<(), SiftError> {
    if node.is_null() {
        return Ok(());
    }
    check_stack_depth()?;
    let n = unsafe { &*node };
    match n.kind {
        SQ_AND | SQ_OR => {
            for i in 0..(n.nchild.max(0) as usize) {
                let child = unsafe { *n.child.add(i) };
                hl_populate(hl, child)?;
            }
        }
        SQ_PHRASE => {
            for i in 0..(n.nterms.max(0) as usize) {
                let tp = unsafe { *n.terms.add(i) };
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
    let mut t = ptr::null_mut();
    host_try(|eb| unsafe { bm25a_datum_detoast_text_try(d, &mut t, eb) })?;
    let (mut p, mut l) = (ptr::null(), 0);
    unsafe { bm25a_text_slice(t, &mut p, &mut l) };
    Ok((t, p, l.max(0) as usize))
}

fn parse_query_impl(fcinfo: *mut c_void) -> Result<Option<*mut c_void>, SiftError> {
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
    let mut an = ptr::null_mut();
    host_try(|eb| unsafe { bm25a_analyzer_create_try(&cfg, cx, &mut an, eb) })?;
    let (_t, qp, qlen) = detoast_bytes(args.vals[0])?;
    let mut q = ptr::null_mut();
    host_try(|eb| unsafe { bm25a_query_parse_analyze_try(qp, qlen as c_int, an, &mut q, eb) })?;
    let mut dep = ptr::null_mut();
    host_try(|eb| unsafe { bm25a_query_deparse_try(q, &mut dep, eb) })?;
    let s = unsafe { CStr::from_ptr(dep).to_bytes() };
    let mut out = ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_cstring_to_text_try(s.as_ptr(), s.len() as c_int, &mut out, eb)
    })?;
    Ok(Some(out))
}

fn field_query_impl(fcinfo: *mut c_void) -> Result<Option<*mut c_void>, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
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
    let spec = core::str::from_utf8(unsafe { opt_slice(fp, flen) }).map_err(|_| {
        pg_ereport(
            ERR_INVALID_PARAM,
            "invalid UTF-8 in field weights",
            None,
            Some("Write the fields with their weights: \"title^3, body\"."),
        )
    })?;
    let max_b = unsafe { bm25a_limit(LIMIT_BOOST, SIFT_MAX_BOOST as u64) } as f64;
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
    host_try(|eb| unsafe { bm25a_validate_fields_try(joined_c.as_ptr(), eb) })?;
    let name_cs: Vec<std::ffi::CString> = names
        .iter()
        .map(|s| std::ffi::CString::new(s.as_str()).unwrap_or_default())
        .collect();
    let name_ptrs: Vec<*const c_char> = name_cs.iter().map(|s| s.as_ptr()).collect();
    let (_qt, qp, qlen) = detoast_bytes(args.vals[0])?;
    let mut dep = ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_query_weigh_try(
            qp,
            qlen as c_int,
            name_ptrs.len() as c_int,
            name_ptrs.as_ptr(),
            weights.as_ptr(),
            &mut dep,
            eb,
        )
    })?;
    let dep_bytes = unsafe { CStr::from_ptr(dep).to_bytes() };
    if !args.isnull[2] {
        let idx_oid = args.vals[2] as u32;
        let cfg = analyzer_config(idx_oid)?;
        if cfg.nfields == 0 {
            let mut rname_p = ptr::null();
            host_try(|eb| unsafe { bm25a_rel_oid_name_try(idx_oid, &mut rname_p, eb) })?;
            let rname = if rname_p.is_null() {
                ""
            } else {
                unsafe { CStr::from_ptr(rname_p).to_str().unwrap_or("") }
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
        let cx = unsafe { bm25a_mcxt_current() };
        let mut an = ptr::null_mut();
        host_try(|eb| unsafe { bm25a_analyzer_create_try(&cfg, cx, &mut an, eb) })?;
        let mut _q = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_query_parse_analyze_try(
                dep_bytes.as_ptr(),
                dep_bytes.len() as c_int,
                an,
                &mut _q,
                eb,
            )
        })?;
    }
    let mut out = ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_cstring_to_text_try(dep_bytes.as_ptr(), dep_bytes.len() as c_int, &mut out, eb)
    })?;
    Ok(Some(out))
}

fn match_text_impl(fcinfo: *mut c_void, with_index: bool) -> Result<bool, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
    let idx = if with_index { args.vals[2] as u32 } else { 0 };
    let (_dt, dp, dlen) = detoast_bytes(args.vals[0])?;
    let (_qt, qp, qlen) = detoast_bytes(args.vals[1])?;
    let qslice = unsafe { opt_slice(qp, qlen) };
    let c = get_match_cache(fcinfo, &args, qslice, idx)?;
    let mut hit = false;
    host_try(|eb| unsafe {
        bm25a_query_match_doc_try(c.query, c.analyzer, dp, dlen as c_int, &mut hit, eb)
    })?;
    unsafe { sift_analyzer_reset(c.analyzer.cast()) };
    Ok(hit)
}

fn match_any_impl(fcinfo: *mut c_void) -> Result<bool, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
    let (_qt, qp, qlen) = detoast_bytes(args.vals[1])?;
    let qslice = unsafe { opt_slice(qp, qlen) };
    let c = get_match_cache(fcinfo, &args, qslice, 0)?;
    if c.outfn.is_null() {
        host_try(|eb| unsafe {
            bm25a_type_outfn_setup_try(args.arg0_type, args.fn_mcxt, &mut c.outfn, eb)
        })?;
    }
    let mut doc_cstr = ptr::null_mut();
    host_try(|eb| unsafe { bm25a_outfn_call_try(c.outfn, args.vals[0], &mut doc_cstr, eb) })?;
    let dbytes = unsafe { CStr::from_ptr(doc_cstr).to_bytes() };
    let mut hit = false;
    let res = host_try(|eb| unsafe {
        bm25a_query_match_doc_try(
            c.query,
            c.analyzer,
            dbytes.as_ptr(),
            dbytes.len() as c_int,
            &mut hit,
            eb,
        )
    });
    unsafe {
        sift_analyzer_reset(c.analyzer.cast());
        bm25a_pfree(doc_cstr.cast());
    }
    res?;
    Ok(hit)
}

fn highlight_impl(fcinfo: *mut c_void) -> Result<Option<*mut c_void>, SiftError> {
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
    host_try(|eb| unsafe {
        bm25a_analyze_tokens_try(c.analyzer, dp, dlen as c_int, &mut toks_ptr, &mut ntok, eb)
    })?;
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
        sift_analyzer_reset(c.analyzer.cast());
        if doc_t as usize != args.vals[0] as usize {
            bm25a_pfree(doc_t);
        }
    }
    let mut out = ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_cstring_to_text_try(rendered.as_ptr(), rendered.len() as c_int, &mut out, eb)
    })?;
    Ok(Some(out))
}

struct QuietSubxactCtx {
    q_text: *mut c_void,
    idx_oid: u32,
    cx: *mut c_void,
    quiet: bool,
}

unsafe extern "C" fn quiet_subxact_cb(arg: *mut c_void) {
    let ctx = unsafe { &mut *(arg.cast::<QuietSubxactCtx>()) };
    let mut eb = SiftErrBuf::zeroed();
    let st = status_from_err(&mut eb, || {
        let cfg = analyzer_config(ctx.idx_oid)?;
        let mut an = ptr::null_mut();
        host_try(|e| unsafe { bm25a_analyzer_create_try(&cfg, ctx.cx, &mut an, e) })?;
        let (mut p, mut l) = (ptr::null(), 0);
        unsafe { bm25a_text_slice(ctx.q_text, &mut p, &mut l) };
        let mut q = ptr::null_mut();
        host_try(|e| unsafe { bm25a_query_parse_analyze_try(p, l, an, &mut q, e) })?;
        ctx.quiet = !has_regex_node(unsafe { (*q).root })?;
        Ok(())
    });
    if st != SiftStatus::Ok {
        unsafe { crate::bm25::host::r3_raise_err(st, &eb) };
    }
}

fn call_quiet_impl(fid: u32, args: *mut c_void, query: *const c_void) -> Result<bool, SiftError> {
    let mut mode = 0;
    let mut q_text = ptr::null_mut();
    let mut idx_oid = 0u32;
    host_try(|eb| unsafe {
        bm25a_call_quiet_check_try(fid, args, query, &mut mode, &mut q_text, &mut idx_oid, eb)
    })?;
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
            let mut had_err = false;
            host_try(|eb| unsafe {
                bm25a_run_in_subxact_try(
                    quiet_subxact_cb,
                    (&raw mut ctx).cast::<c_void>(),
                    &mut had_err,
                    eb,
                )
            })?;
            Ok(!had_err && ctx.quiet)
        }
    }
}

fn match_support_impl(req: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut info = Bm25aSupportInfo::default();
    host_try(|eb| unsafe { bm25a_support_inspect_try(req, &mut info, eb) })?;
    match info.kind {
        1 => {
            // SupportRequestSimplify
            if !info.has_root || !info.is_match_func {
                return Ok(ptr::null_mut());
            }
            let mut oids = [0u32; 256];
            let mut n = 0;
            host_try(|eb| unsafe {
                bm25a_keyed_indexes_try(info.root, info.arg0, oids.as_mut_ptr(), 256, &mut n, eb)
            })?;
            if n <= 0 {
                return Ok(ptr::null_mut());
            }
            let (analyzer, contested) = bind_analyzer(&oids[..(n as usize).min(256)])?;
            if analyzer == 0 && !contested {
                return Ok(ptr::null_mut());
            }
            let mut node = ptr::null_mut();
            host_try(|eb| unsafe {
                bm25a_support_make_match_idx_try(req, analyzer, &mut node, eb)
            })?;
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
            host_try(|eb| unsafe { bm25a_support_make_index_cond_try(req, &mut node, eb) })?;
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
            let (mut rel, mut var, mut q_text, mut vdata) = (
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            host_try(|eb| unsafe {
                bm25a_support_sel_try(req, &mut rel, &mut var, &mut q_text, &mut vdata, eb)
            })?;
            let sel_res = if !rel.is_null() {
                let mut sel = DEFAULT_MATCH_SEL;
                host_try(|eb| unsafe {
                    bm25a_match_selectivity_try(
                        info.root,
                        rel,
                        var,
                        q_text,
                        info.arg2_oid,
                        true,
                        &mut sel,
                        eb,
                    )
                })?;
                unsafe { bm25a_support_set_sel(req, sel.clamp(0.0, 1.0)) };
                Ok(req)
            } else {
                Ok(ptr::null_mut())
            };
            unsafe { bm25a_release_varstats(vdata) };
            sel_res
        }
        _ => Ok(ptr::null_mut()),
    }
}

fn matchsel_impl(fcinfo: *mut c_void) -> Result<f64, SiftError> {
    let mut args = Bm25aFuncArgs::default();
    unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
    let root = args.vals[0] as usize as *mut c_void;
    let list_args = args.vals[2] as usize as *mut c_void;
    let var_relid = args.vals[3] as c_int;
    let mut ok = false;
    let mut rel = ptr::null_mut();
    let mut var = ptr::null_mut();
    let mut q_text = ptr::null_mut();
    let mut vdata = ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_matchsel_extract_try(
            root,
            list_args,
            var_relid,
            &mut ok,
            &mut rel,
            &mut var,
            &mut q_text,
            &mut vdata,
            eb,
        )
    })?;
    let mut sel = DEFAULT_MATCH_SEL;
    let res = if ok && !rel.is_null() && !q_text.is_null() {
        host_try(|eb| unsafe {
            bm25a_match_selectivity_try(root, rel, var, q_text, 0, false, &mut sel, eb)
        })
    } else {
        Ok(())
    };
    if ok {
        unsafe { bm25a_release_varstats(vdata) };
    }
    res?;
    Ok(sel.clamp(0.0, 1.0))
}

/* ---- C-ABI entrypoints called by bm25_pg_a.c trampolines ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_parse_query(
    fcinfo: *mut c_void,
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
    fcinfo: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_match(
    fcinfo: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_match_any(
    fcinfo: *mut c_void,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let h = match_any_impl(fcinfo)?;
        unsafe { *hit_out = h };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_key_equal(
    fcinfo: *mut c_void,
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
        let mut eq = false;
        host_try(|eb| unsafe {
            bm25a_key_equal_try(
                args.arg0_type,
                args.collation,
                args.vals[0],
                args.vals[1],
                &mut eq,
                eb,
            )
        })?;
        unsafe { *eq_out = eq };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_highlight(
    fcinfo: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_score_only(
    fcinfo: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_serves(indexoid: u32, analyzer: u32) -> bool {
    pg_call(ptr::null_mut(), || index_serves_impl(indexoid, analyzer))
}

#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_matchsel(
    fcinfo: *mut c_void,
    sel_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let sel = matchsel_impl(fcinfo)?;
        unsafe { *sel_out = sel };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_build_info(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        host_try(|eb| unsafe { bm25a_build_info_srf_try(fcinfo, eb) })
    })
}
