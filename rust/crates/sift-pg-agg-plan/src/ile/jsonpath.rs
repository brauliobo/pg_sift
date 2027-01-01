use crate::plan::abi::unnest::{CLit, JBV_BOOL, JBV_NULL, JBV_NUMERIC, JBV_STRING};
use core::ffi::{c_char, c_int};
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg as sys;
use sift_plan_ir::ile_jsonb_records::{
    JPI_BOOL, JPI_CURRENT, JPI_KEY, JPI_NULL, JPI_NUMERIC, JPI_STRING, JSONPATH_OID,
};

const JPI_VARIABLE: u64 = 28;

#[repr(C)]
pub(super) struct JsonPathHeader {
    kind: sys::JsonPathItemType,
    next: i32,
}

// PostgreSQL fills the item in place. The host checks its size and alignment in plan/cost/stats.c.
#[repr(C, align(8))]
pub(super) struct JsonPathItem<'p> {
    header: JsonPathHeader,
    payload: MaybeUninit<[u8; 56]>,
    path: PhantomData<&'p sys::JsonPath>,
}

unsafe extern "C-unwind" {
    fn jspInit(item: *mut JsonPathHeader, path: *mut sys::JsonPath);
    fn jspGetNext(item: *const JsonPathHeader, next: *mut JsonPathHeader) -> bool;
    fn jspGetArg(item: *const JsonPathHeader, arg: *mut JsonPathHeader);
    fn jspGetLeftArg(item: *const JsonPathHeader, arg: *mut JsonPathHeader);
    fn jspGetRightArg(item: *const JsonPathHeader, arg: *mut JsonPathHeader);
    fn jspGetString(item: *const JsonPathHeader, len: *mut i32) -> *mut c_char;
    fn jspGetNumeric(item: *const JsonPathHeader) -> sys::Numeric;
    fn jspGetBool(item: *const JsonPathHeader) -> bool;
    fn getKeyJsonValueFromContainer(
        container: *mut sys::JsonbContainer,
        name: *const c_char,
        len: c_int,
        value: *mut sys::JsonbValue,
    ) -> *mut sys::JsonbValue;
}

impl<'p> JsonPathItem<'p> {
    fn empty() -> Self {
        Self {
            header: JsonPathHeader { kind: sys::JsonPathItemType(0), next: 0 },
            payload: MaybeUninit::uninit(),
            path: PhantomData,
        }
    }

    fn read(fill: impl FnOnce(*mut JsonPathHeader) -> bool) -> Result<Option<Self>, SiftError> {
        let mut item = Self::empty();
        let found = guard(|| fill(ptr::from_mut(&mut item).cast()))?;
        Ok(found.then_some(item))
    }

    pub(super) fn lax(constant: PgRef<'p, sys::Const>) -> Result<Option<Self>, SiftError> {
        let Some(value) = constant.value().filter(|_| constant.consttype() == JSONPATH_OID) else { return Ok(None) };
        Self::read(|item| unsafe {
            let path = sys::pg_detoast_datum(sys::DatumGetPointer(value)).cast::<sys::JsonPath>();
            if (*path).header & sys::JSONPATH_LAX == 0 {
                return false;
            }
            jspInit(item, path);
            true
        })
    }

    pub(super) fn kind(&self) -> u64 {
        u64::from(self.header.kind.0)
    }

    pub(super) fn has_next(&self) -> bool {
        self.header.next > 0
    }

    pub(super) fn next(&self) -> Result<Option<Self>, SiftError> {
        Self::read(|out| unsafe { jspGetNext(ptr::from_ref(self).cast(), out) })
    }

    fn child(&self, get: unsafe extern "C-unwind" fn(*const JsonPathHeader, *mut JsonPathHeader)) -> Result<Self, SiftError> {
        let mut child = Self::empty();
        guard(|| unsafe { get(ptr::from_ref(self).cast(), ptr::from_mut(&mut child).cast()) })?;
        Ok(child)
    }

    pub(super) fn arg(&self) -> Result<Self, SiftError> {
        self.child(jspGetArg)
    }

    pub(super) fn args(&self) -> Result<(Self, Self), SiftError> {
        Ok((self.child(jspGetLeftArg)?, self.child(jspGetRightArg)?))
    }

    pub(super) fn bytes(&self) -> Result<&[u8], SiftError> {
        let mut len = 0;
        let value = guard(|| unsafe { jspGetString(ptr::from_ref(self).cast(), &mut len) })?;
        Ok(unsafe { crate::guard::opt_slice(value.cast(), len as usize) })
    }
}

fn literal(kind: u8) -> CLit {
    CLit { kind: kind as c_char, s: ptr::null(), len: 0, num: ptr::null_mut(), b: false }
}

pub(super) fn json_literal(value: &sys::JsonbValue) -> Option<CLit> {
    unsafe {
        match value.type_.0 as i32 {
            JBV_NULL => Some(literal(b'z')),
            JBV_STRING => Some(CLit { s: value.val.string.val, len: value.val.string.len, ..literal(b's') }),
            JBV_BOOL => Some(CLit { b: value.val.boolean, ..literal(b'b') }),
            JBV_NUMERIC => Some(CLit { num: value.val.numeric.cast(), ..literal(b'n') }),
            _ => None,
        }
    }
}

pub(super) unsafe fn path_literal(item: *const JsonPathHeader, vars: *mut sys::Jsonb) -> Result<Option<CLit>, SiftError> {
    let (kind, next) = unsafe { ((*item).kind.0, (*item).next) };
    if next > 0 {
        return Ok(None);
    }
    Ok(guard(|| unsafe {
        match u64::from(kind) {
            JPI_VARIABLE if !vars.is_null() => {
                let mut len = 0;
                let name = jspGetString(item, &mut len);
                let mut value = MaybeUninit::uninit();
                let found = getKeyJsonValueFromContainer(&raw mut (*vars).root, name, len, value.as_mut_ptr());
                found.as_ref().and_then(json_literal)
            }
            JPI_STRING => {
                let mut len = 0;
                let s = jspGetString(item, &mut len);
                Some(CLit { s, len, ..literal(b's') })
            }
            JPI_NUMERIC => Some(CLit { num: jspGetNumeric(item).cast(), ..literal(b'n') }),
            JPI_BOOL => Some(CLit { b: jspGetBool(item), ..literal(b'b') }),
            JPI_NULL => Some(literal(b'z')),
            _ => None,
        }
    })?)
}

pub(super) unsafe fn path_key(item: *const JsonPathHeader) -> Result<*mut c_char, SiftError> {
    if u64::from(unsafe { (*item).kind.0 }) == JPI_CURRENT
        && let Some(key) = JsonPathItem::read(|out| unsafe { jspGetNext(item, out) })?
        && key.kind() == JPI_KEY
        && !key.has_next()
    {
        let name = key.bytes()?;
        return Ok(guard(|| unsafe { sys::pnstrdup(name.as_ptr().cast(), name.len()) })?);
    }
    Ok(ptr::null_mut())
}

pub(super) fn variables(expr: Option<PgRef<'_, sys::Node>>) -> Result<Option<*const sys::Jsonb>, SiftError> {
    let Some(value) = expr
        .and_then(sift_pg_base::pg::exprs::unrelabeled)
        .and_then(PgRef::cast::<sys::Const>)
        .filter(|c| c.consttype() == sift_abi::pg::JSONBOID)
        .and_then(|c| c.value())
    else {
        return Ok(None);
    };
    let json = guard(|| unsafe { sys::pg_detoast_datum(sys::DatumGetPointer(value)).cast::<sys::Jsonb>() })?;
    let header = unsafe { (*json).root.header };
    if header & sys::JB_FOBJECT as u32 == 0 {
        return Ok(None);
    }
    Ok(Some(if header & sys::JB_CMASK as u32 == 0 { ptr::null() } else { json }))
}
