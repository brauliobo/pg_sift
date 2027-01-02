//! Fast `sift.json_build_object(VARIADIC "any")` SQL function ported from `postgres/rt/hooks.c`.

use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use sift_abi::pg::{NAMEOID, TEXTOID, VARCHAROID};
use sift_host::pg_consts::UNKNOWNOID;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::sql_call::SqlText;
use sift_pg_base::pg::{PgError, SqlCall, SqlState, guard, pg_entry};
use sift_pg_sys::pg as pg_sys;
use std::io::Write as _;

const JSONTYPE_BOOL: u32 = 1;
const JSONTYPE_NUMERIC: u32 = 2;
const JSONTYPE_JSON: u32 = 6;
const JSONTYPE_JSONB: u32 = 7;
const JSONTYPE_ARRAY: u32 = 8;
const JSONTYPE_COMPOSITE: u32 = 9;
const JSONTYPE_CAST: u32 = 10;
const JSONTYPE_OTHER: u32 = 11;

const F_INT2OUT: u32 = 39;
const F_INT4OUT: u32 = 43;
const F_FLOAT8OUT: u32 = 215;
const F_JSON_OUT: u32 = 322;
const F_INT8OUT: u32 = 461;

const FUNC_MAX_ARGS: usize = 100;

#[repr(C)]
struct JbSlot {
    cat: pg_sys::JsonTypeCategory,
    outf: pg_sys::Oid,
    raw: bool,
    stable: bool,
    pre: *mut u8,
    prelen: usize,
    out: pg_sys::FmgrInfo,
}

#[repr(C)]
struct JbCache {
    epoch: u64,
    n: usize,
    direct: bool,
    types: *mut pg_sys::Oid,
    slot: *mut JbSlot,
}

static JB_GEN: AtomicU64 = AtomicU64::new(1);
static JB_REGISTERED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn jb_invalidate(_arg: usize, _cacheid: c_int, _hashvalue: u32) {
    JB_GEN.fetch_add(1, Ordering::Relaxed);
}

fn push_escaped_json(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b'"');
    for &b in bytes {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x0c => out.extend_from_slice(b"\\f"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x00..=0x1f => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                out.extend_from_slice(&[b'\\', b'u', b'0', b'0', HEX[(b >> 4) as usize], HEX[(b & 0xf) as usize]]);
            }
            _ => out.push(b),
        }
    }
    out.push(b'"');
}

fn push_number(out: &mut Vec<u8>, outf: u32, v: pg_sys::Datum) -> bool {
    match outf {
        F_INT2OUT => {
            let _ = write!(out, "{}", v as i16);
            true
        }
        F_INT4OUT => {
            let _ = write!(out, "{}", v as i32);
            true
        }
        F_INT8OUT => {
            let _ = write!(out, "{}", v as i64);
            true
        }
        F_FLOAT8OUT => {
            let f = f64::from_bits(v as u64);
            // SAFETY: `extra_float_digits` is a backend-local PostgreSQL GUC integer.
            if unsafe { pg_sys::extra_float_digits } <= 0 || !f.is_finite() {
                return false;
            }
            let mut buf = [0u8; 32];
            // SAFETY: `double_to_shortest_decimal_buf` writes at most 32 bytes into `buf`.
            let len = unsafe { pg_sys::double_to_shortest_decimal_buf(f, buf.as_mut_ptr().cast()) };
            if len > 0 && (len as usize) <= buf.len() {
                out.extend_from_slice(&buf[..len as usize]);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn text_datum_bytes(d: pg_sys::Datum) -> Result<Vec<u8>, PgError> {
    Ok(sift_pg_base::pg::exprs::text_bytes(d)?)
}

fn push_value(out: &mut Vec<u8>, slot: &mut JbSlot, v: pg_sys::Datum, isnull: bool, key: bool) -> Result<(), PgError> {
    if isnull {
        out.extend_from_slice(b"null");
        return Ok(());
    }
    if slot.raw {
        // SAFETY: `raw` is set only for `UNKNOWNOID` arguments, which are NUL-terminated C strings.
        let bytes = unsafe { CStr::from_ptr(v as *const c_char) }.to_bytes();
        push_escaped_json(out, bytes);
        return Ok(());
    }
    match slot.cat.0 {
        JSONTYPE_BOOL => {
            if key {
                out.push(b'"');
            }
            out.extend_from_slice(if (v as u8) != 0 { b"true" } else { b"false" });
            if key {
                out.push(b'"');
            }
            return Ok(());
        }
        JSONTYPE_OTHER => {
            let s = guard(|| unsafe { pg_sys::OutputFunctionCall(&raw mut slot.out, v) })?;
            let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
            push_escaped_json(out, bytes);
            return Ok(());
        }
        JSONTYPE_JSON if !key => {
            if slot.outf == F_JSON_OUT {
                out.extend_from_slice(&text_datum_bytes(v)?);
                return Ok(());
            }
            let s = guard(|| unsafe { pg_sys::OutputFunctionCall(&raw mut slot.out, v) })?;
            out.extend_from_slice(unsafe { CStr::from_ptr(s) }.to_bytes());
            return Ok(());
        }
        JSONTYPE_NUMERIC => {
            if key {
                let s = guard(|| unsafe { pg_sys::OutputFunctionCall(&raw mut slot.out, v) })?;
                out.push(b'"');
                out.extend_from_slice(unsafe { CStr::from_ptr(s) }.to_bytes());
                out.push(b'"');
                return Ok(());
            }
            if push_number(out, slot.outf, v) {
                return Ok(());
            }
        }
        _ => {}
    }
    if key && matches!(slot.cat.0, JSONTYPE_ARRAY | JSONTYPE_COMPOSITE | JSONTYPE_JSON | JSONTYPE_JSONB | JSONTYPE_CAST)
    {
        return Err(PgError::new(
            SqlState::new(b"22023"),
            "sift.json_build_object: key value must be scalar, not array, composite, or json",
        ));
    }
    let d = guard(|| unsafe { pg_sys::datum_to_json(v, slot.cat, slot.outf) })?;
    out.extend_from_slice(&text_datum_bytes(d)?);
    Ok(())
}

unsafe fn jb_fill(
    c: &mut JbCache,
    cx: pg_sys::MemoryContext,
    types: &[pg_sys::Oid],
    epoch: u64,
) -> Result<(), PgError> {
    unsafe {
        if !c.types.is_null() {
            if !c.slot.is_null() {
                for slot in opt_slice(c.slot, c.n) {
                    if !slot.pre.is_null() {
                        pg_sys::pfree(slot.pre.cast());
                    }
                }
                pg_sys::pfree(c.slot.cast());
            }
            pg_sys::pfree(c.types.cast());
            c.types = ptr::null_mut();
            c.slot = ptr::null_mut();
            c.n = 0;
        }
        let n = types.len();
        let types_bytes = n.max(1) * size_of::<pg_sys::Oid>();
        let slots_bytes = n.max(1) * size_of::<JbSlot>();
        c.types = guard(|| pg_sys::MemoryContextAlloc(cx, types_bytes))?.cast();
        c.slot = guard(|| pg_sys::MemoryContextAllocZero(cx, slots_bytes))?.cast();
        c.n = 0;
        let out_types = opt_slice_mut(c.types, n);
        let out_slots = opt_slice_mut(c.slot, n);
        for (i, &ty) in types.iter().enumerate() {
            if ty == pg_sys::InvalidOid {
                return Err(PgError::new(
                    SqlState::new(b"22023"),
                    "sift.json_build_object: could not determine input data type",
                ));
            }
            let s = &mut out_slots[i];
            guard(|| pg_sys::json_categorize_type(ty, false, &raw mut s.cat, &raw mut s.outf))?;
            if s.outf != pg_sys::InvalidOid {
                guard(|| pg_sys::fmgr_info_cxt(s.outf, &raw mut s.out, cx))?;
            }
            out_types[i] = ty;
        }
        c.n = n;
        c.epoch = epoch;
        Ok(())
    }
}

unsafe fn jb_const_string_arg(flinfo: *mut pg_sys::FmgrInfo, i: usize) -> Result<bool, PgError> {
    unsafe {
        let fn_expr = (*flinfo).fn_expr;
        if fn_expr.is_null() || (*fn_expr).type_ != pg_sys::NodeTag::T_FuncExpr {
            return Ok(false);
        }
        let args = (*fn_expr.cast::<pg_sys::FuncExpr>()).args;
        let arg = sift_pg_sys::pg_list_nth_ptr::<pg_sys::Node>(args, i).unwrap_or(ptr::null_mut());
        if arg.is_null() || (*arg).type_ != pg_sys::NodeTag::T_Const {
            return Ok(false);
        }
        let ty = guard(|| pg_sys::exprType(arg))?;
        Ok(matches!(ty, TEXTOID | VARCHAROID | UNKNOWNOID | NAMEOID))
    }
}

#[pg_entry(sql)]
pub fn sift_json_build_object(call: SqlCall<'_>) -> Result<Option<SqlText>, PgError> {
    if !JB_REGISTERED.swap(true, Ordering::Relaxed) {
        let layout = sift_pg_sys::pg_layout();
        crate::crt::dispatch::sift_syscache_register(layout.typeoid as i32, Some(jb_invalidate), 0);
        crate::crt::dispatch::sift_syscache_register(layout.castsourcetarget as i32, Some(jb_invalidate), 0);
    }
    let fcinfo = call.host().as_ptr().cast::<pg_sys::FunctionCallInfoBaseData>();
    // SAFETY: `fcinfo` and its `flinfo` belong to the active PostgreSQL function call.
    unsafe {
        let flinfo = (*fcinfo).flinfo;
        let fn_mcxt = (*flinfo).fn_mcxt;
        let mut nargs = usize::from((*fcinfo).nargs.unsigned_abs());
        if (*flinfo).fn_extra.is_null() {
            (*flinfo).fn_extra = guard(|| pg_sys::MemoryContextAllocZero(fn_mcxt, size_of::<JbCache>()))?;
        }
        let c = &mut *(*flinfo).fn_extra.cast::<JbCache>();
        let epoch = JB_GEN.load(Ordering::Relaxed);
        let mut own = [0usize; FUNC_MAX_ARGS];
        let mut own_null = [false; FUNC_MAX_ARGS];
        let (mut args_p, mut nulls_p) = (ptr::null_mut::<pg_sys::Datum>(), ptr::null_mut::<bool>());
        if !(c.direct && c.epoch == epoch && c.n == nargs) {
            let direct = !guard(|| pg_sys::get_fn_expr_variadic(flinfo))?;
            let mut types_p = ptr::null_mut::<pg_sys::Oid>();
            let got = guard(|| {
                pg_sys::extract_variadic_args(fcinfo, 0, true, &raw mut args_p, &raw mut types_p, &raw mut nulls_p)
            })?;
            if got < 0 {
                return Ok(None);
            }
            nargs = got as usize;
            if nargs % 2 != 0 {
                return Err(PgError::new(
                    SqlState::new(b"22023"),
                    "sift.json_build_object: argument list must have even number of elements",
                )
                .hint("The arguments of json_build_object() must consist of alternating keys and values."));
            }
            let types = opt_slice(types_p, nargs);
            let cur_types = opt_slice(c.types, c.n);
            if c.epoch != epoch || c.n != nargs || cur_types != types {
                jb_fill(c, fn_mcxt, types, epoch)?;
            }
            let slots = opt_slice_mut(c.slot, nargs);
            for (i, slot) in slots.iter_mut().enumerate() {
                slot.raw = direct && guard(|| pg_sys::get_fn_expr_argtype(flinfo, i as c_int))? == UNKNOWNOID;
                slot.stable = direct && i % 2 == 0 && jb_const_string_arg(flinfo, i)?;
            }
            c.direct = direct;
        }
        let (args, nulls): (&[pg_sys::Datum], &[bool]) = if c.direct {
            let raw_args = opt_slice((*fcinfo).args.as_ptr(), nargs);
            for i in 0..nargs {
                own[i] = raw_args[i].value;
                own_null[i] = raw_args[i].isnull;
            }
            (&own[..nargs], &own_null[..nargs])
        } else {
            (opt_slice(args_p, nargs), opt_slice(nulls_p, nargs))
        };

        let mut out = Vec::with_capacity(256);
        out.push(b'{');
        let slots = opt_slice_mut(c.slot, nargs);
        for i in (0..nargs).step_by(2) {
            if !slots[i].pre.is_null() {
                out.extend_from_slice(opt_slice(slots[i].pre, slots[i].prelen));
            } else {
                let start = out.len();
                if i > 0 {
                    out.extend_from_slice(b", ");
                }
                if nulls[i] {
                    return Err(PgError::new(
                        SqlState::new(b"22004"),
                        "sift.json_build_object: null value not allowed for object key",
                    ));
                }
                push_value(&mut out, &mut slots[i], args[i], false, true)?;
                out.extend_from_slice(b" : ");
                if slots[i].stable {
                    let prelen = out.len() - start;
                    let pre = guard(|| pg_sys::MemoryContextAlloc(fn_mcxt, prelen))?.cast::<u8>();
                    sift_pg_base::guard::copy_opt(out[start..].as_ptr(), pre, prelen);
                    slots[i].pre = pre;
                    slots[i].prelen = prelen;
                }
            }
            push_value(&mut out, &mut slots[i + 1], args[i + 1], nulls[i + 1], false)?;
        }
        out.push(b'}');
        Ok(Some(SqlText::new(&out)?))
    }
}
