pub(crate) mod custom_scan;
pub(crate) mod entity_probe;
pub(crate) mod merge_host;
pub(crate) mod plan;
pub(crate) mod unnest_expr;
pub(crate) mod unnest_pairs;
pub(crate) mod unnest_plan;
pub(crate) mod unnest_scan;

#[inline]
pub(crate) fn call_host_init<T>(
    mut val: T,
    f: impl FnOnce(&mut T, *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
) -> Result<T, sift_host::SiftError> {
    crate::call_host_ptr(|err| f(&mut val, err))?;
    Ok(val)
}
