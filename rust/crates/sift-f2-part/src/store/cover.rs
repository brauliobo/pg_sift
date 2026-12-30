//! How much of a `sift_table` its stored summaries cover: the share of rows the
//! part preaggregates answer (`src/col/f2/store/ops_ext.c`) and whether every
//! row holds its JSONB paths exactly (`src/col/f2/store/jsonb_member.c`).

use sift_host::SiftError;

use crate::store::ops::preagg_part_clean_fraction;

/// Above this many parts the largest one stands for them all.
const PREAGG_SAMPLE_PARTS: usize = 16;

#[derive(Copy, Clone, Debug)]
pub struct PreaggPartRows {
    pub nrows: u64,
    pub ndead: u64,
}

#[derive(Copy, Clone, Debug)]
pub struct PreaggQuery {
    pub total_rows: u64,
    pub gran_rows: u64,
    pub unnest: bool,
    /// The aggregate is a count alone, which every summary answers.
    pub count_only: bool,
}

/// `f2_preagg_answered` over the parts that keep a summary. `coverage(part,
/// put)` is the share of the granules of a part whose cubes answer the query;
/// `put` asks to remember its match.
pub fn preagg_answered(
    query: PreaggQuery,
    parts: &[PreaggPartRows],
    mut coverage: impl FnMut(usize, bool) -> Result<f64, SiftError>,
) -> Result<f64, SiftError> {
    let mut clean_rows = 0.0;
    let mut usable = Vec::new();
    let mut best: Option<usize> = None;
    for (i, p) in parts.iter().enumerate() {
        let clean = preagg_part_clean_fraction(p.nrows, p.ndead, query.unnest, query.gran_rows);
        if clean <= 0.0 {
            continue;
        }
        let rows = p.nrows as f64 * clean;
        clean_rows += rows;
        usable.push((i, rows));
        if best.is_none_or(|b| p.nrows > parts[b].nrows) {
            best = Some(i);
        }
    }
    let total = (query.total_rows as f64).max(1.0);
    let share = |rows: f64| (rows / total).min(1.0);
    if query.count_only {
        return Ok(share(clean_rows));
    }
    if let Some(b) = best
        && usable.len() > PREAGG_SAMPLE_PARTS
    {
        return Ok(share(clean_rows) * coverage(b, true)?);
    }
    let mut covered = 0.0;
    for (i, rows) in usable {
        covered += rows * coverage(i, Some(i) == best)?;
    }
    Ok(share(covered))
}

pub trait PathCoverage {
    fn local(&mut self) -> Result<Option<bool>, SiftError>;
    fn shared(&mut self) -> Result<Option<bool>, SiftError>;
    fn keep_local(&mut self, covered: bool) -> Result<(), SiftError>;
    fn keep_shared(&mut self, covered: bool) -> Result<(), SiftError>;
    /// Reads the descriptors of the plan; the number of its partitions.
    fn hydrate(&mut self) -> Result<usize, SiftError>;
    /// Whether the L0 rows of the partition are covered; `None` when it has none.
    fn l0(&mut self, partition: usize) -> Result<Option<bool>, SiftError>;
    fn nparts(&mut self, partition: usize) -> Result<usize, SiftError>;
    fn part(&mut self, partition: usize, part: usize) -> Result<bool, SiftError>;
    /// Whether the table still is the one the cache key was taken from.
    fn still_current(&mut self) -> Result<bool, SiftError>;
}

/// The key the answer of [`paths_covered`] is cached under, if it has one.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PathKey {
    None,
    /// Rows in L0 make the key this backend's alone.
    Local,
    Shared,
}

fn partition_covered(host: &mut impl PathCoverage, p: usize) -> Result<bool, SiftError> {
    if host.l0(p)? == Some(false) {
        return Ok(false);
    }
    for j in 0..host.nparts(p)? {
        if !host.part(p, j)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn cached(host: &mut impl PathCoverage, key: PathKey) -> Result<Option<bool>, SiftError> {
    if key == PathKey::None {
        return Ok(None);
    }
    if let Some(covered) = host.local()? {
        return Ok(Some(covered));
    }
    if key == PathKey::Shared
        && let Some(covered) = host.shared()?
    {
        host.keep_local(covered)?;
        return Ok(Some(covered));
    }
    Ok(None)
}

/// `sealed_paths`.
pub fn paths_covered(host: &mut impl PathCoverage, key: PathKey) -> Result<bool, SiftError> {
    if let Some(covered) = cached(host, key)? {
        return Ok(covered);
    }
    let mut covered = true;
    for p in 0..host.hydrate()? {
        if !partition_covered(host, p)? {
            covered = false;
            break;
        }
    }
    if key != PathKey::None && host.still_current()? {
        host.keep_local(covered)?;
        if key == PathKey::Shared {
            host.keep_shared(covered)?;
        }
    }
    Ok(covered)
}

#[derive(Clone, Copy, Debug)]
pub struct CubeCoverage<const N: usize> {
    pub values: [f64; N],
    pub loaded: u64,
}

impl<const N: usize> CubeCoverage<N> {
    pub fn best_match<T>(
        &mut self,
        cubes: &[T],
        mut matches: impl FnMut(&T) -> Result<bool, SiftError>,
        mut read: impl FnMut(usize, &T) -> Result<f64, SiftError>,
    ) -> Result<f64, SiftError> {
        let mut best = 0.0;
        for (i, cube) in cubes.iter().enumerate() {
            if !matches(cube)? {
                continue;
            }
            if self.loaded & (1 << i) == 0 {
                self.values[i] = read(i, cube)?;
                self.loaded |= 1 << i;
            }
            if self.values[i] > best {
                best = self.values[i];
            }
        }
        Ok(best)
    }
}
