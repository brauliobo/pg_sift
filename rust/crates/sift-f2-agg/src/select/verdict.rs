use sift_f2_wire::abi_consts::shared::{V_MAYBE, V_NO, V_YES};

/// What an index knows about a predicate on a row; `Maybe` asks for the heap row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Verdict {
    No = V_NO,
    Yes = V_YES,
    Maybe = V_MAYBE,
}

impl Verdict {
    #[inline]
    pub const fn code(self) -> u32 {
        self as u32
    }
}

impl From<bool> for Verdict {
    #[inline]
    fn from(holds: bool) -> Self {
        if holds { Self::Yes } else { Self::No }
    }
}
