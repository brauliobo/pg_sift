#![allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    missing_debug_implementations,
    clippy::missing_safety_doc
)]

#[cfg_attr(feature = "pg17", path = "../../bindings/pg17.rs")]
#[cfg_attr(feature = "pg19", path = "../../bindings/pg19.rs")]
#[cfg_attr(not(any(feature = "pg17", feature = "pg19")), path = "../../bindings/pg18.rs")]
#[allow(unsafe_op_in_unsafe_fn, clippy::all, clippy::pedantic, clippy::undocumented_unsafe_blocks)]
mod bindings;

/// Functions over live server objects, which share one contract.
macro_rules! of_live {
    ($($name:ident $(<$generic:ident>)? ($($arg:ident: $ty:ty),+) -> $ret:ty => $body:expr;)*) => { $(
        /// # Safety
        /// Every pointer must address a live object of its type, and an index must be inside it. Can raise an error.
        #[inline(always)]
        pub unsafe fn $name $(<$generic>)? ($($arg: $ty),+) -> $ret {
            // SAFETY: the caller passes live objects.
            unsafe { $body }
        }
    )* };
}

mod catalog;
mod datum;
mod exec;
mod fmgr;
mod node;
mod page;
mod plan;
mod rmgr;
mod rt;
mod scope;
#[cfg(all(feature = "host-pg", feature = "testing"))]
mod selftest;
mod table;
mod tuple;
mod varatt;

pub use bindings::*;

/// # Safety
/// Initialize all columns before returning. The descriptor belongs to the current
/// memory context. PostgreSQL can raise an error during construction.
pub unsafe fn tuple_desc(natts: core::ffi::c_int, init: impl FnOnce(TupleDesc)) -> TupleDesc {
    // SAFETY: the caller supplies the entries for this new descriptor.
    unsafe {
        let desc = bindings::CreateTemplateTupleDesc(natts);
        init(desc);
        #[cfg(feature = "pg19")]
        bindings::TupleDescFinalize(desc);
        desc
    }
}

/// # Safety
/// `desc`, `values`, and `isnull` must be valid for `desc->natts` attributes. Can raise an error.
#[inline]
pub unsafe fn form_minimal_tuple(desc: TupleDesc, values: *const Datum, isnull: *const bool) -> MinimalTuple {
    // SAFETY: caller passes valid tuple descriptor and arrays matching `natts`.
    unsafe {
        #[cfg(feature = "pg17")]
        {
            bindings::heap_form_minimal_tuple(desc, values, isnull)
        }
        #[cfg(not(feature = "pg17"))]
        {
            bindings::heap_form_minimal_tuple(desc, values, isnull, 0)
        }
    }
}

/// # Safety
/// `ssup` must be a live initialized `SortSupport`. Can raise an error.
#[inline]
pub unsafe fn apply_sort_comparator(
    datum1: Datum,
    is_null1: bool,
    datum2: Datum,
    is_null2: bool,
    ssup: SortSupport,
) -> core::ffi::c_int {
    // SAFETY: `ssup` is a live `SortSupportData` with a valid comparator function pointer.
    unsafe {
        if is_null1 {
            if is_null2 {
                0
            } else if (*ssup).ssup_nulls_first {
                -1
            } else {
                1
            }
        } else if is_null2 {
            if (*ssup).ssup_nulls_first { 1 } else { -1 }
        } else {
            let mut compare = match (*ssup).comparator {
                Some(f) => f(datum1, datum2, ssup),
                None => 0,
            };
            if (*ssup).ssup_reverse {
                compare = if compare == i32::MIN { i32::MAX } else { -compare };
            }
            compare
        }
    }
}
pub use catalog::*;
pub use datum::*;
pub use exec::*;
pub use fmgr::*;
pub use node::*;
pub use page::*;
pub use plan::*;
pub use rmgr::*;
pub use rt::*;
pub use scope::*;
pub use table::*;
pub use tuple::*;
pub use varatt::*;

/// Names the major version of these bindings in the archive. `scripts/build/exports.sh` refuses to link another.
#[cfg_attr(feature = "pg17", unsafe(export_name = "sift.pg.17"))]
#[cfg_attr(feature = "pg19", unsafe(export_name = "sift.pg.19"))]
#[cfg_attr(not(any(feature = "pg17", feature = "pg19")), unsafe(export_name = "sift.pg.18"))]
pub static BUILT_FOR: u8 = 0;

#[cfg(all(feature = "pg17", feature = "pg19"))]
compile_error!("the library is built for one PostgreSQL major: enable pg17 or pg19, or neither for 18");
