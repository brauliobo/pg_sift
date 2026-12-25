//! SQL funcs leaf wrappers over `bm25a_leaf_funcs` in `src/host_pg/bm25_pg_a.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::SiftQuery;
use crate::r3_bm25_ffi::pg_a::host_a::{Bm25aCall, Bm25aFuncArgs, Bm25aSupportInfo, leaf_try};
use crate::r3_bm25_ffi::pg_highlight_ffi::SiftTokenC;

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

pub(crate) unsafe fn bm25a_fcinfo_inspect(fcinfo: *mut c_void, out: *mut Bm25aFuncArgs) {
    let mut a = Bm25aCall::default();
    a.p[0] = fcinfo;
    a.p[1] = out.cast();
    let _ = unsafe { bm25a_leaf_funcs(0, &mut a, ptr::null_mut()) };
}
pub(crate) unsafe fn bm25a_fcinfo_set_extra(fcinfo: *mut c_void, extra: *mut c_void) {
    let mut a = Bm25aCall::default();
    a.p[0] = fcinfo;
    a.p[1] = extra;
    let _ = unsafe { bm25a_leaf_funcs(1, &mut a, ptr::null_mut()) };
}
pub(crate) unsafe fn bm25a_query_parse_analyze_try(
    text: *const u8,
    len: c_int,
    analyzer: *mut c_void,
    out_q: *mut *mut SiftQuery,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            let raw = crate::bm25_engine::query_api::sift_query_parse(text.cast(), len);
            *out_q = crate::bm25_engine::query_api::sift_query_analyze(raw, analyzer.cast());
        })
    }
}
pub(crate) unsafe fn bm25a_query_deparse_try(
    q: *const SiftQuery,
    out_cstr: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *out_cstr = crate::bm25_engine::query_api::sift_query_deparse(q);
        })
    }
}
pub(crate) unsafe fn bm25a_query_weigh_try(
    text: *const u8,
    len: c_int,
    n: c_int,
    names: *const *const c_char,
    weights: *const f64,
    out_cstr: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            let raw = crate::bm25_engine::query_api::sift_query_parse(text.cast(), len);
            let w = crate::bm25_engine::query_api::sift_query_weigh(raw, n, names, weights);
            *out_cstr = crate::bm25_engine::query_api::sift_query_deparse(w);
        })
    }
}
pub(crate) unsafe fn bm25a_validate_fields_try(
    joined: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            crate::bm25_engine::analyze_api::sift_analyze_validate_fields(joined);
        })
    }
}
pub(crate) unsafe fn bm25a_query_match_doc_try(
    q: *const SiftQuery,
    an: *mut c_void,
    doc: *const u8,
    len: c_int,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *hit_out =
                crate::bm25_engine::query_api::sift_query_match_doc(q, an.cast(), doc.cast(), len);
        })
    }
}
pub(crate) unsafe fn bm25a_analyze_tokens_try(
    an: *mut c_void,
    doc: *const u8,
    len: c_int,
    toks_out: *mut *const SiftTokenC,
    ntok_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            let mut toks = ptr::null_mut();
            *ntok_out = crate::bm25_engine::analyze_api::sift_analyze_tokens(
                an.cast(),
                doc.cast(),
                len,
                &mut toks,
            );
            *toks_out = toks.cast();
        })
    }
}
pub(crate) unsafe fn bm25a_type_outfn_setup_try(
    typid: u32,
    mcxt: *mut c_void,
    out_finfo: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.u[0] = u64::from(typid);
    a.p[0] = mcxt;
    let st = unsafe { bm25a_leaf_funcs(8, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_finfo = a.p[1] };
    }
    st
}
pub(crate) unsafe fn bm25a_outfn_call_try(
    finfo: *mut c_void,
    val: u64,
    out_cstr: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = finfo;
    a.u[0] = val;
    let st = unsafe { bm25a_leaf_funcs(9, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_cstr = a.p[1].cast() };
    }
    st
}
pub(crate) unsafe fn bm25a_key_equal_try(
    typid: u32,
    collation: u32,
    va: u64,
    vb: u64,
    out_eq: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.u = [u64::from(typid), u64::from(collation), va, vb, 0, 0];
    let st = unsafe { bm25a_leaf_funcs(10, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_eq = a.b[0] };
    }
    st
}
pub(crate) unsafe fn bm25a_call_quiet_check_try(
    fid: u32,
    args: *mut c_void,
    query: *const c_void,
    mode_out: *mut c_int,
    q_text_out: *mut *mut c_void,
    idx_oid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.u[0] = u64::from(fid);
    a.p[0] = args;
    a.p[1] = query.cast_mut();
    let st = unsafe { bm25a_leaf_funcs(11, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *mode_out = a.i[0] as c_int;
            *q_text_out = a.p[2];
            *idx_oid_out = a.u[1] as u32;
        }
    }
    st
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_match_selectivity_try(
    root: *mut c_void,
    rel: *mut c_void,
    expr: *mut c_void,
    query: *mut c_void,
    named_oid: u32,
    has_named: bool,
    sel_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_funcs,
            12,
            err,
            |a| {
                a.p = [
                    root,
                    rel,
                    expr,
                    query,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ];
                a.u[0] = u64::from(named_oid);
                a.b[0] = has_named;
            },
            |a| *sel_out = a.f[0],
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_matchsel_extract_try(
    root: *mut c_void,
    args: *mut c_void,
    var_relid: c_int,
    ok_out: *mut bool,
    rel_out: *mut *mut c_void,
    var_out: *mut *mut c_void,
    query_out: *mut *mut c_void,
    vardata_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_funcs,
            13,
            err,
            |a| {
                a.p[0] = root;
                a.p[1] = args;
                a.i[0] = i64::from(var_relid);
            },
            |a| {
                *ok_out = a.b[0];
                *rel_out = a.p[2];
                *var_out = a.p[3];
                *query_out = a.p[4];
                *vardata_out = a.p[5];
            },
        )
    }
}
pub(crate) unsafe fn bm25a_release_varstats(vardata: *mut c_void) {
    let mut a = Bm25aCall::default();
    a.p[0] = vardata;
    let _ = unsafe { bm25a_leaf_funcs(14, &mut a, ptr::null_mut()) };
}
pub(crate) unsafe fn bm25a_support_inspect_try(
    req: *mut c_void,
    out: *mut Bm25aSupportInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = req;
    a.p[1] = out.cast();
    unsafe { bm25a_leaf_funcs(15, &mut a, err) }
}
pub(crate) unsafe fn bm25a_keyed_indexes_try(
    root: *mut c_void,
    expr: *mut c_void,
    oids_out: *mut u32,
    cap: c_int,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_funcs,
            16,
            err,
            |a| {
                a.p[0] = root;
                a.p[1] = expr;
                a.p[2] = oids_out.cast();
                a.i[0] = i64::from(cap);
            },
            |a| *n_out = a.i[1] as c_int,
        )
    }
}
pub(crate) unsafe fn bm25a_support_make_match_idx_try(
    req: *mut c_void,
    analyzer_oid: u32,
    out_node: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = req;
    a.u[0] = u64::from(analyzer_oid);
    let st = unsafe { bm25a_leaf_funcs(17, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_node = a.p[1] };
    }
    st
}
pub(crate) unsafe fn bm25a_support_make_index_cond_try(
    req: *mut c_void,
    out_node: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = req;
    let st = unsafe { bm25a_leaf_funcs(18, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_node = a.p[1] };
    }
    st
}
pub(crate) unsafe fn bm25a_support_sel_try(
    req: *mut c_void,
    rel_out: *mut *mut c_void,
    var_out: *mut *mut c_void,
    query_out: *mut *mut c_void,
    vardata_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = req;
    let st = unsafe { bm25a_leaf_funcs(19, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *rel_out = a.p[1];
            *var_out = a.p[2];
            *query_out = a.p[3];
            *vardata_out = a.p[4];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_support_set_sel(req: *mut c_void, sel: f64) {
    let mut a = Bm25aCall::default();
    a.p[0] = req;
    a.f[0] = sel;
    let _ = unsafe { bm25a_leaf_funcs(20, &mut a, ptr::null_mut()) };
}
pub(crate) unsafe fn bm25a_build_info_srf_try(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = fcinfo;
    unsafe { bm25a_leaf_funcs(21, &mut a, err) }
}
