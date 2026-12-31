use crate::f2::storage::abi::base::{
    CExtent, CRelFileLocator, sift_f2d_fsm_release_try, sift_f2d_register_preferred_cbs,
};
use core::cell::RefCell;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
struct PreferredState {
    extents: Vec<CExtent>,
    pos: usize,
    locator: CRelFileLocator,
    registered: bool,
}
impl PreferredState {
    fn clear(&mut self) {
        self.extents.clear();
        self.pos = 0;
    }
    fn has_any(&self) -> bool {
        self.pos < self.extents.len()
    }
}
sift_pg_base::pg_backend_local! {
    static PREFERRED: RefCell<PreferredState> = const {
        RefCell::new(PreferredState {
            extents: Vec::new(),
            pos: 0,
            locator: CRelFileLocator { spc_oid: 0, db_oid: 0, rel_number: 0 },
            registered: false,
        })
    };
}
extern "C" fn preferred_clear_cb() {
    PREFERRED.with(|cell| cell.borrow_mut().clear());
}
#[inline]
fn rel_matches(rel: &HostRel, st: &PreferredState) -> bool {
    st.has_any() && rel.locator() == st.locator
}
pub fn sift_part_preferred_of(rel: &HostRel) -> bool {
    PREFERRED.with(|cell| rel_matches(rel, &cell.borrow()))
}
pub unsafe fn sift_rs_part_prefer_extents(
    rel: &HostRel,
    ext: *const CExtent,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    if PREFERRED.with(|cell| !cell.borrow().registered) {
        unsafe { sift_f2d_register_preferred_cbs(preferred_clear_cb, preferred_clear_cb)? };
        PREFERRED.with(|cell| cell.borrow_mut().registered = true);
    }
    let count = n.max(0) as usize;
    let copy = if count > 0 && !ext.is_null() { unsafe { opt_slice(ext, count) }.to_vec() } else { Vec::new() };
    let loc = rel.locator();
    PREFERRED.with(|cell| {
        let mut st = cell.borrow_mut();
        st.extents = copy;
        st.pos = 0;
        st.locator = loc;
    });
    Ok(())
}
pub unsafe fn sift_part_discard_preferred(locator: *const CRelFileLocator) {
    let Some(&target) = (unsafe { locator.as_ref() }) else {
        return;
    };
    PREFERRED.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.has_any() && st.locator == target {
            st.clear();
        }
    });
}
pub fn sift_rs_part_release_preferred(rel: &HostRel) -> Result<(), sift_host::SiftError> {
    let held = PREFERRED.with(|cell| {
        let mut st = cell.borrow_mut();
        if rel_matches(rel, &st) {
            let pos = st.pos;
            st.pos = 0;
            Some((core::mem::take(&mut st.extents), pos))
        } else {
            None
        }
    });
    if let Some((extents, pos)) = held {
        let rem = &extents[pos..];
        unsafe { sift_f2d_fsm_release_try(rel.as_ptr(), rem, rem.len() as c_int) }?;
    }
    Ok(())
}
pub unsafe fn sift_part_take_preferred(rel: &HostRel, want: &mut u64, chunk: u64, out: *mut CExtent) -> c_int {
    if out.is_null() {
        return 0;
    }
    PREFERRED.with(|cell| {
        let mut st = cell.borrow_mut();
        let (mut taken, mut rem) = (0usize, *want);
        while rem > 0 && rel_matches(rel, &st) {
            let pos = st.pos;
            let head = &mut st.extents[pos];
            let take = u64::from(head.nblocks).min(rem).min(chunk);
            unsafe { out.add(taken).write(CExtent { start: head.start, nblocks: take as u32 }) };
            taken += 1;
            rem -= take;
            head.start += take as u32;
            head.nblocks -= take as u32;
            if head.nblocks == 0 {
                st.pos += 1;
                if !st.has_any() {
                    st.clear();
                }
            }
        }
        *want = rem;
        taken as i32
    })
}
pub unsafe fn sift_part_take_preferred_page(rel: &HostRel, blk: *mut u32) -> bool {
    let Some(dst) = (unsafe { blk.as_mut() }) else {
        return false;
    };
    let (mut want, mut one) = (1u64, CExtent::default());
    if !sift_part_preferred_of(rel) || unsafe { sift_part_take_preferred(rel, &mut want, 1, &mut one) } == 0 {
        return false;
    }
    *dst = one.start;
    true
}
