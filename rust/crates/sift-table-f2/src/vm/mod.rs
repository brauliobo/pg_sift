//! Visibility Map clear-batch tracker & closed-vblock recycling (`src/table/f2/vm/*`).

pub mod recycle;
pub mod state;

pub use state::VmClearRange;
