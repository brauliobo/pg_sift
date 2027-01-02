use crate::crt::entry::pg_snap_read;
use crate::guard::{opt_slice, opt_slice_mut};
use sift_abi::HostSnap;
pub use sift_pg_base::abi::engine::SiftSnapVisKey;
#[repr(C)]
#[derive(Default)]
pub(crate) struct PgSnapFields {
    pub(crate) mvcc: bool,
    pub(crate) suboverflowed: bool,
    pub(crate) recovery: bool,
    pub(crate) xmin: u32,
    pub(crate) xmax: u32,
    pub(crate) xcnt: u32,
    pub(crate) subxcnt: i32,
    pub(crate) xip: *const u32,
    pub(crate) subxip: *const u32,
}
impl PgSnapFields {
    unsafe fn read(snap: *const HostSnap) -> Self {
        let mut fields = Self::default();
        if !snap.is_null() {
            unsafe { pg_snap_read(snap, &mut fields) };
        }
        fields
    }
    fn nsub(&self) -> u32 {
        if self.suboverflowed && !self.recovery { 0 } else { self.subxcnt.max(0) as u32 }
    }
    fn count(&self) -> usize {
        self.xcnt as usize + self.nsub() as usize
    }
    fn xids(&self) -> (&[u32], &[u32]) {
        unsafe { (opt_slice(self.xip, self.xcnt as usize), opt_slice(self.subxip, self.nsub() as usize)) }
    }
    fn key(&self, xids: *mut u32) -> SiftSnapVisKey {
        SiftSnapVisKey {
            mvcc: self.mvcc,
            xmin: self.xmin,
            xmax: self.xmax,
            xcnt: self.xcnt,
            nsub: self.nsub(),
            suboverflowed: self.suboverflowed,
            recovery: self.recovery,
            xids,
        }
    }
}
pub fn sift_snap_vis_bytes(snap: Option<&HostSnap>) -> usize {
    size_of::<u32>()
        * unsafe { PgSnapFields::read(snap.map_or(core::ptr::null(), |s| s.as_ptr().cast_const())) }.count()
}
pub unsafe fn sift_snap_vis_copy(snap: *const HostSnap, xids: *mut u32) -> SiftSnapVisKey {
    let (fields, copy) = unsafe {
        let fields = PgSnapFields::read(snap);
        let copy = opt_slice_mut(xids, fields.count());
        (fields, copy)
    };
    let (xip, subxip) = fields.xids();
    for (to, from) in copy.iter_mut().zip(xip.iter().chain(subxip)) {
        *to = *from;
    }
    fields.key(xids)
}
pub fn sift_snap_vis_equal(k: Option<&SiftSnapVisKey>, snap: Option<&HostSnap>) -> bool {
    let Some(key) = k.filter(|key| key.mvcc) else {
        return false;
    };
    unsafe {
        let fields = PgSnapFields::read(snap.map_or(core::ptr::null(), |s| s.as_ptr().cast_const()));
        let (xip, subxip) = fields.xids();
        *key == fields.key(key.xids) && opt_slice(key.xids, fields.count()).strip_prefix(xip) == Some(subxip)
    }
}
