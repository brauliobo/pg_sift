use core::ffi::c_void;

#[derive(Default, Copy, Clone, Debug)]
pub struct CoreAArgs {
    pub p: [*mut c_void; 8],
    pub u: [u64; 6],
    pub i: [i64; 4],
    pub w: [u32; 6],
    pub s: [i32; 4],
    pub f: [f64; 4],
    pub b: [bool; 6],
}
