use super::HostCallback;
use crate::storage::col_delta::{srv_stage::LocateCurrent, validate::SiftCdiValidation};

#[derive(Default)]
enum PointLookup<'a> {
    #[default]
    Plain,
    Published(LocateCurrent<'a>),
    Validation(core::cell::RefCell<&'a mut SiftCdiValidation>),
}
#[derive(Default)]
struct PointCallbacks<'a, 'b, 'p> {
    lookup: PointLookup<'a>,
    check: Option<&'a mut sift_pg_table::types::RowCheck<'b>>,
    packed: Option<&'p mut dyn sift_pg_table::leaf::PackedHit>,
}
#[derive(Clone, Copy)]
enum GranuleLoader {
    Cache,
    Uncached,
}

mod loc;
pub mod locate;
pub mod locate_ops;
mod morsel;
pub mod par;
pub mod par_host;
pub(crate) mod parallel;
mod pin_prims;
pub mod pin_slot;
pub mod pin_win;
mod prims;
mod slab;
pub mod slab_view;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_root_scan: sift_pg_base::FnTable<4> = sift_pg_base::FnTable([
    par::sift_f2_par_plan_build as *const (),
    par::sift_f2_par_plan_stream as *const (),
    pin_slot::sift_pin_slot_filter_a as *const (),
    pin_slot::sift_pin_win_json as *const (),
]);
