use core::mem::size_of;

pub(crate) unsafe fn sorted_record<T: Copy>(data: &[core::mem::MaybeUninit<u8>]) -> Result<T, sift_host::SiftError> {
    if data.len() != size_of::<T>() {
        return Err(sift_host::SiftError::invariant("unexpected sorted record size"));
    }
    Ok(unsafe { data.as_ptr().cast::<T>().read_unaligned() })
}
