use crate::plan::abi::unnest::{CLit, JBV_BOOL, JBV_NULL, JBV_NUMERIC, JBV_STRING};
use core::ffi::c_char;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg::{self as sys, JsonPathItem, JsonPathItem__bindgen_ty_1 as Content, JsonPathItemType};
use sift_plan_ir::ile_jsonb_records::{
    JPI_BOOL, JPI_CURRENT, JPI_KEY, JPI_NULL, JPI_NUMERIC, JPI_STRING, JSONPATH_OID,
};

const JPI_VARIABLE: u64 = 28;

pub(super) struct PathItem<'p>(JsonPathItem, PhantomData<&'p sys::JsonPath>);

impl<'p> PathItem<'p> {
    fn empty() -> Self {
        let content = Content { arg: 0 };
        Self(JsonPathItem { type_: JsonPathItemType(0), nextPos: 0, base: ptr::null_mut(), content }, PhantomData)
    }

    fn read(fill: impl FnOnce(&mut JsonPathItem) -> bool) -> Result<Option<Self>, SiftError> {
        let mut item = Self::empty();
        let found = guard(|| fill(&mut item.0))?;
        Ok(found.then_some(item))
    }

    pub(super) fn lax(constant: PgRef<'p, sys::Const>) -> Result<Option<Self>, SiftError> {
        let Some(value) = constant.value().filter(|_| constant.consttype() == JSONPATH_OID) else { return Ok(None) };
        Self::read(|item| unsafe {
            let path = sys::pg_detoast_datum(sys::DatumGetPointer(value)).cast::<sys::JsonPath>();
            if (*path).header & sys::JSONPATH_LAX == 0 {
                return false;
            }
            sys::jspInit(item, path);
            true
        })
    }

    pub(super) fn kind(&self) -> u64 {
        u64::from(self.0.type_.0)
    }

    pub(super) fn has_next(&self) -> bool {
        self.0.nextPos > 0
    }

    pub(super) fn next(&self) -> Result<Option<Self>, SiftError> {
        let mut item = self.0;
        Self::read(|out| unsafe { sys::jspGetNext(&mut item, out) })
    }

    fn child(&self, get: impl FnOnce(&mut JsonPathItem, &mut JsonPathItem)) -> Result<Self, SiftError> {
        let mut child = Self::empty();
        let mut item = self.0;
        guard(|| get(&mut item, &mut child.0))?;
        Ok(child)
    }

    pub(super) fn arg(&self) -> Result<Self, SiftError> {
        self.child(|parent, out| unsafe { sys::jspGetArg(parent, out) })
    }

    pub(super) fn args(&self) -> Result<(Self, Self), SiftError> {
        unsafe {
            Ok((
                self.child(|parent, out| sys::jspGetLeftArg(parent, out))?,
                self.child(|parent, out| sys::jspGetRightArg(parent, out))?,
            ))
        }
    }

    pub(super) fn bytes(&self) -> Result<&[u8], SiftError> {
        let mut len = 0;
        let mut item = self.0;
        unsafe {
            let value = guard(|| sys::jspGetString(&mut item, &mut len))?;
            Ok(crate::guard::opt_slice(value.cast(), len as usize))
        }
    }
}

fn literal(kind: u8) -> CLit {
    CLit { kind: kind as c_char, s: ptr::null(), len: 0, num: ptr::null_mut(), b: false }
}

pub(crate) fn json_literal(value: &sys::JsonbValue) -> Option<CLit> {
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

pub(crate) fn path_literal(
    item: &JsonPathItem,
    vars: Option<PgRef<'_, sys::Jsonb>>,
) -> Result<Option<CLit>, SiftError> {
    let (kind, next) = (item.type_.0, item.nextPos);
    if next > 0 {
        return Ok(None);
    }
    let mut input = *item;
    let item = &mut input;
    Ok(guard(|| unsafe {
        let mut len = 0;
        match u64::from(kind) {
            JPI_VARIABLE => {
                let vars = vars?.as_ptr();
                let name = sys::jspGetString(item, &mut len);
                let mut value = MaybeUninit::uninit();
                let found = sys::getKeyJsonValueFromContainer(&raw mut (*vars).root, name, len, value.as_mut_ptr());
                found.as_ref().and_then(json_literal)
            }
            JPI_STRING => Some(CLit { s: sys::jspGetString(item, &mut len), len, ..literal(b's') }),
            JPI_NUMERIC => Some(CLit { num: sys::jspGetNumeric(item).cast(), ..literal(b'n') }),
            JPI_BOOL => Some(CLit { b: sys::jspGetBool(item), ..literal(b'b') }),
            JPI_NULL => Some(literal(b'z')),
            _ => None,
        }
    })?)
}

pub(crate) fn path_key(item: &JsonPathItem) -> Result<Option<PgRef<'_, c_char>>, SiftError> {
    let mut item = *item;
    if u64::from(item.type_.0) == JPI_CURRENT
        && let Some(key) = PathItem::read(|out| unsafe { sys::jspGetNext(&mut item, out) })?
        && key.kind() == JPI_KEY
        && !key.has_next()
    {
        let name = key.bytes()?;
        return Ok(guard(|| unsafe { PgRef::from_raw(sys::pnstrdup(name.as_ptr().cast(), name.len())) })?);
    }
    Ok(None)
}

pub(crate) fn variables(
    expr: Option<PgRef<'_, sys::Node>>,
) -> Result<Option<Option<PgRef<'_, sys::Jsonb>>>, SiftError> {
    let Some(value) = expr
        .and_then(sift_pg_base::pg::exprs::unrelabeled)
        .and_then(PgRef::cast::<sys::Const>)
        .filter(|c| c.consttype() == sift_abi::pg::JSONBOID)
        .and_then(|c| c.value())
    else {
        return Ok(None);
    };
    unsafe {
        let json = guard(|| sys::pg_detoast_datum(sys::DatumGetPointer(value)).cast::<sys::Jsonb>())?;
        let header = (*json).root.header;
        if header & sys::JB_FOBJECT as u32 == 0 {
            return Ok(None);
        }
        Ok(Some(if header & sys::JB_CMASK as u32 == 0 { None } else { PgRef::from_raw(json) }))
    }
}
