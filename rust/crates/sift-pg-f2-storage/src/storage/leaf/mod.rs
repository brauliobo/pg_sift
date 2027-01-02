pub(super) trait LeafOut {
    fn into_err(self) -> Option<sift_host::SiftError>;
}
impl LeafOut for () {
    #[inline]
    fn into_err(self) -> Option<sift_host::SiftError> {
        None
    }
}
impl LeafOut for Result<(), sift_host::SiftError> {
    #[inline]
    fn into_err(self) -> Option<sift_host::SiftError> {
        self.err()
    }
}
macro_rules! leaf_try {
    ($name:ident, |$r:ident| $body:expr) => {
        impl super::$name {
            pub(super) fn run(mut self, err: Option<&mut SiftErrBuf>) -> (SiftStatus, Self) {
                let $r = &mut self;
                let mut out = None;
                let err_p = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
                let status = unsafe {
                    let st = sift_pg_base::pg::pg_try_eb(err_p, || {
                        out = Some((|| $body)());
                    });
                    if st != SiftStatus::Ok {
                        st
                    } else if let Some(e) = out.and_then(crate::storage::leaf::LeafOut::into_err) {
                        if err_p.is_null() {
                            SiftStatus::ErrInvariant
                        } else {
                            crate::guard::write_error(&mut *err_p, &e)
                        }
                    } else {
                        SiftStatus::Ok
                    }
                };
                (status, self)
            }
        }
    };
}
macro_rules! leaf_plain {
    ($name:ident, |$r:ident| $body:expr) => {
        impl super::$name {
            pub(super) fn run(mut self, _: Option<&mut SiftErrBuf>) -> (SiftStatus, Self) {
                let $r = &mut self;
                #[allow(unused_unsafe)]
                (unsafe { $body }, self)
            }
        }
    };
}
macro_rules! leaf_request {
    (@arg in $obj:ident $field:ident) => { $obj.$field };
    (@arg out $obj:ident $field:ident) => { &mut $obj.$field };
    (@ty in $ty:ty) => { $ty };
    (@ty out $ty:ty) => { &mut $ty };
    (@declare shared $($args:tt)*) => {};
    (@declare ffi $function:ident, $($mode:ident $field:ident: $ty:ty),*) => {
        sift_pg_base::pg_extern! {
            fn $function($($field: leaf_request!(@ty $mode $ty),)* err: Option<&mut SiftErrBuf>) -> SiftStatus;
        }
    };
    (@err shared $err:ident) => { $err.map_or(core::ptr::null_mut(), core::ptr::from_mut) };
    (@err ffi $err:ident) => { $err };
    (@run rust, $($args:tt)*) => {};
    (@run $kind:ident $function:ident, $($mode:ident $field:ident: $ty:ty),*) => {
        fn run(mut self, err: Option<&mut SiftErrBuf>) -> (SiftStatus, Self) {
            leaf_request!(@declare $kind $function, $($mode $field: $ty),*);
            let _args = &mut self;
            let status = unsafe {
                $function($(leaf_request!(@arg $mode _args $field),)* leaf_request!(@err $kind err))
            };
            (status, self)
        }
    };
    ($name:ident $(($($input:ident),*))?, $kind:ident $($function:ident)?, $($mode:ident $field:ident: $ty:ty),*) => {
        #[derive(Default, Debug, Clone, Copy)]
        pub struct $name {
            $(pub $field: $ty,)*
        }
        #[allow(non_snake_case, unused_macros)]
        macro_rules! $name {
            $(($field) => { $ty };)*
            (@_empty) => {};
        }
        impl $name {
            $(
                pub fn new($($input: $name!($input)),*) -> Self {
                    Self { $($input,)* ..Self::default() }
                }
            )?
            leaf_request!(@run $kind $($function)?, $($mode $field: $ty),*);
            #[inline]
            pub unsafe fn query(self) -> Self {
                self.run(None).1
            }
            #[inline]
            pub unsafe fn with_status(self, err: &mut SiftErrBuf) -> (SiftStatus, Self) {
                self.run(Some(err))
            }
            #[inline]
            pub unsafe fn call(&mut self, err: &mut SiftErrBuf) -> SiftStatus {
                unsafe { self.invoke(Some(err)) }
            }
            pub unsafe fn invoke(&mut self, err: Option<&mut SiftErrBuf>) -> SiftStatus {
                let (status, result) = self.run(err);
                *self = result;
                status
            }
        }
    };
}
pub mod custom_scan;
pub mod preaggregate;
pub mod primitives;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgList, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::borrow::PgRefOpt as _;
#[inline]
pub fn pg_slot_getattr(slot: &sift_abi::HostSlot, att: i32, err: &mut SiftErrBuf) -> (SiftStatus, u64, bool) {
    let (status, result) = unsafe { custom_scan::SlotGetattr::new(att, slot.as_ptr().cast()).with_status(err) };
    (status, result.value0, result.flag0)
}
pub fn pg_bind_single_pred(
    spec: &sift_abi::handles::SiftAggSpec,
    fidx: c_int,
) -> Result<Option<preaggregate::Kind>, sift_host::SiftError> {
    unsafe {
        use preaggregate::{AggClauseBind, AggSpecNvec, Kind};
        let mut eb = SiftErrBuf::default();
        let (st, info) = AggSpecNvec::new(9, ptr::null_mut(), ptr::null_mut(), spec.as_ptr()).with_status(&mut eb);
        if st != SiftStatus::Ok {
            return Err(crate::storage::common::err_from_buf(st, &eb));
        }
        let mut clause = vec![0u8; info.value0 as usize];
        let expr = pg_list_nth(info.arg1.cast::<sift_abi::PgList>().as_ref(), fidx).as_ptr();
        let (st, bound) =
            AggClauseBind::new(expr.cast(), spec.as_ptr(), clause.as_mut_ptr().cast()).with_status(&mut eb);
        if st != SiftStatus::Ok {
            return Err(crate::storage::common::err_from_buf(st, &eb));
        }
        if !bound.flag0 {
            return Ok(None);
        }
        let (st, predicate) = Kind::new(1, 2, 0, 0, clause.as_mut_ptr().cast()).with_status(&mut eb);
        if st != SiftStatus::Ok {
            return Err(crate::storage::common::err_from_buf(st, &eb));
        }
        Ok((predicate.index0 == 1).then_some(predicate))
    }
}
pub use sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx as pg_chunk_cx;
pub use sift_pg_base::pg::{mcxt_current as pg_mcxt_current, mcxt_switch as pg_mcxt_switch};
#[inline]
pub fn pg_mcxt_mem_allocated(cx: &HostMemCtx) -> usize {
    unsafe { sift_pg_base::pg::externs::sift_r3_host_mcxt_allocated(cx.as_ptr(), true) }
}
unsafe extern "C" {
    #[link_name = "sift_f2agg_context_parent"]
    pub fn pg_mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx;
}
#[inline]
pub fn pg_mcxt_alloc(
    cx: Option<&HostMemCtx>,
    size: usize,
    align: usize,
    zero: bool,
) -> Result<sift_pg_base::pg::PgSlice<'_, core::mem::MaybeUninit<u8>>, sift_host::SiftError> {
    const ALLOC_ZERO: i32 = 0x04;
    let p = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let ctx = cx.map_or_else(|| sift_pg_base::pg::mcxt_current(), HostMemCtx::as_ptr);
            if align != 0 {
                sift_pg_base::pg::server::MemoryContextAllocAligned(ctx, size, align, if zero { ALLOC_ZERO } else { 0 })
            } else if zero {
                sift_pg_base::pg::server::MemoryContextAllocZero(ctx, size)
            } else {
                sift_pg_base::pg::server::MemoryContextAlloc(ctx, size)
            }
        })
    }?;
    unsafe { sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(p.cast(), size)) }
        .ok_or_else(crate::storage::common::oom_err)
}
pub use sift_pg_base::c::sift_host_free as pg_pfree;
pub use sift_pg_base::pg::externs::bms_free as pg_bms_free;
pub use sift_pg_base::pg::externs::bms_is_member as pg_bms_is_member;
pub use sift_pg_base::pg::externs::list_free as pg_list_free;
#[inline]
pub unsafe fn pg_list_len(list: Option<&PgList>) -> c_int {
    list.map_or(0, |list| unsafe { sift_pg_base::pg::list_len(list) as c_int })
}
#[inline]
pub unsafe fn pg_list_nth(list: Option<&PgList>, index: c_int) -> Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>> {
    let list = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(list?.as_ptr().cast()) };
    list.get(usize::try_from(index).ok()?)
}
#[inline]
pub fn pg_list_nth_int(list: Option<&PgList>, index: c_int) -> c_int {
    list.and_then(|list| unsafe { sift_pg_base::pg::list_nth_int(list, usize::try_from(index).ok()?) }).unwrap_or(0)
}
pub fn pg_placeholder_datum(
    typid: u32,
    non_empty_text: bool,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> (SiftStatus, u64) {
    unsafe {
        *ok_out = true;
        let (st, et) = primitives::GetElementType::new(1, typid).with_status(err);
        if st != SiftStatus::Ok {
            return (st, 0);
        }
        let elem = et.oid0;
        if elem != 0 {
            let mut eok = false;
            let (st, mut d) = pg_placeholder_datum(elem, non_empty_text, &mut eok, err);
            *ok_out = eok;
            if st != SiftStatus::Ok || !eok {
                return (st, 0);
            }
            let (status, array) = primitives::ConstructArray::new((&raw mut d).cast(), elem, 1).with_status(err);
            return (status, array.value0);
        }
        if typid == 25 || typid == 1043 || (typid == 17 && non_empty_text) {
            let use_a = (typid == 25 || typid == 1043) && non_empty_text;
            let text = if use_a { c"a" } else { c"" };
            let (status, datum) =
                primitives::CstringToText::new(i32::from(use_a), text.as_ptr().cast_mut()).with_status(err);
            return (status, datum.value0);
        }
        if typid == 2950 {
            return match pg_mcxt_alloc(None, 16, 0, true) {
                Ok(p) => (SiftStatus::Ok, p.into_raw().cast::<u8>() as usize as u64),
                Err(e) => (crate::guard::write_error(err, &e), 0),
            };
        }
        if typid == 1700 && non_empty_text {
            return match primitives::f2s_pg_datum_op(13, 0.0, 0, 0, 0, 0, 0) {
                Ok(datum) => (SiftStatus::Ok, datum as u64),
                Err(e) => (crate::guard::write_error(err, &e), 0),
            };
        }
        let (status, info) = primitives::GetTyplenbyvalalign::new(typid).with_status(err);
        *ok_out = info.flag0;
        (status, 0)
    }
}
#[repr(C)]
#[derive(Default, Debug)]
pub struct F2NodeView {
    pub args: *mut c_void,
    pub first: *mut c_void,
    pub second: *mut c_void,
    pub value: u64,
    pub type_id: u32,
    pub collation: u32,
    pub operator_id: u32,
    pub function_id: u32,
    pub kind: i32,
    pub varno: i32,
    pub attno: i32,
    pub levels_up: i32,
    pub param_kind: i32,
    pub param_id: i32,
    pub typmod: i32,
    pub test_kind: i32,
    pub bool_op: i32,
    pub count: i32,
    pub const_len: i32,
    pub unextended: bool,
    pub is_null: bool,
    pub by_value: bool,
    pub row_test: bool,
    pub use_or: bool,
}
pub fn node_view(node: Option<&sift_abi::PgNode>, strip: bool) -> F2NodeView {
    use sift_pg_sys::pg::{self as pg, NodeTag};
    let mut n = node.map_or(ptr::null(), |p| p.as_ptr().cast::<pg::Node>());
    unsafe {
        if strip {
            while !n.is_null() && (*n).type_ == NodeTag::T_RelabelType {
                n = (*n.cast::<pg::RelabelType>()).arg.cast();
            }
        }
        let mut out = F2NodeView::default();
        if n.is_null() {
            return out;
        }
        let args: *mut pg::List;
        match (*n).type_ {
            NodeTag::T_Var => {
                let v = &*n.cast::<pg::Var>();
                return F2NodeView {
                    kind: 1,
                    varno: v.varno as i32,
                    attno: i32::from(v.varattno),
                    levels_up: v.varlevelsup as i32,
                    type_id: v.vartype,
                    collation: v.varcollid,
                    unextended: v.varnullingrels.is_null(),
                    ..out
                };
            }
            NodeTag::T_Const => {
                let v = &*n.cast::<pg::Const>();
                return F2NodeView {
                    kind: 2,
                    value: v.constvalue as u64,
                    type_id: v.consttype,
                    const_len: i32::from(v.constlen),
                    is_null: v.constisnull,
                    by_value: v.constbyval,
                    ..out
                };
            }
            NodeTag::T_OpExpr => {
                let v = &*n.cast::<pg::OpExpr>();
                (out.kind, out.operator_id, out.function_id, out.collation, args) =
                    (3, v.opno, v.opfuncid, v.inputcollid, v.args);
            }
            NodeTag::T_FuncExpr => {
                let v = &*n.cast::<pg::FuncExpr>();
                (out.kind, out.function_id, out.collation, args) = (4, v.funcid, v.inputcollid, v.args);
            }
            NodeTag::T_NullTest => {
                let v = &*n.cast::<pg::NullTest>();
                return F2NodeView {
                    kind: 5,
                    args: v.arg.cast(),
                    test_kind: v.nulltesttype.0 as i32,
                    row_test: v.argisrow,
                    ..out
                };
            }
            NodeTag::T_BoolExpr => {
                let v = &*n.cast::<pg::BoolExpr>();
                (out.kind, out.bool_op, args) = (6, v.boolop.0 as i32, v.args);
            }
            NodeTag::T_ScalarArrayOpExpr => {
                let v = &*n.cast::<pg::ScalarArrayOpExpr>();
                (out.kind, out.operator_id, out.collation, out.use_or, args) =
                    (7, v.opno, v.inputcollid, v.useOr, v.args);
            }
            NodeTag::T_List => {
                out.kind = 8;
                args = n.cast_mut().cast();
            }
            NodeTag::T_Param => {
                let v = &*n.cast::<pg::Param>();
                return F2NodeView {
                    kind: 9,
                    type_id: v.paramtype,
                    collation: v.paramcollid,
                    param_kind: v.paramkind.0 as i32,
                    param_id: v.paramid,
                    typmod: v.paramtypmod,
                    ..out
                };
            }
            _ => return out,
        }
        if !args.is_null() {
            let len = (*args).length;
            out.args = args.cast();
            out.count = len;
            if len >= 1 {
                out.first = (*(*args).elements).ptr_value;
            }
            if len >= 2 {
                out.second = (*(*args).elements.add(1)).ptr_value;
            }
        }
        out
>>>>>>> a96478bb9d6 (storage: buf: port and delete postgres/buf/store/agg.c)
    }
}
