#!/usr/bin/env bash
# The work of a stored map summary read against the raw read it replaces, the inputs of sift_preagg_elem_cube_per_cell
# and sift_preagg_elem_raw_budget (src/col/f2/agg/preagg_lattice.h).
#
#   scripts/bench/preagg-cell-cost.sh [--runs N] [--codes "4 16 250"]
#
# Against the cluster of scripts/pgtest.sh (stock build): for each code count, 4,096 rows of four map members over 32 granules
# of 128 rows and a granule summary whose cells grow with the codes, once per summary shape (5 and 3 dimensions, the map key
# and the text code dictionary-coded in both). Three queries: count and full read every cell, filtered keeps one code (its
# summary read decodes the blocks the code may be in). Each runs N times reading every granule from the summary
# (sift.agg_force), alternating with the same query on a copy of the rows without one; the minimum of each is kept.
# Prints per shape and query the decoded cells, the raw elements (members and rows) and the microseconds per granule, then
# the least-squares stored nanoseconds per decoded cell, the raw nanoseconds per element and per filtered-out row, and these
# in the raw element unit of sift_preagg_elem_cube_beats_raw (1.6): the per-cell work over the unscaled formula of each
# shape and its median, the scale of the per-cell cost.
set -Eeuo pipefail
export LC_ALL=C
REPO=$(cd "$(dirname "$0")/../.." && pwd)
RUNS=40 CODES="4 16 250"
SHAPES=("entity, date_trunc('month', day::timestamp), grp, region|5|2" "entity, region|3|2")
while (( $# )); do
	case $1 in
		--runs) RUNS=$2; shift ;;
		--codes) CODES=$2; shift ;;
		*) sed -n '2,16p' "$0"; exit 1 ;;
	esac
	shift
done
eval "$("$REPO/scripts/pgtest.sh" env | grep '^export')"
DB=sift_cell_cost
psql -d postgres -Xq -c "DROP DATABASE IF EXISTS $DB" -c "CREATE DATABASE $DB"
psql -d "$DB" -Xq -c 'CREATE EXTENSION pg_sift_test CASCADE'
trap 'psql -d postgres -Xq -c "DROP DATABASE IF EXISTS $DB"' EXIT
for shape in "${SHAPES[@]}"; do
	for c in $CODES; do
		echo "shape|$shape"
		psql -d "$DB" -X -v codes="$c" -v runs="$RUNS" -v dims="${shape%%|*}" -f "$REPO/scripts/bench/preagg-cell-cost.sql"
	done
done | python3 -I -c '
import statistics, sys
from types import SimpleNamespace as NS

def fit(pts):
    n = len(pts)
    mx = sum(x for x, _ in pts) / n
    my = sum(y for _, y in pts) / n
    slope = sum((x - mx) * (y - my) for x, y in pts) / sum((x - mx) ** 2 for x, _ in pts)
    return my - slope * mx, slope

fmt = lambda xs: " ".join(f"{x:.2f}" for x in xs)
model, runs = {}, {}
print("dims, codes, query, decoded cells/gran, elems/gran, stored us/gran, raw us/gran")
for line in sys.stdin:
    f = line.strip().split("|")
    if f[0] == "shape":
        model[f[1]] = 0.75 + 0.10 * int(f[2]) + 0.05 * int(f[3])
    elif len(f) == 10:
        dims, codes, q, gr, dec, nrows, mrows, elems, st, raw = f
        gr = float(gr)
        r = NS(cells=float(dec) / gr, rows=float(nrows) / gr, out=(float(nrows) - float(mrows)) / gr, elems=float(elems) / gr,
                 st=float(st) * 1000 / gr, raw=float(raw) * 1000 / gr)
        runs.setdefault(dims, {}).setdefault(q, []).append(r)
        print(f"{dims}, {codes}, {q}, {r.cells:.1f}, {r.elems:.1f}, {r.st:.1f}, {r.raw:.1f}")
scales, row_work, filt = [], [], []
for dims, qs in runs.items():
    per_elem = {}
    for q in ("count", "full"):
        rs = qs[q]
        fixed, ns = fit([(r.cells, r.st) for r in rs])
        per_elem[q] = sum(r.raw for r in rs) / sum(r.elems for r in rs)
        work = 1.6 * ns / per_elem[q]
        scales.append(work / model[dims])
        print(f"{dims} / {q}: stored {fixed:.1f} us/granule + {ns * 1000:.0f} ns/cell; raw {per_elem[q] * 1000:.0f} ns/element;"
              f" per-cell work {work:.2f} raw element units = {work / model[dims]:.2f} x the formula")
    rs = qs["filtered"]
    _, ns_full = fit([(r.cells, r.st) for r in qs["full"]])
    fixed, ns = fit([(r.cells, r.st) for r in rs])
    filt.append(ns / ns_full)
    for r in rs:
        row_work.append(1.6 * (r.raw - r.elems * per_elem["full"]) / r.out / per_elem["full"])
    print(f"{dims} / filtered: stored {fixed:.1f} us/granule + {ns * 1000:.0f} ns/decoded cell ({ns / ns_full:.2f} x full)")
print(f"median per-cell scale over the formula: {statistics.median(scales):.2f} (of {fmt(scales)})")
print(f"median filtered/full decode cost per cell: {statistics.median(filt):.2f}")
print(f"median raw work per filtered-out row: {statistics.median(row_work):.2f} raw element units (of {fmt(row_work)})")
'
