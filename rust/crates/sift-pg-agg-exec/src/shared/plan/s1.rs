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
    pub subject: u64,
    pub input: u64,
    pub context: u64,
    pub target: u64,
    pub data: u64,
    pub callback: u64,
    pub mode: i64,
    pub detail: i64,
    pub option: i64,
    pub auxiliary: i64,
    pub estimate: f64,
    pub rows: f64,
    pub cost: f64,
    pub fraction: f64,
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
        let slots = [
            &mut io.subject,
            &mut io.input,
            &mut io.context,
            &mut io.target,
            &mut io.data,
            &mut io.callback,
        ];
        for (slot, value) in slots.into_iter().zip(values) {
            *slot = value.expose_provenance() as u64;
        }
        io
    }
    #[inline]
    pub fn word(mut self, slot: usize, value: u64) -> Self {
        match slot {
            0 => self.subject = value,
            1 => self.input = value,
            2 => self.context = value,
            3 => self.target = value,
            4 => self.data = value,
            5 => self.callback = value,
            _ => unreachable!("invalid S1Io word slot"),
        }
        self
    }
    #[inline]
    fn fill<T, const N: usize>(slots: [&mut T; 4], values: [T; N]) {
        for (slot, value) in slots.into_iter().zip(values) {
            *slot = value;
        }
    }
    #[inline]
    pub fn ints<const N: usize>(mut self, values: [i64; N]) -> Self {
        Self::fill(
            [
                &mut self.mode,
                &mut self.detail,
                &mut self.option,
                &mut self.auxiliary,
            ],
            values,
        );
        self
    }
    #[inline]
    pub fn floats<const N: usize>(mut self, values: [f64; N]) -> Self {
        Self::fill(
            [
                &mut self.estimate,
                &mut self.rows,
                &mut self.cost,
                &mut self.fraction,
            ],
            values,
        );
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
