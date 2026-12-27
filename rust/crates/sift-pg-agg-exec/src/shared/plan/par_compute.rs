use sift_vec::par_compute::ParArenaSizes;
/// C-ABI mirror of `ParSizes` (`src/agg/par/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParSizes {
    pub scratch: usize,
    pub work: usize,
    pub state_min: usize,
    pub state_want: usize,
}
impl From<ParArenaSizes> for CParSizes {
    #[inline]
    fn from(s: ParArenaSizes) -> Self {
        Self {
            scratch: s.scratch,
            work: s.work,
            state_min: s.state_min,
            state_want: s.state_want,
        }
    }
}
