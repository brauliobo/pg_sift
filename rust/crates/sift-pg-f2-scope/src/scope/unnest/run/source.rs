//! Where a run reads its rows: the parts of Format 2, or a scan of Format 1.
use super::abi::{CUnPullStats, CUnRun};
use crate::f2::scope::common::check_interrupts_rs;
use crate::host::{sift_f2_pull_stats, sift_r3_rs_pull_begin, sift_r3_rs_pull_end, sift_r3_rs_pull_next};
use crate::shared::{CSiftF2ExtBatch, CSiftF2PullSpec};
use core::ptr::{self, NonNull};
use sift_host::SiftError;

impl CUnRun {
    /// Opens the source for `shared`, the columns of several runs, or for this run alone.
    /// # Safety
    /// The run is open, and `shared` lives until the source ends.
    pub(crate) unsafe fn begin_source(&mut self, shared: Option<&CSiftF2PullSpec>) -> Result<(), SiftError> {
        // SAFETY: the caller keeps `shared` alive, and the run owns its source, its spec and its snapshot.
        unsafe {
            if let Some(source) = self.format1.as_mut() {
                return source.begin(None);
            }
            let spec = shared.map_or(&raw const self.ps, ptr::from_ref);
            sift_pg_base::guard::call_host(|err| {
                sift_r3_rs_pull_begin(self.host.cast(), self.snap, spec, &mut self.pull, err)
            })
        }
    }
    /// The next batch, which lives until the source reads again.
    pub(crate) fn next_batch(&mut self) -> Result<Option<NonNull<CSiftF2ExtBatch>>, SiftError> {
        // SAFETY: the run owns its source, which `begin_source` opened.
        let batch = unsafe {
            match self.format1.as_mut() {
                Some(source) => source.next()?.map(NonNull::from),
                None => NonNull::new(
                    crate::scope::leaf::call_host_init(ptr::null(), |batch, err| {
                        sift_r3_rs_pull_next(self.pull, batch, err)
                    })?
                    .cast_mut(),
                ),
            }
        };
        if batch.is_some() {
            check_interrupts_rs()?;
        }
        Ok(batch)
    }
    pub(crate) fn end_source(&mut self) -> Result<(), SiftError> {
        // SAFETY: the run owns its source, which `begin_source` opened.
        unsafe {
            match self.format1.as_mut() {
                Some(source) => source.end(),
                None => sift_pg_base::guard::call_host(|err| sift_r3_rs_pull_end(self.pull, err)),
            }
        }
    }
    pub(crate) fn source_stats(&self) -> &CUnPullStats {
        // SAFETY: the run owns its source, and an open pull has statistics.
        unsafe {
            match self.format1.as_ref() {
                Some(source) => source.stats(),
                None => &*sift_f2_pull_stats(self.pull).cast(),
            }
        }
    }
}
