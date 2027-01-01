use crate::leaf::segment_callbacks::sift_r3_unit_cache_init;
use crate::seg::{SIFT_COL_PAD, SegPriv, SiftColSegmentC};
use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::mem::{ManuallyDrop, MaybeUninit};
use core::ops::Deref;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};
use sift_pg_col::host::types::UnitBuffer;
const UNIT_KEEP: usize = 4;
const UNIT_KEEP_BYTES: usize = 4usize << 20;
#[derive(Default)]
struct UnitPool {
    memory: Option<McxtRef<'static>>,
    spares: Vec<ManuallyDrop<UnitBuffer>>,
    tick: u64,
}
sift_pg_base::pg_backend_local! {
    static UNIT_POOL: RefCell<UnitPool> = RefCell::new(UnitPool::default());
}
pub extern "C" fn sift_rs_unit_spare_oldest() -> u64 {
    UNIT_POOL.with_borrow(|pool| if pool.spares.is_empty() { u64::MAX } else { pool.tick })
}
pub extern "C" fn sift_rs_unit_spare_evict_one() -> bool {
    let Some(spare) = UNIT_POOL.with_borrow_mut(|pool| pool.spares.pop()) else { return false };
    // SAFETY: eviction transfers this chunk to the cache for release and budget resynchronization.
    unsafe { crate::host::sift_cache_free(ManuallyDrop::into_inner(spare).into_raw().cast()) };
    true
}
fn spare(buf: ManuallyDrop<UnitBuffer>) {
    let limit = UNIT_KEEP_BYTES.min(crate::host::sift_cache_scan_bytes());
    if buf.len() > limit || UNIT_POOL.with_borrow(|pool| pool.spares.len() == UNIT_KEEP) {
        drop(ManuallyDrop::into_inner(buf));
        return;
    }
    UNIT_POOL.with_borrow_mut(|pool| {
        pool.spares.push(buf);
        pool.tick = crate::host::sift_cache_tick();
    });
}
fn unit_give_back(state: &SegPriv<'_>) {
    if let Some(buf) = state.unitbuf.take() {
        spare(buf);
    }
}
/// The unit buffer of a segment while a reader has it. The segment has none meanwhile, so nothing is borrowed across
/// a read, and a context reset that runs on top of a reader that never returns (the process exits) gives nothing back.
pub(crate) struct UnitHold<'s> {
    slot: &'s Cell<Option<ManuallyDrop<UnitBuffer>>>,
    buf: Option<ManuallyDrop<UnitBuffer>>,
}
impl<'s> UnitHold<'s> {
    pub(crate) fn of(state: &'s SegPriv<'_>) -> Self {
        Self { slot: &state.unitbuf, buf: state.unitbuf.take() }
    }
}
impl Deref for UnitHold<'_> {
    type Target = [Cell<MaybeUninit<u8>>];
    fn deref(&self) -> &Self::Target {
        self.buf.as_ref().map_or(&[], |buf| buf)
    }
}
impl Drop for UnitHold<'_> {
    fn drop(&mut self) {
        if let Some(buf) = self.buf.take()
            && let Some(other) = self.slot.replace(Some(buf))
        {
            spare(other);
        }
    }
}
pub unsafe extern "C" fn sift_rs_unit_release_cb(arg: *mut c_void) {
    unsafe { unit_give_back(&*arg.cast::<SegPriv<'_>>()) };
}
pub unsafe fn sift_cseg_unit_release(seg: *mut SiftColSegmentC) {
    unsafe { unit_give_back((*seg).state()) };
}
pub fn sift_cseg_unit_bytes(seg: &SiftColSegmentC) -> usize {
    UnitHold::of(seg.state()).len()
}
fn take_spare(need: usize) -> Option<ManuallyDrop<UnitBuffer>> {
    UNIT_POOL.with_borrow_mut(|pool| {
        let best = pool
            .spares
            .iter()
            .enumerate()
            .rev()
            .min_by_key(|(_, buf)| {
                let cap = buf.len();
                if cap >= need { (false, cap) } else { (true, usize::MAX - cap) }
            })?
            .0;
        Some(pool.spares.swap_remove(best))
    })
}
/// # Safety
/// The state must live through its context's reset callback.
pub(crate) unsafe fn unit_room<'s>(
    mcxt: McxtRef<'_>,
    state: &'s SegPriv<'_>,
    len: u32,
) -> Result<UnitHold<'s>, SiftError> {
    let need = len as usize + SIFT_COL_PAD;
    let mut held = UnitHold::of(state);
    let cap = held.len();
    if need > cap {
        let memory = if let Some(cx) = UNIT_POOL.with_borrow(|pool| pool.memory) {
            cx
        } else {
            // SAFETY: the registered pool context lives for the backend.
            let cx = unsafe { McxtRef::from_raw(sift_r3_unit_cache_init()?) };
            UNIT_POOL.with_borrow_mut(|pool| pool.memory = Some(cx));
            cx
        };
        if !state.unit_kept.get() {
            unsafe { mcxt.on_reset(sift_rs_unit_release_cb, ptr::from_ref(state).cast_mut().cast())? };
            state.unit_kept.set(true);
        }
        if held.buf.is_none() {
            held.buf = take_spare(need);
        }
        if held.len() < need {
            let next = need.max(cap.saturating_mul(2));
            let old = held.buf.as_ref().map_or(ptr::null_mut(), |buf| buf.as_ptr().cast_mut().cast());
            // SAFETY: the reader owns this chunk. A failed growth leaves it intact. Cells may contain unread bytes.
            let data = unsafe { crate::common::regrow_huge_in(memory.as_ptr(), old, next)? };
            let grown = unsafe { PgSlice::from_raw(ptr::slice_from_raw_parts_mut(data.cast(), next)) };
            held.buf = grown.map(ManuallyDrop::new);
        }
    }
    Ok(held)
}
