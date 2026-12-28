use crate::guard::run_ffi;
use core::ffi::c_void;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
pub unsafe fn s1_pg_call<T>(default: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut out = default;
    unsafe {
        pg_global::call(|eb| {
            run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}
/// C-ABI envelope matching `S1Io` (`src/host_pg/agg_plan_leaf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct S1Io {
    pub a: [u64; 6],
    pub i: [i64; 4],
    pub f: [f64; 4],
    pub out: [u64; 4],
}
#[inline]
pub fn handle<T>(value: *const T) -> *const c_void {
    value.cast()
}
impl S1Io {
    #[inline]
    pub fn handles<const N: usize>(values: [*const c_void; N]) -> Self {
        let mut io = Self::default();
        for (slot, value) in io.a.iter_mut().zip(values) {
            *slot = value.expose_provenance() as u64;
        }
        io
    }
    #[inline]
    pub fn word(mut self, slot: usize, value: u64) -> Self {
        self.a[slot] = value;
        self
    }
    #[inline]
    pub fn ints<const N: usize>(mut self, values: [i64; N]) -> Self {
        self.i[..N].copy_from_slice(&values);
        self
    }
    #[inline]
    pub fn floats<const N: usize>(mut self, values: [f64; N]) -> Self {
        self.f[..N].copy_from_slice(&values);
        self
    }
}
pub fn s1_enter(entry: impl FnOnce(&mut S1Io) -> Result<(), SiftError>, mut io: S1Io) -> [u64; 4] {
    unsafe {
        s1_pg_call([0u64; 4], || {
            entry(&mut io)?;
            Ok(io.out)
        })
    }
}
