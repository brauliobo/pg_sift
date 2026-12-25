//! Live C-ABI cutover for `src/col/am/options.c`, backed by `sift-col-am::options`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::options::{FORMAT1_ONLY_RELOPTS, SIFT_SUPER_MIN_FAN};
use sift_col_api::ident_take;

use crate::ffi_guard;
use crate::flip4_table_f2::col_am_opts::CSiftKeyOrderItem;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::col_am_relopts::{COL_RELOPTS, CReloptDesc};
use crate::r3_tbl2_ffi::{R3_ERR_INVALID_PARAM, cstr_str, pg_strdup_in, raise_pg_err};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDefPair {
    pub name: *const c_char,
    pub val: *const c_char,
}

unsafe extern "C" {
    fn sift_r3_opt_register_one_try(
        kind: u32,
        desc: *const CReloptDesc,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_opt_check_syntax_try(
        validator_id: c_int,
        value: *const c_char,
        out_err: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_opt_return_col_check_try(
        r: *mut c_void,
        desc: *mut c_void,
        name: *const c_char,
        out_status: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_opt_key_order_parse_try(
        text: *const c_char,
        items: *mut CSiftKeyOrderItem,
        n_out: *mut c_int,
        out_err: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_opt_super_fan_max() -> i64;
    fn sift_r3_opt_check_alter_gate_try(validate: bool, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_opt_build_reloptions_try(
        reloptions: usize,
        validate: bool,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_opt_read_fields(
        o: *mut c_void,
        compact_l0: *mut c_int,
        dead_sf: *mut f64,
        superunit: *mut c_int,
        key_order_str: *mut *const c_char,
        track_str: *mut *mut c_char,
    );
    fn sift_r3_opt_apply_aliases(o: *mut c_void);
    fn sift_r3_opt_expand_key_order_try(
        op: *mut *mut c_void,
        items: *const CSiftKeyOrderItem,
        n: c_int,
        autochosen: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_opt_untransform_try(
        datum: usize,
        out_pairs: *mut *mut CDefPair,
        out_n: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_opt_rel_stored_relopts_try(
        index: *mut c_void,
        out_datum: *mut usize,
        out_isnull: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_opt_is_build_fresh_try(
        heap: *mut c_void,
        index: *mut c_void,
        out_fresh: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_opt_alias_notice_try(
        old_name: *const c_char,
        new_name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_opt_removed_notice_try(name: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
}

fn projection_syntax_check(value: &str) -> Option<&'static str> {
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_lowercase()
                || bytes[i].is_ascii_digit()
                || bytes[i] == b'_'
                || bytes[i] == b'$')
        {
            i += 1;
        }
        let n = i - start;
        if n == 0 || bytes[start].is_ascii_digit() || (i < bytes.len() && bytes[i] != b',') {
            return Some(
                "a list of projection names (lower case letters, digits, _ and $) separated by commas",
            );
        }
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
        }
    }
    None
}

fn row_key_syntax_check(value: &str) -> Result<Option<&'static str>, sift_host::SiftError> {
    let (_, rest) = ident_take(value, ",;")?;
    Ok(if rest.is_empty() {
        None
    } else {
        Some("a single column: a composite key is not supported")
    })
}

fn return_walk_impl(
    opt: &str,
    r: *mut c_void,
    desc: *mut c_void,
) -> Result<Option<String>, sift_host::SiftError> {
    let trimmed = opt.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if trimmed.is_empty() || trimmed == "off" {
        return Ok(None);
    }
    let mut cur = trimmed;
    loop {
        let (name_str, rest) = ident_take(cur, ",")?;
        if name_str.is_empty() {
            return Ok(Some("empty column name".to_owned()));
        }
        if !r.is_null() {
            let c_name = CString::new(name_str.as_bytes()).unwrap_or_default();
            let mut status: c_int = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_opt_return_col_check_try(r, desc, c_name.as_ptr(), &mut status, eb)
                }
            })?;
            if status == 1 {
                return Ok(Some(format!("\"{name_str}\" is not a column of the index")));
            }
            if status == 2 {
                return Ok(Some(
                    "not a text, varchar, uuid or opaque-type column".to_owned(),
                ));
            }
        }
        if rest.is_empty() {
            return Ok(None);
        }
        cur = &rest[1..];
    }
}

/// Entrypoint for `am_return_walk`.
///
/// # Safety
/// `opt`, `out_err`, and `err` must be valid pointers; `r` and `desc` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_am_return_walk(
    opt: *const c_char,
    r: *mut c_void,
    desc: *mut c_void,
    out_err: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `opt` is a valid C string or null.
        let s = unsafe { cstr_str(opt) };
        let res = return_walk_impl(s, r, desc)?;
        let ptr_out = match res {
            None => ptr::null(),
            Some(msg) => pg_strdup_in(ptr::null_mut(), msg.as_bytes())?.cast_const(),
        };
        // SAFETY: caller provides writable `out_err`.
        unsafe { *out_err = ptr_out };
        Ok(())
    })
}

/// Entrypoint for `sift_col_option_error`.
///
/// # Safety
/// All string pointers and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_option_error(
    option: *const c_char,
    value: *const c_char,
    reason: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: valid C strings or null.
        let (opt, val, why) = unsafe { (cstr_str(option), cstr_str(value), cstr_str(reason)) };
        Err(raise_pg_err(
            R3_ERR_INVALID_PARAM,
            &format!("invalid {opt} option \"{val}\": {why}"),
            None,
            None,
        ))
    })
}

/// Unified validator entrypoint for all `sift_col_validate_*` reloption validators.
///
/// # Safety
/// `value` may be null or a valid C string; `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_validate_opt(
    validator_id: c_int,
    value: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let opt_name = match validator_id {
            1 => "compression",
            2 => "key_columns",
            3 => "preagg",
            4 => "rollup",
            5 => "rollup_dims",
            6 => "rollup_leaves",
            7 => "rollup_columns",
            8 => "calendar_columns",
            9 => "return_columns",
            10 => "order_array_group",
            11 => "order_layout",
            12 => "order_array_columns",
            13 => "hll_columns",
            14 => "sketches",
            15 => "paths",
            16 => "time_slice",
            17 => "buckets",
            18 => "count_columns",
            19 => "point_tid_columns",
            20 => "track_changes",
            21 => "skip_index",
            22 => "connect",
            23 => "scope",
            24 => "projection",
            25 => "key_order",
            _ => "option",
        };
        if (validator_id == 2 || validator_id == 14 || validator_id == 15) && value.is_null() {
            return Ok(());
        }
        // SAFETY: `value` is a valid C string (null handled above).
        let val_str = unsafe { cstr_str(value) };
        if validator_id == 9 {
            if let Some(reason) = return_walk_impl(val_str, ptr::null_mut(), ptr::null_mut())? {
                return Err(raise_pg_err(
                    R3_ERR_INVALID_PARAM,
                    &format!("invalid {opt_name} option \"{val_str}\": {reason}"),
                    None,
                    None,
                ));
            }
            return Ok(());
        }
        if validator_id == 20 {
            if let Some(reason) = row_key_syntax_check(val_str)? {
                return Err(raise_pg_err(
                    R3_ERR_INVALID_PARAM,
                    &format!("invalid {opt_name} option \"{val_str}\": {reason}"),
                    None,
                    None,
                ));
            }
            return Ok(());
        }
        if validator_id == 24 {
            if let Some(reason) = projection_syntax_check(val_str) {
                return Err(raise_pg_err(
                    R3_ERR_INVALID_PARAM,
                    &format!("invalid {opt_name} option \"{val_str}\": {reason}"),
                    None,
                    None,
                ));
            }
            return Ok(());
        }
        if validator_id == 25 {
            if val_str.is_empty() || val_str == "off" || val_str == "auto" {
                return Ok(());
            }
            let sub = val_str.strip_prefix("auto:").unwrap_or(val_str);
            let (_, _, syn_err) = parse_key_order_sub(sub)?;
            check_opt_syntax_err(syn_err, opt_name, val_str)?;
            return Ok(());
        }
        if validator_id == 15 {
            if val_str.is_empty() || val_str == "auto" {
                return Ok(());
            }
            if let Some(rest) = val_str.strip_prefix("auto:")
                && rest.trim_start_matches(' ').is_empty()
            {
                return Ok(());
            }
        }
        if validator_id == 22
            && (val_str.is_empty() || val_str == "off" || val_str == "auto" || val_str == "auto:")
        {
            return Ok(());
        }
        if validator_id == 23 && (val_str.is_empty() || val_str == "off") {
            return Ok(());
        }
        let mut syn_err: *const c_char = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_opt_check_syntax_try(validator_id, value, &mut syn_err, eb) }
        })?;
        check_opt_syntax_err(syn_err, opt_name, val_str)
    })
}

fn parse_key_order_sub(
    sub: &str,
) -> Result<
    (
        [CSiftKeyOrderItem; SIFT_KEY_ORDER_MAX],
        c_int,
        *const c_char,
    ),
    sift_host::SiftError,
> {
    let c_sub = CString::new(sub).unwrap_or_default();
    let mut items = [CSiftKeyOrderItem {
        name: ptr::null_mut(),
        flags: 0,
    }; SIFT_KEY_ORDER_MAX];
    let mut n: c_int = 0;
    let mut syn_err: *const c_char = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_opt_key_order_parse_try(
                c_sub.as_ptr(),
                items.as_mut_ptr(),
                &mut n,
                &mut syn_err,
                eb,
            )
        }
    })?;
    Ok((items, n, syn_err))
}

fn check_opt_syntax_err(
    syn_err: *const c_char,
    opt_name: &str,
    val_str: &str,
) -> Result<(), sift_host::SiftError> {
    if !syn_err.is_null() {
        // SAFETY: `syn_err` is a valid C string.
        let why = unsafe { cstr_str(syn_err) };
        let msg = if why.starts_with("invalid list of column names:") {
            why.to_owned()
        } else {
            format!("invalid {opt_name} option \"{val_str}\": {why}")
        };
        return Err(raise_pg_err(R3_ERR_INVALID_PARAM, &msg, None, None));
    }
    Ok(())
}

/// Registers all `sift_col` reloptions from the Rust descriptor table.
///
/// # Safety
/// `err` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_init_relopts(kind: u32, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        for spec in COL_RELOPTS {
            let desc = spec.to_c();
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_opt_register_one_try(kind, &desc, eb) }
            })?;
        }
        Ok(())
    })
}

fn untransform_pairs(datum: usize) -> Result<Vec<(String, String)>, sift_host::SiftError> {
    if datum == 0 {
        return Ok(Vec::new());
    }
    let mut pairs: *mut CDefPair = ptr::null_mut();
    let mut n: c_int = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_opt_untransform_try(datum, &mut pairs, &mut n, eb) }
    })?;
    let mut out = Vec::new();
    if !pairs.is_null() && n > 0 {
        // SAFETY: `pairs` holds `n` valid entries allocated by host callback.
        let slice = unsafe { core::slice::from_raw_parts(pairs, n as usize) };
        for p in slice {
            // SAFETY: `p.name` and `p.val` are valid C strings or null.
            let (k, v) = unsafe { (cstr_str(p.name).to_owned(), cstr_str(p.val).to_owned()) };
            out.push((k, v));
        }
        // SAFETY: frees host-allocated buffer.
        unsafe { sift_r3_opt_pfree(pairs.cast()) };
    }
    Ok(out)
}

fn warn_f2_deprecated_impl(index: *mut c_void, before: usize) -> Result<(), sift_host::SiftError> {
    let mut stored: usize = 0;
    let mut isnull = true;
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe {
        sift_r3_opt_rel_stored_relopts_try(index, &mut stored, &mut isnull, eb)
    })?;
    if isnull {
        return Ok(());
    }
    let had = untransform_pairs(before)?;
    let cur = untransform_pairs(stored)?;
    for (name, val) in cur {
        if !FORMAT1_ONLY_RELOPTS.contains(&name.as_str()) {
            continue;
        }
        let written = match had.iter().find(|(k, _)| k == &name) {
            Some((_, old_val)) => old_val != &val,
            None => true,
        };
        if written {
            let c_name = CString::new(name).unwrap_or_default();
            crate::guard::host_try(|eb| {
                // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_opt_removed_notice_try(c_name.as_ptr(), eb) }
            })?;
        }
    }
    Ok(())
}

/// Entrypoint for `sift_col_warn_f2_deprecated_relopts`.
///
/// # Safety
/// `index` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_warn_f2_deprecated_relopts(
    index: *mut c_void,
    before: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, { warn_f2_deprecated_impl(index, before) })
}

/// Entrypoint for `sift_col_warn_f2_build_relopts`.
///
/// # Safety
/// `heap`, `index`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_warn_f2_build_relopts(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut fresh = false;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_opt_is_build_fresh_try(heap, index, &mut fresh, eb) }
        })?;
        if fresh {
            warn_f2_deprecated_impl(index, 0)?;
        }
        Ok(())
    })
}

/// Entrypoint for `am_col_amoptions`.
///
/// # Safety
/// `out` and `err` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_amoptions(
    reloptions: usize,
    validate: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut o: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_opt_build_reloptions_try(reloptions, validate, &mut o, eb) }
        })?;
        let mut compact_l0: c_int = -1;
        let mut dead_sf: f64 = -1.0;
        let mut superunit: c_int = 0;
        let mut ko_str: *const c_char = ptr::null();
        let mut track_str: *mut c_char = ptr::null_mut();
        if !o.is_null() {
            // SAFETY: reads parsed `SiftColOptions` fields.
            unsafe {
                sift_r3_opt_read_fields(
                    o,
                    &mut compact_l0,
                    &mut dead_sf,
                    &mut superunit,
                    &mut ko_str,
                    &mut track_str,
                );
            }
        }
        if validate && !o.is_null() && compact_l0 != -1 && compact_l0 < 2 {
            return Err(raise_pg_err(
                R3_ERR_INVALID_PARAM,
                "compact_l0_threshold must be -1 or at least 2",
                None,
                None,
            ));
        }
        if validate && !o.is_null() && dead_sf < 0.0 && dead_sf != -1.0 {
            return Err(raise_pg_err(
                R3_ERR_INVALID_PARAM,
                "dead_scale_factor must be -1 or between 0 and 1",
                None,
                None,
            ));
        }
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_opt_check_alter_gate_try(validate, eb) }
        })?;
        if !o.is_null() {
            // SAFETY: copies alias offsets inside `SiftColOptions`.
            unsafe { sift_r3_opt_apply_aliases(o) };
        }
        if validate && !o.is_null() && reloptions != 0 {
            for (name, _) in untransform_pairs(reloptions)? {
                match name.as_str() {
                    "rollup" => {
                        crate::guard::host_try(|eb| {
                            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                            unsafe {
                                sift_r3_opt_alias_notice_try(
                                    c"rollup".as_ptr(),
                                    c"rollup_leaves".as_ptr(),
                                    eb,
                                )
                            }
                        })?;
                    }
                    "rollup_dims" => {
                        crate::guard::host_try(|eb| {
                            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                            unsafe {
                                sift_r3_opt_alias_notice_try(
                                    c"rollup_dims".as_ptr(),
                                    c"rollup_columns".as_ptr(),
                                    eb,
                                )
                            }
                        })?;
                    }
                    "key_cut_rows" | "point_columns" | "order_columns" => {
                        let c_name = CString::new(name).unwrap_or_default();
                        // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                        host_try(|eb| unsafe {
                            sift_r3_opt_removed_notice_try(c_name.as_ptr(), eb)
                        })?;
                    }
                    _ => {}
                }
            }
        }
        // SAFETY: reads `sift_limit(super_fan_max, SIFT_SUPER_MAX_FAN)`.
        let fan_max = unsafe { sift_r3_opt_super_fan_max() };
        if validate && !o.is_null() && (superunit == 1 || i64::from(superunit) > fan_max) {
            return Err(raise_pg_err(
                R3_ERR_INVALID_PARAM,
                &format!(
                    "superunit must be 0 or between {SIFT_SUPER_MIN_FAN} and {}",
                    fan_max as c_int
                ),
                None,
                None,
            ));
        }
        if !o.is_null() && !ko_str.is_null() {
            // SAFETY: `ko_str` points inside `o`.
            let spec = unsafe { cstr_str(ko_str) };
            if !spec.is_empty() && spec != "off" && spec != "auto" {
                let (autochosen, sub) = match spec.strip_prefix("auto:") {
                    Some(rest) => (true, rest),
                    None => (false, spec),
                };
                let (items, n, syn_err) = parse_key_order_sub(sub)?;
                if !syn_err.is_null() {
                    return Err(raise_pg_err(
                        R3_ERR_INVALID_PARAM,
                        &format!("invalid value for key_order: \"{spec}\""),
                        None,
                        None,
                    ));
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: host callback repallocs `o`, appends names, and frees `items[i].name`.
                    unsafe {
                        sift_r3_opt_expand_key_order_try(&mut o, items.as_ptr(), n, autochosen, eb)
                    }
                })?;
                // SAFETY: reads fields from possibly moved `o`.
                unsafe {
                    sift_r3_opt_read_fields(
                        o,
                        &mut compact_l0,
                        &mut dead_sf,
                        &mut superunit,
                        &mut ko_str,
                        &mut track_str,
                    );
                }
            }
        }
        if !o.is_null() && !track_str.is_null() {
            // SAFETY: `track_str` points into mutable bytea `o`.
            let s = unsafe { cstr_str(track_str) };
            if s.starts_with('"') {
                let (unquoted, _) = ident_take(s, "")?;
                let ubytes = unquoted.as_bytes();
                // SAFETY: `ubytes.len() <= s.len()`, writing in-place into `track_str`.
                unsafe {
                    ptr::copy_nonoverlapping(ubytes.as_ptr(), track_str.cast::<u8>(), ubytes.len());
                    *track_str.cast::<u8>().add(ubytes.len()) = 0;
                }
            }
        }
        // SAFETY: caller provides writable `out`.
        unsafe { *out = o };
        Ok(())
    })
}

use crate::r3_col_ffi::pg_prim::sift_cpg_pfree as sift_r3_opt_pfree;
