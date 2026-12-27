#![forbid(unsafe_code)]

//! Safe Rust ring wraparound site tracker and walk verifier for `src/core/ring_test.c`.

pub const RING_SITES_MAX: usize = 32;
pub(crate) const RING_WALK_MAX_STEPS: u32 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingSitesFull;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RingSiteEntry {
    pub site: String,
    pub takes: u64,
    pub wraps: u64,
    pub last: u32,
}

#[derive(Clone, Debug, Default)]
pub struct RingSiteTracker {
    entries: Vec<RingSiteEntry>,
}

impl RingSiteTracker {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, idx: usize) -> Option<&RingSiteEntry> {
        self.entries.get(idx)
    }

    /// Records a slot acquisition at `at` for `site`. Returns `Err(RingSitesFull)` if more than
    /// `RING_SITES_MAX` distinct sites are observed.
    pub fn note(&mut self, site: &str, at: u32) -> Result<(), RingSitesFull> {
        if let Some(ent) = self.entries.iter_mut().find(|e| e.site == site) {
            if ent.takes > 0 && at < ent.last {
                ent.wraps += 1;
            }
            ent.takes += 1;
            ent.last = at;
            return Ok(());
        }
        if self.entries.len() >= RING_SITES_MAX {
            return Err(RingSitesFull);
        }
        self.entries.push(RingSiteEntry {
            site: site.to_owned(),
            takes: 1,
            wraps: 0,
            last: at,
        });
        Ok(())
    }
}

/// Validates parameters for `sift._test_ring_walk(slots, steps)`.
pub const fn ring_walk_params_valid(slots: u32, steps: u32) -> bool {
    slots != 0 && (slots & (slots - 1)) == 0 && steps <= RING_WALK_MAX_STEPS
}

/// Runs the two wraparound walks (around `2^31` and around `2^32`) over a power-of-two ring,
/// recording each take under `"walk"` in `tracker`.
pub fn ring_walk_verify(
    slots: u32,
    steps: u32,
    tracker: &mut RingSiteTracker,
) -> Result<bool, RingSitesFull> {
    if !ring_walk_params_valid(slots, steps) {
        return Ok(false);
    }
    let mask = slots - 1;
    let starts = [
        0x8000_0000u32.wrapping_sub(steps / 2),
        0u32.wrapping_sub(steps / 2),
    ];
    let mut ok = true;
    for from in starts {
        let mut cursor = from;
        let mut want = from & mask;
        for _ in 0..steps {
            let at = cursor;
            cursor = cursor.wrapping_add(1);
            tracker.note("walk", at)?;
            let got = at & mask;
            ok &= got < slots && got == want;
            want = (want + 1) & mask;
        }
    }
    Ok(ok)
}
