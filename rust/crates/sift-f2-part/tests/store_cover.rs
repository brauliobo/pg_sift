use sift_f2_part::store::cover::PathCoverage;
use sift_f2_part::store::cover::PathKey;
use sift_f2_part::store::cover::PreaggPartRows;
use sift_f2_part::store::cover::PreaggQuery;
use sift_f2_part::store::cover::paths_covered;
use sift_f2_part::store::cover::preagg_answered;
use sift_host::SiftError;

type Res<T> = Result<T, SiftError>;

fn share(parts: usize, count_only: bool) -> (f64, Vec<(usize, bool)>) {
    let rows: Vec<PreaggPartRows> = (0..parts)
        .map(|i| PreaggPartRows {
            nrows: if i == 1 { 200 } else { 100 },
            ndead: 0,
        })
        .collect();
    let query = PreaggQuery {
        total_rows: 100 * parts as u64 + 100,
        gran_rows: 8192,
        unnest: false,
        count_only,
    };
    let mut asked = Vec::new();
    let got = preagg_answered(query, &rows, |i, put| {
        asked.push((i, put));
        Ok(0.5)
    });
    (got.unwrap(), asked)
}

#[test]
fn preagg_share_samples_the_largest_of_many_parts() {
    assert_eq!(share(3, true), (1.0, vec![]));
    assert_eq!(share(2, false), (0.5, vec![(0, false), (1, true)]));
    assert_eq!(share(17, false), (0.5, vec![(1, true)]));
}

#[derive(Default)]
struct Paths {
    local: Option<bool>,
    shared: Option<bool>,
    l0: Option<bool>,
    parts: Vec<bool>,
    current: bool,
    log: Vec<&'static str>,
}

impl PathCoverage for Paths {
    fn local(&mut self) -> Res<Option<bool>> {
        Ok(self.local)
    }
    fn shared(&mut self) -> Res<Option<bool>> {
        Ok(self.shared)
    }
    fn keep_local(&mut self, _: bool) -> Res<()> {
        self.log.push("local");
        Ok(())
    }
    fn keep_shared(&mut self, _: bool) -> Res<()> {
        self.log.push("shared");
        Ok(())
    }
    fn hydrate(&mut self) -> Res<usize> {
        self.log.push("hydrate");
        Ok(1)
    }
    fn l0(&mut self, _: usize) -> Res<Option<bool>> {
        Ok(self.l0)
    }
    fn nparts(&mut self, _: usize) -> Res<usize> {
        Ok(self.parts.len())
    }
    fn part(&mut self, _: usize, j: usize) -> Res<bool> {
        self.log.push("part");
        Ok(self.parts[j])
    }
    fn still_current(&mut self) -> Res<bool> {
        Ok(self.current)
    }
}

#[test]
fn path_coverage_stops_at_the_first_gap_and_keeps_current_answers() {
    let base = || Paths {
        parts: vec![true, false, true],
        current: true,
        ..Paths::default()
    };
    let cases: [(Paths, PathKey, bool, &[&str]); 5] = [
        (
            base(),
            PathKey::Shared,
            false,
            &["hydrate", "part", "part", "local", "shared"],
        ),
        (
            base(),
            PathKey::Local,
            false,
            &["hydrate", "part", "part", "local"],
        ),
        (
            Paths {
                l0: Some(false),
                ..base()
            },
            PathKey::None,
            false,
            &["hydrate"],
        ),
        (
            Paths {
                shared: Some(true),
                ..base()
            },
            PathKey::Shared,
            true,
            &["local"],
        ),
        (
            Paths {
                local: Some(true),
                ..base()
            },
            PathKey::Local,
            true,
            &[],
        ),
    ];
    for (mut host, key, want, log) in cases {
        assert_eq!(paths_covered(&mut host, key).unwrap(), want);
        assert_eq!(host.log, log);
    }
}

#[test]
fn preagg_reads_missing_matches_without_borrowing_live_cache_values() {
    use sift_f2_part::store::cover::CubeCoverage;
    let mut cache = CubeCoverage {
        values: [0.0, 0.75, 1.0],
        loaded: 6,
    };
    let mut snapshot = cache;
    let mut reads = Vec::new();
    let best = snapshot.best_match(
        &[true, true, false],
        |&matched| Ok(matched),
        |i, _| {
            reads.push(i);
            cache.values[i] = 0.5;
            Ok(cache.values[i])
        },
    );
    assert_eq!(best.unwrap(), 0.75);
    assert_eq!(reads, [0]);
    assert_eq!(snapshot.loaded, 7);
    assert_eq!(snapshot.values, cache.values);
}
