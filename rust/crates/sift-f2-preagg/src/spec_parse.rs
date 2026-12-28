#![forbid(unsafe_code)]

//! Safe `grouping_sets` parser, per-fact rollup & grouping-set cube builder,
//! lineage granule-map builder, and cost-synopsis / granule-read helpers backing
//! `src/col/f2/preagg/{spec,cost_synopsis,merge_lookup,build_read}.c`.

use crate::wire::{
    PreaggCubeDesc, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST,
};

fn parse_grouping_ident(bytes: &[u8], pos: &mut usize) -> Result<String, String> {
    if *pos < bytes.len() && bytes[*pos] == b'"' {
        *pos += 1;
        let mut out = Vec::new();
        while *pos < bytes.len() {
            if bytes[*pos] == b'"' {
                if *pos + 1 < bytes.len() && bytes[*pos + 1] == b'"' {
                    out.push(b'"');
                    *pos += 2;
                    continue;
                }
                *pos += 1;
                if out.is_empty() {
                    return Err("empty quoted dimension name in grouping_sets".to_owned());
                }
                return String::from_utf8(out)
                    .map_err(|_| "invalid UTF-8 in quoted dimension name".to_owned());
            }
            out.push(bytes[*pos]);
            *pos += 1;
        }
        return Err("unterminated quoted dimension name in grouping_sets".to_owned());
    }
    if *pos >= bytes.len() || !(bytes[*pos].is_ascii_alphabetic() || bytes[*pos] == b'_') {
        return Err("expected dimension name in grouping_sets".to_owned());
    }
    let mut out = Vec::new();
    while *pos < bytes.len()
        && (bytes[*pos].is_ascii_alphanumeric() || bytes[*pos] == b'_' || bytes[*pos] == b'$')
    {
        out.push(bytes[*pos].to_ascii_lowercase());
        *pos += 1;
    }
    String::from_utf8(out).map_err(|_| "invalid UTF-8 in dimension name".to_owned())
}

fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
}

fn skip_ws_opt_comma(
    bytes: &[u8],
    pos: &mut usize,
    end_ch: Option<u8>,
    trailing_err: &str,
) -> Result<bool, String> {
    skip_ws(bytes, pos);
    let saw_comma = *pos < bytes.len() && bytes[*pos] == b',';
    if saw_comma {
        *pos += 1;
        skip_ws(bytes, pos);
        let at_end = match end_ch {
            Some(ch) => *pos < bytes.len() && bytes[*pos] == ch,
            None => *pos >= bytes.len(),
        };
        if at_end {
            return Err(trailing_err.to_owned());
        }
    }
    Ok(saw_comma)
}

/// Parses a `grouping_sets` reloption string (e.g. `"(a, b), (a), ()"`),
/// matching `parse_grouping_sets` in `src/col/f2/preagg/spec.c`.
pub fn parse_grouping_sets(value: &str) -> Result<Vec<Vec<String>>, String> {
    let bytes = value.as_bytes();
    let mut pos = 0usize;
    skip_ws(bytes, &mut pos);
    if pos >= bytes.len() {
        return Err("empty grouping_sets option".to_owned());
    }
    let mut sets: Vec<Vec<String>> = Vec::new();
    while pos < bytes.len() {
        if bytes[pos] != b'(' {
            return Err("expected '(' to start a grouping set".to_owned());
        }
        if sets.len() >= SIFT_PREAGG_MAX_CUBES {
            return Err(format!(
                "grouping_sets exceeds maximum of {SIFT_PREAGG_MAX_CUBES} cubes"
            ));
        }
        pos += 1;
        skip_ws(bytes, &mut pos);
        let mut dims: Vec<String> = Vec::new();
        if pos < bytes.len() && bytes[pos] != b')' {
            while dims.len() <= SIFT_PREAGG_MAX_DIMS {
                let name = parse_grouping_ident(bytes, &mut pos)?;
                if dims.iter().any(|existing| existing == &name) {
                    return Err(format!("duplicate dimension \"{name}\" in grouping set"));
                }
                if dims.len() >= SIFT_PREAGG_MAX_DIMS {
                    return Err(format!(
                        "grouping set exceeds maximum of {SIFT_PREAGG_MAX_DIMS} dimensions"
                    ));
                }
                dims.push(name);
                let comma = skip_ws_opt_comma(
                    bytes,
                    &mut pos,
                    Some(b')'),
                    "trailing comma in grouping set",
                )?;
                if !comma {
                    break;
                }
            }
        }
        if pos >= bytes.len() || bytes[pos] != b')' {
            return Err("expected ')' or ',' in grouping set".to_owned());
        }
        pos += 1;
        let comma = skip_ws_opt_comma(bytes, &mut pos, None, "trailing comma in grouping_sets")?;
        if !comma && pos < bytes.len() {
            return Err("expected ',' between grouping sets".to_owned());
        }
        sets.push(dims);
    }
    Ok(sets)
}

/// Generates per-fact rollup cube descriptors by dropping trailing element dimensions
/// (`per_fact_rollups` in `src/col/f2/preagg/spec.c`).
pub fn build_per_fact_rollups(
    full: &PreaggCubeDesc,
    elem_dims: &[u16],
    existing_ncubes: usize,
) -> Vec<PreaggCubeDesc> {
    let mut out = Vec::new();
    let nelem = elem_dims.len();
    for k in 1..=nelem {
        if existing_ncubes + out.len() >= SIFT_PREAGG_MAX_CUBES {
            break;
        }
        let drop_from = nelem - k;
        let mut c = *full;
        c.ndims = 0;
        for d in 0..usize::from(full.ndims) {
            let leaf = full.dim_leaf[d];
            if elem_dims[drop_from..nelem].contains(&leaf) {
                continue;
            }
            let idx = usize::from(c.ndims);
            c.dim_leaf[idx] = leaf;
            c.dim_kind[idx] = full.dim_kind[d];
            c.ndims += 1;
        }
        out.push(c);
    }
    out
}

fn same_dim_set(a: &PreaggCubeDesc, b: &PreaggCubeDesc) -> bool {
    if a.ndims != b.ndims {
        return false;
    }
    let na = usize::from(a.ndims);
    let nb = usize::from(b.ndims);
    for i in 0..na {
        let mut found = false;
        for j in 0..nb {
            if a.dim_leaf[i] == b.dim_leaf[j] && a.dim_kind[i] == b.dim_kind[j] {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

fn add_cube_dim(c: &mut PreaggCubeDesc, leaf: u16, kind: u8) -> bool {
    let nd = usize::from(c.ndims);
    for d in 0..nd {
        if c.dim_leaf[d] == leaf && c.dim_kind[d] == kind {
            return true;
        }
    }
    if nd == SIFT_PREAGG_MAX_DIMS || kind == 0 {
        return false;
    }
    c.dim_leaf[nd] = leaf;
    c.dim_kind[nd] = kind;
    c.ndims += 1;
    true
}

fn add_cube_distinct(c: &mut PreaggCubeDesc, leaf: u16, kind: u8) -> bool {
    for d in 0..usize::from(c.ndims) {
        if c.dim_leaf[d] == leaf && c.dim_kind[d] == kind {
            return true;
        }
    }
    let nd = usize::from(c.ndistinct);
    for d in 0..nd {
        if c.dist_leaf[d] == leaf {
            return true;
        }
    }
    if nd == SIFT_PREAGG_MAX_DIST || kind == 0 {
        return false;
    }
    c.dist_leaf[nd] = leaf;
    c.ndistinct += 1;
    true
}

/// Builds all grouping-set cubes from `tmpl`, resolved base-dim indices per set,
/// and distinct `(leaf, dim_kind)` pairs (`apply_grouping_sets` in `spec.c`).
pub fn build_grouping_set_cubes(
    tmpl: &PreaggCubeDesc,
    nbase_dims: usize,
    set_base_indices: &[Vec<usize>],
    distinct_meas: &[(u16, u8)],
) -> Result<Vec<PreaggCubeDesc>, &'static str> {
    let mut cubes = Vec::with_capacity(set_base_indices.len());
    for indices in set_base_indices {
        let mut ck = *tmpl;
        ck.ndims = 0;
        ck.ndistinct = 0;
        for &at in indices {
            if !add_cube_dim(&mut ck, tmpl.dim_leaf[at], tmpl.dim_kind[at]) {
                return Err("Too many dimensions in grouping set.");
            }
        }
        for idx in nbase_dims..usize::from(tmpl.ndims) {
            if !add_cube_dim(&mut ck, tmpl.dim_leaf[idx], tmpl.dim_kind[idx]) {
                return Err("Too many dimensions in grouping set.");
            }
        }
        if cubes.iter().any(|prev| same_dim_set(&ck, prev)) {
            return Err("Duplicate grouping set in grouping_sets.");
        }
        for &(leaf, kind) in distinct_meas {
            if !add_cube_distinct(&mut ck, leaf, kind) {
                return Err("Unsupported distinct measure or too many distinct measures.");
            }
        }
        cubes.push(ck);
    }
    Ok(cubes)
}

#[derive(Debug)]
pub struct SynopsisMayCarryForwardArgs {
    pub ledger_n: i32,
    pub has_cur: bool,
    pub cur_base_relnum: u32,
    pub led_base_relnum: u32,
    pub cur_spec_hash: u32,
    pub led_spec_hash: u32,
    pub prev_bytes: u64,
    pub cur_bytes: u64,
}
/// Evaluates whether a recent large-ledger cost synopsis can be carried forward
/// (`sift_preagg_cost_synopsis_build` in `src/col/f2/preagg/cost_synopsis.c`).
#[inline]
pub const fn synopsis_may_carry_forward(
    SynopsisMayCarryForwardArgs {
        ledger_n,
        has_cur,
        cur_base_relnum,
        led_base_relnum,
        cur_spec_hash,
        led_spec_hash,
        prev_bytes,
        cur_bytes,
    }: SynopsisMayCarryForwardArgs,
) -> bool {
    if ledger_n <= 64
        || !has_cur
        || cur_base_relnum != led_base_relnum
        || cur_spec_hash != led_spec_hash
        || prev_bytes == 0
    {
        return false;
    }
    let diff = cur_bytes.abs_diff(prev_bytes);
    diff.saturating_mul(10) <= prev_bytes
}

/// Validates and expands a `SIFT_CLNG_GRANULE_CONCAT` or `SIFT_CLNG_GRANULE_MAP`
/// lineage granule map (`sift_merge_lineage_gmap` in `src/col/f2/preagg/merge_lookup.c`).
pub fn build_concat_lineage_gmap(src_ngranules: &[u32], ng: u32) -> Option<Vec<(u32, u32, u32)>> {
    const EXACT: u32 = 1 << 0;
    if ng == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(ng as usize);
    for (i, &sg) in src_ngranules.iter().enumerate() {
        if sg == 0 || (out.len() as u64) + u64::from(sg) > u64::from(ng) {
            return None;
        }
        for k in 0..sg {
            out.push((i as u32, k, EXACT));
        }
    }
    if out.len() != ng as usize {
        return None;
    }
    Some(out)
}

/// Computes remaining non-predicate wanted columns (including group parents)
/// for two-stage granule decoding (`sift_preagg_read_granule` in `build_read.c`).
pub fn compute_rem_want(
    want: &[bool],
    pred_want: &[bool],
    pass: Option<&[bool]>,
    parent: Option<&[i16]>,
) -> (Vec<bool>, bool) {
    let ncols = want.len();
    let mut rem = vec![false; ncols];
    let mut any_rem = false;
    for c in 0..ncols {
        if want[c] && !pred_want[c] && pass.is_none_or(|p| !p[c]) {
            rem[c] = true;
            any_rem = true;
        }
    }
    if any_rem && let Some(par) = parent {
        for c in 0..ncols {
            if rem[c] && par[c] >= 0 {
                let p = par[c] as usize;
                if p < ncols {
                    rem[p] = true;
                }
            }
        }
    }
    (rem, any_rem)
}

/// Scans `SiftTransformCorrection` row payloads (`SiftCorrRowHdr` + `SiftCorrVal[]` + string pool)
/// and collects `(leaf, bytes)` strings missing from the current sorted `dicts[leaf]`
/// (`extend_dicts_with_corrs` in `src/col/f2/preagg/merge_index.c`).
pub fn find_missing_corr_dict_strings<'a>(
    corrs: &[(u32, u32)],
    payload: &'a [u8],
    dicts: &[Option<&[&[u8]]>],
) -> Vec<(usize, &'a [u8])> {
    const SIFT_CORR_VAL_NULL: u8 = 1 << 0;
    const HDR_LEN: usize = 8;
    const VAL_LEN: usize = 16;
    let mut missing = Vec::new();
    for &(off_u, len_u) in corrs {
        let off = off_u as usize;
        let len = len_u as usize;
        if len < HDR_LEN || off.saturating_add(len) > payload.len() {
            continue;
        }
        let rec = &payload[off..off + len];
        let nvals = u32::from_le_bytes(rec[0..4].try_into().unwrap_or([0; 4])) as usize;
        let str_bytes = u32::from_le_bytes(rec[4..8].try_into().unwrap_or([0; 4])) as usize;
        let vals_bytes = nvals.saturating_mul(VAL_LEN);
        if HDR_LEN.saturating_add(vals_bytes).saturating_add(str_bytes) != len {
            continue;
        }
        let strs = &rec[HDR_LEN + vals_bytes..];
        for vi in 0..nvals {
            let vb = &rec[HDR_LEN + vi * VAL_LEN..HDR_LEN + (vi + 1) * VAL_LEN];
            let leaf = u16::from_le_bytes(vb[0..2].try_into().unwrap_or([0; 2])) as usize;
            let isnull = vb[2];
            let str_len = u32::from_le_bytes(vb[4..8].try_into().unwrap_or([0; 4])) as usize;
            let val = i64::from_le_bytes(vb[8..16].try_into().unwrap_or([0; 8]));
            if (isnull & SIFT_CORR_VAL_NULL) != 0 || val < 0 {
                continue;
            }
            let Some(Some(dict)) = dicts.get(leaf) else {
                continue;
            };
            let v_off = val as usize;
            if v_off.saturating_add(str_len) > str_bytes {
                continue;
            }
            let s = &strs[v_off..v_off + str_len];
            if dict.binary_search(&s).is_err() {
                missing.push((leaf, s));
            }
        }
    }
    missing
}

/// Computes `old_dict -> new_dict` code remap by binary-searching each old entry in sorted `new_dict`.
pub fn build_dict_remap(old_dict: &[&[u8]], new_dict: &[&[u8]]) -> Option<Vec<u32>> {
    let mut remap = Vec::with_capacity(old_dict.len());
    for &entry in old_dict {
        let idx = new_dict.binary_search(&entry).ok()?;
        remap.push(idx as u32);
    }
    Some(remap)
}
