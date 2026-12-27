//! Pure-Rust logic for `src/agg/join/seed.c`:
//! seeding `SiftAggExt` dimensions, keys, VALUES uniqueness/disjointness proofs,
//! and probe-raise / empty-reads flags.

use crate::agg_join::host::AggJoinOp;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use std::cmp::Ordering;

use crate::agg_join::common::dim_dense_bytes;
use crate::agg_join::common::in_target;
use crate::agg_join::common::key_type_ok;
use crate::agg_join::host::CLS_NONE;
use crate::agg_join::host::ELEM_UNNEST;
use crate::agg_join::host::EMPTY_ALL;
use crate::agg_join::host::EMPTY_FIRST;
use crate::agg_join::host::EMPTY_NONE;
use crate::agg_join::host::JM_INNER_EQUI;
use crate::agg_join::host::JM_LEFT_EQUI;
use crate::agg_join::host::JM_RANGE_LEFT;
use crate::agg_join::host::JM_RANGE_SMALL;
use crate::agg_join::host::JoinHost;
use crate::agg_join::host::NTAG_VAR;
use crate::agg_join::host::RTE_KIND_VALUES;
use crate::agg_join::host::SERIES_DIM;
use crate::agg_join::host::SRC_DIM;
use crate::agg_join::host::star_filters;
use crate::agg_join::host::star_keeps_fact;
use crate::agg_join::host::star_period;

// Module-local ext ops for seed.c
pub(crate) const SD_EXT_INIT_EXT: u32 = 200;
pub(crate) const SD_EXT_PROBE_COL: u32 = 201;
pub(crate) const SD_EXT_SEED_KEY_EXPR: u32 = 202;
pub(crate) const SD_EXT_VALUES_RTE: u32 = 203;
pub(crate) const SD_EXT_VALUES_RANGE_EVAL: u32 = 204;
pub(crate) const SD_EXT_RANGE_CMP_OVERLAP: u32 = 205;
pub(crate) const SD_EXT_VALUES_EQUI_EVAL: u32 = 206;
pub(crate) const SD_EXT_DIM_COMMIT: u32 = 207;
pub(crate) const SD_EXT_FINISH_SEED: u32 = 208;
pub(crate) const SD_EXT_SPEC_EXT_INFO: u32 = 209;
pub(crate) const SD_EXT_LATE_CHECK: u32 = 210;
pub(crate) const SD_EXT_UNIQUE_ON_KEYS: u32 = 211;
pub(crate) const SD_EXT_STAR_BUDGET: u32 = 212;

#[inline]
const fn payload_before(mode: u32, d: i32, dim: i32) -> bool {
    d == SERIES_DIM
        || (d < dim
            && matches!(
                mode,
                JM_INNER_EQUI | JM_LEFT_EQUI | JM_RANGE_SMALL | JM_RANGE_LEFT
            ))
}

#[inline]
fn dim_payload_ok(dim_modes: &[u32], c_dim: i32, cur_dim: i32) -> bool {
    let mode = usize::try_from(c_dim)
        .ok()
        .and_then(|idx| dim_modes.get(idx).copied())
        .unwrap_or(0);
    payload_before(mode, c_dim, cur_dim)
}

fn values_rte_of<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    d: usize,
    max_rows: usize,
) -> Result<Option<(u32, u64, usize)>, H::Error> {
    let jd = h.shape_dim(sh, d)?;
    if jd.lateral || jd.nkeys != 1 {
        return Ok(None);
    }
    let Some(rti) = h.bms_read(jd.rels_bms)?.singleton_member() else {
        return Ok(None);
    };
    let info = h.ext(SD_EXT_VALUES_RTE, root, rti as u64, 0, &[], &[], &mut [])?;
    let rtekind = info[0] as u32;
    let vlist = info[1];
    let nrows = info[2] as usize;
    if rtekind != RTE_KIND_VALUES || nrows > max_rows {
        return Ok(None);
    }
    Ok(Some((rti, vlist, nrows)))
}

fn values_period_disjoint<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    d: usize,
) -> Result<bool, H::Error> {
    let jd = h.shape_dim(sh, d)?;
    if jd.mode != JM_RANGE_SMALL && jd.mode != JM_RANGE_LEFT {
        return Ok(false);
    }
    let Some((rti, vlist, nrows)) = values_rte_of(h, root, sh, d, 256)? else {
        return Ok(false);
    };
    if nrows <= 1 {
        return Ok(true);
    }
    let dk = h.shape_dim_key(sh, d, 0)?;
    let key_vi = h.pg(AggJoinOp::VarInfo as u32, dk.key_var, 0, 0)?;
    let key_att = (key_vi[0] >> 32) as i32;
    let key_ty = (key_vi[1] & 0xffff_ffff) as u32;
    let tc = h.ext(
        SD_EXT_VALUES_RANGE_EVAL,
        key_ty as u64,
        0,
        0,
        &[],
        &[],
        &mut [],
    )?[0];
    if tc == 0 {
        return Ok(false);
    }
    if dk.kexpr != 0
        && (h.pg(AggJoinOp::ContainVolatile as u32, dk.kexpr, 0, 0)?[0] != 0
            || h.pg(AggJoinOp::PgexprPlanOk as u32, 0, dk.kexpr, 0)?[0] == 0)
    {
        return Ok(false);
    }
    let mut ranges: Vec<u64> = Vec::new();
    for row in h.list_ptrs(vlist)? {
        let ev = h.ext(
            SD_EXT_VALUES_RANGE_EVAL,
            root,
            row,
            1,
            &[rti as u64, dk.kexpr, key_att as u64],
            &[],
            &mut [],
        )?;
        match ev[0] {
            1 => continue, // NULL or empty range
            2 => {
                if ranges.len() >= 256 {
                    return Ok(false);
                }
                ranges.push(ev[1]);
            }
            _ => return Ok(false),
        }
    }
    if ranges.len() > 1 {
        let mut cmp_err: Option<H::Error> = None;
        sift_host::sort::sort_by(&mut ranges[..], &mut |&a, &b| {
            if cmp_err.is_some() {
                return Ordering::Equal;
            }
            match h.ext(SD_EXT_RANGE_CMP_OVERLAP, tc, a, 0, &[b], &[], &mut []) {
                Ok(r) => (r[0] as i64).cmp(&0),
                Err(e) => {
                    cmp_err = Some(e);
                    Ordering::Equal
                }
            }
        });
        if let Some(e) = cmp_err {
            return Err(e);
        }
        for pair in ranges.windows(2) {
            if h.ext(
                SD_EXT_RANGE_CMP_OVERLAP,
                tc,
                pair[0],
                1,
                &[pair[1]],
                &[],
                &mut [],
            )?[0]
                != 0
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn values_equi_unique<H: JoinHost>(h: &H, root: u64, sh: u64, d: usize) -> Result<bool, H::Error> {
    let jd = h.shape_dim(sh, d)?;
    if jd.mode != JM_INNER_EQUI && jd.mode != JM_LEFT_EQUI {
        return Ok(false);
    }
    let dk = h.shape_dim_key(sh, d, 0)?;
    if dk.kexpr != 0 || dk.null_safe || dk.kopno == 0 {
        return Ok(false);
    }
    let meta = h.ext(
        SD_EXT_VALUES_EQUI_EVAL,
        dk.kopno as u64,
        dk.kcoll as u64,
        0,
        &[],
        &[],
        &mut [],
    )?;
    let coll_det = meta[0] != 0;
    let eq_fn = meta[1];
    if !coll_det || eq_fn == 0 {
        return Ok(false);
    }
    let Some((_, vlist, nrows)) = values_rte_of(h, root, sh, d, 64)? else {
        return Ok(false);
    };
    if nrows <= 1 {
        return Ok(true);
    }
    let att = (h.pg(AggJoinOp::VarInfo as u32, dk.key_var, 0, 0)?[0] >> 32) as i32;
    let mut vals: Vec<u64> = Vec::new();
    for row in h.list_ptrs(vlist)? {
        let cell = h.ext(SD_EXT_VALUES_EQUI_EVAL, row, 0, att, &[], &[], &mut [])?;
        match cell[0] {
            1 => continue, // NULL
            2 => {
                let dval = cell[1];
                for &prev in &vals {
                    if h.ext(
                        SD_EXT_VALUES_EQUI_EVAL,
                        eq_fn,
                        dk.kcoll as u64,
                        -1,
                        &[prev, dval],
                        &[],
                        &mut [],
                    )?[0]
                        != 0
                    {
                        return Ok(false);
                    }
                }
                if vals.len() >= 64 {
                    return Ok(false);
                }
                vals.push(dval);
            }
            _ => return Ok(false),
        }
    }
    Ok(true)
}

fn ext_dim_key<H: JoinHost>(
    h: &H,
    op: u32,
    plan: u64,
    sh: u64,
    d: usize,
    k: usize,
    extra_flag: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], H::Error> {
    h.ext(
        op,
        plan,
        sh,
        ((d as i32) << 8) | (k as i32) | extra_flag,
        in_u64,
        &[],
        &mut [],
    )
}

pub(crate) fn seed_dims<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    sh: u64,
    extra: u64,
    allow_tests: bool,
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let init = h.ext(
        SD_EXT_INIT_EXT,
        plan,
        sh,
        if allow_tests { 1 } else { 0 },
        &[extra],
        &[],
        &mut [],
    )?;
    if init[0] == 0 {
        return Ok(false);
    }
    let mut dim_modes = Vec::with_capacity(hdr.nd);
    for d in 0..hdr.nd {
        dim_modes.push(h.shape_dim(sh, d)?.mode);
    }
    let mut ext_no_fanout = true;
    let mut ext_on_keeps_fact = false;
    let budget = h.ext(SD_EXT_STAR_BUDGET, 0, 0, hdr.nd as i32, &[], &[], &mut [])?[0];

    for d in 0..hdr.nd {
        let jd = h.shape_dim(sh, d)?;
        let jd_rels = h.bms_read(jd.rels_bms)?;
        let is_singleton = jd_rels.is_singleton();
        let unique_keys = if jd.key_relid != 0 {
            h.ext(SD_EXT_UNIQUE_ON_KEYS, root, sh, d as i32, &[], &[], &mut [])?[0] != 0
        } else {
            false
        };
        let dim_at_most_one = star_filters(jd.mode)
            || values_period_disjoint(h, root, sh, d)?
            || ((jd.mode == JM_INNER_EQUI || jd.mode == JM_LEFT_EQUI)
                && (if jd.lateral {
                    !jd.ranked
                } else {
                    (jd.key_relid != 0 && is_singleton && unique_keys)
                        || values_equi_unique(h, root, sh, d)?
                }));
        let first_row = jd.lateral && !jd.probed;
        let at_most_one = jd.mode == JM_LEFT_EQUI
            && (if jd.lateral {
                !jd.ranked
            } else {
                jd.key_relid != 0 && unique_keys
            });
        ext_no_fanout &= dim_at_most_one;
        ext_on_keeps_fact |= jd.on_list != 0 && star_keeps_fact(jd.mode);

        let mut null_safe_mask = 0u32;
        let mut ftype0 = 0u32;
        for k in 0..jd.nkeys {
            let dk = h.shape_dim_key(sh, d, k)?;
            let kvi = h.pg(AggJoinOp::VarInfo as u32, dk.key_var, 0, 0)?;
            let kvarno = (kvi[0] & 0xffff_ffff) as u32;
            let kattno = (kvi[0] >> 32) as i32;
            let ktype = (kvi[1] & 0xffff_ffff) as u32;

            if (!star_period(jd.mode) && !key_type_ok(h, ktype)?)
                || (dk.kexpr == 0 && !in_target(h, jd.rel_ptr, dk.key_var)?)
            {
                return Ok(false);
            }
            if h.node_tag(dk.probe)? != NTAG_VAR {
                let sk = ext_dim_key(h, SD_EXT_SEED_KEY_EXPR, plan, sh, d, k, 0, &[dk.probe])?;
                if sk[0] == 0 {
                    return Ok(false);
                }
                for vr in h.list_ptrs(sk[1])? {
                    let att = (h.pg(AggJoinOp::VarInfo as u32, vr, 0, 0)?[0] >> 32) as i32;
                    let col_info =
                        h.ext(SD_EXT_SEED_KEY_EXPR, plan, 0, -(att + 1), &[], &[], &mut [])?;
                    let bad = if col_info[0] as u32 == SRC_DIM {
                        !dim_payload_ok(&dim_modes, col_info[1] as i32, d as i32)
                    } else {
                        h.pg(AggJoinOp::SiftClass as u32, col_info[2], 0, 0)?[0] as u32 == CLS_NONE
                    };
                    if bad {
                        return Ok(false);
                    }
                }
                let fty = h.pg(AggJoinOp::ExprType as u32, dk.probe, 0, 0)?[0] as u32;
                if k == 0 {
                    ftype0 = fty;
                }
                let _ = ext_dim_key(
                    h,
                    SD_EXT_SEED_KEY_EXPR,
                    plan,
                    sh,
                    d,
                    k,
                    1 << 16,
                    &[sk[2], dk.probe, fty as u64],
                )?;
            } else {
                let pc = ext_dim_key(h, SD_EXT_PROBE_COL, plan, sh, d, k, 0, &[dk.probe])?;
                if pc[0] == 0 {
                    return Ok(false);
                }
                if pc[1] as u32 == SRC_DIM && !dim_payload_ok(&dim_modes, pc[2] as i32, d as i32) {
                    return Ok(false);
                }
                let out_typid = pc[3] as u32;
                if !key_type_ok(h, out_typid)? {
                    return Ok(false);
                }
                if k == 0 {
                    ftype0 = out_typid;
                }
            }
            if dk.null_safe {
                null_safe_mask |= 1u32 << k;
            }
            let kres = if dk.kexpr != 0 { dk.kpos } else { 0 };
            let eff_kvarno = if is_singleton { 0 } else { kvarno };
            let _ = h.ext(
                SD_EXT_DIM_COMMIT,
                plan,
                0,
                ((d as i32) << 8) | (k as i32),
                &[ktype as u64, kres as u64, kattno as u64, eff_kvarno as u64],
                &[],
                &mut [],
            )?;
        }

        let mut span = 0.0f64;
        let mut sparse = false;
        if jd.nkeys == 1 && !jd.lateral {
            let dk0 = h.shape_dim_key(sh, d, 0)?;
            if dk0.kexpr == 0 && !dk0.null_safe {
                let (_, sp, spr) = dim_dense_bytes(
                    h,
                    root,
                    jd.rel_ptr,
                    jd.mode,
                    jd.nkeys as i32,
                    dk0.key_var,
                    ftype0,
                    budget,
                )?;
                span = sp;
                sparse = spr;
            }
        }
        let dim_flags = (if first_row { 1u64 } else { 0 })
            | (if jd.probed { 2 } else { 0 })
            | (if at_most_one { 4 } else { 0 })
            | (if sparse { 8 } else { 0 })
            | ((null_safe_mask as u64) << 16);
        let _ = h.ext(
            SD_EXT_DIM_COMMIT,
            plan,
            jd.rel_ptr,
            -(d as i32) - 1,
            &[jd.mode as u64, jd.nkeys as u64, dim_flags, span.to_bits()],
            &[],
            &mut [],
        )?;
    }

    let ok = h.ext(
        SD_EXT_FINISH_SEED,
        plan,
        sh,
        (if ext_no_fanout { 1 } else { 0 }) | (if ext_on_keeps_fact { 2 } else { 0 }),
        &[],
        &[],
        &mut [],
    )?[0]
        != 0;
    Ok(ok)
}

#[inline]
const fn rcol_raises(jleaf: i32, jtype: bool, typid: u32, jint: bool, jmember: i32) -> bool {
    (jleaf > 0 && !jtype && (typid == FLOAT8OID || typid == FLOAT4OID || typid == BOOLOID || jint))
        || jmember > 0
}

fn rcol_in_expr<H: JoinHost>(h: &H, n: u64, attno: i32) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    if h.node_tag(n)? == NTAG_VAR {
        let va = (h.pg(AggJoinOp::VarInfo as u32, n, 0, 0)?[0] >> 32) as i32;
        if va == attno {
            return Ok(true);
        }
    }
    let ch = h.pg(AggJoinOp::WalkExprChildren as u32, n, 0, 0)?[0];
    for c in h.list_ptrs(ch)? {
        if rcol_in_expr(h, c, attno)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn spec_ext<H: JoinHost>(h: &H, plan: u64, root: u64) -> Result<u64, H::Error> {
    let info = h.ext(SD_EXT_SPEC_EXT_INFO, plan, 0, 0, &[], &[], &mut [])?;
    let x = info[0];
    if x == 0 {
        return Ok(0);
    }
    let fl = info[1];
    let elem_semi = (fl & 1) != 0;
    let has_test_dims = ((fl >> 1) & 1) != 0;
    let kexpr_raises = ((fl >> 2) & 1) != 0;
    let elem_fn = ((fl >> 8) & 0xff) as u32;
    let has_elem_array = ((fl >> 16) & 1) != 0;
    let skip_td_late = ((fl >> 17) & 1) != 0;
    let ndims = ((fl >> 24) & 0xff) as i32;
    let mut nmain = ((fl >> 32) & 0xff) as i32;
    let nrcol = ((fl >> 40) & 0xff) as i32;

    let out_rel = info[2];
    let fact_rel = info[3];
    let info2 = h.ext(SD_EXT_SPEC_EXT_INFO, plan, 0, 1, &[], &[], &mut [])?;
    let fact_relid = (info2[0] & 0xffff_ffff) as u32;
    let fact_bri = info2[1];
    let elem_rels = info2[2];
    let kexpr_list = info2[3];

    if !elem_semi && !has_test_dims {
        nmain = ndims;
    }
    let quals_first = h.pg(AggJoinOp::RinfosRaise as u32, root, fact_bri, 0)?[0] != 0;
    let empty_reads = if elem_semi && nmain == 0 {
        if quals_first || elem_fn != ELEM_UNNEST || has_elem_array {
            EMPTY_ALL
        } else {
            EMPTY_NONE
        }
    } else if quals_first && nmain > 0 {
        h.ext(
            SD_EXT_SPEC_EXT_INFO,
            root,
            out_rel,
            2,
            &[fact_relid as u64, elem_rels],
            &[],
            &mut [],
        )?[0] as u32
    } else {
        EMPTY_NONE
    };

    let mut key_raises = kexpr_raises;
    if !key_raises {
        'dim_loop: for d in 0..ndims {
            if skip_td_late && d >= nmain {
                continue;
            }
            let nk = h.ext(SD_EXT_LATE_CHECK, x, 0, d, &[], &[], &mut [])?[0] as i32;
            for k in 0..nk {
                if h.ext(SD_EXT_LATE_CHECK, x, 1, (d << 8) | k, &[], &[], &mut [])?[0] != 0 {
                    key_raises = true;
                    break 'dim_loop;
                }
            }
        }
    }
    if !key_raises {
        for i in 0..nrcol {
            let rc = h.ext(SD_EXT_LATE_CHECK, x, 2, i, &[], &[], &mut [])?;
            let jleaf = (rc[0] & 0xffff_ffff) as i32;
            let jmember = (rc[0] >> 32) as i32;
            let typid = (rc[1] & 0xffff_ffff) as u32;
            let rfl = rc[1] >> 32;
            let jtype = (rfl & 1) != 0;
            let jint = ((rfl >> 1) & 1) != 0;
            let late_col = ((rfl >> 2) & 1) != 0;
            if (rcol_raises(jleaf, jtype, typid, jint, jmember) || (!skip_td_late && late_col))
                && rcol_in_expr(h, kexpr_list, i + 1)?
            {
                key_raises = true;
                break;
            }
        }
    }

    let probe_empty = if key_raises && ndims > 0 {
        h.ext(
            SD_EXT_SPEC_EXT_INFO,
            root,
            out_rel,
            3,
            &[fact_relid as u64, elem_rels],
            &[],
            &mut [],
        )?[0] as u32
    } else {
        EMPTY_NONE
    };

    let mut commit_flags = 0u64;
    if !elem_semi && !has_test_dims {
        commit_flags |= 1;
    }
    if quals_first {
        commit_flags |= 2;
    }
    if key_raises {
        commit_flags |= 4;
    }
    if empty_reads == EMPTY_FIRST {
        commit_flags |= 8;
    }
    let _ = h.ext(
        SD_EXT_SPEC_EXT_INFO,
        plan,
        fact_rel,
        4,
        &[
            commit_flags,
            nmain as u64,
            empty_reads as u64,
            probe_empty as u64,
        ],
        &[],
        &mut [],
    )?;
    Ok(x)
}
