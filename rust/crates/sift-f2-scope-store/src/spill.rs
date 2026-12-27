//! Temporary spill codecs (`Lz4SpillWriter`/`Lz4SpillReader`, `SLZ4`),
//! parallel worker handoff (`HandoffChannel`), memory-bounded external
//! 8-way merge pair spool (`PairSpool`), and two-hop pair resolution
//! (`TwoHopResolver`) matching `src/col/f2/scope/{lz4file.c,handoff.c,spool.c,twohop.c}`.

// ---------------------------------------------------------------------------
// `SLZ4` Block-Compressed Spill File (`lz4file.h` / `lz4file.c`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Parallel Worker Handoff Channel (`handoff.h` / `handoff.c`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Memory-Bounded External PairSpool (`spool.h` / `spool.c`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Two-Hop Pair Resolver (`twohop.c`)
// ---------------------------------------------------------------------------

/// Streaming cursor trait for `#![forbid(unsafe_code)]` external two-hop join
/// (`join_via` in `src/col/f2/scope/twohop.c`).
pub trait SpoolStream {
    type Error;

    fn sort(&mut self) -> Result<(), Self::Error>;
    fn next_pair(&mut self) -> Result<Option<(i64, i64)>, Self::Error>;
    fn seek(&mut self, pos: u64) -> Result<(), Self::Error>;
    fn put_pair(&mut self, a: i64, b: i64) -> Result<(), Self::Error>;
}

/// The steps of [`join_via_spools`] its host counts.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum JoinStep {
    NextGroup,
    EmitKeys,
}

/// Rows `start..end` of the sorted groups stream hold the group last passed; `next` is the row after them.
struct GroupRun {
    next: Option<(i64, i64)>,
    start: u64,
    end: u64,
}

impl GroupRun {
    fn advance<S: SpoolStream>(
        &mut self,
        groups: &mut S,
        check_interrupts: &mut impl FnMut() -> Result<(), S::Error>,
    ) -> Result<(), S::Error> {
        let group = self.next.map(|(g, _)| g);
        self.start = self.end;
        loop {
            check_interrupts()?;
            self.end += 1;
            self.next = groups.next_pair()?;
            if self.next.map(|(g, _)| g) != group {
                return Ok(());
            }
        }
    }
}

/// Joins sorted `(group, key)` stream `groups` with `(group, member)` stream `hop`,
/// emitting deduplicated `(member, key)` pairs into `out`.
pub fn join_via_spools<S: SpoolStream>(
    groups: &mut S,
    hop: &mut S,
    out: &mut S,
    mut check_interrupts: impl FnMut() -> Result<(), S::Error>,
    mut step: impl FnMut(JoinStep),
) -> Result<(), S::Error> {
    groups.sort()?;
    hop.sort()?;

    let mut run = GroupRun {
        next: groups.next_pair()?,
        start: 0,
        end: 0,
    };
    let mut active_group = None;

    while let Some((group, member)) = hop.next_pair()? {
        check_interrupts()?;
        if active_group != Some(group) {
            while matches!(run.next, Some((g, _)) if g < group) {
                step(JoinStep::NextGroup);
                run.advance(groups, &mut check_interrupts)?;
            }
            if !matches!(run.next, Some((g, _)) if g == group) {
                continue;
            }
            step(JoinStep::NextGroup);
            run.advance(groups, &mut check_interrupts)?;
            active_group = Some(group);
        }
        step(JoinStep::EmitKeys);
        groups.seek(run.start)?;
        let mut prev = 0i64;
        for i in run.start..run.end {
            check_interrupts()?;
            if let Some((_, key)) = groups.next_pair()? {
                if i == run.start || key != prev {
                    out.put_pair(member, key)?;
                }
                prev = key;
            }
        }
        if run.next.is_some() {
            groups.seek(run.end + 1)?;
        }
    }
    Ok(())
}
