#![forbid(unsafe_code)]

//! Memory budgets, and the budget classes and pressure states of `core/memtrack.h`.

mod budget;
mod budget_vec;

pub use budget::{Budget, Charge, Full, SharedBudget, Source};
pub use budget_vec::BudgetVec;

/// Memory budget class mirroring `SiftBudgetClass` in `src/core/memtrack.h`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BudgetClass {
    WorkMem = 0,
    HashMem = 1,
    MaintMem = 2,
}

impl BudgetClass {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::WorkMem),
            1 => Some(Self::HashMem),
            2 => Some(Self::MaintMem),
            _ => None,
        }
    }
}

/// Memory pressure state mirroring `SiftMemPressure` in `src/core/memtrack.h`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum MemPressure {
    Ok = 0,
    Soft = 1,
    Hard = 2,
}

impl MemPressure {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Ok,
            1 => Self::Soft,
            _ => Self::Hard,
        }
    }
}
