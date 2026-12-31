//! Brings a stale summary up to date: restamps it, takes over the summary of a
//! compaction, leaves it to the overlay of the readers, rewrites what changed, or
//! gives up in favour of a full rebuild.

use core::ffi::CStr;

use sift_f2_wire::abi_consts::preagg_scope::SIFT_SCOPE_DUE_PAIR_EDITS;

use crate::scope_common_consts::SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS;

/// Added rows that make a refresh due, whatever their share of the summary.
const DUE_MAX_ROWS: u64 = 2_000_000;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Mode {
    /// Rewrite once the changes weigh on the readers.
    Due,
    /// Rewrite any change.
    Forced,
    /// As `Due`, but always rewrite after a compaction.
    Merged,
}

#[derive(Copy, Clone, Debug)]
pub struct RefreshRequest {
    pub mode: Mode,
    /// The summary has a relation of its own.
    pub separate: bool,
    /// Bytes of new parts to read in one step, or 0 for all.
    pub cap: u64,
}

/// The parts of the table against those the summary was built from.
#[derive(Copy, Clone, Debug, Default)]
pub struct PartsDiff {
    pub retired: u32,
    /// Retired parts whose replacements hold the same rows.
    pub bridged: u32,
    pub added: u32,
    pub delta_partitions: u32,
    pub added_rows: u64,
    pub bridged_rows: u64,
    pub kept_rows: u64,
    pub unmerged_rows: u64,
    pub absorbable_rows: u64,
}

#[derive(Copy, Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Tier {
    Fresh = 0,
    Due = 1,
    Urgent = 2,
}

impl PartsDiff {
    pub fn unchanged(&self, changed_pairs: u32) -> bool {
        self.retired == 0
            && self.added == 0
            && self.delta_partitions == 0
            && self.absorbable_rows == 0
            && changed_pairs == 0
    }

    /// Rows of the summary that are still served.
    pub fn covered_rows(&self) -> u64 {
        self.kept_rows.wrapping_add(self.bridged_rows)
    }

    /// How much the changes weigh on a reader that overlays at most `overlay_rows` rows.
    pub fn tier(&self, changed_pairs: u32, overlay_rows: u64) -> Tier {
        let unmerged = if self.retired > 0 { self.unmerged_rows } else { 0 };
        let added = self.added_rows.wrapping_sub(self.bridged_rows).wrapping_add(unmerged);
        let edits = u64::from(changed_pairs).saturating_add(self.absorbable_rows);
        let due_rows = self.covered_rows().saturating_add(added).saturating_add(49) / 50;
        let urgent_rows = overlay_rows.saturating_mul(4).saturating_add(4) / 5;
        if self.retired > self.bridged
            || edits > u64::from(SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS)
            || (added > 0 && added >= urgent_rows)
        {
            Tier::Urgent
        } else if edits >= u64::from(SIFT_SCOPE_DUE_PAIR_EDITS)
            || self.retired > 1
            || (added > 0 && added >= DUE_MAX_ROWS.min(due_rows))
        {
            Tier::Due
        } else {
            Tier::Fresh
        }
    }
}

/// The pair edits the journal recorded since the summary.
#[derive(Copy, Clone, Debug, Default)]
pub struct JournalEdits {
    pub changed: u32,
    pub fits: bool,
    /// The journal moved, though no pair may have changed.
    pub lagged: bool,
}

/// The pair edits found by comparing the pairs with those of the summary.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CheckpointDiff {
    Failed(Option<&'static CStr>),
    Whole {
        changed: u32,
    },
    /// Only a range of keys was compared; the next step continues after it.
    Range {
        changed: u32,
    },
}

/// The stamps of the journals now.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Stamps {
    Unknown,
    Same,
    Moved,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Refreshed {
    /// The summary is current, or the readers overlay what it lacks.
    Done {
        partial: bool,
    },
    Rebuild,
}

/// The summary, its relations and the changes since it was built.
pub trait RefreshHost {
    type Error;

    /// Whether the summary has the layout the configuration asks for.
    fn compatible(&mut self) -> Result<bool, Self::Error>;
    /// Compares the parts, setting [`Self::parts`].
    fn diff_parts(&mut self) -> Result<(), Self::Error>;
    fn parts(&self) -> PartsDiff;
    /// `None` when the journal cannot tell the edits.
    fn journal_edits(&mut self) -> Result<Option<JournalEdits>, Self::Error>;
    fn diff_checkpoint(&mut self) -> Result<CheckpointDiff, Self::Error>;
    fn take_stamps(&mut self) -> Result<Stamps, Self::Error>;
    /// Writes the header alone with the stamps taken; `false` if it cannot.
    fn restamp(&mut self) -> Result<bool, Self::Error>;
    /// Takes over the summary the compaction made of the same rows.
    fn hand_off(&mut self, restamped: bool) -> Result<bool, Self::Error>;
    /// Replaces the retired parts by those of a compaction, changing [`Self::parts`].
    fn compose(&mut self) -> Result<bool, Self::Error>;
    /// Whether a compaction folded rows the summary lacks into a retired part.
    fn folded(&mut self) -> Result<bool, Self::Error>;
    fn tier(&mut self, changed_pairs: u32) -> Result<Tier, Self::Error>;
    fn note_skipped(&mut self) -> Result<(), Self::Error>;
    /// Applies the edits to the pairs of the summary; why it could not, if it said so.
    fn merge_pairs(&mut self) -> Result<Option<&'static CStr>, Self::Error>;
    /// Drops the added parts past `cap` bytes; `false` when all fit.
    fn cap_parts(&mut self, cap: u64) -> Result<bool, Self::Error>;
    fn write(&mut self, how: Rewrite) -> Result<bool, Self::Error>;
    fn note_fallback(&mut self, why: &'static CStr) -> Result<(), Self::Error>;
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Rewrite {
    pub composed: bool,
    pub ranged: bool,
    /// Added parts before the step was capped.
    pub total_added: u32,
}

struct Edits {
    changed: u32,
    /// The stamps moved, so the header has to be written even if nothing else does.
    restamp: bool,
    ranged: bool,
}

enum Found {
    Edits(Edits),
    Unknown(&'static CStr),
}

pub fn refresh<H: RefreshHost>(host: &mut H, req: &RefreshRequest) -> Result<Refreshed, H::Error> {
    if !host.compatible()? {
        return rebuild(host, c"schema_mismatch");
    }
    host.diff_parts()?;
    let edits = match find_edits(host)? {
        Found::Edits(edits) => edits,
        Found::Unknown(why) => return rebuild(host, why),
    };
    if host.parts().unchanged(edits.changed) {
        if req.separate && !edits.restamp {
            return Ok(DONE);
        }
        if edits.restamp && host.restamp()? {
            return Ok(DONE);
        }
    }
    let retired = host.parts().retired > 0;
    if retired && edits.changed == 0 && host.hand_off(edits.restamp)? {
        return Ok(DONE);
    }
    let composed = retired && host.compose()?;
    if overlay_serves(host, req.mode, &edits, composed)? {
        host.note_skipped()?;
        return Ok(DONE);
    }
    rewrite(host, req, &edits, composed)
}

const DONE: Refreshed = Refreshed::Done { partial: false };

fn rebuild<H: RefreshHost>(host: &mut H, why: &'static CStr) -> Result<Refreshed, H::Error> {
    host.note_fallback(why)?;
    Ok(Refreshed::Rebuild)
}

fn find_edits<H: RefreshHost>(host: &mut H) -> Result<Found, H::Error> {
    let unavailable = c"journal_unavailable";
    let (changed, restamp, ranged) = match host.journal_edits()? {
        Some(journal) if !journal.fits => return Ok(Found::Unknown(unavailable)),
        Some(journal) => {
            let lagged = journal.changed == 0 && journal.lagged;
            (journal.changed, lagged && host.take_stamps()? == Stamps::Moved, false)
        }
        None => match host.diff_checkpoint()? {
            CheckpointDiff::Failed(why) => return Ok(Found::Unknown(why.unwrap_or(unavailable))),
            CheckpointDiff::Whole { changed } => (changed, host.take_stamps()? != Stamps::Unknown, false),
            CheckpointDiff::Range { changed } => (changed, false, true),
        },
    };
    Ok(Found::Edits(Edits { changed, restamp, ranged }))
}

/// Whether the readers can keep overlaying the changes on the summary as it is.
fn overlay_serves<H: RefreshHost>(host: &mut H, mode: Mode, edits: &Edits, composed: bool) -> Result<bool, H::Error> {
    let wanted = match mode {
        Mode::Due => false,
        Mode::Forced => true,
        Mode::Merged => host.parts().retired > 0,
    };
    if wanted || composed || edits.restamp || edits.ranged {
        return Ok(false);
    }
    Ok(!host.folded()? && host.tier(edits.changed)? == Tier::Fresh)
}

fn rewrite<H: RefreshHost>(
    host: &mut H,
    req: &RefreshRequest,
    edits: &Edits,
    composed: bool,
) -> Result<Refreshed, H::Error> {
    if edits.changed > 0
        && let Some(why) = host.merge_pairs()?
    {
        host.note_fallback(why)?;
    }
    let parts = host.parts();
    if !req.separate && parts.kept_rows == 0 && parts.added > 0 {
        return rebuild(host, c"no_kept_rows");
    }
    let capped = req.cap > 0 && host.cap_parts(req.cap)?;
    if capped && parts.retired > 0 {
        return rebuild(host, c"rebuild_cost");
    }
    let how = Rewrite { composed, ranged: edits.ranged, total_added: parts.added };
    if !host.write(how)? {
        return rebuild(host, c"write_fallback");
    }
    Ok(Refreshed::Done { partial: capped || edits.ranged })
}
