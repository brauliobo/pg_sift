use crate::f2::storage::abi::base::{
    CExtent, CRelFileLocator, sift_f2d_fsm_release_try, sift_f2d_register_preferred_cbs,
};
use sift_abi::HostRel;
use sift_pg_base::backend_cell::StateCell;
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
    static PREFERRED: StateCell<PreferredState> = const {
        StateCell::new(PreferredState {
            extents: Vec::new(),
            pos: 0,
            locator: CRelFileLocator { spc_oid: 0, db_oid: 0, rel_number: 0 },
            registered: false,
        })
    };
}
extern "C" fn preferred_clear_cb() {
    PREFERRED.with_data(|s| s.clear());
}
#[inline]
fn matches(loc: CRelFileLocator, st: &PreferredState) -> bool {
    st.has_any() && loc == st.locator
}
pub fn sift_part_preferred_of(rel: &HostRel) -> bool {
    let loc = rel.locator();
    PREFERRED.with_data(|s| matches(loc, s))
}
pub fn sift_rs_part_prefer_extents(rel: &HostRel, ext: &[CExtent]) -> Result<(), sift_host::SiftError> {
    if PREFERRED.with_data(|st| !st.registered) {
        unsafe { sift_f2d_register_preferred_cbs(preferred_clear_cb, preferred_clear_cb)? };
        PREFERRED.with_data(|s| s.registered = true);
    }
    let copy = ext.to_vec();
    let loc = rel.locator();
    PREFERRED.with_data(|st| {
        st.extents = copy;
        st.pos = 0;
        st.locator = loc;
    });
    Ok(())
}
pub fn sift_part_discard_preferred(target: &CRelFileLocator) {
    PREFERRED.with_data(|st| {
        if st.has_any() && st.locator == *target {
            st.clear();
        }
    });
}
pub fn sift_rs_part_release_preferred(rel: &HostRel) -> Result<(), sift_host::SiftError> {
    let loc = rel.locator();
    let held = PREFERRED.with_data(|st| {
        if matches(loc, st) {
            let pos = st.pos;
            st.pos = 0;
            Some((core::mem::take(&mut st.extents), pos))
        } else {
            None
        }
    });
    if let Some((extents, pos)) = held {
        let rem = &extents[pos..];
        sift_f2d_fsm_release_try(rel, rem)?;
    }
    Ok(())
}
pub fn sift_part_take_preferred(rel: &HostRel, want: &mut u64, chunk: u64) -> Vec<CExtent> {
    let loc = rel.locator();
    PREFERRED.with_data(|st| {
        let (mut taken, mut rem) = (Vec::new(), *want);
        while rem > 0 && matches(loc, st) {
            let pos = st.pos;
            let head = &mut st.extents[pos];
            let take = u64::from(head.nblocks).min(rem).min(chunk);
            taken.push(CExtent { start: head.start, nblocks: take as u32 });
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
        taken
    })
}
pub fn sift_part_take_preferred_page(rel: &HostRel) -> Option<u32> {
    let mut want = 1u64;
    if !sift_part_preferred_of(rel) {
        return None;
    }
    sift_part_take_preferred(rel, &mut want, 1).first().map(|e| e.start)
}
