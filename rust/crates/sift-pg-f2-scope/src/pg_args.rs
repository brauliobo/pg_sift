#[cfg(feature = "testing")]
use core::ffi::c_void;

#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct PgArgs {
    pub p: [*mut c_void; 10],
    pub u: [u64; 8],
    pub i: [i64; 4],
}

#[cfg(feature = "testing")]
impl PgArgs {
    #[inline]
    pub(crate) fn new(
        pointers: impl sift_pg_base::frame::FramePointers,
        unsigned: &[u64],
        signed: &[i64],
    ) -> Self {
        let mut p = [core::ptr::null_mut(); 10];
        pointers.write(&mut p);
        Self {
            p,
            u: slots(unsigned),
            i: slots(signed),
        }
    }
}

#[inline]
pub(crate) fn slots<T: Default + Copy, const N: usize>(values: &[T]) -> [T; N] {
    let mut slots = [T::default(); N];
    slots[..values.len()].copy_from_slice(values);
    slots
}
