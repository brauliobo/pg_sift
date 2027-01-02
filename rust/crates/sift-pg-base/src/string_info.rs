//! String buffers of the server, or of the program that embeds the library.
use sift_abi::ffi::CStringInfoData;
use sift_host::SiftError;
use sift_host::SiftErrorKind;

#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    fn sift_host_stringinfo_append(
        si: *mut CStringInfoData,
        data: *const u8,
        len: usize,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
}

/// Appends `data`, and grows the buffer when it does not fit.
///
/// # Safety
/// `buffer` is null, which appends nothing, or an initialized string buffer of the server that nothing else uses.
#[inline]
pub unsafe fn append(buffer: *mut CStringInfoData, data: &[u8]) -> Result<(), SiftError> {
    if data.is_empty() {
        return Ok(());
    }
    // SAFETY: the caller passes null or a live, exclusive string buffer; nothing here needs `Drop` across PG calls.
    unsafe {
        let Some(target) = buffer.as_mut() else { return Ok(()) };
        let (used, room) = (target.len as usize, target.maxlen as usize);
        if used.saturating_add(data.len()) >= room {
            let Ok(len) = i32::try_from(data.len()) else {
                return Err(SiftError::new(SiftErrorKind::Limit {
                    msg: "stringinfo append exceeds INT_MAX bytes".into(),
                }));
            };
            #[cfg(feature = "host-pg")]
            return crate::pg::pg_try_call(|| {
                sift_pg_sys::pg::appendBinaryStringInfo(buffer.cast(), data.as_ptr().cast(), len);
            });
            #[cfg(not(feature = "host-pg"))]
            return crate::guard::call_host(|err| {
                sift_host_stringinfo_append(buffer, data.as_ptr(), len as usize, err)
            });
        }
        target.len += data.len() as i32;
        let buf = crate::guard::opt_slice_mut(target.data.cast::<u8>(), room);
        buf[used..used + data.len()].copy_from_slice(data);
        buf[used + data.len()] = 0;
    }
    Ok(())
}

/// Empties the buffer and keeps its memory.
///
/// # Safety
/// As for [`append`].
#[inline]
pub unsafe fn reset(buffer: *mut CStringInfoData) {
    // SAFETY: the caller passes null or a buffer, whose memory holds at least one byte.
    unsafe {
        if let Some(target) = buffer.as_mut() {
            target.data.write(0);
            (target.len, target.cursor) = (0, 0);
        }
    }
}

/// The number of bytes in the buffer, zero for null.
///
/// # Safety
/// `buffer` is null or an initialized string buffer.
#[inline]
pub const unsafe fn len(buffer: *const CStringInfoData) -> i32 {
    // SAFETY: the caller passes null or a buffer.
    match unsafe { buffer.as_ref() } {
        Some(target) => target.len,
        None => 0,
    }
}
