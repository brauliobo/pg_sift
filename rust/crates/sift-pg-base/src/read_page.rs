//! One page of a relation, pinned and share-locked in the server or in the program that embeds the library.
use core::ops::Deref;
use sift_abi::HostRel;
use sift_abi::bytes::PageBytes;
use sift_host::SiftError;

#[cfg(feature = "host-pg")]
use crate::pg::pages::LockedPage as Page;
#[cfg(not(feature = "host-pg"))]
use host::HostPage as Page;

#[cfg(not(feature = "host-pg"))]
mod host {
    use super::{HostRel, PageBytes, SiftError};
    use core::ptr;
    use sift_abi::{HostBuf, SIFT_BUF_LOCK_SHARE, SiftErrBuf, SiftStatus};

    unsafe extern "C" {
        fn sift_host_buf_read(
            rel: *mut HostRel,
            block: u32,
            lock_mode: u8,
            out: *mut HostBuf,
            err: *mut SiftErrBuf,
        ) -> SiftStatus;
        fn sift_host_buf_release(buf: *mut HostBuf);
    }

    #[derive(Debug)]
    pub(super) struct HostPage(HostBuf);

    impl HostPage {
        pub(super) fn read(rel: &HostRel, block: u32) -> Result<Self, SiftError> {
            let mut buf = HostBuf::INVALID;
            // SAFETY: the relation is open.
            crate::guard::call_host(|err| unsafe {
                sift_host_buf_read(ptr::from_ref(rel).cast_mut(), block, SIFT_BUF_LOCK_SHARE, &mut buf, err)
            })?;
            Ok(Self(buf))
        }
        pub(super) const fn bytes(&self) -> *const PageBytes {
            self.0.page.cast()
        }
    }

    impl Drop for HostPage {
        fn drop(&mut self) {
            // SAFETY: this value holds the buffer.
            unsafe { sift_host_buf_release(&mut self.0) }
        }
    }
}

/// A page that nobody changes until this value is dropped.
#[derive(Debug)]
pub struct ReadPage(Page);

impl ReadPage {
    /// Reads block `block` of the main fork.
    pub fn read(rel: &HostRel, block: u32) -> Result<Self, SiftError> {
        Page::read(rel, block).map(Self)
    }
}

impl Deref for ReadPage {
    type Target = PageBytes;

    fn deref(&self) -> &PageBytes {
        // SAFETY: the pin keeps the page in place, and the lock keeps writers out.
        unsafe { &*self.0.bytes() }
    }
}
