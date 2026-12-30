use core::mem::MaybeUninit;

/// A record of a C interface with every byte zero, as its initializer expects it.
///
/// # Safety
/// All-zero bytes must be a valid `T`.
pub unsafe fn zeroed<T>() -> T {
    // SAFETY: the caller guarantees that all-zero bytes are a valid value.
    unsafe { MaybeUninit::zeroed().assume_init() }
}
