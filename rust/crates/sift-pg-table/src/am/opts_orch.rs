use crate::am::opts::{Edit, change_option, config_get_rs, opt_rel_open, opt_require_any_priv, parse_bool_rs};
use crate::common::{
    TABLE_ERR_INVALID_PARAM, TABLE_ERR_UNDEFINED_OBJECT, cstr_str, raise_pg_err, tbl_pg_val, tbl_pg_void,
};
use crate::f2::leaf::F1_OPT_META;
use crate::f2::{leaf_fast, pg};
use crate::row::cost_opts::{sift_rs_tbl_f1_opt_check_int, sift_rs_tbl_f1_opt_find};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::LockMode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt as _};
use sift_table_f1::options::{OPTION_NAMES, format_int_text};
use std::borrow::Cow;
use std::ffi::{CStr, CString};

const SIFT_TBLOPT_COMPRESSION: c_int = 9;
const SIFT_TBLOPT_KEY_ORDER: c_int = 16;
pub unsafe extern "C" fn sift_tbl_f2_option_default(name: *const c_char, setting: *mut *const c_char) -> *mut c_char {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let (pct, auto) = leaf_fast::f2_defaults();
            let def = sift_table_f2::options::option_default(cstr_str(name), pct, auto);
            let guc = match def.cluster_setting {
                Some("sift.dead_rewrite_pct") => c"sift.dead_rewrite_pct".as_ptr(),
                Some("sift.async_maintenance") => c"sift.async_maintenance".as_ptr(),
                _ => ptr::null(),
            };
            sift_pg_base::guard::write_opt(setting, guc);
            crate::common::pg_strdup_in(ptr::null_mut(), def.value.as_bytes())
        })
    }
}
pub fn f1_opt_require_rs(name: &CStr) -> Result<c_int, SiftError> {
    let id = sift_rs_tbl_f1_opt_find(name);
    if id >= 0 {
        return Ok(id);
    }
    let names = OPTION_NAMES.map(|n| n.to_string_lossy()).join(", ");
    let nm = name.to_str().unwrap_or("");
    Err(raise_pg_err(
        TABLE_ERR_UNDEFINED_OBJECT,
        &format!("\"{nm}\" is not a per-table option of a sift_table"),
        None,
        Some(&format!("The options are: {names}.")),
    ))
}
fn f1_opt_invalid_err(id: c_int, value: &str, detail: Option<&str>) -> SiftError {
    let nm = OPTION_NAMES[id as usize].to_string_lossy();
    raise_pg_err(
        TABLE_ERR_INVALID_PARAM,
        &format!("invalid value for the option \"{nm}\" of a sift_table: \"{value}\""),
        detail.filter(|d| !d.is_empty()),
        None,
    )
}
fn f1_opt_check_rs<'a>(id: c_int, value: &'a CStr) -> Result<Cow<'a, CStr>, SiftError> {
    let val = value.to_str().unwrap_or("");
    let (kind, unit, min, max) = F1_OPT_META[id as usize];
    match kind {
        0 => {
            let (ok, on) = parse_bool_rs(value)?;
            if !ok {
                return Err(f1_opt_invalid_err(id, val, None));
            }
            Ok(Cow::Borrowed(if on { c"on" } else { c"off" }))
        }
        1 => {
            let parsed = pg::parse_integer(value.as_ptr(), unit as i32)?;
            if !parsed.ok {
                let hint = unsafe { sift_pg_base::guard::opt_cstr(parsed.hint.cast()) };
                return Err(f1_opt_invalid_err(id, val, hint));
            }
            sift_rs_tbl_f1_opt_check_int(id, parsed.value, min, max as i32)
                .map_err(|detail| f1_opt_invalid_err(id, val, Some(&detail)))?;
            let text = CString::new(format_int_text(parsed.value, unit as i32))
                .map_err(|_| SiftError::invariant("integer option contains NUL"))?;
            Ok(Cow::Owned(text))
        }
        _ => {
            if id == SIFT_TBLOPT_COMPRESSION {
                pg::validate_compression(value.as_ptr())?
            }
            Ok(Cow::Borrowed(value))
        }
    }
}
pub unsafe extern "C" fn sift_tbl_f1_option_default(name: *const c_char, setting: *mut *const c_char) -> *mut c_char {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            *setting = ptr::null();
            let id = f1_opt_require_rs(if name.is_null() { c"" } else { CStr::from_ptr(name) })? as usize;
            let (kind, unit, _, _) = F1_OPT_META[id];
            match kind {
                0 => crate::common::pg_strdup_in(
                    ptr::null_mut(),
                    if leaf_fast::f1_default_bool(id) { b"on" } else { b"off" },
                ),
                1 => {
                    let text = format_int_text(leaf_fast::f1_default_i32(id), unit as i32);
                    crate::common::pg_strdup_in(ptr::null_mut(), text.as_bytes())
                }
                _ => crate::common::pg_strdup_in(ptr::null_mut(), leaf_fast::f1_default_text(id).to_bytes()),
            }
        })
    }
}
fn edit_lock(paths: bool) -> LockMode {
    if paths { LockMode::ACCESS_EXCLUSIVE } else { LockMode::SHARE_UPDATE_EXCLUSIVE }
}
pub extern "C" fn sift_tbl_set_option_rs(relid: u32, name: Option<PgRef<'_, c_char>>, val: Option<PgRef<'_, c_char>>) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let name = name.map_or(c"", |p| CStr::from_ptr(p.as_ptr()));
            let value = val.map_or(c"", |p| CStr::from_ptr(p.as_ptr()));
            let (rel, _, check) = opt_rel_open(relid, Some(c"sift.table_set_option()"), edit_lock(name == c"paths"))?;
            if check {
                let ops = pg::format_ops(rel.as_ptr())?;
                let mut why: *const c_char = ptr::null();
                if !pg::option_check(ops, rel.as_ptr(), name.as_ptr(), val.as_ptr(), (&raw mut why).cast())? {
                    let nstr = name.to_str().unwrap_or("");
                    let rname = leaf_fast::relation_name(&rel);
                    let w = cstr_str(why);
                    return Err(raise_pg_err(
                        TABLE_ERR_INVALID_PARAM,
                        &format!("option \"{nstr}\" of sift_table \"{rname}\": {w}"),
                        None,
                        None,
                    ));
                }
                return change_option(relid, Edit::Set(name, value));
            }
            let id = f1_opt_require_rs(name)?;
            let key = OPTION_NAMES[id as usize];
            if id == SIFT_TBLOPT_KEY_ORDER {
                let canonical = crate::host::key_order_check_rs(&rel, value)?;
                let canonical = canonical.as_c_str();
                change_option(relid, Edit::Set(key, canonical))?;
                crate::host::key_order_notice_rs(&rel, canonical)
            } else {
                change_option(relid, Edit::Set(key, &f1_opt_check_rs(id, value)?))
            }
        })
    }
}
fn require_option(rel: &HostRel, known: bool, name: &CStr) -> Result<(), SiftError> {
    if !known {
        f1_opt_require_rs(name)?;
    } else if !pg::option_known(pg::format_ops(rel.as_ptr())?, name.as_ptr())? {
        let nm = name.to_str().unwrap_or("");
        return Err(raise_pg_err(
            TABLE_ERR_UNDEFINED_OBJECT,
            &format!("\"{nm}\" is not a per-table option of a sift_table"),
            None,
            None,
        ));
    }
    Ok(())
}
pub extern "C" fn sift_tbl_reset_option_rs(relid: u32, name: Option<PgRef<'_, c_char>>) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let name = name.map(|p| CStr::from_ptr(p.as_ptr()));
            let paths = name.is_none_or(|n| n == c"paths");
            let (rel, known, _) = opt_rel_open(relid, Some(c"sift.table_reset_option()"), edit_lock(paths))?;
            if let Some(key) = name {
                require_option(&rel, known, key)?
            }
            if paths && config_get_rs(relid, c"paths")?.is_some() {
                pg::paths_changed(pg::format_ops(rel.as_ptr())?, rel.as_ptr())?;
            }
            change_option(relid, Edit::Reset(name))
        })
    }
}
pub extern "C" fn sift_tbl_opt_stored_rs(
    relid: u32,
    name: Option<PgRef<'_, c_char>>,
    effective: bool,
) -> Option<PgRef<'static, sift_abi::handles::Varlena>> {
    unsafe {
        PgRef::from_raw(
            tbl_pg_val(ptr::null_mut(), || {
                let name = name.map_or(c"", |p| CStr::from_ptr(p.as_ptr()));
                let (rel, known, _) = opt_rel_open(relid, None, LockMode::ACCESS_SHARE)?;
                require_option(&rel, known, name)?;
                opt_require_any_priv(&rel)?;
                if let Some(stored) = config_get_rs(relid, name)? {
                    return pg::option_text(stored.as_ptr());
                }
                if !effective {
                    return Ok(ptr::null_mut());
                }
                let mut setting: *const c_char = ptr::null();
                let d = pg::option_default(pg::format_ops(rel.as_ptr())?, name.as_ptr(), (&raw mut setting).cast())?;
                if d.is_null() { Ok(ptr::null_mut()) } else { pg::option_text(d) }
            })
            .cast(),
        )
    }
}
