//! Safe-Rust column resolution, derivation eligibility, and refusal-detail engine
//! for `src/agg/plan/cols.c`.

use super::{
    BR_CATALOG, BR_NODE_META, BR_WALK_COLLECT, FN_JSONB_ARRAY_LENGTH, NT_FUNC, NT_VAR, PlanHost,
    PlanHostOps,
};
use sift_abi::pg::{
    BOOLOID, FIRST_NORMAL_OID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID,
    NUMERICOID,
};

/// Virtual attribute and store constants verified against C headers by `rust-abi.py`.
pub(crate) const SIFT_AGG_IXPR_VATT: i32 = 8192;
pub const SIFT_AGG_XFLAG_VATT: i32 = 12288;
pub const SIFT_AGG_XTESTS: i32 = sift_abi::agg::MAX_UNNEST_TESTS as i32;
pub(crate) const INDEX_MAX_KEYS: i32 = 32;
pub const SIFT_AGG_SCALE_DATUM: i32 = -1;
pub use sift_abi::agg::{SAGG_C_DATUM, SAGG_C_NONE};
pub use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8};
pub const SAGG_J_LEFT_EQUI: u64 = 2;
pub const SAGG_J_RANGE_LEFT: u64 = 12;
pub(crate) const AGG_REFUSE_WHERE: u64 = 3;

/// Module-local extension opcodes handled by `src/agg/plan/cols.c`.
pub(crate) const CL_PLAN_HEAD: u32 = 800;
pub(crate) const CL_HOST_ATT: u32 = 801;
pub(crate) const CL_COL_WRITE: u32 = 802;
pub(crate) const CL_SPECIAL_COL: u32 = 803;
pub(crate) const CL_DERIVE_TRY: u32 = 804;
pub(crate) const CL_MEMBER_TRY: u32 = 805;
pub(crate) const CL_PIPED_INFO: u32 = 806;
pub(crate) const CL_GEN_RAISES_ONE: u32 = 807;
pub(crate) const CL_PG_DERIVE_PREP: u32 = 808;
pub(crate) const CL_PG_DERIVE_RUN: u32 = 809;
pub(crate) const CL_REFUSE_DETAIL: u32 = 810;
pub(crate) const CL_JSON_VARS: u32 = 811;
pub(crate) const CL_EXPR_COL: u32 = 812;

/// Pure check for whether a member type is readable as an unnest map value.
pub fn unnest_member_type_ok(typid: u32) -> bool {
    matches!(typid, FLOAT8OID | FLOAT4OID | INT8OID | INT4OID | INT2OID)
}

#[derive(Debug)]
pub struct UnnestMemberAllowedArgs {
    pub is_unnest: bool,
    pub unnest_keys: bool,
    pub is_length: bool,
    pub numeric_match: bool,
    pub jsonb_cast: bool,
    pub typid: u32,
    pub leaf_parent: i32,
    pub leaf_store: u64,
}
/// Pure check for unnest member eligibility rules matching `member_of()` in `cols.c`.
pub fn unnest_member_allowed(
    UnnestMemberAllowedArgs {
        is_unnest,
        unnest_keys,
        is_length,
        numeric_match,
        jsonb_cast,
        typid,
        leaf_parent,
        leaf_store,
    }: UnnestMemberAllowedArgs,
) -> bool {
    if !is_unnest {
        return true;
    }
    if !is_length
        && leaf_parent >= 0
        && leaf_store != u64::from(SIFT_COLS_F8)
        && leaf_store != u64::from(SIFT_COLS_F4)
    {
        return false;
    }
    if !numeric_match
        && typid != FLOAT8OID
        && !jsonb_cast
        && leaf_parent >= 0
        && (!unnest_keys || leaf_store != u64::from(SIFT_COLS_F8) || !unnest_member_type_ok(typid))
    {
        return false;
    }
    !(!unnest_keys
        && !is_length
        && !jsonb_cast
        && !numeric_match
        && matches!(typid, BOOLOID | INT2OID | INT4OID | INT8OID))
}

/// Pure check for whether a piped join keeps every fact row (`sift_agg_piped_keeps_fact`).
pub fn piped_dims_keep_fact(dims: &[(u64, bool, bool, bool)]) -> bool {
    dims.iter().all(|&(mode, has_on, first_row, probed)| {
        (mode == SAGG_J_LEFT_EQUI || mode == SAGG_J_RANGE_LEFT) && !has_on && !first_row && !probed
    })
}

fn host_attno<H: PlanHost>(host: &H, p: u64, attno: i32) -> Result<i32, H::Error> {
    if attno <= 0 {
        return Ok(0);
    }
    Ok(host.ext0(CL_HOST_ATT, p, attno as u64, 0)?[0] as i32)
}

fn host_holds<H: PlanHost>(host: &H, p: u64, att: i32, cls: u64) -> Result<bool, H::Error> {
    if att <= 0 {
        return Ok(false);
    }
    Ok(host.ext0(CL_HOST_ATT, p, att as u64, cls as i32)?[1] != 0)
}

fn host_scale<H: PlanHost>(host: &H, p: u64, att: i32) -> Result<i32, H::Error> {
    Ok(host.ext0(CL_HOST_ATT, p, att as u64, -1)?[0] as i32)
}

fn write_col<H: PlanHost>(host: &H, attno: i32, typid: u32, scale: i32) -> Result<(), H::Error> {
    let _ = host.ext(
        CL_COL_WRITE,
        attno as u32 as u64,
        u64::from(typid),
        scale,
        &[],
        &[],
        &mut [],
    )?;
    Ok(())
}

/// Safe-Rust implementation of `column_of` / `sift_agg_plan_column`.
pub fn run_column_of<H: PlanHost>(
    host: &H,
    p: u64,
    e: u64,
    numeric_ok: bool,
) -> Result<bool, H::Error> {
    if e == 0 || host.node_tag(e)? != NT_VAR {
        return Ok(false);
    }
    let head = host.ext0(CL_PLAN_HEAD, p, 0, 0)?;
    let relid = head[0] as u32;
    let vh = host.var_head(e)?;
    if vh.varno != relid || vh.levelsup != 0 {
        return Ok(false);
    }
    let vartype = host.br0(BR_NODE_META, e, 0, 0)?[0] as u32;
    let typid = host.br0(BR_CATALOG, u64::from(vartype), 3, 0)?[0] as u32;
    if typid == NUMERICOID && (!numeric_ok || vartype != NUMERICOID) {
        return Ok(false);
    }
    let vatt = i32::from(vh.attno);
    if vatt > SIFT_AGG_IXPR_VATT && vatt <= SIFT_AGG_IXPR_VATT + INDEX_MAX_KEYS {
        let att = vatt - SIFT_AGG_IXPR_VATT;
        let cls = host.br0(BR_CATALOG, u64::from(typid), 6, 0)?[2];
        if typid != NUMERICOID && host_holds(host, p, att, cls)? {
            write_col(host, att, typid, 0)?;
            return Ok(true);
        }
        return Ok(false);
    }
    if (SIFT_AGG_XFLAG_VATT..SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS).contains(&vatt) {
        write_col(host, vatt, BOOLOID, 0)?;
        return Ok(true);
    }
    let sp = host.ext0(CL_SPECIAL_COL, p, e, 0)?;
    if sp[0] != 0 {
        return Ok(sp[1] != 0);
    }
    let att = host_attno(host, p, vatt)?;
    let cls = host.br0(BR_CATALOG, u64::from(typid), 6, 0)?[2];
    if att == 0 || !host_holds(host, p, att, cls)? {
        return Ok(false);
    }
    let scale = if typid == NUMERICOID {
        host_scale(host, p, att)?
    } else {
        0
    };
    write_col(host, att, typid, scale)?;
    Ok(true)
}

/// Safe-Rust implementation of `datum_column_of`.
pub fn run_datum_column_of<H: PlanHost>(host: &H, p: u64, e: u64) -> Result<bool, H::Error> {
    if e == 0 || host.node_tag(e)? != NT_VAR {
        return Ok(false);
    }
    let relid = host.ext0(CL_PLAN_HEAD, p, 0, 0)?[0] as u32;
    let vh = host.var_head(e)?;
    let vartype = host.br0(BR_NODE_META, e, 0, 0)?[0] as u32;
    if vh.varno != relid
        || vh.levelsup != 0
        || vartype == JSONBOID
        || host.br0(BR_CATALOG, u64::from(vartype), 6, 0)?[3] != 0
    {
        return Ok(false);
    }
    let att = host_attno(host, p, i32::from(vh.attno))?;
    if att == 0 || !host_holds(host, p, att, u64::from(SAGG_C_DATUM))? {
        return Ok(false);
    }
    write_col(host, att, vartype, SIFT_AGG_SCALE_DATUM)?;
    Ok(true)
}

/// Safe-Rust implementation of `sift_agg_plan_doc_column`.
pub fn run_plan_doc_column<H: PlanHost>(host: &H, p: u64, e: u64) -> Result<bool, H::Error> {
    if e == 0 || host.node_tag(e)? != NT_VAR {
        return Ok(false);
    }
    let relid = host.ext0(CL_PLAN_HEAD, p, 0, 0)?[0] as u32;
    let vh = host.var_head(e)?;
    let vartype = host.br0(BR_NODE_META, e, 0, 0)?[0] as u32;
    if vh.varno != relid || vh.levelsup != 0 || vartype != JSONBOID {
        return Ok(false);
    }
    let att = host_attno(host, p, i32::from(vh.attno))?;
    if att == 0 || !host_holds(host, p, att, u64::from(SAGG_C_DATUM))? {
        return Ok(false);
    }
    write_col(host, att, JSONBOID, 0)?;
    Ok(true)
}

/// Safe-Rust implementation of `sift_agg_plan_read_column`.
pub fn run_plan_read_column<H: PlanHost>(
    host: &H,
    p: u64,
    e: u64,
    numeric_ok: bool,
) -> Result<bool, H::Error> {
    Ok(run_column_of(host, p, e, numeric_ok)?
        || run_datum_column_of(host, p, e)?
        || host.ext0(CL_SPECIAL_COL, p, e, 1)?[0] != 0)
}

/// Safe-Rust implementation of `sift_agg_plan_expr_column`.
pub fn run_plan_expr_column<H: PlanHost>(host: &H, p: u64, e: u64) -> Result<bool, H::Error> {
    if e == 0 {
        return Ok(false);
    }
    let etype = host.br0(BR_NODE_META, e, 0, 0)?[0] as u32;
    let cls = host.br0(BR_CATALOG, u64::from(etype), 6, 0)?[2];
    if cls != u64::from(SAGG_C_NONE) {
        let ix = host.ext0(CL_EXPR_COL, p, e, 0)?;
        if ix[0] != 0 {
            let att = ix[1] as i32;
            if etype != NUMERICOID && host_holds(host, p, att, cls)? {
                write_col(host, att, etype, 0)?;
                return Ok(true);
            }
            return Ok(false);
        }
    }
    let g = host.ext0(CL_EXPR_COL, p, e, 1)?;
    if g[0] != 0 {
        return run_column_of(host, p, g[1], false);
    }
    Ok(false)
}

/// Safe-Rust implementation of `member_of` (used by `read_of` and `map_member_vatt`).
pub fn run_member_of<H: PlanHost>(host: &H, p: u64, e: u64) -> Result<bool, H::Error> {
    let head = host.ext0(CL_PLAN_HEAD, p, 0, 0)?;
    let flags = head[1];
    let is_unnest = (flags & 2) != 0;
    let unnest_keys = (flags & 4) != 0;
    let is_len_call = e != 0
        && host.node_tag(e)? == NT_FUNC
        && (host.func_fields(e)?[1] as u32) == FN_JSONB_ARRAY_LENGTH;
    let mr = host.ext0(CL_MEMBER_TRY, p, e, i32::from(is_len_call))?;
    if mr[0] == 0 {
        return Ok(false);
    }
    let mflags = mr[1];
    let is_length = (mflags & 1) != 0;
    let numeric_match = (mflags & 2) != 0;
    let jsonb_cast = (mflags & 4) != 0;
    let path_nil = (mflags & 8) != 0;
    let typid = (mr[1] >> 32) as u32;
    let leaf_parent = mr[2] as i32;
    let leaf_store = mr[2] >> 32;
    if !unnest_member_allowed(UnnestMemberAllowedArgs {
        is_unnest,
        unnest_keys,
        is_length,
        numeric_match,
        jsonb_cast,
        typid,
        leaf_parent,
        leaf_store,
    }) {
        return Ok(false);
    }
    if path_nil && !is_length {
        return Ok(true);
    }
    Ok(host.ext0(CL_MEMBER_TRY, p, mr[3], 2)?[0] != 0)
}

/// Safe-Rust implementation of `sift_agg_read_of`.
pub fn run_read_of<H: PlanHost>(
    host: &H,
    p: u64,
    e: u64,
    numeric_ok: bool,
) -> Result<bool, H::Error> {
    Ok(run_column_of(host, p, e, numeric_ok)?
        || run_plan_expr_column(host, p, e)?
        || host.ext0(CL_SPECIAL_COL, p, e, 2)?[0] != 0
        || run_member_of(host, p, e)?
        || run_plan_read_column(host, p, e, numeric_ok)?)
}

/// Safe-Rust implementation of `sift_agg_gen_raises`.
pub fn run_gen_raises<H: PlanHost>(host: &H, aggs: u64) -> Result<bool, H::Error> {
    let n = host.len_of(aggs)?;
    for i in 0..n {
        let a = host.nth_ptr(aggs, i)?;
        let r = host.ext0(CL_GEN_RAISES_ONE, a, 0, 0)?;
        if r[0] != 0 || (r[1] as u32) >= FIRST_NORMAL_OID {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Safe-Rust implementation of `sift_agg_piped_keeps_fact`.
pub fn run_piped_keeps_fact<H: PlanHost>(host: &H, p: u64) -> Result<bool, H::Error> {
    let pi = host.ext0(CL_PIPED_INFO, p, 0, 0)?;
    if pi[0] == 0 {
        return Ok(false);
    }
    if run_gen_raises(host, pi[1])? || run_gen_raises(host, pi[2])? {
        return Ok(false);
    }
    let ndims = pi[3] as usize;
    let mut dims = Vec::with_capacity(ndims);
    for d in 0..ndims {
        let dr = host.ext0(CL_PIPED_INFO, p, d as u64, 1)?;
        dims.push((dr[0], dr[1] != 0, dr[2] != 0, dr[3] != 0));
    }
    Ok(piped_dims_keep_fact(&dims))
}

fn join_derive_ok<H: PlanHost>(host: &H, p: u64, e: u64) -> Result<bool, H::Error> {
    let h = host.ext0(CL_PLAN_HEAD, p, 0, 0)?;
    let (relid, flags, elem_relid) = (h[0] as u32, h[1], h[2] as u32);
    let has_xseed = (flags & 1) != 0;
    if !has_xseed {
        return Ok(true);
    }
    let is_piped = (flags & 8) != 0;
    if is_piped && !run_piped_keeps_fact(host, p)? && host.ext0(CL_DERIVE_TRY, p, e, 2)?[0] != 0 {
        return Ok(false);
    }
    if host.ext0(CL_DERIVE_TRY, p, e, 3)?[0] != 0 {
        return Ok(false);
    }
    let vars = host.br0(BR_WALK_COLLECT, e, 4, 0)?[0];
    let n = host.len_of(vars)?;
    for i in 0..n {
        let v = host.var_head(host.nth_ptr(vars, i)?)?;
        if v.varno != relid && (elem_relid == 0 || v.varno != elem_relid) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Safe-Rust implementation of `sift_agg_derived_col`.
pub fn run_derived_col<H: PlanHost>(host: &H, p: u64, e: u64, key: bool) -> Result<bool, H::Error> {
    let flags = host.ext0(CL_PLAN_HEAD, p, 0, 0)?[1];
    let pg_derive = (flags & 16) != 0;
    if pg_derive || !join_derive_ok(host, p, e)? {
        return Ok(false);
    }
    Ok(host.ext0(CL_DERIVE_TRY, p, e, i32::from(key))?[0] != 0)
}

/// Safe-Rust implementation of `sift_agg_pg_derived_col`.
pub fn run_pg_derived_col<H: PlanHost>(
    host: &H,
    p: u64,
    e: u64,
    key: bool,
) -> Result<bool, H::Error> {
    let pr = host.ext0(CL_PG_DERIVE_PREP, p, e, 0)?;
    if pr[0] == 0 {
        return Ok(false);
    }
    let e2 = pr[1];
    if !join_derive_ok(host, p, e2)? {
        return Ok(host.ext0(CL_PG_DERIVE_RUN, p, e2, if key { 3 } else { 2 })?[0] != 0);
    }
    Ok(host.ext0(CL_PG_DERIVE_RUN, p, e2, i32::from(key))?[0] != 0)
}

/// Safe-Rust implementation of `sift_agg_single_refused`.
pub fn run_single_refused<H: PlanHost>(host: &H, p: u64) -> Result<(), H::Error> {
    let r = host.ext0(CL_REFUSE_DETAIL, p, 0, 0)?;
    if r[0] == 0 {
        return Ok(());
    }
    let (why, why_at) = (r[1], r[2]);
    let mut detail = 0u64;
    if why == AGG_REFUSE_WHERE && why_at != 0 {
        let relid = host.ext0(CL_PLAN_HEAD, p, 0, 0)?[0] as u32;
        let vars = host.br0(BR_WALK_COLLECT, why_at, 2, 0)?[0];
        let n = host.len_of(vars)?;
        let mut unheld = 0i16;
        for i in 0..n {
            let v = host.var_head(host.nth_ptr(vars, i)?)?;
            if v.varno == relid
                && v.levelsup == 0
                && v.attno > 0
                && host_attno(host, p, i32::from(v.attno))? == 0
            {
                unheld = v.attno;
                break;
            }
        }
        host.drop_list(vars)?;
        if unheld > 0 {
            detail = host.ext0(CL_REFUSE_DETAIL, p, unheld as u64, 1)?[0];
        } else if host.is_volatile(why_at)? {
            detail = host.ext0(CL_REFUSE_DETAIL, p, 0, 2)?[0];
        }
    }
    let _ = host.ext0(CL_REFUSE_DETAIL, p, detail, 3)?;
    Ok(())
}

/// Safe-Rust implementation of `sift_agg_plan_json_vars` / `sift_agg_plan_json_test`.
pub fn run_json_vars<H: PlanHost>(
    host: &H,
    p: u64,
    e: u64,
    values: bool,
    truth: bool,
) -> Result<u64, H::Error> {
    let flags = host.ext0(CL_PLAN_HEAD, p, 0, 0)?[1];
    let is_unnest = (flags & 2) != 0;
    let unnest_keys = (flags & 4) != 0;
    if is_unnest && !unnest_keys && (truth || !values) {
        return Ok(e);
    }
    let mode = i32::from(values) | (i32::from(truth) << 1);
    Ok(host.ext0(CL_JSON_VARS, p, e, mode)?[0])
}
