use core::ffi::c_void;

pub type HostCallback = unsafe extern "C" fn(*mut c_void);

#[derive(Debug)]
pub struct Callback<'a, T>(&'a mut T);

impl<'a, T> Callback<'a, T> {
    pub fn new(state: &'a mut T) -> Self {
        Self(state)
    }

    pub fn as_arg(&mut self) -> *mut c_void {
        core::ptr::from_mut(&mut *self.0).cast()
    }

    /// SAFETY: arg must be an outstanding exclusive as_arg borrow of this
    /// exact T, with no concurrent or recursive invocation for that borrow.
    pub unsafe fn invoke<R>(arg: *mut c_void, f: impl FnOnce(&mut T) -> R) -> R {
        // SAFETY: the caller supplies the unique live borrow from as_arg.
        f(unsafe { &mut *arg.cast::<T>() })
    }
}
