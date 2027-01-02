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
mod fmgr;
mod node;
mod page;
mod rt;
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
pub use catalog::*;
pub use datum::*;
pub use fmgr::*;
pub use node::*;
pub use page::*;
pub use rt::*;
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
