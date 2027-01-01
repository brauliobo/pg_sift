use super::pg_syms::pg_try;
use crate::SiftSegEntry;
use crate::bm25::{sift_cwbuf_decoded, sift_dir_free, sift_dir_read, sift_dir_version, sift_maint_kind_backoff_ms};
use crate::consts::{SIFT_SEG_DIRTY, SIFT_SEG_WBUF_SEALED};
use crate::dispatch::io::pg_dir_segs;
use crate::merge::irreducible_segments;
use crate::seg_abi::CSiftScoreRef;
use crate::text_index::TextIndex;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_f1_store::store_abi_types::CSiftF1MetaPage;
use sift_host::SiftError;
use sift_host::pg_consts::SIFT_META_FAILURES_MASK;
use sift_pg_base::abi::engine::CSiftDirSnapshot;
use sift_pg_base::guard::opt_slice;

/// The metapage of an index and its list of segments, as they were at one moment.
#[derive(Debug)]
pub(crate) struct IndexDirectory {
    pub meta: CSiftF1MetaPage,
    pub version: u32,
    pub segs: Vec<SiftSegEntry>,
}

impl IndexDirectory {
    pub(crate) fn read(index: &HostRel) -> Result<Self, SiftError> {
        // SAFETY: the index is open, and the snapshot is copied before it is freed.
        unsafe {
            let snap = pg_try(|| sift_dir_read(index.as_ptr()))?;
            let directory = Self::copy_of(snap);
            pg_try(|| sift_dir_free(snap))?;
            Ok(directory)
        }
    }

    /// # Safety
    /// `snap` must be a live snapshot.
    pub(crate) unsafe fn copy_of(snap: *const CSiftDirSnapshot) -> Self {
        let mut count = 0;
        // SAFETY: the caller's; `CSiftF1MetaPage` is the layout of `meta`.
        unsafe {
            let segs = pg_dir_segs(snap, &mut count);
            Self {
                meta: ptr::read_unaligned((&raw const (*snap).meta).cast::<CSiftF1MetaPage>()),
                version: (*snap).version,
                segs: opt_slice(segs, count.max(0) as usize).to_vec(),
            }
        }
    }

    /// The version that the index has now.
    pub(crate) fn current_version(index: &HostRel) -> Result<u32, SiftError> {
        // SAFETY: the index is open.
        pg_try(|| unsafe { sift_dir_version(index.as_ptr()) })
    }

    pub(crate) fn has(&self, seg_gen: u64, kind: u8) -> bool {
        self.segs.iter().any(|s| s.seg_gen == seg_gen && s.kind == kind)
    }

    pub(crate) fn immutable(&self) -> impl Iterator<Item = &SiftSegEntry> {
        self.segs.iter().filter(|s| s.kind == SIFT_SEG_IMMUTABLE)
    }

    pub(crate) fn dirty(&self) -> impl Iterator<Item = &SiftSegEntry> {
        self.immutable().filter(|s| (s.flags & SIFT_SEG_DIRTY) != 0)
    }

    pub(crate) fn sealed(&self) -> usize {
        self.segs.iter().filter(|s| s.kind == SIFT_SEG_WBUF_SEALED).count()
    }

    /// Segments that no other one fits together with below the size limit.
    pub(crate) fn irreducible(&self, max_bytes: u64) -> usize {
        irreducible_segments(&self.segs, max_bytes)
    }

    pub(crate) const fn score_ref(&self) -> CSiftScoreRef {
        CSiftScoreRef { k1: self.meta.k1, b: self.meta.b, avgdl: 0.0, avgdl_ref: [0.0; SIFT_MAX_FIELDS] }
    }

    /// Documents of write buffer `seg_gen` that searches have decoded.
    pub(crate) fn decoded(&self, index: &TextIndex, seg_gen: u64) -> u64 {
        // SAFETY: the metapage has the layout that the function reads.
        unsafe { sift_cwbuf_decoded(index.as_ptr(), ptr::from_ref(&self.meta).cast(), seg_gen) }
    }

    /// Failures of maintenance since the last success.
    pub(crate) const fn failures(&self) -> u32 {
        self.meta.flags & SIFT_META_FAILURES_MASK
    }

    /// When maintenance may try again; 0 when it did not fail.
    pub(crate) fn retry_at(&self) -> i64 {
        if self.failures() == 0 {
            return 0;
        }
        // SAFETY: the metapage has the layout that the function reads.
        let backoff = unsafe { sift_maint_kind_backoff_ms(ptr::from_ref(&self.meta).cast(), false) };
        self.meta.maint_requested_at + backoff * 1000
    }

    /// The text of the last failure.
    pub(crate) fn failure_message(&self) -> &[u8] {
        let message = &self.meta.maint_errmsg;
        message[..message.len() - 1].split(|&byte| byte == 0).next().unwrap_or_default()
    }
}
