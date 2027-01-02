use core::ffi::c_int;
use sift_f1_store::ver_xstamp::{SIFT_XSTAMP_OPEN_MAX, XStamp, xstamp_pack, xstamp_union, xwait_note};
/// C-ABI mirror of `SiftXStamp` in `src/col/f1/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftXStampC {
    pub next: u32,
    pub base: u32,
    pub open: u64,
}
/// C-ABI mirror of `SiftXWait` in `src/col/f1/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftXWaitC {
    pub top: u32,
    pub n: c_int,
    pub xid: [u32; SIFT_XSTAMP_OPEN_MAX],
}
sift_pg_base::from_zeros!(SiftXWaitC);
pub fn sift_xwait_note(wr: &mut SiftXWaitC, x: u32) -> bool {
    let mut n = wr.n.max(0) as usize;
    let ok = xwait_note(&mut wr.xid, &mut n, x);
    wr.n = n as i32;
    ok
}
pub extern "C" fn sift_xstamp_pack(top: u32, xid: Option<&u32>, n: c_int) -> SiftXStampC {
    let xs = unsafe {
        crate::guard::opt_slice(xid.map_or(core::ptr::null(), core::ptr::from_ref), n.max(0) as usize)
    };
    let s = xstamp_pack(top, xs);
    SiftXStampC { next: s.next, base: s.base, open: s.open }
}
pub extern "C" fn sift_xstamp_union(a: Option<&mut SiftXStampC>, b: Option<&SiftXStampC>) -> bool {
    let (Some(ar), Some(br)) = (a, b) else {
        return false;
    };
    let mut xa = XStamp { next: ar.next, base: ar.base, open: ar.open };
    let xb = XStamp { next: br.next, base: br.base, open: br.open };
    let ok = xstamp_union(&mut xa, xb);
    ar.next = xa.next;
    ar.base = xa.base;
    ar.open = xa.open;
    ok
}
