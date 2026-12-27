//! Direct Rust orchestration and C-ABI entrypoints for Format 1 and Format 2
//! per-table options (`table_opts_bridge.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am::opts_leaf::opts_op_impl;
use crate::common::{
    TABLE_ERR_INVALID_PARAM, TABLE_ERR_UNDEFINED_OBJECT, cstr_str, raise_pg_err, tbl_pg_val,
    tbl_pg_void,
};
use crate::row::cost_opts::{
    sift_rs_tbl_f1_opt_check_int, sift_rs_tbl_f1_opt_find, sift_rs_tbl_f1_opt_int_text,
    sift_rs_tbl_f1_opt_name, sift_rs_tbl_f2_check_compression, sift_rs_tbl_f2_option_default,
    sift_rs_tbl_f2_option_kind,
};

const F2_OPT_TEXT: u8 = 0;
const F2_OPT_BOOL: u8 = 1;
const F2_OPT_PCT: u8 = 2;
const F2_OPT_KB: u8 = 3;
const F2_OPT_MB: u8 = 4;
const F2_OPT_L0: u8 = 5;
const F2_OPT_SCALE: u8 = 6;

const F2_DOC_KINDS: [u8; 13] = [
    F2_OPT_TEXT,
    F2_OPT_TEXT,
    F2_OPT_TEXT,
    F2_OPT_PCT,
    F2_OPT_BOOL,
    F2_OPT_TEXT,
    F2_OPT_TEXT,
    F2_OPT_TEXT,
    F2_OPT_TEXT,
    F2_OPT_TEXT,
    F2_OPT_TEXT,
    F2_OPT_L0,
    F2_OPT_SCALE,
];
const F2_HID_KINDS: [u8; 13] = [
    F2_OPT_KB,
    F2_OPT_BOOL,
    F2_OPT_BOOL,
    F2_OPT_BOOL,
    F2_OPT_BOOL,
    F2_OPT_BOOL,
    F2_OPT_BOOL,
    F2_OPT_BOOL,
    F2_OPT_BOOL,
    F2_OPT_PCT,
    F2_OPT_MB,
    F2_OPT_BOOL,
    F2_OPT_BOOL,
];
use crate::am::opts_leaf::SIFT_TBLOPT_N;
const SIFT_TBLOPT_COMPRESSION: c_int = 9;
const SIFT_TBLOPT_KEY_ORDER: c_int = 16;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COptsOp {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub cp0: *const c_char,
    pub cp1: *const c_char,
    pub i0: c_int,
    pub i1: c_int,
    pub i2: c_int,
    pub u32_0: u32,
    pub b0: bool,
    pub b1: bool,
    pub _pad: [u8; 2],
}

impl Default for COptsOp {
    fn default() -> Self {
        Self {
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            cp0: ptr::null(),
            cp1: ptr::null(),
            i0: 0,
            i1: 0,
            i2: 0,
            u32_0: 0,
            b0: false,
            b1: false,
            _pad: [0; 2],
        }
    }
}

#[inline]
fn opts_op(op: c_int, io: &mut COptsOp) -> Result<(), SiftError> {
    opts_op_impl(op, io)
}

fn f2_option_check_rs(
    name: *const c_char,
    value: *const c_char,
    why: *mut *const c_char,
) -> Result<bool, SiftError> {
    // SAFETY: `name` and `value` are valid NUL-terminated C strings.
    unsafe {
        let k = sift_rs_tbl_f2_option_kind(name);
        if k < 0 {
            *why = c"no such option".as_ptr();
            return Ok(false);
        }
        let kind = if k < 100 {
            F2_DOC_KINDS[k as usize]
        } else {
            F2_HID_KINDS[(k - 100) as usize]
        };
        let mut vio = COptsOp {
            cp0: value,
            i0: c_int::from(kind),
            ..Default::default()
        };
        opts_op(1, &mut vio)?;
        if !vio.b0 {
            *why = c"the value does not fit the type of the option".as_ptr();
            return Ok(false);
        }
        if k == 0 && !sift_rs_tbl_f2_check_compression(value) {
            *why = c"compression is a policy (auto, none, lz4[:level], zstd[:level]) or a list \"policy; column=policy; ...\"".as_ptr();
            return Ok(false);
        }
        let vstr = cstr_str(value);
        if (k == 1 && vstr != "off" && vstr != "auto")
            || (k == 5 && vstr != "off")
            || (k == 6 && vstr != "off" && vstr != "auto" && vstr != "auto:")
            || k == 8
            || k == 9
            || k == 10
        {
            let mut sio = COptsOp {
                cp0: value,
                i0: k,
                ..Default::default()
            };
            opts_op(2, &mut sio)?;
            if !sio.b0 {
                *why = sio.cp1;
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_option_check_set`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_option_check_set(
    rel: *mut HostRel,
    name: *const c_char,
    value: *const c_char,
    why: *mut *const c_char,
) -> bool {
    // SAFETY: validates option in Rust and delegates PG catalog/schema checks via leaf ops.
    unsafe {
        tbl_pg_val(rel, || {
            if !f2_option_check_rs(name, value, why)? {
                return Ok(false);
            }
            let nstr = cstr_str(name);
            let k = sift_rs_tbl_f2_option_kind(name);
            if nstr == "key_order" || nstr == "scope" || nstr == "sketches" || nstr == "preagg" {
                let mut cio = COptsOp {
                    p0: rel.cast(),
                    cp0: value,
                    i0: k,
                    ..Default::default()
                };
                opts_op(3, &mut cio)?;
                if !cio.b0 {
                    *why = cio.cp1;
                    return Ok(false);
                }
            }
            if nstr == "paths" {
                let mut pio = COptsOp {
                    p0: rel.cast(),
                    cp0: value,
                    ..Default::default()
                };
                opts_op(4, &mut pio)?;
            }
            if k >= 100 {
                let mut nio = COptsOp {
                    p0: rel.cast(),
                    cp0: name,
                    ..Default::default()
                };
                opts_op(5, &mut nio)?;
            }
            Ok(true)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_option_default`.
///
/// # Safety
/// `name` and `setting` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_option_default(
    name: *const c_char,
    setting: *mut *const c_char,
) -> *mut c_char {
    // SAFETY: reads cluster GUCs via leaf op and returns Rust-formatted default.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let mut gio = COptsOp::default();
            opts_op(6, &mut gio)?;
            Ok(sift_rs_tbl_f2_option_default(name, gio.i0, gio.b0, setting))
        })
    }
}

pub fn f1_opt_require_rs(name: *const c_char) -> Result<c_int, SiftError> {
    // SAFETY: looks up F1 option id and formats full list on error.
    unsafe {
        let id = sift_rs_tbl_f1_opt_find(name);
        if id >= 0 {
            return Ok(id);
        }
        let mut names = String::new();
        for i in 0..SIFT_TBLOPT_N as i32 {
            if i > 0 {
                names.push_str(", ");
            }
            names.push_str(cstr_str(sift_rs_tbl_f1_opt_name(i)));
        }
        let nm = cstr_str(name);
        Err(raise_pg_err(
            TABLE_ERR_UNDEFINED_OBJECT,
            &format!("\"{nm}\" is not a per-table option of a sift_table"),
            None,
            Some(&format!("The options are: {names}.")),
        ))
    }
}

fn f1_opt_invalid_err(id: c_int, value: *const c_char, detail: Option<&str>) -> SiftError {
    // SAFETY: reads static F1 option name and valid `value`.
    let (nm, val) = unsafe { (cstr_str(sift_rs_tbl_f1_opt_name(id)), cstr_str(value)) };
    raise_pg_err(
        TABLE_ERR_INVALID_PARAM,
        &format!("invalid value for the option \"{nm}\" of a sift_table: \"{val}\""),
        detail.filter(|d| !d.is_empty()),
        None,
    )
}

fn f1_opt_check_rs(id: c_int, value: *const c_char) -> Result<*mut c_char, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut io = COptsOp {
            cp0: value,
            i0: id,
            ..Default::default()
        };
        opts_op(7, &mut io)?;
        let kind = io.i0; // 0=bool, 1=int, 2=string
        if kind == 0 {
            if !io.b0 {
                return Err(f1_opt_invalid_err(id, value, None));
            }
            let mut dio = COptsOp {
                cp0: if io.b1 {
                    c"on".as_ptr()
                } else {
                    c"off".as_ptr()
                },
                ..Default::default()
            };
            opts_op(8, &mut dio)?;
            return Ok(dio.p0.cast());
        }
        if kind == 1 {
            if !io.b0 {
                let d = if io.cp1.is_null() {
                    None
                } else {
                    Some(cstr_str(io.cp1))
                };
                return Err(f1_opt_invalid_err(id, value, d));
            }
            let v = io.i1;
            let min_v = io.i2;
            let max_v = io.u32_0 as c_int;
            let unit_kind = io.p1 as usize as c_int;
            let mut eb = SiftErrBuf::zeroed();
            if sift_rs_tbl_f1_opt_check_int(id, v, min_v, max_v, &mut eb) != SiftStatus::Ok {
                let det = CStr::from_bytes_until_nul(&eb.detail)
                    .ok()
                    .and_then(|c| c.to_str().ok())
                    .unwrap_or("");
                return Err(f1_opt_invalid_err(id, value, Some(det)));
            }
            return Ok(sift_rs_tbl_f1_opt_int_text(v, unit_kind));
        }
        if id == SIFT_TBLOPT_COMPRESSION {
            let mut cio = COptsOp {
                cp0: value,
                ..Default::default()
            };
            opts_op(9, &mut cio)?;
        }
        let mut dio = COptsOp {
            cp0: value,
            ..Default::default()
        };
        opts_op(8, &mut dio)?;
        Ok(dio.p0.cast())
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f1_option_default`.
///
/// # Safety
/// `name` and `setting` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_option_default(
    name: *const c_char,
    setting: *mut *const c_char,
) -> *mut c_char {
    // SAFETY: validates option name and formats default text.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            *setting = ptr::null();
            let id = f1_opt_require_rs(name)?;
            let mut io = COptsOp {
                i0: id,
                ..Default::default()
            };
            opts_op(10, &mut io)?;
            if io.i0 == 1 {
                Ok(sift_rs_tbl_f1_opt_int_text(io.i1, io.i2))
            } else {
                Ok(io.p0.cast())
            }
        })
    }
}

/// Direct Rust implementation for `sift_table_set_option`.
///
/// # Safety
/// `name` and `val` must be valid C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_set_option_rs(
    relid: u32,
    name: *const c_char,
    val: *const c_char,
) {
    // SAFETY: validates option and writes catalog entry via leaf ops.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let nstr = cstr_str(name);
            let mut oio = COptsOp {
                u32_0: relid,
                b0: nstr == "paths",
                cp0: c"sift.table_set_option()".as_ptr(),
                ..Default::default()
            };
            opts_op(11, &mut oio)?;
            let rel = oio.p0;
            let has_check_set = oio.b1;
            let mut id: c_int = -1;
            let mut eff_name = name;
            let canon: *mut c_char = if has_check_set {
                let mut why: *const c_char = ptr::null();
                let mut cio = COptsOp {
                    p0: rel,
                    cp0: name,
                    cp1: val,
                    p1: (&raw mut why).cast(),
                    ..Default::default()
                };
                opts_op(12, &mut cio)?;
                if !cio.b0 {
                    let rname = cstr_str(sift_r3_host_rel_name(rel.cast()));
                    let w = cstr_str(why);
                    return Err(raise_pg_err(
                        TABLE_ERR_INVALID_PARAM,
                        &format!("option \"{nstr}\" of sift_table \"{rname}\": {w}"),
                        None,
                        None,
                    ));
                }
                val.cast_mut()
            } else {
                id = f1_opt_require_rs(name)?;
                eff_name = sift_rs_tbl_f1_opt_name(id);
                if id == SIFT_TBLOPT_KEY_ORDER {
                    let mut kio = COptsOp {
                        p0: rel,
                        cp0: val,
                        ..Default::default()
                    };
                    opts_op(13, &mut kio)?;
                    kio.p1.cast()
                } else {
                    f1_opt_check_rs(id, val)?
                }
            };
            let mut wio = COptsOp {
                p0: rel,
                u32_0: relid,
                cp0: eff_name,
                cp1: canon,
                b0: id == SIFT_TBLOPT_KEY_ORDER,
                ..Default::default()
            };
            opts_op(14, &mut wio)?;
            Ok(())
        });
    }
}

/// Direct Rust implementation for `sift_table_reset_option`.
///
/// # Safety
/// `name` may be null or a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_reset_option_rs(relid: u32, name: *const c_char) {
    // SAFETY: validates option name, triggers paths_changed if needed, and deletes catalog row.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let is_paths = name.is_null() || cstr_str(name) == "paths";
            let mut oio = COptsOp {
                u32_0: relid,
                b0: is_paths,
                cp0: c"sift.table_reset_option()".as_ptr(),
                ..Default::default()
            };
            opts_op(11, &mut oio)?;
            let rel = oio.p0;
            if !name.is_null() {
                if !oio.b0 {
                    let _ = f1_opt_require_rs(name)?;
                } else {
                    let mut kio = COptsOp {
                        p0: rel,
                        cp0: name,
                        ..Default::default()
                    };
                    opts_op(15, &mut kio)?;
                    if !kio.b0 {
                        let nm = cstr_str(name);
                        return Err(raise_pg_err(
                            TABLE_ERR_UNDEFINED_OBJECT,
                            &format!("\"{nm}\" is not a per-table option of a sift_table"),
                            None,
                            None,
                        ));
                    }
                }
            }
            let mut dio = COptsOp {
                p0: rel,
                u32_0: relid,
                cp0: name,
                b0: is_paths,
                ..Default::default()
            };
            opts_op(16, &mut dio)?;
            Ok(())
        });
    }
}

/// Direct Rust implementation for `sift_table_get_option` / `sift_table_option_stored`.
///
/// # Safety
/// `name` must be a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_opt_stored_rs(
    relid: u32,
    name: *const c_char,
    effective: bool,
) -> *mut c_void {
    // SAFETY: validates option name, checks privilege, reads stored or default value.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let mut io = COptsOp {
                u32_0: relid,
                cp0: name,
                b0: effective,
                ..Default::default()
            };
            opts_op(17, &mut io)?;
            if io.i0 == 1 {
                let _ = f1_opt_require_rs(name)?;
            } else if io.i0 == 2 {
                let nm = cstr_str(name);
                return Err(raise_pg_err(
                    TABLE_ERR_UNDEFINED_OBJECT,
                    &format!("\"{nm}\" is not a per-table option of a sift_table"),
                    None,
                    None,
                ));
            }
            Ok(io.p0)
        })
    }
}
