use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC, tier_error};
use crate::f2::storage::tier::io::{CFileBe, CTierBackend, CTierObjInfo, Listing};
use crate::f2::storage::tier::policy::op_dispatch::CTierSrc;
use crate::f2::storage::tier::s3::CS3Be;
use core::ffi::c_int;
use sift_f2_tier::chunk_cache::{FetchError, RangeGet, RangeReader};
use sift_f2_tier::crypto::SHA256_LEN;
use sift_host::SiftError;

/// What a store answered to an upload.
#[derive(Debug, Default)]
pub(crate) struct Uploaded {
    pub(crate) rc: c_int,
    pub(crate) info: CTierObjInfo,
    pub(crate) crc: u32,
    pub(crate) sha: [u8; SHA256_LEN],
}

/// An open object store: a directory of this host, or a bucket.
#[derive(Debug)]
pub enum Store<'a> {
    File(&'a CFileBe),
    S3(&'a mut CS3Be),
}

impl<'a> Store<'a> {
    /// # Safety
    /// `be` is null or a store that `sift_rs_tier_open` returned, stays open for the lifetime of the result, and nothing else uses it meanwhile.
    pub(crate) unsafe fn borrow(be: Option<sift_pg_base::pg::borrow::PgRef<'a, CTierBackend>>) -> Option<Self> {
        // SAFETY: the caller promises an open store; `is_local` says which of the two types it was made as.
        let be = be?.as_ptr();
        unsafe { Some(if (*be).is_local { Self::File(&*be.cast()) } else { Self::S3(&mut *be.cast()) }) }
    }

    /// The store of a policy that must have one.
    ///
    /// # Safety
    /// As for [`Self::borrow`].
    pub(crate) unsafe fn open(
        be: Option<sift_pg_base::pg::borrow::PgRef<'a, CTierBackend>>,
    ) -> Result<Self, SiftError> {
        // SAFETY: the caller's promise about `be` is passed on.
        unsafe { Self::borrow(be) }.ok_or_else(|| SiftError::invalid("the tier policy has no open store"))
    }

    pub(crate) fn is_local(&self) -> bool {
        matches!(self, Self::File(_))
    }

    pub(crate) fn head(&mut self, key: &str, err: &mut SiftTierErrC) -> Result<(c_int, CTierObjInfo), SiftError> {
        match self {
            Self::File(f) => Ok(f.head(key, err)),
            Self::S3(b) => b.head(key, err),
        }
    }

    pub(crate) fn read(
        &mut self,
        key: &str,
        off: u64,
        dst: &mut [u8],
        err: &mut SiftTierErrC,
    ) -> Result<c_int, SiftError> {
        match self {
            Self::File(f) => Ok(f.get(key, off, dst, err)),
            Self::S3(b) => b.get(key, off, dst, err),
        }
    }

    pub(crate) fn del(&mut self, key: &str, err: &mut SiftTierErrC) -> Result<c_int, SiftError> {
        match self {
            Self::File(f) => Ok(f.del(key, err)),
            Self::S3(b) => b.del(key, err),
        }
    }

    pub(crate) fn list(
        &mut self,
        prefix: &str,
        page: &mut Listing,
        err: &mut SiftTierErrC,
    ) -> Result<c_int, SiftError> {
        match self {
            Self::File(f) => f.list(prefix, page, err),
            Self::S3(b) => b.list(prefix, page, err),
        }
    }

    pub(crate) fn put_empty(&mut self, key: &str, sha_hex: &str, err: &mut SiftTierErrC) -> Result<c_int, SiftError> {
        // SAFETY: an empty source is never read.
        unsafe { self.put(key, &CTierSrc::EMPTY, sha_hex, err) }.map(|(rc, _)| rc)
    }

    /// # Safety
    /// `src.read` reads every range below `src.len` with `src.arg`.
    pub(crate) unsafe fn put(
        &mut self,
        key: &str,
        src: &CTierSrc,
        sha_hex: &str,
        err: &mut SiftTierErrC,
    ) -> Result<(c_int, CTierObjInfo), SiftError> {
        // SAFETY: the caller's promise about `src` is passed on.
        unsafe {
            match self {
                Self::File(f) => f.put(key, src, err),
                Self::S3(b) => b.put(key, src, sha_hex, err),
            }
        }
    }

    /// Uploads in parts and digests on the way; only a bucket takes parts.
    ///
    /// # Safety
    /// As for [`Self::put`].
    pub(crate) unsafe fn put_parts(
        &mut self,
        key: &str,
        src: &CTierSrc,
        err: &mut SiftTierErrC,
    ) -> Result<Uploaded, SiftError> {
        match self {
            Self::File(_) => Ok(Uploaded { rc: SIFT_TIER_OK, ..Uploaded::default() }),
            // SAFETY: the caller's promise about `src` is passed on.
            Self::S3(b) => unsafe { b.put_parts(key, src, err) },
        }
    }
}

fn fetched(rc: c_int, err: &SiftTierErrC) -> Result<(), FetchError> {
    if rc == SIFT_TIER_OK { Ok(()) } else { Err(tier_error(rc, err).into()) }
}

impl RangeReader for Store<'_> {
    fn get(&mut self, key: &str, off: u64, dst: &mut [u8]) -> Result<(), FetchError> {
        let mut err = SiftTierErrC::default();
        fetched(self.read(key, off, dst, &mut err)?, &err)
    }

    fn get_batch(&mut self, gets: &mut [RangeGet<'_>]) -> Result<(), FetchError> {
        let mut err = SiftTierErrC::default();
        let rc = match self {
            Self::File(f) => f.get_batch(gets, &mut err),
            Self::S3(b) => b.get_batch(gets, &mut err)?,
        };
        fetched(rc, &err)
    }
}
