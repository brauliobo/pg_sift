//! Safe Rust test-tournament helper logic for `src/agg/topn/test.c`.

use crate::topn::tourn::{TOURN_MAX_KEYS, TopNWinRow, TournBound, TournUnitKind};

/// Computes zone-map `TournBound` for key column `key[from..to]` (`bound_of`).
pub fn test_topn_bound_of(
    vals: &[i64],
    nulls: &[bool],
    from: usize,
    to: usize,
    unit_rows: usize,
) -> TournBound {
    let mut b = TournBound {
        known: true,
        has_null: false,
        all_null: true,
        min: i64::MAX,
        max: i64::MIN,
    };
    let hi = to.min(unit_rows).min(vals.len()).min(nulls.len());
    for r in from..hi {
        if nulls[r] {
            b.has_null = true;
        } else {
            b.all_null = false;
            b.min = b.min.min(vals[r]);
            b.max = b.max.max(vals[r]);
        }
    }
    b
}

/// Builds a `TopNWinRow` for row `r` (`row_of`).
pub fn test_topn_row_of(
    nkeys: usize,
    vals: &[&[i64]],
    nulls: &[&[bool]],
    r: usize,
    granule_rows: usize,
    granules_per_part: usize,
) -> TopNWinRow {
    let mut row = TopNWinRow {
        tid: r as u64,
        part_slot: (r / (granule_rows * granules_per_part)) as u32,
        local_g: (r / granule_rows) as u16,
        row_ord: (r % granule_rows) as u16,
        key: [0; TOURN_MAX_KEYS],
        nulls: 0,
    };
    for j in 0..nkeys.min(TOURN_MAX_KEYS) {
        if nulls[j][r] {
            row.nulls |= 1u8 << j;
        } else {
            row.key[j] = vals[j][r];
        }
    }
    row
}

/// One push action produced by `test_topn_expand` or `test_topn_frontier_next`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TestTournPush {
    pub kind: TournUnitKind,
    pub slot: u32,
    pub g: u32,
    pub from: usize,
    pub to: usize,
}

/// Computes child pushes for `test_expand` (`src/agg/topn/test.c`).
#[allow(clippy::too_many_arguments)]
pub fn test_topn_expand_plan(
    tok_kind: TournUnitKind,
    part_slot: u32,
    granule_rows: usize,
    granules_per_part: usize,
    parts_per_partition: usize,
    unit_rows: usize,
    frontier: bool,
    desc0: bool,
) -> Vec<TestTournPush> {
    let part_rows = granule_rows * granules_per_part;
    let mut out = Vec::new();
    if tok_kind == TournUnitKind::Partition {
        for q in 0..parts_per_partition {
            let part = (part_slot as usize) * parts_per_partition + q;
            if part * part_rows < unit_rows {
                out.push(TestTournPush {
                    kind: TournUnitKind::Part,
                    slot: part as u32,
                    g: 0,
                    from: part * part_rows,
                    to: (part + 1) * part_rows,
                });
            }
        }
        return out;
    }
    let first = (part_slot as usize) * granules_per_part;
    let total_grans = unit_rows.div_ceil(granule_rows);
    let last_excl = (first + granules_per_part).min(total_grans);
    if last_excl <= first {
        return out;
    }
    let last = last_excl - 1;
    if frontier {
        let g = if desc0 { last } else { first };
        out.push(TestTournPush {
            kind: TournUnitKind::KeyFrontier,
            slot: part_slot,
            g: g as u32,
            from: g * granule_rows,
            to: (g + 1) * granule_rows,
        });
    } else {
        for g in first..=last {
            out.push(TestTournPush {
                kind: TournUnitKind::Granule,
                slot: part_slot,
                g: g as u32,
                from: g * granule_rows,
                to: (g + 1) * granule_rows,
            });
        }
    }
    out
}

/// Computes the next frontier granule push for `test_frontier_next`.
pub fn test_topn_frontier_next(
    part_slot: u32,
    local_g: u32,
    granule_rows: usize,
    granules_per_part: usize,
    unit_rows: usize,
    desc0: bool,
) -> Option<TestTournPush> {
    let first = (part_slot as usize) * granules_per_part;
    let total_grans = unit_rows.div_ceil(granule_rows);
    let last_excl = (first + granules_per_part).min(total_grans);
    if last_excl <= first {
        return None;
    }
    let last = last_excl - 1;
    let next = if desc0 {
        (local_g as isize) - 1
    } else {
        (local_g as isize) + 1
    };
    if next >= first as isize && next <= last as isize {
        let g = next as usize;
        Some(TestTournPush {
            kind: TournUnitKind::KeyFrontier,
            slot: part_slot,
            g: g as u32,
            from: g * granule_rows,
            to: (g + 1) * granule_rows,
        })
    } else {
        None
    }
}
