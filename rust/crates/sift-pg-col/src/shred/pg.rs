use crate::shred::abi::{
    CSiftShred, SIFT_SHRED_ASTEXT, SIFT_SHRED_FLOAT4, SIFT_SHRED_FLOAT8, SIFT_SHRED_INT2, SIFT_SHRED_INT8,
};
use crate::shred::core::{ShredKeyAction, ShredTarget};
use crate::shred::host::{
    HostFree, JbContainer, JbNumeric, JbVal, sift_r3_arr_iter_begin, sift_r3_arr_iter_end, sift_r3_arr_iter_next,
    sift_r3_check_stack_depth, sift_r3_int8_out,
};
use crate::shred::recheck::CSiftShredRecheck;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, TEXTOID, VARCHAROID};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_shred::dec::f8_exact_int;

const LOOKUP_RATIO: u32 = 3;
pub const JBV_NULL: c_int = 0;
pub const JBV_STRING: c_int = 1;
pub const JBV_NUMERIC: c_int = 2;
pub const JBV_BOOL: c_int = 3;
pub const JBV_BINARY: c_int = 0x12;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3JsonbVal {
    pub ty: c_int,
    pub boolean: bool,
    pub ptr: *const c_void,
    pub len: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3ArrElem {
    pub isnull: bool,
    pub is_int: bool,
    pub ival: i64,
    pub str_ptr: *const c_char,
    pub str_len: c_int,
    pub str_free_ptr: *mut c_void,
}

#[inline]
fn check_interrupts() -> Result<(), SiftError> {
    sift_pg_base::pg::check_interrupts()
}

fn numeric_fast_float(num: JbNumeric<'_>, scale: c_int, f4: bool) -> Option<f64> {
    const POWERS: [f64; 16] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15];
    if scale < 0 || scale > if f4 { 10 } else { 15 } {
        return None;
    }
    let v = num.exact_i64(scale)?;
    if f4 {
        if !(-16_777_216..=16_777_216).contains(&v) {
            return None;
        }
        Some(f64::from((v as f32) / (POWERS[scale as usize] as f32)))
    } else {
        if !(-1_000_000_000_000_000..=1_000_000_000_000_000).contains(&v) {
            return None;
        }
        Some((v as f64) / POWERS[scale as usize])
    }
}

fn walk_number(sh: &mut CSiftShred, num: JbNumeric<'_>) -> Result<(), SiftError> {
    let ShredTarget::Leaf(col) = sh.target() else {
        return sh.number(None);
    };
    let ty = sh.spec().cols.get(col).map_or(0, |c| c.ty);
    let scale = if (SIFT_SHRED_INT2..=SIFT_SHRED_FLOAT8).contains(&ty) { num.scale()? } else { 0 };
    if (SIFT_SHRED_INT2..=SIFT_SHRED_INT8).contains(&ty) {
        if scale != 0 {
            sh.number(None)
        } else if let Some(i) = num.exact_i64(0) {
            sh.number_i64(i)
        } else {
            sh.number_range()
        }
    } else if (ty == SIFT_SHRED_FLOAT4 || ty == SIFT_SHRED_FLOAT8)
        && let Some(f) = numeric_fast_float(num, scale, ty == SIFT_SHRED_FLOAT4)
    {
        sh.value_f64(f)
    } else if ty == SIFT_SHRED_FLOAT8 {
        let f = num.to_f64()?;
        if !f.is_finite() || (f8_exact_int(f) && num.exact_i64(0).is_none()) {
            sh.number_range()
        } else {
            sh.value_f64(if f == 0.0 { 0.0 } else { f })
        }
    } else if ty == SIFT_SHRED_FLOAT4 {
        if let Some(i) = num.exact_i64(0) {
            sh.value_f64(f64::from(i as f32))
        } else {
            num.with_text(|bytes| sh.number(Some(bytes)))?
        }
    } else if ty == SIFT_SHRED_ASTEXT {
        num.with_text(|bytes| sh.number(Some(bytes)))?
    } else {
        sh.number(None)
    }
}

fn lookup_members(
    sh: &mut CSiftShred,
    cont: JbContainer<'_>,
    nkeys: usize,
    mut rc: Option<&mut CSiftShredRecheck>,
) -> Result<(), SiftError> {
    for i in 0..nkeys {
        check_interrupts()?;
        let val = {
            let Some(kbytes) = sh.object_key(i) else {
                continue;
            };
            let Some(val) = cont.get_key(kbytes)? else {
                continue;
            };
            val
        };
        sh.select_object_key(i);
        walk_value(sh, val, rc.as_deref_mut())?;
    }
    Ok(())
}

fn walk_object(
    sh: &mut CSiftShred,
    cont: JbContainer<'_>,
    mut rc: Option<&mut CSiftShredRecheck>,
) -> Result<(), SiftError> {
    let nkeys = sh.object_keys_count();
    if nkeys > 0 && (cont.len() as u32) > LOOKUP_RATIO.saturating_mul(nkeys as u32) {
        return lookup_members(sh, cont, nkeys, rc);
    }
    for entry in cont.object_iter()? {
        let (key, val) = entry?;
        check_interrupts()?;
        let act = sh.key(key)?;
        if act == ShredKeyAction::Skip {
            continue;
        }
        walk_value(sh, val, rc.as_deref_mut())?;
        if act == ShredKeyAction::Stop {
            return Ok(());
        }
    }
    Ok(())
}

fn walk_array(
    sh: &mut CSiftShred,
    cont: JbContainer<'_>,
    mut rc: Option<&mut CSiftShredRecheck>,
) -> Result<(), SiftError> {
    for val in cont.array_iter() {
        let val = val?;
        check_interrupts()?;
        walk_value(sh, val, rc.as_deref_mut())?;
        if sh.is_full() {
            return Ok(());
        }
    }
    Ok(())
}

struct LeaveGuard<'a>(&'a mut CSiftShred);
impl Drop for LeaveGuard<'_> {
    fn drop(&mut self) {
        self.0.leave();
    }
}

fn walk_plain(sh: &mut CSiftShred, v: JbVal<'_>, rc: Option<&mut CSiftShredRecheck>) -> Result<(), SiftError> {
    match v {
        JbVal::Null => sh.null(),
        JbVal::Bool(b) => sh.bool_val(b),
        JbVal::String(s) => sh.string(s),
        JbVal::Numeric(num) => walk_number(sh, num),
        JbVal::Binary(cont) => {
            let is_array = cont.is_array();
            if !sh.enter(is_array)? {
                return Ok(());
            }
            let guard = LeaveGuard(sh);
            sift_r3_check_stack_depth()?;
            if is_array { walk_array(guard.0, cont, rc) } else { walk_object(guard.0, cont, rc) }
        }
    }
}

fn walk_value(sh: &mut CSiftShred, v: JbVal<'_>, rc: Option<&mut CSiftShredRecheck>) -> Result<(), SiftError> {
    let jbv = v.to_pg_jbv();
    // walk_plain drops its frame before the event and the borrowed JSONB value.
    let event = unsafe { super::host::EventGuard::enter(sh, &jbv) };
    let sh = &mut *event.shred;
    if let Some(rc) = rc {
        if !rc.value(sh, v)? {
            walk_plain(sh, v, Some(rc))?;
        }
        rc.settle(sh);
        Ok(())
    } else {
        walk_plain(sh, v, None)
    }
}

pub(crate) fn shred_value_rc(
    sh: &mut CSiftShred,
    cont: JbContainer<'_>,
    rc: Option<&mut CSiftShredRecheck>,
) -> Result<(), SiftError> {
    let val = if cont.is_scalar() { cont.extract_scalar()? } else { JbVal::Binary(cont) };
    walk_value(sh, val, rc)
}

pub unsafe fn sift_rs_shred_value_rc(
    sh: &mut CSiftShred,
    jb: *const c_void,
    rc: Option<&mut CSiftShredRecheck>,
) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `jb` is a valid detoasted PostgreSQL `Jsonb *`.
    let cont = unsafe { JbContainer::from_pg_jsonb(jb) }?;
    shred_value_rc(sh, cont, rc)
}

pub unsafe fn sift_rs_shred_jsonb(sh: &mut CSiftShred, jb: *const c_void) -> Result<(), SiftError> {
    sh.begin()?;
    // SAFETY: caller guarantees `jb` is a valid detoasted PostgreSQL `Jsonb *`.
    unsafe { sift_rs_shred_value_rc(sh, jb, None) }?;
    sh.finish()
}

struct ArrIterGuard(*mut c_void);
impl Drop for ArrIterGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created by `sift_r3_arr_iter_begin`.
            unsafe { sift_r3_arr_iter_end(self.0) };
        }
    }
}

pub unsafe fn sift_rs_shred_array(sh: &mut CSiftShred, arr: *const c_void) -> Result<(), SiftError> {
    if !sh.enter(true)? {
        return Ok(());
    }
    let sh_guard = LeaveGuard(sh);
    let (mut elem_oid, mut it_raw) = (0u32, ptr::null_mut());
    // SAFETY: caller guarantees `arr` is a valid detoasted PostgreSQL `ArrayType *`.
    unsafe { sift_pg_base::host_result!(sift_r3_arr_iter_begin(arr, &mut elem_oid, &mut it_raw,)) }?;
    let it = ArrIterGuard(it_raw);
    while !sh_guard.0.is_full() {
        let mut elem = CR3ArrElem {
            isnull: false,
            is_int: false,
            ival: 0,
            str_ptr: ptr::null(),
            str_len: 0,
            str_free_ptr: ptr::null_mut(),
        };
        // SAFETY: `it.0` is an open array iterator for `elem_oid`.
        let has_next =
            host_out(false, |output, eb| unsafe { sift_r3_arr_iter_next(it.0, elem_oid, &mut elem, output, eb) })?;
        if !has_next {
            break;
        }
        check_interrupts()?;
        if elem.isnull {
            sh_guard.0.null()?;
        } else if elem.is_int {
            let is_astext = matches!(
                sh_guard.0.target(),
                ShredTarget::Leaf(col) if sh_guard.0.spec().cols.get(col).is_some_and(|c| c.ty == SIFT_SHRED_ASTEXT)
            );
            if is_astext {
                // SAFETY: `sift_r3_int8_out` formats `elem.ival` into a `palloc`'d C string.
                let text = HostFree(host_out(ptr::null_mut(), |output, eb| unsafe {
                    sift_r3_int8_out(elem.ival, output, eb)
                })?);
                // SAFETY: `text.0` is a valid NUL-terminated string until `text` drops.
                let bytes = unsafe { sift_pg_base::cstr::cstr_bytes(text.0) };
                sh_guard.0.number(Some(bytes))?;
            } else {
                sh_guard.0.number_i64(elem.ival)?;
            }
        } else {
            let _free = HostFree(elem.str_free_ptr);
            // SAFETY: `elem.str_ptr` is valid for `elem.str_len` bytes until `_free` drops.
            let bytes = unsafe { opt_slice(elem.str_ptr.cast::<u8>(), elem.str_len.max(0) as usize) };
            sh_guard.0.string(bytes)?;
        }
    }
    Ok(())
}

pub extern "C" fn sift_shred_array_elem_ok(elem: u32) -> bool {
    matches!(elem, TEXTOID | VARCHAROID | INT2OID | INT4OID | INT8OID)
}
