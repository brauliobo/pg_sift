//! Submodule `map_each` split from `scope_lookup_map_rt`.

use super::*;

/* ---- Map-each engine (`agg_plan_scope_map_each.c`) ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) fn fn_rel_path(
    root: *mut c_void,
    rel: *const c_void,
    p: *const CScopePlan,
    allow_join: bool,
    want_recordset: bool,
    col_out: Option<&mut i32>,
    is_text_out: Option<&mut bool>,
    path_out: Option<&mut u64>,
    rtf_out: Option<&mut u64>,
) -> Result<bool, SiftError> {
    if rel.is_null() {
        return Ok(false);
    }
    let r0 = pg(10, p2u(rel), 0, 0)?;
    let r3 = pg(10, p2u(rel), 0, 3)?;
    if (r3[0] & 1) == 0
        || (!allow_join && (r3[2] != 0 || r0[3] != 0))
        || bms_is_empty(r0[2])?
        || bms_count(r0[2])? != 1
    {
        return Ok(false);
    }
    let rte = rte_fetch(p2u(root), r0[0] as u32)?;
    let re0 = pg(9, rte, 0, 0)?;
    let re2 = pg(9, rte, 0, 2)?;
    if (re0[0] & 0xF) != 4 || (re2[0] & 4) != 0 || (re0[0] & 32) != 0 || list_len(re2[1])? != 1 {
        return Ok(false);
    }
    let rtf = list_nth(re2[1], 0)?;
    let ri = pg(7, rtf, 0, 24)?;
    if ri[0] == 0 || tag(ri[0])? != 4 {
        return Ok(false);
    }
    if want_recordset {
        if ri[1] == 0 || ri[2] == 0 {
            return Ok(false);
        }
    } else if ri[2] != 0 {
        return Ok(false);
    }
    let fe = pg(7, ri[0], 0, 2)?;
    if list_len(fe[0])? != 1 {
        return Ok(false);
    }
    let fid = fe[1] as u32;
    let fn_ok = if want_recordset {
        fid == F_JSONB_TO_RECORDSET
    } else {
        fid == F_JSONB_EACH || fid == F_JSONB_EACH_TEXT
    };
    if !fn_ok {
        return Ok(false);
    }
    let mut path = 0u64;
    let var = map_arg_chain(
        list_nth(fe[0], 0)?,
        if path_out.is_some() {
            Some(&mut path)
        } else {
            None
        },
    )?;
    if var == 0 || !bms_is_member(pg(4, var, 0, 0)?[0] as i32, r0[2])? {
        return Ok(false);
    }
    let mut col = 0i32;
    if !p.is_null() {
        col = index_col(p, u2p(var))?;
        if col < 1 {
            return Ok(false);
        }
    }
    if let Some(co) = col_out {
        *co = col;
    }
    if let Some(ito) = is_text_out {
        *ito = fid == F_JSONB_EACH_TEXT;
    }
    if let Some(po) = path_out {
        *po = path;
    }
    if let Some(ro) = rtf_out {
        *ro = rtf;
    }
    Ok(true)
}

pub(crate) fn mentions_rel(n: u64, relid: u32) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if tag(n)? == 1 {
        let v0 = pg(4, n, 0, 0)?;
        return Ok(v0[0] as u32 == relid && v0[2] == 0);
    }
    let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
    for i in 0..list_len(kids)? {
        if mentions_rel(list_nth(kids, i)?, relid)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn fn_rel_isolated(
    root: *mut c_void,
    map_rel: *const c_void,
    all_rels: u64,
) -> Result<bool, SiftError> {
    let mid = pg(10, p2u(map_rel), 0, 0)?[0] as u32;
    let r1 = pg(10, p2u(root), 0, 1)?;
    let (pool, sjs) = pack_special_joins(r1[1])?;
    if pg(6, p2u(root), u64::from(mid), 54)?[0] != 0 || !rel_sjs_isolated(&pool, mid, &sjs) {
        return Ok(false);
    }
    for i in 0..list_len(r1[0])? {
        let e0 = pg(11, list_nth(r1[0], i)?, 0, 0)?;
        if bms_is_member(mid as i32, e0[2])? && ((e0[0] & (1 | 4)) != 0 || bms_count(e0[2])? != 1) {
            return Ok(false);
        }
    }
    let mut r = bms_next(all_rels, -1)?;
    while r >= 0 {
        let other = rel_at(p2u(root), r)?;
        if other != 0 && other != p2u(map_rel) {
            for br in [pg(10, other, 0, 0)?[1], pg(10, other, 0, 3)?[2]] {
                for i in 0..list_len(br)? {
                    if mentions_rel(pg(7, list_nth(br, i)?, 0, 12)?[0], mid)? {
                        return Ok(false);
                    }
                }
            }
        }
        r = bms_next(all_rels, r)?;
    }
    Ok(true)
}

pub(crate) fn map_each_setup(
    root: *mut c_void,
    semi: *const CSiftScopeSemi,
    map_rel_out: &mut *mut c_void,
    period_rel_out: &mut *mut c_void,
    rtis_out: &mut Vec<i32>,
) -> Result<bool, SiftError> {
    let (rels, folded) = unsafe { (p2u((*semi).rels), (*semi).folded) };
    if bms_count(rels)? < 3 {
        return Ok(false);
    }
    let (mut map_rel, mut period_rel): (*mut c_void, *mut c_void) =
        (ptr::null_mut(), ptr::null_mut());
    let mut r = bms_next(rels, -1)?;
    while r >= 0 {
        let rel = u2p::<c_void>(rel_at(p2u(root), r)?);
        if unsafe {
            sift_agg_scope_map_rel_fn(
                root,
                rel,
                ptr::null(),
                false,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } {
            if !map_rel.is_null() {
                return Ok(false);
            }
            map_rel = rel;
        } else if !rel.is_null() && period_rel_rows(root, rel)? != 0 {
            let p0 = pg(10, p2u(rel), 0, 0)?;
            if !period_rel.is_null() || p0[1] != 0 || p0[3] != 0 || p0[2] != 0 {
                return Ok(false);
            }
            period_rel = rel;
        }
        r = bms_next(rels, r)?;
    }
    if map_rel.is_null() || !fn_rel_isolated(root, map_rel, rels)? {
        return Ok(false);
    }
    let mut no_mp = bms_del(bms_copy(rels)?, pg(10, p2u(map_rel), 0, 0)?[0] as i32)?;
    if !period_rel.is_null() {
        no_mp = bms_del(no_mp, pg(10, p2u(period_rel), 0, 0)?[0] as i32)?;
    }
    let nm = bms_count(no_mp)?;
    let jlen = pg(10, p2u(root), 0, 2)?[0] as i32;
    if nm < 2
        || (!period_rel.is_null() && (nm != 2 || outer_join(root)?))
        || jlen >= nm + i32::from(folded != 0)
    {
        return Ok(false);
    }
    *rtis_out = collect_rtis(no_mp)?;
    *map_rel_out = map_rel;
    *period_rel_out = period_rel;
    Ok(true)
}

pub(crate) fn map_fact_ji_check(
    root: *mut c_void,
    fact: *const c_void,
    pairs: *const c_void,
    period_rel: *const c_void,
) -> Result<bool, SiftError> {
    let all_base = pg(10, p2u(root), 0, 6)?[1];
    let f_ji = pg(10, p2u(fact), 0, 3)?[2];
    let nji = list_len(f_ji)?;
    let mut pool = Vec::new();
    let mut jis = Vec::with_capacity(nji.max(0) as usize);
    for i in 0..nji {
        let req0 = pg(7, list_nth(f_ji, i)?, 0, 12)?[2];
        let req = bms_intersect(req0, all_base)?;
        let off = pool.len() as u32;
        let mut r = bms_next(req, -1)?;
        while r >= 0 {
            pool.push(r as u32);
            r = bms_next(req, r)?;
        }
        bms_free(req)?;
        jis.push(RtiSpan {
            off,
            len: pool.len() as u32 - off,
        });
    }
    let f_id = pg(10, p2u(fact), 0, 0)?[0] as u32;
    let p_id = pg(10, p2u(pairs), 0, 0)?[0] as u32;
    let pr_id = if period_rel.is_null() {
        0
    } else {
        pg(10, p2u(period_rel), 0, 0)?[0] as u32
    };
    Ok(map_each_fact_joininfo_ok(&pool, f_id, p_id, pr_id, &jis))
}

pub(super) fn map_key_walk(
    n: u64,
    map_relid: u32,
    case_depth: &mut i32,
    saw_var: &mut bool,
) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    match t {
        28 | 29 | 11 | 49 | 7 | 6 | 15 | 45 | 46 | 47 => {}
        2 => {
            let ccoll = pg(5, n, 0, 1)?[0];
            return Ok(pg(6, ccoll, 0, 13)?[0] == 0);
        }
        1 => {
            let v0 = pg(4, n, 0, 0)?;
            let v1 = pg(4, n, 0, 1)?;
            let bad = v0[0] as u32 != map_relid
                || v0[1] as i16 != 1
                || v0[2] != 0
                || pg(6, v1[2], 0, 13)?[0] == 0;
            *saw_var |= !bad;
            return Ok(bad);
        }
        16 => {
            let coll = pg(7, n, 3, 31)?[0];
            return Ok(*case_depth <= 0 || pg(6, coll, 0, 13)?[0] == 0);
        }
        10 | 44 => {
            if pg(6, u64::from(expr_type_mod_coll(n)?.2), 0, 13)?[0] == 0 {
                return Ok(true);
            }
            *case_depth += 1;
            let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
            let mut bad = false;
            for i in 0..list_len(kids)? {
                if map_key_walk(list_nth(kids, i)?, map_relid, case_depth, saw_var)? {
                    bad = true;
                    break;
                }
            }
            *case_depth -= 1;
            return Ok(bad);
        }
        3 | 17 | 18 => {
            let o3 = pg(7, n, 0, 1)?[3];
            if pg(6, o3 as u32 as u64, 0, 13)?[0] == 0
                || pg(6, (o3 >> 32) as u32 as u64, 0, 13)?[0] == 0
            {
                return Ok(true);
            }
        }
        4 => {
            let fe = pg(7, n, 0, 2)?;
            if fe[2] as u32 == OID_CSTRING
                || pg(6, fe[3] as u32 as u64, 0, 13)?[0] == 0
                || pg(6, (fe[3] >> 32) as u32 as u64, 0, 13)?[0] == 0
            {
                return Ok(true);
            }
        }
        5 => {
            let coll = pg(7, n, 0, 15)?[3];
            if pg(6, coll, 0, 13)?[0] == 0 {
                return Ok(true);
            }
        }
        39 => {
            let mm = pg(7, n, 4, 31)?[0];
            if pg(6, mm as u32 as u64, 0, 13)?[0] == 0
                || pg(6, (mm >> 32) as u32 as u64, 0, 13)?[0] == 0
            {
                return Ok(true);
            }
        }
        40 => {
            let colls = pg(7, n, 5, 31)?[0];
            for i in 0..list_len(colls)? {
                if pg(
                    6,
                    u64::from(crate::agg_plan_ffi::scope_pg_leaf::list_nth_oid(colls, i)?),
                    0,
                    13,
                )?[0]
                    == 0
                {
                    return Ok(true);
                }
            }
        }
        12 => {
            let ci = pg(7, n, 0, 3)?;
            if pg(6, u64::from(expr_type_mod_coll(ci[0])?.0), 0, 31)?[0] == 0
                || pg(6, ci[1], 0, 31)?[0] == 0
                || pg(6, ci[3], 0, 13)?[0] == 0
            {
                return Ok(true);
            }
        }
        14 | 41 | 42 | 13 | 30 | 43 | 31 => {
            if pg(6, u64::from(expr_type_mod_coll(n)?.2), 0, 13)?[0] == 0 {
                return Ok(true);
            }
        }
        _ => return Ok(true),
    }
    let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
    for i in 0..list_len(kids)? {
        if map_key_walk(list_nth(kids, i)?, map_relid, case_depth, saw_var)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn map_key_safe(
    p: *const CScopePlan,
    n: *mut c_void,
    require_var: bool,
) -> Result<bool, SiftError> {
    let nd = p2u(n);
    let t = tag(nd)?;
    // SAFETY: `p` is valid readable `CScopePlan`.
    let pl = unsafe { &*p };
    if nd == 0
        || matches!(t, 28 | 29 | 11 | 49)
        || pg(6, nd, 0, 35)?[0] != 0
        || pg(6, nd, 0, 8)?[0] != 0
        || pg(6, nd, 0, 17)?[0] != 0
        || pg(6, p2u(pl.root), nd, 15)?[0] != 0
    {
        return Ok(false);
    }
    let m_id = pg(10, p2u(pl.map_rel), 0, 0)?[0] as u32;
    let (mut depth, mut saw_var) = (0i32, false);
    let bad = map_key_walk(nd, m_id, &mut depth, &mut saw_var)?;
    Ok(!bad && (!require_var || saw_var))
}

pub(super) fn eval_map_key_expr(
    map_relid: u32,
    key_ptr: *const c_char,
    expr: u64,
) -> Result<u64, SiftError> {
    let kc = make_text_const_cstr(key_ptr, DEFAULT_COLLATION_OID)?;
    let sub = cat(
        2,
        copy_obj(expr)?,
        2,
        0,
        &[u64::from(map_relid), 1, kc, 0, 0, 0, 0, 9],
    )?[0];
    eval_const_node(sub, expr)
}

pub(crate) fn expected_path(
    p: *const CScopePlan,
    att: i32,
    path: u64,
    suffix: &str,
) -> Result<Option<String>, SiftError> {
    let ncols = cat(5, p2u(p), 0, 1, &[0, 0, 0, 0, 0, 0, 0, 1])?[0] as i32;
    if ncols <= 0 {
        return Ok(None);
    }
    let mut col_name: Option<String> = None;
    for c in 0..ncols {
        let ci = cat(5, p2u(p), 0, 1, &[c as u64, 0, 0, 0, 0, 0, 0, 1])?;
        if (ci[1] as u16 as i16 as i32) == att {
            let np = cat(5, p2u(p), 1, 1, &[c as u64, 0, 0, 0, 0, 0, 0, 1])?[0];
            if np != 0 {
                col_name =
                    Some(unsafe { crate::guard::cstr_or_empty(u2p::<c_char>(np)) }.to_owned());
                break;
            }
        }
    }
    let Some(mut out) = col_name else {
        return Ok(None);
    };
    for i in 0..list_len(path)? {
        let sp = pg(7, list_nth(path, i)?, 0, 30)?[0];
        out.push('.');
        out.push_str(unsafe { crate::guard::cstr_or_empty(u2p::<c_char>(sp)) });
    }
    out.push_str(suffix);
    Ok(Some(out))
}

#[inline]
pub(super) fn mm_test(w: &[u64; 2], bit: u32) -> bool {
    let idx = (bit >> 6) as usize;
    idx < 2 && ((w[idx] >> (bit & 63)) & 1) != 0
}

pub(crate) fn map_prepare_cands(
    p: *mut CScopePlan,
    cands_out: *mut SiftRsMapMeasCand,
    ncands_out: *mut c_int,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid writable `CScopePlan`.
    let pl = unsafe { &mut *p };
    let mut map_path = 0u64;
    if !fn_rel_path(
        pl.root,
        pl.map_rel,
        p,
        pl.nlookup_rels > 0,
        false,
        Some(&mut pl.map_col),
        Some(&mut pl.map_is_text),
        Some(&mut map_path),
        None,
    )? {
        return Ok(false);
    }
    let Some(want_path) = expected_path(p, pl.map_col, map_path, ".*")? else {
        return Ok(false);
    };
    let br = pg(10, p2u(pl.map_rel), 0, 0)?[1];
    for i in 0..list_len(br)? {
        let ri = pg(7, list_nth(br, i)?, 0, 12)?;
        if ri[1] != 0 || !map_key_safe(p, u2p(ri[0]), false)? {
            return Ok(false);
        }
    }
    let ncols = cat(5, p2u(p), 0, 1, &[0, 0, 0, 0, 0, 0, 0, 1])?[0] as i32;
    let nmeas = pl.layout.nmeas.max(0) as usize;
    let out_sl = unsafe { crate::guard::opt_slice_mut(cands_out, nmeas) };
    for m in 0..nmeas {
        let vl = pl.layout.meas_path[m] - 1;
        let grp = if vl >= 0 && vl < ncols {
            cat(5, p2u(p), 0, 1, &[vl as u64, 0, 0, 0, 0, 0, 0, 1])?[3] as i64 as i32
        } else {
            -1
        };
        let hit = mm_test(&pl.layout.complete_map_meas.w, m as u32)
            && pl.layout.meas_col[m] == pl.map_col
            && pl.layout.meas_path[m] > 0
            && pl.layout.meas_key[m][0] != 0
            && grp >= 0
            && grp < ncols
            && {
                let gci = cat(5, p2u(p), 0, 1, &[grp as u64, 0, 0, 0, 0, 0, 0, 1])?;
                let gkind = ((gci[1] >> 16) & 0xFFFF) as u16;
                let gp = unsafe { crate::guard::cstr_or_empty(u2p::<c_char>(gci[2])) };
                gkind == 2 && gp == want_path
            };
        out_sl[m] = SiftRsMapMeasCand {
            cut0: pl.layout.bin_cut[m][0],
            cut1: pl.layout.bin_cut[m][1],
            path: pl.layout.meas_path[m],
            meas_idx: m as u8,
            scale: pl.layout.meas_scale[m],
            is_float: mm_test(&pl.layout.float_meas.w, m as u32),
            has_bin: mm_test(&pl.layout.bin_meas.w, m as u32),
            matches_group: hit,
        };
    }
    unsafe { *ncands_out = pl.layout.nmeas };
    Ok(true)
}

pub(crate) fn map_slot_passes_quals(p: *const CScopePlan, slot_m: i32) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid readable `CScopePlan`.
    let pl = unsafe { &*p };
    let m0 = pg(10, p2u(pl.map_rel), 0, 0)?;
    let key_ptr = pl.layout.meas_key[slot_m as usize].as_ptr();
    for i in 0..list_len(m0[1])? {
        let cl = pg(7, list_nth(m0[1], i)?, 0, 12)?[0];
        let res = eval_map_key_expr(m0[0] as u32, key_ptr, cl)?;
        let rc = pg(5, res, 0, 0)?;
        if rc[0] != 0 || (rc[2] & 0xFF) == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn map_eval_slot_row(
    p: *const CScopePlan,
    slot_m: i32,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `p` is valid readable `CScopePlan`.
    let pl = unsafe { &*p };
    let m_id = pg(10, p2u(pl.map_rel), 0, 0)?[0] as u32;
    let key_ptr = pl.layout.meas_key[slot_m as usize].as_ptr();
    let mut row = 0u64;
    for i in 0..list_len(p2u(pl.map_out_exprs))? {
        let e = list_nth(p2u(pl.map_out_exprs), i)?;
        let c = eval_map_key_expr(m_id, key_ptr, e)?;
        row = lappend(row, c)?;
    }
    Ok(u2p(row))
}

pub(super) fn is_empty_text_array(n: u64) -> Result<bool, SiftError> {
    let (t, b) = strip_relabel(n)?;
    if t == 2 {
        let kc = pg(5, b, 0, 0)?;
        if kc[0] == 0 && kc[1] as u32 == OID_TEXTARRAY {
            return Ok(cat(4, kc[2], 0, 3, &[])?[0] != 0);
        }
    }
    Ok(t == 30 && list_len(pg(7, b, 0, 32)?[0])? == 0)
}

pub(super) fn is_map_var(p: &CScopePlan, n: u64, attno: i16) -> Result<bool, SiftError> {
    let (t, b) = strip_relabel(n)?;
    if t != 1 {
        return Ok(false);
    }
    let v0 = pg(4, b, 0, 0)?;
    let m_id = pg(10, p2u(p.map_rel), 0, 0)?[0];
    Ok(v0[0] == m_id && v0[1] as i16 == attno && v0[2] == 0)
}

pub(super) fn map_leaf_cast_ok_pg(p: &CScopePlan, typid: u32) -> Result<bool, SiftError> {
    let path = p.layout.meas_path[p.spec.map_slots[0] as usize];
    if path < 1 {
        return Ok(false);
    }
    let ncols = cat(5, p2u(p), 0, 1, &[0, 0, 0, 0, 0, 0, 0, 1])?[0] as i32;
    if ncols <= 0 || path > ncols {
        return Ok(false);
    }
    let ci = cat(5, p2u(p), 0, 1, &[(path - 1) as u64, 0, 0, 0, 0, 0, 0, 1])?;
    let col_ty = (ci[1] >> 32) as u32;
    let o_fl = exec(5, p2u(p.ops), 100, 0, &[])?[0];
    let int_casts = (o_fl & 1024) != 0 && (o_fl & 2048) != 0;
    Ok(map_leaf_cast_ok(col_ty, typid, int_casts))
}

pub(super) fn match_map_val_extract(p: &CScopePlan, n: u64) -> Result<Option<u32>, SiftError> {
    let (t, b) = strip_relabel(n)?;
    if b == 0 {
        return Ok(None);
    }
    let guc = guc_snapshot()?.0;
    let null_cast_raises = (guc & 128) != 0;
    if !p.map_is_text && t == 4 {
        let fe = pg(7, b, 0, 2)?;
        if list_len(fe[0])? == 1 {
            let fid = fe[1] as u32;
            let rty = fe[2] as u32;
            if matches!(
                fid,
                F_FLOAT8_JSONB
                    | F_NUMERIC_JSONB
                    | F_FLOAT4_JSONB
                    | F_INT8_JSONB
                    | F_INT4_JSONB
                    | F_INT2_JSONB
            ) && !null_cast_raises
                && is_map_var(p, list_nth(fe[0], 0)?, 2)?
                && map_leaf_cast_ok_pg(p, rty)?
            {
                return Ok(Some(rty));
            }
            return Ok(None);
        }
    }
    if t != 12 {
        return Ok(None);
    }
    let ci = pg(7, b, 0, 3)?;
    let typid = ci[1] as u32;
    let (it, inner) = strip_relabel(ci[0])?;
    if inner == 0 || !map_leaf_cast_ok_pg(p, typid)? {
        return Ok(None);
    }
    if p.map_is_text {
        return Ok(if is_map_var(p, inner, 2)? {
            Some(typid)
        } else {
            None
        });
    }
    if it == 3 || it == 4 {
        let (fn_id, args) = if it == 3 {
            let op = pg(7, inner, 0, 1)?;
            (pg(6, op[1], 0, 19)?[0] as u32, op[0])
        } else {
            let fe = pg(7, inner, 0, 2)?;
            (fe[1] as u32, fe[0])
        };
        let fname = unsafe {
            crate::guard::cstr_or_empty(u2p::<c_char>(cat(3, u64::from(fn_id), 7, 1, &[])?[0]))
        };
        if fname == "jsonb_extract_path_text"
            && list_len(args)? == 2
            && is_map_var(p, list_nth(args, 0)?, 2)?
            && is_empty_text_array(list_nth(args, 1)?)?
            && map_leaf_cast_ok_pg(p, typid)?
        {
            let _ = F_JSONB_EXTRACT_PATH_TEXT;
            return Ok(Some(typid));
        }
    }
    Ok(None)
}

pub(crate) fn const_double(c_node: *const c_void, out: &mut f64) -> Result<bool, SiftError> {
    let kc = pg(5, p2u(c_node), 0, 0)?;
    let is_null = kc[0] != 0;
    let typid = kc[1] as u32;
    let (mut iv, mut fv) = (0i64, 0.0f64);
    if !is_null {
        match typid {
            OID_FLOAT8 => fv = f64::from_bits(kc[2]),
            OID_FLOAT4 => fv = f64::from_bits(cat(4, kc[2], 4, 0, &[])?[0]),
            OID_INT2 => iv = i64::from(kc[2] as i16),
            OID_INT4 => iv = i64::from(kc[2] as i32),
            OID_INT8 => iv = kc[2] as i64,
            _ => {}
        }
    }
    if let Some(d) = const_to_double_exact(typid, is_null, iv, fv) {
        *out = d;
        return Ok(true);
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn map_inspect_bin_node(
    p: *const CScopePlan,
    kind_out: &mut u8,
    val_out: &mut f64,
    strat_out: &mut i32,
    flip_out: &mut bool,
    bool_args_out: &mut *const c_void,
    n_raw: *const c_void,
) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid readable `CScopePlan`.
    let pl = unsafe { &*p };
    let n = p2u(n_raw);
    let t = tag(n)?;
    if t == 6 {
        let nt = pg(7, n, 0, 7)?;
        if nt[2] != 0 || match_map_val_extract(pl, nt[0])?.is_none() {
            return Ok(false);
        }
        *kind_out = if nt[1] == 0 { 0 } else { 1 };
        return Ok(true);
    }
    if t == 3 {
        let op = pg(7, n, 0, 1)?;
        if list_len(op[0])? == 2 {
            let mut l = list_nth(op[0], 0)?;
            let mut r = list_nth(op[0], 1)?;
            *flip_out = tag(l)? == 2;
            if *flip_out {
                core::mem::swap(&mut l, &mut r);
            }
            if tag(r)? != 2
                || !const_double(u2p(r), val_out)?
                || match_map_val_extract(pl, l)?.is_none()
            {
                return Ok(false);
            }
            *kind_out = 2;
            *strat_out = pg(6, op[1], u64::from(expr_type_mod_coll(l)?.0), 27)?[0] as i32;
            return Ok(true);
        }
    }
    if t == 7 {
        let be = pg(7, n, 0, 6)?;
        if be[1] == 0 || be[1] == 1 {
            *kind_out = if be[1] == 0 { 3 } else { 4 };
            *bool_args_out = u2p(be[0]);
            return Ok(true);
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn map_agg_inspect(
    p: *const CScopePlan,
    written_raw: *const c_void,
    a_raw: *const c_void,
    is_star_out: &mut bool,
    restype_out: &mut u32,
    filter_out: &mut *const c_void,
    kind_out: &mut u32,
    arg_expr_out: &mut *const c_void,
    arg_is_map_var_out: &mut bool,
    arg_typid_out: &mut u32,
    plain_valid_out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: `p` is valid readable `CScopePlan`.
    let pl = unsafe { &*p };
    let wr = pg(7, p2u(written_raw), 0, 17)?;
    *restype_out = wr[2] as u32;
    *kind_out = 0;
    *arg_expr_out = ptr::null();
    *arg_is_map_var_out = false;
    *arg_typid_out = 0;
    *plain_valid_out = false;
    if a_raw.is_null() {
        *is_star_out = true;
        *filter_out = u2p(wr[1]);
        return Ok(());
    }
    let ar = pg(7, p2u(a_raw), 0, 17)?;
    *is_star_out = (ar[3] & 4) != 0;
    *filter_out = u2p(ar[1]);
    *arg_typid_out = 0;
    let kr = cat(5, p2u(a_raw), 1, 0, &[])?;
    *plain_valid_out = list_len(ar[0])? == 1 && (ar[3] & 3) == 0 && kr[0] != 0;
    if *plain_valid_out {
        let arg = pg(7, list_nth(ar[0], 0)?, 0, 11)?[0];
        *kind_out = kr[1] as u32;
        *arg_expr_out = u2p(arg);
        *arg_is_map_var_out = is_map_var(pl, arg, 1)? || is_map_var(pl, arg, 2)?;
        if !*arg_is_map_var_out && let Some(ty) = match_map_val_extract(pl, arg)? {
            *arg_typid_out = ty;
        }
    }
    Ok(())
}

pub(crate) fn const_lists_equal(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    let n = list_len(p2u(a))?.min(list_len(p2u(b))?);
    for i in 0..n {
        let ca_n = list_nth(p2u(a), i)?;
        let cb_n = list_nth(p2u(b), i)?;
        let ca = pg(5, ca_n, 0, 0)?;
        let cb = pg(5, cb_n, 0, 0)?;
        if ca[0] != cb[0] {
            return Ok(false);
        }
        if ca[0] == 0 {
            let tc = cat(3, ca[1], 13, 1, &[0x20])?;
            let coll = pg(5, ca_n, 0, 1)?[0];
            let eff_coll = if coll != 0 {
                coll
            } else {
                DEFAULT_COLLATION_OID
            };
            let eq_finfo = tc[2];
            // Check fn_oid (first u32 of FmgrInfo)
            let fn_oid = if eq_finfo != 0 {
                // SAFETY: `eq_finfo` points to `TypeCacheEntry.eq_opr_finfo`.
                unsafe { *u2p::<u32>(eq_finfo) }
            } else {
                0
            };
            if fn_oid != 0 {
                let r = cat(4, 0, 8, 0, &[eq_finfo, eff_coll, ca[2], cb[2]])?[0];
                if (r & 0xFF) == 0 {
                    return Ok(false);
                }
            } else {
                let byval = ca[3] & 1;
                let len = (ca[3] >> 16) as u16 as i16 as i64 as u64;
                if cat(4, 0, 5, 0, &[ca[2], cb[2], byval, len])?[0] == 0 {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

/// Direct C-ABI export of `sift_agg_scope_const_lists_equal` (called from `plan_bridge_scope.c` & `pg_hooks_ext.c`).
///
/// # Safety
/// `a` and `b` must be valid PG `List*` of `Const*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_const_lists_equal(
    a: *const c_void,
    b: *const c_void,
) -> bool {
    unsafe { scope_pg_call(false, || const_lists_equal(a, b)) }
}

#[allow(unused)]
pub(super) fn _unused_alloc_ref() {
    let _ = pg_alloc_typed::<i32>;
    let _ = cstr_to_pg;
}
