#[doc(hidden)]
pub(crate) trait LeafArg<T> {
    fn into_leaf_arg(self) -> T;
}
macro_rules! impl_leaf_arg_id {
    ($($t:ty),*) => {
        $(impl LeafArg<$t> for $t {
            #[inline(always)]
            fn into_leaf_arg(self) -> $t { self }
        }
        impl LeafArg<*mut $t> for &mut $t {
            #[inline(always)]
            fn into_leaf_arg(self) -> *mut $t { self }
        })*
    };
}
impl_leaf_arg_id!(bool, i32, u32, i64, u64, f64);
impl<T, U> LeafArg<*mut U> for *mut T {
    #[inline(always)]
    fn into_leaf_arg(self) -> *mut U {
        self.cast()
    }
}
impl<T, U> LeafArg<*const U> for *mut T {
    #[inline(always)]
    fn into_leaf_arg(self) -> *const U {
        self.cast()
    }
}
impl<T, U> LeafArg<*mut *mut U> for &mut *mut T {
    #[inline(always)]
    fn into_leaf_arg(self) -> *mut *mut U {
        (self as *mut *mut T).cast()
    }
}
impl<T, U> LeafArg<*mut *const U> for &mut *mut T {
    #[inline(always)]
    fn into_leaf_arg(self) -> *mut *const U {
        (self as *mut *mut T).cast()
    }
}
macro_rules! leaf_request {
    (@arg in $obj:ident $field:ident) => { $obj.$field };
    (@arg out $obj:ident $field:ident) => { &mut $obj.$field };
    ($name:ident $(($($input:ident),*))?, $function:ident, $($mode:ident $field:ident: $ty:ty),*) => {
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
            #[inline]
            pub unsafe fn query(mut self) -> Self {
                unsafe { self.call(core::ptr::null_mut()) };
                self
            }
            #[inline]
            pub unsafe fn with_status(mut self, err: *mut SiftErrBuf) -> (SiftStatus, Self) {
                (unsafe { self.call(err) }, self)
            }
            #[inline]
            pub unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
                unsafe {
                    $function(
                        $($crate::f2::storage::leaf::LeafArg::into_leaf_arg(
                            leaf_request!(@arg $mode self $field),
                        ),)*
                        err,
                    )
                }
            }
        }
    };
}
pub mod custom_scan;
pub mod preaggregate;
pub mod primitives;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgList, SiftErrBuf, SiftStatus};
#[inline]
pub unsafe fn pg_slot_getattr(
    slot: *mut sift_abi::HostSlot,
    att: i32,
    err: *mut SiftErrBuf,
) -> (SiftStatus, u64, bool) {
    let (status, result) =
        unsafe { custom_scan::SlotGetattr::new(att, slot.cast()).with_status(err) };
    (status, result.value0, result.flag0)
}
#[inline]
pub unsafe fn pg_init_expr_at(
    exprs: *const PgList,
    idx: i32,
    ps: *mut sift_abi::handles::PlanState,
) -> *mut c_void {
    unsafe {
        let e = pg_list_nth(exprs, idx);
        custom_scan::ExecInitExpr::new(e.cast(), ps.cast())
            .query()
            .arg0
            .cast()
    }
}
pub unsafe fn pg_create_small_mcxt(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> (SiftStatus, *mut HostMemCtx) {
    let (status, result) = unsafe {
        primitives::AllocSetContextCreateInternal::new(parent.cast(), name.cast_mut())
            .with_status(err)
    };
    (status, result.arg0.cast())
}
pub unsafe fn pg_bind_single_pred(
    spec: *const sift_abi::handles::SiftAggSpec,
    fidx: c_int,
    err: *mut SiftErrBuf,
) -> Option<preaggregate::Kind> {
    unsafe {
        use preaggregate::{AggClauseBind, AggSpecNvec, Kind};
        let (_, info) =
            AggSpecNvec::new(9, ptr::null_mut(), ptr::null_mut(), spec.cast_mut()).with_status(err);
        let mut clause = vec![0u8; info.value0 as usize];
        let expr = pg_list_nth(info.arg1.cast(), fidx);
        let (status, bound) =
            AggClauseBind::new(expr.cast(), spec.cast_mut(), clause.as_mut_ptr().cast())
                .with_status(err);
        if status != SiftStatus::Ok || !bound.flag0 {
            return None;
        }
        let (_, predicate) = Kind::new(1, 2, 0, 0, clause.as_mut_ptr().cast()).with_status(err);
        (predicate.index0 == 1).then_some(predicate)
    }
}
#[inline]
pub unsafe fn pg_mcxt_current() -> *mut HostMemCtx {
    unsafe { sift_pg_base::pg::mcxt_current() }
}
pub use sift_pg_base::pg::mcxt_switch as pg_mcxt_switch;
#[inline]
pub unsafe fn pg_chunk_cx(p: *const c_void) -> *mut HostMemCtx {
    unsafe { sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(p.cast::<u8>().cast_mut()) }
}
#[inline]
pub unsafe fn pg_mcxt_mem_allocated(cx: *mut HostMemCtx) -> usize {
    unsafe { sift_pg_base::pg::externs::sift_r3_host_mcxt_allocated(cx, true) }
}
unsafe extern "C" {
    #[link_name = "sift_f2agg_context_parent"]
    pub fn pg_mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx;
    #[link_name = "sift_f2agg_context_huge"]
    pub fn pg_mcxt_alloc_huge(
        cx: *mut HostMemCtx,
        size: usize,
        err: *mut SiftErrBuf,
    ) -> *mut c_void;
    #[link_name = "sift_f2agg_resize"]
    pub fn pg_repalloc(ptr: *mut c_void, size: usize, err: *mut SiftErrBuf) -> *mut c_void;
}
#[inline]
pub unsafe fn pg_mcxt_alloc(
    cx: *mut HostMemCtx,
    size: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    const ALLOC_ZERO: i32 = 0x04;
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let ctx = if cx.is_null() {
                sift_pg_base::pg::mcxt_current()
            } else {
                cx
            };
            if align != 0 {
                sift_pg_base::pg::server::MemoryContextAllocAligned(
                    ctx,
                    size,
                    align,
                    if zero { ALLOC_ZERO } else { 0 },
                )
            } else if zero {
                sift_pg_base::pg::server::MemoryContextAllocZero(ctx, size)
            } else {
                sift_pg_base::pg::server::MemoryContextAlloc(ctx, size)
            }
        })
    } {
        Ok(p) => p.cast(),
        Err(e) => {
            let _ = crate::guard::write_err_buf(err, &e);
            ptr::null_mut()
        }
    }
}
#[inline]
pub unsafe fn pg_repalloc0(
    ptr_val: *mut c_void,
    old: usize,
    size: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let p =
        unsafe { sift_pg_base::c::sift_host_realloc(ptr_val.cast(), ptr::null_mut(), size, err) };
    if !p.is_null() && size > old {
        unsafe { sift_pg_base::guard::opt_slice_mut(p.add(old), size - old).fill(0) };
    }
    p.cast()
}
#[inline]
pub unsafe fn pg_pfree(ptr_val: *mut c_void) {
    if !ptr_val.is_null() {
        unsafe { sift_pg_base::pg::externs::pfree(ptr_val.cast()) };
    }
}
#[inline]
pub unsafe fn pg_register_reset(cx: *mut HostMemCtx, callback: *mut c_void) {
    unsafe {
        let ctx = if cx.is_null() {
            sift_pg_base::pg::mcxt_current()
        } else {
            cx
        };
        sift_pg_base::pg::externs::MemoryContextRegisterResetCallback(ctx, callback.cast());
    }
}
pub use sift_pg_base::pg::externs::bms_free as pg_bms_free;
pub use sift_pg_base::pg::externs::bms_is_member as pg_bms_is_member;
pub use sift_pg_base::pg::externs::list_free as pg_list_free;
#[inline]
pub unsafe fn pg_list_len(list: *const PgList) -> c_int {
    unsafe { sift_pg_sys::pg_list_len(list.cast()) as i32 }
}
#[inline]
pub unsafe fn pg_list_nth(list: *const PgList, index: c_int) -> *mut c_void {
    usize::try_from(index)
        .ok()
        .and_then(|idx| unsafe { sift_pg_sys::pg_list_nth_ptr(list.cast(), idx) })
        .unwrap_or(core::ptr::null_mut())
}
#[inline]
pub unsafe fn pg_list_nth_int(list: *const PgList, index: c_int) -> c_int {
    usize::try_from(index)
        .ok()
        .and_then(|idx| unsafe { sift_pg_sys::pg_list_nth_cell(list.cast(), idx) })
        .map_or(0, |c| unsafe { sift_pg_sys::pg_cell_int(c) })
}
#[inline]
pub unsafe fn pg_list_nth_oid(list: *const PgList, index: c_int) -> u32 {
    usize::try_from(index)
        .ok()
        .and_then(|idx| unsafe { sift_pg_sys::pg_list_nth_cell(list.cast(), idx) })
        .map_or(0, |c| unsafe { sift_pg_sys::pg_cell_oid(c) })
}
pub unsafe fn pg_placeholder_datum(
    typid: u32,
    non_empty_text: bool,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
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
            let (status, array) =
                primitives::ConstructArray::new((&raw mut d).cast(), elem, 1).with_status(err);
            return (status, array.value0);
        }
        if typid == 25 || typid == 1043 || (typid == 17 && non_empty_text) {
            let use_a = (typid == 25 || typid == 1043) && non_empty_text;
            let text = if use_a { c"a" } else { c"" };
            let (status, datum) =
                primitives::CstringToText::new(i32::from(use_a), text.as_ptr().cast_mut())
                    .with_status(err);
            return (status, datum.value0);
        }
        if typid == 2950 {
            let p = pg_mcxt_alloc(ptr::null_mut(), 16, 0, true, err);
            let st = if p.is_null() {
                SiftStatus::ErrOom
            } else {
                SiftStatus::Ok
            };
            return (st, p as usize as u64);
        }
        if typid == 1700 && non_empty_text {
            let mut datum = 0u64;
            let status =
                primitives::relations::sift_pg_f2agg_direct_function_call1_33_4_5(&mut datum, err);
            return (status, datum);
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
pub unsafe fn node_view(node: *const sift_abi::PgNode, strip: bool) -> F2NodeView {
    unsafe extern "C" {
        fn sift_f2_node_view(node: *const sift_abi::PgNode, strip: bool, out: *mut F2NodeView);
    }
    let mut view = F2NodeView::default();
    unsafe { sift_f2_node_view(node.cast(), strip, &raw mut view) };
    view
}
