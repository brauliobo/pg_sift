//! C-ABI FFI option parsers for Format 1 pre-aggregates (`preagg`, `rollup`,
//! `rollup_columns`, `calendar_columns`), replacing parser section of `src/col/f1/preagg/opt.c`.

use core::ffi::{c_char, c_int};
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLT_NUMERIC;

use sift_col_api::ident::ident_take;

use crate::am_table_ffi::col_api::{SiftColSchema, def_needs_wide};
use crate::am_table_ffi::host_helpers::{cstr_bytes, host_strdup_bytes};
use crate::flip2_f1::f1_limit;
use crate::flip2_f1::pagg_opt::{
    add_dim, depth1, dim_ok_inner, make_room, max_dims_limit, max_meas_limit, max_rdims_limit,
    max_rollups_limit, meas_in_inner, rollup_measures, rows_meas_ok, sift_cpagg_spec_calendar,
    sift_cpagg_spec_default,
};
use crate::flip2_f1::pagg_types::{
    SIFT_PAGG_CUBE_GROUPS, SIFT_PAGG_MAX_MEAS, SiftCPaggDimC, SiftCPaggRollupC, SiftCPaggSpecC,
    cal_type_inner,
};

const SKIP_ROWS_TWO: &str = "a rollup of the rows needs two columns, the cube answers one";
const SKIP_NOT_DIM: &str =
    "not a low-cardinality leaf: a boolean, integer, date, numeric or text one is";

// ============================================================================
// Option parsers (`preagg`, `rollup`, `rollup_columns`, `calendar_columns`)
// ============================================================================

fn dup_err(msg: &str) -> *const c_char {
    // SAFETY: allocates NUL-terminated error message in `CurrentMemoryContext`.
    unsafe { host_strdup_bytes(ptr::null_mut(), msg.as_bytes()) }
}

fn trim_ws(s: &str) -> &str {
    s.trim_start_matches([' ', '\t', '\n'])
}

fn is_word(s: &str, w: &str) -> bool {
    let t = trim_ws(s);
    t.len() >= w.len()
        && t.as_bytes()[..w.len()].eq_ignore_ascii_case(w.as_bytes())
        && trim_ws(&t[w.len()..]).is_empty()
}

fn starts_ci(s: &str, w: &str) -> bool {
    s.len() >= w.len() && s.as_bytes()[..w.len()].eq_ignore_ascii_case(w.as_bytes())
}

fn eat_char(p: &mut &str, ch: char) -> bool {
    *p = trim_ws(p);
    if let Some(rest) = p.strip_prefix(ch) {
        *p = rest;
        true
    } else {
        false
    }
}

fn take_name(p: &mut &str) -> Result<String, String> {
    let (name, rest) = ident_take(p, ":;,)").map_err(|e| e.to_string())?;
    *p = rest;
    Ok(name)
}

fn find_scalar(s: &SiftColSchema, names: *const *const c_char, name: &str) -> Option<usize> {
    let ncols = s.ncols.max(0) as usize;
    // SAFETY: `s.cols` and `names` each have `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(s.cols, ncols) };
    for (i, d) in cols.iter().enumerate() {
        // SAFETY: `i < ncols`.
        let np = unsafe { *names.add(i) };
        if !np.is_null() && d.kind == SIFT_COLK_SCALAR {
            // SAFETY: `np` is NUL-terminated.
            if unsafe { cstr_bytes(np) } == name.as_bytes() {
                return Some(i);
            }
        }
    }
    None
}

fn rollup_say_skip(spec: &mut SiftCPaggSpecC, what: &str) {
    let next = if spec.skipped.is_null() {
        what.to_owned()
    } else {
        // SAFETY: `spec.skipped` is NUL-terminated.
        let prev = String::from_utf8_lossy(unsafe { cstr_bytes(spec.skipped) });
        format!("{prev}, {what}")
    };
    // SAFETY: allocates in `CurrentMemoryContext`.
    spec.skipped = unsafe { host_strdup_bytes(ptr::null_mut(), next.as_bytes()) };
}

fn rollup_skip(spec: &mut SiftCPaggSpecC, name: &str, why: &str) {
    rollup_say_skip(spec, &format!("\"{name}\" ({why})"));
}

fn rollup_skip_rows(spec: &mut SiftCPaggSpecC, why: &str) {
    rollup_say_skip(spec, &format!("the columns of the rows ({why})"));
}

fn rollup_of(spec: &mut SiftCPaggSpecC, list: i16) -> Option<&mut SiftCPaggRollupC> {
    let nr = spec.nrollups as usize;
    if let Some(pos) = spec.rollup[..nr].iter().position(|r| r.list == list) {
        return Some(&mut spec.rollup[pos]);
    }
    if nr >= max_rollups_limit() {
        return None;
    }
    spec.rollup[nr] = SiftCPaggRollupC {
        list,
        ..SiftCPaggRollupC::default()
    };
    spec.nrollups += 1;
    Some(&mut spec.rollup[nr])
}

fn rollup_add_dim(spec: &mut SiftCPaggSpecC, ru: &mut SiftCPaggRollupC, leaf: usize, name: &str) {
    let max_rdims = max_rdims_limit();
    if ru.dim[..ru.ndims as usize].contains(&(leaf as i16)) {
        return;
    }
    if (ru.ndims as usize) >= max_rdims {
        rollup_skip(
            spec,
            name,
            &format!("a rollup holds at most {max_rdims} dimensions"),
        );
    } else {
        ru.dim[ru.ndims as usize] = leaf as i16;
        ru.ndims += 1;
    }
}

fn rows_default_measures(s: &SiftColSchema, ru: &mut SiftCPaggRollupC) {
    let max_meas = max_meas_limit();
    let ncols = s.ncols.max(0) as usize;
    // SAFETY: `s.cols` has `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(s.cols, ncols) };
    for pass in 0..2 {
        for (m, d) in cols.iter().enumerate() {
            if (ru.nmeas as usize) >= max_meas {
                break;
            }
            let is_dim = ru.dim[..ru.ndims as usize].contains(&(m as i16));
            if !is_dim && rows_meas_ok(s, d) && (d.col_type == SIFT_COLT_NUMERIC) == (pass == 0) {
                ru.meas[ru.nmeas as usize] = m as i16;
                ru.nmeas += 1;
            }
        }
    }
}

fn parse_rollup(
    p: &mut &str,
    s: Option<&SiftColSchema>,
    names: *const *const c_char,
    mut spec: Option<&mut SiftCPaggSpecC>,
) -> Result<(), String> {
    loop {
        let mut ru_idx: Option<usize> = None;
        let mut first_name = String::new();
        loop {
            let dn = take_name(p)?;
            if dn.is_empty() {
                return Err("a rollup entry needs a dimension name".to_owned());
            }
            if let (Some(sr), Some(sp)) = (s, spec.as_deref_mut()) {
                let leaf = find_scalar(sr, names, &dn).ok_or_else(|| {
                    format!("rollup dimension \"{dn}\" is not a column of the index")
                })?;
                // SAFETY: `leaf < sr.ncols`.
                let d = unsafe { &*sr.cols.add(leaf) };
                if d.parent < 0 {
                    return Err(format!(
                        "rollup dimension \"{dn}\" must be a leaf of a list"
                    ));
                }
                if !dim_ok_inner(sr, d) {
                    rollup_skip(sp, &dn, SKIP_NOT_DIM);
                } else {
                    let idx = match ru_idx {
                        None => {
                            let existing = sp.rollup[..sp.nrollups as usize]
                                .iter()
                                .position(|r| r.list == d.parent);
                            let idx = match existing {
                                Some(pos) => pos,
                                None => {
                                    let mr = max_rollups_limit();
                                    if (sp.nrollups as usize) >= mr {
                                        rollup_skip(
                                            sp,
                                            &dn,
                                            &format!("a rollup option holds at most {mr} lists"),
                                        );
                                        if !eat_char(p, ',') {
                                            break;
                                        }
                                        continue;
                                    }
                                    let pos = sp.nrollups as usize;
                                    sp.rollup[pos] = SiftCPaggRollupC {
                                        list: d.parent,
                                        ..SiftCPaggRollupC::default()
                                    };
                                    sp.nrollups += 1;
                                    pos
                                }
                            };
                            if sp.rollup[idx].ndims > 0 {
                                return Err(format!("the list of \"{dn}\" has a rollup already"));
                            }
                            first_name = dn.clone();
                            ru_idx = Some(idx);
                            idx
                        }
                        Some(idx) => {
                            if sp.rollup[idx].list != d.parent {
                                return Err(format!(
                                    "rollup dimension \"{dn}\" is not a column of the same list as \"{first_name}\""
                                ));
                            }
                            idx
                        }
                    };
                    let mut ru_copy = sp.rollup[idx];
                    rollup_add_dim(sp, &mut ru_copy, leaf, &dn);
                    sp.rollup[idx] = ru_copy;
                }
            }
            if !eat_char(p, ',') {
                break;
            }
        }
        parse_rollup_measures(p, s, names, spec.as_deref_mut(), ru_idx, &first_name)?;
        if !eat_char(p, ';') {
            break;
        }
    }
    Ok(())
}

type ColRefFound<'a> = (usize, &'a crate::am_table_ffi::col_api::SiftColDef);

fn parse_col_ref<'a>(
    p: &mut &str,
    s: Option<&'a SiftColSchema>,
    names: *const *const c_char,
    missing_msg: &str,
    not_found_suffix: &str,
) -> Result<(String, Option<ColRefFound<'a>>), String> {
    let dn = take_name(p)?;
    if dn.is_empty() {
        return Err(missing_msg.to_owned());
    }
    let found = if let Some(sr) = s {
        let leaf =
            find_scalar(sr, names, &dn).ok_or_else(|| format!("\"{dn}\" {not_found_suffix}"))?;
        // SAFETY: `leaf < sr.ncols`.
        let d = unsafe { &*sr.cols.add(leaf) };
        Some((leaf, d))
    } else {
        None
    };
    Ok((dn, found))
}

fn parse_colon_measures(
    p: &mut &str,
    s: Option<&SiftColSchema>,
    names: *const *const c_char,
    mut target: Option<(&mut [i16], &mut u8, i16)>,
    kind: &str,
    dim_name: &str,
    limit_subject: &str,
) -> Result<(), String> {
    if !eat_char(p, ':') {
        return Ok(());
    }
    loop {
        let mn = take_name(p)?;
        if mn.is_empty() {
            return Err("a measure name is missing".to_owned());
        }
        if let (Some(sr), Some((dst, nmeas, parent))) = (s, target.as_mut()) {
            let m = find_scalar(sr, names, &mn)
                .ok_or_else(|| format!("{kind} measure \"{mn}\" is not a column of the index"))?;
            // SAFETY: `m < sr.ncols`.
            let md = unsafe { &*sr.cols.add(m) };
            if md.parent != *parent {
                return Err(format!(
                    "{kind} measure \"{mn}\" is not a column of the same list as the dimension \"{dim_name}\""
                ));
            }
            if !meas_in_inner(sr, md, *parent) {
                return Err(format!(
                    "{kind} measure \"{mn}\" must be a smallint, integer, bigint, numeric, real or double precision column"
                ));
            }
            let mm = max_meas_limit();
            if (**nmeas as usize) >= mm {
                return Err(format!("{limit_subject} holds at most {mm} measures"));
            }
            dst[**nmeas as usize] = m as i16;
            **nmeas += 1;
        }
        if !eat_char(p, ',') {
            break;
        }
    }
    Ok(())
}

fn parse_rollup_measures(
    p: &mut &str,
    s: Option<&SiftColSchema>,
    names: *const *const c_char,
    spec: Option<&mut SiftCPaggSpecC>,
    ru_idx: Option<usize>,
    first_name: &str,
) -> Result<(), String> {
    let target = match (spec, ru_idx) {
        (Some(sp), Some(idx)) => {
            let ru = &mut sp.rollup[idx];
            Some((&mut ru.meas[..], &mut ru.nmeas, ru.list))
        }
        _ => None,
    };
    parse_colon_measures(p, s, names, target, "rollup", first_name, "a rollup")
}

fn apply_spec_opt<F>(
    raw: &str,
    s: *const SiftColSchema,
    names: *const *const c_char,
    spec: *mut SiftCPaggSpecC,
    f: F,
) -> *const c_char
where
    F: FnOnce(
        &str,
        Option<&SiftColSchema>,
        *const *const c_char,
        Option<&mut SiftCPaggSpecC>,
    ) -> Result<(), String>,
{
    // SAFETY: `spec` and `s` per caller contract.
    let is_off = !spec.is_null() && unsafe { (*spec).off };
    if is_off {
        // SAFETY: zeroed plain C struct.
        let mut dummy: SiftCPaggSpecC = unsafe { core::mem::zeroed() };
        // SAFETY: `s` is valid.
        return res_to_c(f(raw, unsafe { s.as_ref() }, names, Some(&mut dummy)));
    }
    // SAFETY: `s` and `spec` per caller contract.
    res_to_c(f(raw, unsafe { s.as_ref() }, names, unsafe {
        spec.as_mut()
    }))
}

fn parse_cube(
    p: &mut &str,
    s: Option<&SiftColSchema>,
    names: *const *const c_char,
    mut spec: Option<&mut SiftCPaggSpecC>,
) -> Result<(), String> {
    loop {
        let (dn, found) = parse_col_ref(
            p,
            s,
            names,
            "a cube entry needs a dimension name",
            "is not a column of the index",
        )
        .map_err(|e| {
            if e.starts_with('"') {
                format!("cube dimension {e}")
            } else {
                e
            }
        })?;
        let mut sd_idx: Option<usize> = None;
        if let (Some(sr), Some(sp), Some((leaf, d))) = (s, spec.as_deref_mut(), found) {
            if d.parent >= 0 {
                return Err(format!(
                    "cube dimension \"{dn}\" is a leaf of a list: name it in rollup(...)"
                ));
            }
            if !dim_ok_inner(sr, d) {
                return Err(format!(
                    "cube dimension \"{dn}\" must be a scalar integer, date, numeric or text column"
                ));
            }
            let md = max_dims_limit();
            if (sp.ndims as usize) >= md {
                return Err(format!("a cube holds at most {md} dimensions"));
            }
            let idx = sp.ndims as usize;
            sp.ndims += 1;
            sp.dim[idx] = SiftCPaggDimC {
                leaf: leaf as i16,
                ..SiftCPaggDimC::default()
            };
            sd_idx = Some(idx);
        }
        let target = match (s, spec.as_deref_mut(), sd_idx) {
            (Some(sr), Some(sp), Some(idx)) => {
                let sd = &mut sp.dim[idx];
                // SAFETY: `sd.leaf < sr.ncols`.
                let parent = unsafe { (*sr.cols.add(sd.leaf as usize)).parent };
                Some((&mut sd.meas[..], &mut sd.nmeas, parent))
            }
            _ => None,
        };
        parse_colon_measures(p, s, names, target, "cube", &dn, "a cube dimension")?;
        if !eat_char(p, ';') {
            break;
        }
    }
    Ok(())
}

fn parse_auto(
    p: &mut &str,
    s: Option<&SiftColSchema>,
    names: *const *const c_char,
    mut spec: Option<&mut SiftCPaggSpecC>,
) -> Result<(), String> {
    if let Some(sp) = spec.as_deref_mut() {
        sp.ndims = 0;
    }
    loop {
        let dn = take_name(p)?;
        if dn.is_empty() {
            return Err("a column name is missing".to_owned());
        }
        if let (Some(sr), Some(sp)) = (s, spec.as_deref_mut()) {
            let leaf = find_scalar(sr, names, &dn)
                .ok_or_else(|| format!("\"{dn}\" is not a column of the index"))?;
            // SAFETY: `leaf < sr.ncols`.
            let d = unsafe { &*sr.cols.add(leaf) };
            if d.parent >= 0 || !dim_ok_inner(sr, d) {
                return Err(format!(
                    "\"{dn}\" must be a top-level integer, date, timestamp, bool or text column"
                ));
            }
            if sp.dim[..sp.ndims as usize]
                .iter()
                .any(|dm| i32::from(dm.leaf) == leaf as i32)
            {
                return Err(format!("\"{dn}\" is named twice"));
            }
            if (sp.ndims as usize) >= max_dims_limit() {
                return Err("too many dimensions".to_owned());
            }
            add_dim(sr, sp, leaf, false);
        }
        if !eat_char(p, ',') {
            break;
        }
    }
    if !p.is_empty() {
        return Err(format!("unexpected \"{}\"", *p));
    }
    Ok(())
}

fn parse_option(
    opt: Option<&str>,
    s: Option<&SiftColSchema>,
    names: *const *const c_char,
    mut spec: Option<&mut SiftCPaggSpecC>,
) -> Result<(), String> {
    if let (Some(sr), Some(sp)) = (s, spec.as_deref_mut()) {
        // SAFETY: valid references.
        unsafe { sift_cpagg_spec_default(sr, sp) };
    }
    let Some(raw) = opt else {
        return Ok(());
    };
    if trim_ws(raw).is_empty()
        || is_word(raw, "default")
        || is_word(raw, "auto")
        || is_word(raw, "basic")
    {
        return Ok(());
    }
    if is_word(raw, "off") {
        if let Some(sp) = spec.as_deref_mut() {
            // SAFETY: zero-initializes `sp`.
            unsafe { ptr::write_bytes(sp as *mut SiftCPaggSpecC, 0, 1) };
            sp.off = true;
        }
        return Ok(());
    }
    let mut p = trim_ws(raw);
    if starts_ci(p, "auto:") {
        p = &p[5..];
        return parse_auto(&mut p, s, names, spec);
    }
    loop {
        let cube = starts_ci(p, "cube");
        let rollup = !cube && starts_ci(p, "rollup");
        if !cube && !rollup {
            return Err(format!(
                "expected default, auto, off, cube(...) or rollup(...), got \"{p}\""
            ));
        }
        p = &p[if cube { 4 } else { 6 }..];
        if !eat_char(&mut p, '(') {
            return Err(if cube {
                "expected ( after cube"
            } else {
                "expected ( after rollup"
            }
            .to_owned());
        }
        if let (Some(_), Some(sp)) = (s, spec.as_deref_mut()) {
            if cube && !sp.fixed {
                sp.ndims = 0;
                sp.fixed = true;
                sp.max_groups =
                    f1_limit(c"explicit_groups", i64::from(SIFT_PAGG_CUBE_GROUPS)).max(0) as u32;
                sp.permille = 0;
            }
            if rollup && !sp.rfixed {
                sp.nrollups = 0;
                sp.rfixed = true;
            }
        }
        if cube {
            parse_cube(&mut p, s, names, spec.as_deref_mut())?;
        } else {
            parse_rollup(&mut p, s, names, spec.as_deref_mut())?;
        }
        if !eat_char(&mut p, ')') {
            return Err(if cube {
                "expected ) at the end of cube(...)"
            } else {
                "expected ) at the end of rollup(...)"
            }
            .to_owned());
        }
        let _ = eat_char(&mut p, ',');
        p = trim_ws(p);
        if p.is_empty() {
            break;
        }
    }
    if let (Some(_), Some(sp)) = (s, spec)
        && sp.nrollups > 1
    {
        let nr = sp.nrollups as usize;
        sp.rollup[..nr].sort_by_key(|r| r.list);
    }
    Ok(())
}

fn for_each_col_ref<'a, F>(
    raw: &str,
    s: Option<&'a SiftColSchema>,
    names: *const *const c_char,
    mut spec: Option<&mut SiftCPaggSpecC>,
    missing_msg: &str,
    not_found_suffix: &str,
    mut f: F,
) -> Result<(), String>
where
    F: FnMut(
        &'a SiftColSchema,
        &mut SiftCPaggSpecC,
        usize,
        &'a crate::am_table_ffi::col_api::SiftColDef,
        &str,
    ) -> Result<(), String>,
{
    let mut p = raw;
    loop {
        let (dn, found) = parse_col_ref(&mut p, s, names, missing_msg, not_found_suffix)?;
        if let (Some(sr), Some(sp), Some((leaf, d))) = (s, spec.as_deref_mut(), found) {
            f(sr, sp, leaf, d, &dn)?;
        }
        if !eat_char(&mut p, ',') {
            break;
        }
    }
    if !p.is_empty() {
        return Err(format!("unexpected \"{p}\""));
    }
    Ok(())
}

fn parse_rollup_dims(
    raw: &str,
    s: Option<&SiftColSchema>,
    names: *const *const c_char,
    mut spec: Option<&mut SiftCPaggSpecC>,
) -> Result<(), String> {
    if is_word(raw, "off") {
        if let Some(sp) = spec.as_deref_mut() {
            sp.nrollups = 0;
        }
        return Ok(());
    }
    if let Some(sp) = spec.as_deref_mut() {
        sp.nrollups = 0;
    }
    for_each_col_ref(
        raw,
        s,
        names,
        spec.as_deref_mut(),
        "a leaf name is missing",
        "is not a leaf declared in paths",
        |sr, sp, leaf, d, dn| {
            if !dim_ok_inner(sr, d) {
                rollup_skip(sp, dn, SKIP_NOT_DIM);
            } else if let Some(ru) = rollup_of(sp, d.parent) {
                let mut ru_copy = *ru;
                let list = ru_copy.list;
                rollup_add_dim(sp, &mut ru_copy, leaf, dn);
                if let Some(slot) = sp.rollup[..sp.nrollups as usize]
                    .iter_mut()
                    .find(|r| r.list == list)
                {
                    *slot = ru_copy;
                }
            } else {
                rollup_skip(sp, dn, "a rollup option holds at most 8 lists");
            }
            Ok(())
        },
    )?;
    if let (Some(sr), Some(sp)) = (s, spec) {
        let mut n = 0usize;
        let nr = sp.nrollups as usize;
        for i in 0..nr {
            let mut ru = sp.rollup[i];
            if ru.list < 0 && ru.ndims < 2 {
                rollup_skip_rows(sp, SKIP_ROWS_TWO);
                continue;
            }
            if ru.list < 0 {
                rows_default_measures(sr, &mut ru);
            } else {
                rollup_measures(sr, ru.list, &mut ru);
            }
            sp.rollup[n] = ru;
            n += 1;
        }
        sp.nrollups = n as c_int;
        sp.rollup[..n].sort_by_key(|r| r.list);
    }
    Ok(())
}

fn parse_rows(
    raw: &str,
    s: Option<&SiftColSchema>,
    names: *const *const c_char,
    mut spec: Option<&mut SiftCPaggSpecC>,
) -> Result<(), String> {
    if is_word(raw, "off") || is_word(raw, "auto") {
        return Ok(());
    }
    let mut ru = SiftCPaggRollupC {
        list: -1,
        ..SiftCPaggRollupC::default()
    };
    let mut p = trim_ws(raw);
    if starts_ci(p, "auto:") {
        p = &p[5..];
    }
    let mut nrows = 0;
    loop {
        let dn = take_name(&mut p)?;
        if dn.is_empty() {
            return Err("a column name is missing".to_owned());
        }
        nrows += 1;
        if let (Some(sr), Some(sp)) = (s, spec.as_deref_mut()) {
            let leaf = find_scalar(sr, names, &dn)
                .ok_or_else(|| format!("\"{dn}\" is not a column of the index"))?;
            // SAFETY: `leaf < sr.ncols`.
            let d = unsafe { &*sr.cols.add(leaf) };
            if d.parent >= 0 {
                return Err(format!("\"{dn}\" is a leaf of a list: name it in rollup"));
            }
            if !dim_ok_inner(sr, d) {
                rollup_skip(sp, &dn, SKIP_NOT_DIM);
            } else {
                rollup_add_dim(sp, &mut ru, leaf, &dn);
            }
        }
        if !eat_char(&mut p, ',') {
            break;
        }
    }
    if nrows < 2 {
        return Err("rollup_columns needs at least two columns (the cube answers one)".to_owned());
    }
    let named = eat_char(&mut p, ':');
    if named && !trim_ws(p).is_empty() {
        loop {
            let mn = take_name(&mut p)?;
            if mn.is_empty() {
                return Err("a measure name is missing".to_owned());
            }
            if let Some(sr) = s {
                let m = find_scalar(sr, names, &mn)
                    .ok_or_else(|| format!("\"{mn}\" is not a column of the index"))?;
                // SAFETY: `m < sr.ncols`.
                let md = unsafe { &*sr.cols.add(m) };
                if !rows_meas_ok(sr, md) {
                    return Err(format!(
                        "measure \"{mn}\" must be a smallint, integer, bigint or numeric column"
                    ));
                }
                if (ru.nmeas as usize) == SIFT_PAGG_MAX_MEAS {
                    return Err("a rollup holds at most 8 measures".to_owned());
                }
                ru.meas[ru.nmeas as usize] = m as i16;
                ru.nmeas += 1;
            }
            if !eat_char(&mut p, ',') {
                break;
            }
        }
    } else if !named && let Some(sr) = s {
        rows_default_measures(sr, &mut ru);
    }
    if !p.is_empty() {
        return Err(format!("unexpected \"{p}\""));
    }
    if let (Some(_), Some(sp)) = (s, spec) {
        if ru.ndims < 2 {
            rollup_skip_rows(sp, SKIP_ROWS_TWO);
        } else if (sp.nrollups as usize) >= max_rollups_limit() {
            rollup_skip_rows(
                sp,
                &format!(
                    "a rollup option holds at most {} lists",
                    max_rollups_limit()
                ),
            );
        } else {
            let nr = sp.nrollups as usize;
            sp.rollup.copy_within(0..nr, 1);
            sp.rollup[0] = ru;
            sp.nrollups += 1;
        }
    }
    Ok(())
}

fn parse_calendar(
    raw: &str,
    s: Option<&SiftColSchema>,
    names: *const *const c_char,
    mut spec: Option<&mut SiftCPaggSpecC>,
) -> Result<(), String> {
    if is_word(raw, "off") {
        return Ok(());
    }
    if is_word(raw, "all") {
        if let (Some(sr), Some(sp)) = (s, spec.as_deref_mut()) {
            // SAFETY: valid references.
            unsafe { sift_cpagg_spec_calendar(sr, sp) };
            sp.cal_all = true;
        }
        return Ok(());
    }
    for_each_col_ref(
        raw,
        s,
        names,
        spec,
        "a column name is missing",
        "is not a column of the index",
        |sr, sp, leaf, d, dn| {
            if !cal_type_inner(sr, leaf) || !depth1(sr, d) || def_needs_wide(d) {
                return Err(format!(
                    "\"{dn}\" must be a date, timestamp or timestamptz column"
                ));
            }
            if sp.dim[..sp.ndims as usize]
                .iter()
                .any(|dm| i32::from(dm.leaf) == leaf as i32 && dm.cal)
            {
                return Err(format!("\"{dn}\" is named twice"));
            }
            make_room(sr, sp, 1);
            if (sp.ndims as usize) >= max_dims_limit() {
                return Err("too many dimensions".to_owned());
            }
            add_dim(sr, sp, leaf, true);
            Ok(())
        },
    )
}

unsafe fn opt_str<'a>(opt: *const c_char) -> Option<&'a str> {
    if opt.is_null() {
        return None;
    }
    // SAFETY: caller guarantees NUL-terminated C string.
    core::str::from_utf8(unsafe { cstr_bytes(opt) }).ok()
}

fn res_to_c(r: Result<(), String>) -> *const c_char {
    match r {
        Ok(()) => ptr::null(),
        Err(msg) => dup_err(&msg),
    }
}

/// Parses `preagg` reloption into `spec` (`sift_cpagg_spec_parse`).
///
/// # Safety
/// `opt` may be null or valid C string; `s`, `names`, `spec` must be valid when `s` is non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_spec_parse(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    spec: *mut SiftCPaggSpecC,
) -> *const c_char {
    // SAFETY: `opt`, `s`, `spec` per caller contract.
    let sref = unsafe { s.as_ref() };
    // SAFETY: `spec` per caller contract.
    let spref = unsafe { spec.as_mut() };
    // SAFETY: `opt` per caller contract.
    res_to_c(parse_option(unsafe { opt_str(opt) }, sref, names, spref))
}

/// Syntax-checks `preagg` reloption (`sift_cpagg_syntax`).
///
/// # Safety
/// `opt` may be null or valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_syntax(opt: *const c_char) -> *const c_char {
    // SAFETY: `opt` per caller contract.
    res_to_c(parse_option(
        unsafe { opt_str(opt) },
        None,
        ptr::null(),
        None,
    ))
}

/// Applies `rollup` reloption to `spec` (`sift_cpagg_rollup_apply`).
///
/// # Safety
/// `opt`, `s`, `names`, `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_rollup_apply(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    spec: *mut SiftCPaggSpecC,
) -> *const c_char {
    // SAFETY: `opt` per caller contract.
    let Some(raw) = (unsafe { opt_str(opt) }) else {
        return ptr::null();
    };
    if trim_ws(raw).is_empty() || is_word(raw, "auto") || is_word(raw, "default") {
        return ptr::null();
    }
    if !spec.is_null() {
        // SAFETY: `spec` is writable.
        unsafe { (*spec).rfixed = true };
    }
    // SAFETY: `s` and `spec` per caller contract.
    res_to_c(parse_rollup_dims(
        raw,
        unsafe { s.as_ref() },
        names,
        unsafe { spec.as_mut() },
    ))
}

/// Syntax-checks `rollup` reloption (`sift_cpagg_rollup_syntax`).
///
/// # Safety
/// `opt` may be null or valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_rollup_syntax(opt: *const c_char) -> *const c_char {
    // SAFETY: `opt` per caller contract.
    let Some(raw) = (unsafe { opt_str(opt) }) else {
        return ptr::null();
    };
    if trim_ws(raw).is_empty() || is_word(raw, "auto") || is_word(raw, "default") {
        return ptr::null();
    }
    res_to_c(parse_rollup_dims(raw, None, ptr::null(), None))
}

/// Applies `rollup_columns` reloption (`sift_cpagg_rows_apply`).
///
/// # Safety
/// `opt`, `s`, `names`, `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_rows_apply(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    spec: *mut SiftCPaggSpecC,
) -> *const c_char {
    // SAFETY: `opt` per caller contract.
    let Some(raw) = (unsafe { opt_str(opt) }) else {
        return ptr::null();
    };
    if trim_ws(raw).is_empty() {
        return ptr::null();
    }
    apply_spec_opt(raw, s, names, spec, parse_rows)
}

/// Syntax-checks `rollup_columns` reloption (`sift_cpagg_rows_syntax`).
///
/// # Safety
/// `opt` may be null or valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_rows_syntax(opt: *const c_char) -> *const c_char {
    // SAFETY: `opt` per caller contract.
    let Some(raw) = (unsafe { opt_str(opt) }) else {
        return ptr::null();
    };
    if trim_ws(raw).is_empty() {
        return ptr::null();
    }
    res_to_c(parse_rows(raw, None, ptr::null(), None))
}

/// Applies `calendar_columns` reloption (`sift_cpagg_calendar_apply`).
///
/// # Safety
/// `opt`, `s`, `names`, `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_calendar_apply(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    spec: *mut SiftCPaggSpecC,
) -> *const c_char {
    // SAFETY: `opt` per caller contract.
    let raw_opt = unsafe { opt_str(opt) };
    let is_auto = match raw_opt {
        None => true,
        Some(raw) => trim_ws(raw).is_empty() || is_word(raw, "auto"),
    };
    if is_auto {
        // SAFETY: `s` and `spec` per caller contract.
        let (sref, spref) = unsafe { (s.as_ref(), spec.as_mut()) };
        if let (Some(sr), Some(sp)) = (sref, spref)
            && !sp.off
            && !sp.fixed
            && !sr.kinds
        {
            // SAFETY: valid pointers.
            unsafe { sift_cpagg_spec_calendar(sr, sp) };
            sp.cal_all = true;
        }
        return ptr::null();
    }
    let raw = raw_opt.unwrap_or("");
    apply_spec_opt(raw, s, names, spec, parse_calendar)
}

/// Syntax-checks `calendar_columns` reloption (`sift_cpagg_calendar_syntax`).
///
/// # Safety
/// `opt` may be null or valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_calendar_syntax(opt: *const c_char) -> *const c_char {
    // SAFETY: `opt` per caller contract.
    let Some(raw) = (unsafe { opt_str(opt) }) else {
        return ptr::null();
    };
    if trim_ws(raw).is_empty() || is_word(raw, "auto") {
        return ptr::null();
    }
    res_to_c(parse_calendar(raw, None, ptr::null(), None))
}
