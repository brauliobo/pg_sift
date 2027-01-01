//! State that all backends share, each kind in a named segment of dynamic shared memory.

use super::SiftDsmInitFn;
use core::cell::Cell;
use core::ffi::{CStr, c_void};
use core::mem::{align_of, size_of};
use sift_host::SiftError;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::lwlock::Tranche;

/// How a segment is named and made.
#[derive(Clone, Copy, Debug)]
pub struct SegmentKind {
    pub name: &'static CStr,
    /// The name of its locks in the wait events.
    pub locks: &'static CStr,
    pub zeroed: usize,
}

/// # Safety
/// Other backends change the value while this one holds a shared reference: all of it that changes after `init` lies in cells, atomics and
/// locks. `zeroed` leading bytes of zeros and any bytes after them are a valid value.
pub unsafe trait SharedState: 'static {
    fn segment() -> SegmentKind;
    /// Fills a new segment, before another backend can see it.
    fn init(&self, tranche: Tranche);
}

#[repr(C)]
struct ShmState<T> {
    tranche: Cell<Tranche>,
    state: T,
}

fn state_offset<T>(address: usize) -> usize {
    address.wrapping_neg() & (align_of::<ShmState<T>>() - 1)
}

unsafe extern "C" fn init<T: SharedState>(raw: *mut c_void, _: *mut c_void) {
    let new = raw.wrapping_byte_add(state_offset::<T>(raw.addr())).cast::<ShmState<T>>();
    // SAFETY: `attach` asked for a whole segment and the way to its first aligned byte, and only this backend knows the memory yet.
    let new = unsafe {
        new.cast::<u8>().write_bytes(0, core::mem::offset_of!(ShmState<T>, state) + T::segment().zeroed);
        &*new
    };
    new.tranche.set(Tranche::new(T::segment().locks));
    new.state.init(new.tranche.get());
}

/// The state, made by the first backend that asks, or `None` when shared memory has no room for it. [`shortage`] then tells why.
pub fn attach<T: SharedState>() -> Result<Option<&'static T>, SiftError> {
    let bytes = size_of::<ShmState<T>>() + align_of::<ShmState<T>>();
    let init: SiftDsmInitFn = init::<T>;
    // SAFETY: the name is a C string and `init` fills a segment of this size.
    let raw =
        guard(|| unsafe { (crate::host::bindings().csys.sift_dsm_try)(T::segment().name.as_ptr(), bytes, init) })?;
    if raw.is_null() {
        return Ok(None);
    }
    // SAFETY: `init` has filled the segment, which stays mapped until the backend ends.
    let found = unsafe { &*raw.wrapping_byte_add(state_offset::<T>(raw.addr())).cast::<ShmState<T>>() };
    found.tranche.get().register(T::segment().locks);
    Ok(Some(&found.state))
}

pub fn shortage() -> String {
    // SAFETY: the reason is a C string of this backend, copied before the next call can change it.
    unsafe { sift_pg_base::cstr::cstr_lossy((crate::host::bindings().csys.sift_dsm_why)()) }.into()
}
