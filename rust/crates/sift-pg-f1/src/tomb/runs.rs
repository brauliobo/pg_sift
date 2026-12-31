use crate::tomb::abi::CSiftTombLog;
use sift_abi::ffi::CSiftTomb;
use sift_host::SiftError;
use sift_maint::sort_runs::{HotLink, MergedRuns, RUN_BLOCK, RunCursor, RunFile, RunStage, SortRuns};
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned, SpillFile, SpillPos, check_interrupts};

/// The part of a tombstone log that did not fit in its memory. It ends with the transaction.
#[derive(Debug, Default)]
pub(crate) struct TombRuns {
    /// The entries before `CSiftTombLog::ents`, in the same order.
    pub(crate) entries: SortRuns<CSiftTomb, TombFile>,
    /// The chain members before the ones that `CSiftTombLog::hotm` holds.
    pub(crate) links: SortRuns<HotLink, TombFile>,
    /// The entries that the last lookup found.
    pub(crate) found: Vec<CSiftTomb>,
}

pub(crate) type TombCursor = RunCursor<CSiftTomb, TombFile>;
pub(crate) type MergedTombs = MergedRuns<CSiftTomb, TombFile>;

#[derive(Debug)]
pub(crate) struct TombFile(SpillFile);

const _: () = assert!(RUN_BLOCK == sift_abi::pg::BLCKSZ);

impl RunFile for TombFile {
    fn create(stage: RunStage) -> Result<Self, SiftError> {
        let file = SpillFile::for_transaction()?;
        test_phase(stage)?;
        Ok(Self(file))
    }

    fn append(&mut self, block: &[u8]) -> Result<(), SiftError> {
        check_interrupts()?;
        self.0.write(block)
    }

    fn finish(&mut self) -> Result<(), SiftError> {
        self.0.finish()
    }

    fn read(&self, block: u32, dst: &mut [u8]) -> Result<(), SiftError> {
        self.0.seek(SpillPos::after(u64::from(block) * RUN_BLOCK as u64))?;
        self.0.read(dst)
    }
}

#[cfg(feature = "testing")]
fn test_phase(stage: RunStage) -> Result<(), SiftError> {
    let phase = match stage {
        RunStage::Write => 8,
        RunStage::Merge => 9,
    };
    // SAFETY: waits on the backend thread until the test lets it go on.
    Ok(sift_pg_base::pg::guard(|| unsafe { sift_pg_base::pg::externs::sift_test_phase_wait(phase) })?)
}

#[cfg(not(feature = "testing"))]
const fn test_phase(_: RunStage) -> Result<(), SiftError> {
    Ok(())
}

impl CSiftTombLog {
    /// `None` until the log outgrows its memory for the first time.
    #[inline]
    pub(crate) fn runs(&self) -> Option<&TombRuns> {
        // SAFETY: a shared borrow of the log allows shared borrows of its runs.
        unsafe { self.runs_at() }.map(|runs| &*runs)
    }

    #[inline]
    pub(crate) fn runs_mut(&mut self) -> Option<&mut TombRuns> {
        // SAFETY: the log is borrowed exclusively, and only the log leads to its runs.
        unsafe { self.runs_at() }
    }

    /// # Safety
    /// The result must follow the borrow of the log: shared or exclusive.
    unsafe fn runs_at<'a>(&self) -> Option<&'a mut TombRuns> {
        if self.runs.is_null() {
            return None;
        }
        // SAFETY: `make_runs` stored the pointer, and the memory context of the log owns both.
        unsafe { PgOwned::from_opaque(self.runs) }.ok()?.into_mut()
    }

    pub(crate) fn make_runs(&mut self) -> Result<&mut TombRuns, SiftError> {
        if self.runs.is_null() {
            // SAFETY: the context of the log lives as long as the log.
            self.runs = unsafe { McxtRef::from_raw(self.cxt) }.own(TombRuns::default())?.as_opaque();
        }
        self.runs_mut().ok_or_else(|| SiftError::invariant("a tombstone log lost its runs"))
    }

    pub(crate) fn has_spilled_entries(&self) -> bool {
        self.runs().is_some_and(|runs| !runs.entries.is_empty())
    }

    pub(crate) fn has_spilled_links(&self) -> bool {
        self.runs().is_some_and(|runs| !runs.links.is_empty())
    }
}
