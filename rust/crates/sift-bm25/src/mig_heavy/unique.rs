//! The probe protocol of a UNIQUE sift index (`bm25/unique.c`).
//!
//! The immutable segments are probed before the key lock is taken: a row enters them only from a write buffer,
//! where the probe under the lock finds it, or by a promotion or a merge that writes a segment the first probe did
//! not see, which the probe under the lock reads too.

use sift_host::SiftError;

/// What the heap says of one candidate row.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Probe {
    Free,
    Duplicate,
    /// An open transaction wrote the row; the host remembers which one to wait for.
    Wait,
}

pub trait UniqueHost {
    /// Forgets the last attempt.
    fn begin_attempt(&mut self) -> Result<(), SiftError>;
    /// Reads the rows of the key: the immutable segments, or under the lock what that probe did not see.
    fn candidates(&mut self, under_lock: bool) -> Result<usize, SiftError>;
    fn probe(&mut self, candidate: usize) -> Result<Probe, SiftError>;
    fn lock(&mut self) -> Result<(), SiftError>;
    fn unlock(&mut self) -> Result<(), SiftError>;
    fn wait(&mut self) -> Result<(), SiftError>;
}

fn find<H: UniqueHost>(h: &mut H, under_lock: bool) -> Result<Probe, SiftError> {
    let mut found = Probe::Free;
    for i in 0..h.candidates(under_lock)? {
        match h.probe(i)? {
            Probe::Duplicate => return Ok(Probe::Duplicate),
            Probe::Wait => found = Probe::Wait,
            Probe::Free => {}
        }
    }
    Ok(found)
}

/// Whether the key has a live duplicate. Returns with the key lock held.
pub fn probe_locked<H: UniqueHost>(h: &mut H) -> Result<bool, SiftError> {
    loop {
        h.begin_attempt()?;
        let mut found = find(h, false)?;
        if found != Probe::Wait {
            h.lock()?;
            if found == Probe::Free {
                found = find(h, true)?;
            }
            if found != Probe::Wait {
                return Ok(found == Probe::Duplicate);
            }
            h.unlock()?;
        }
        h.wait()?;
    }
}
