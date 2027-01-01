use crate::tomb::abi::CSiftTombLog;
use sift_abi::ffi::CSiftTomb;
use sift_host::SiftError;
use sift_maint::sort_runs::{HotLink, MergedRuns, RUN_BLOCK, RunCursor, RunFile, RunStage, SortRuns};
use sift_pg_base::pg::{McxtOps, McxtRef, SpillFile, SpillPos, check_interrupts};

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

#[repr(transparent)]
#[derive(Debug, Default)]
pub(super) struct RunSlot(*mut TombRuns);

impl RunSlot {
    pub(super) fn get(&self) -> Option<&TombRuns> {
        // SAFETY: the log context owns the runs for the lifetime of this slot.
        unsafe { self.0.as_ref() }
    }

    pub(super) fn get_mut(&mut self) -> Option<&mut TombRuns> {
        // SAFETY: the slot is the only path to the runs.
        unsafe { self.0.as_mut() }
    }

    /// # Safety
    /// The context owns this slot and must outlive all uses of it.
    pub(super) unsafe fn make(&mut self, cx: McxtRef<'_>) -> Result<&mut TombRuns, SiftError> {
        if self.0.is_null() {
            self.0 = cx
                .own(TombRuns::default())?
                .into_mut()
                .ok_or_else(|| SiftError::invariant("a tombstone log lost its runs"))?;
        }
        Ok(unsafe { &mut *self.0 })
    }
}

impl CSiftTombLog {
    pub(crate) fn has_spilled_entries(&self) -> bool {
        self.runs.get().is_some_and(|runs| !runs.entries.is_empty())
    }

    pub(crate) fn has_spilled_links(&self) -> bool {
        self.runs.get().is_some_and(|runs| !runs.links.is_empty())
    }
}
