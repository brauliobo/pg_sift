use core::ops::Range;

const MIN_STEP: u32 = 4;
const MAX_GAP: u32 = 2;

/// Doubles the read-ahead while a reader keeps missing the cache on neighbouring pages.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReadAhead {
    last_miss: Option<u32>,
    step: u32,
}

impl ReadAhead {
    pub(crate) fn window(&self, page: u32, pages: u32, limit: u32) -> Option<Range<u32>> {
        let gap = page.checked_sub(self.last_miss?)?;
        let step = self.step.saturating_mul(2).min(limit).max(MIN_STEP);
        (1..=MAX_GAP)
            .contains(&gap)
            .then(|| page..page.saturating_add(step).min(pages))
    }

    pub(crate) fn missed(&mut self, page: u32, window: Option<Range<u32>>) {
        self.last_miss = Some(window.as_ref().map_or(page, |w| w.end - 1));
        self.step = window.map_or(0, |w| w.end - w.start);
    }
}
