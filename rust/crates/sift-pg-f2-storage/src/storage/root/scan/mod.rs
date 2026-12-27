//! Format 2 root scan modules: slab_view, locate, par, and pin_win.

mod loc;
pub mod locate;
pub mod locate_ops;
mod morsel;
pub mod par;
pub mod par_host;
mod parallel;
mod pin_prims;
pub mod pin_slot;
pub mod pin_win;
mod prims;
mod slab;
pub mod slab_view;
