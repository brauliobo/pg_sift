#!/usr/bin/env python3
"""Differential fuzz of the aggregate pushdown (docs/AGG.md, "Differential suite").

A seed gives a database (test/fuzz/diff/data.sql: small tables, NULLs, duplicates, a sift_col index on each fact table) and a script
of episodes: a few DML statements (updates, deletes, inserts: dirty rows and write-buffer rows) and then random queries of the shapes of
the pushdown (first-row lookups, two-level aggregates, partition pruning, pre-aggregates, dirty-row shapes, UNION ALL arms, top-N). Each
query runs under the plan PostgreSQL has without sift (sift.enable_agg off, the reference) and under variants of the pushdown (the scan,
the pre-aggregates, the arms alone, parallel workers, ...); the results are compared exactly, floats within 1e-12 + 1e-9 relative
(test/col/run.sql), rows by position only when the query orders them totally. A query that raises must raise the same SQLSTATE everywhere.

  test/fuzz/diff/cli.py [--format f2|f1|release] --check-variants --seeds 1-3 --queries 40 --rows 3000   the quick tier (scripts/ci.sh, job difftest-fuzz)
  test/fuzz/diff/cli.py --seeds 100-199 --queries 300 --out DIR     a long search: a reproducer per divergence in DIR (shrunk)
  test/fuzz/diff/cli.py --seeds 1-8 --jobs 4                        four seeds at a time (default 2), each on a database of its own
  test/fuzz/diff/cli.py --replay FILE                               runs a reproducer written by --out again
  test/fuzz/diff/cli.py --table --seeds 1-3 --queries 40            the same on sift_tables (scripts/ci.sh, job difftest-fuzz-tbl)
  test/fuzz/diff/cli.py --selftest                                  no server: every family generates and renders in both modes (the lint job)

--table rewrites the fact tables USING sift_table (no sift_col index; the jsonb paths are declared with sift.table_set_paths) and runs the DML on them
(updates, deletes, inserts, rolled back writes, VACUUM [FULL], sift.maintain: tombstones, write buffers, unfrozen groups); the reference is the
normal plan on the same table. The families that need an option of the column index are skipped (TABLE_SKIP).
--format f2 (default) runs on Format 2.0 with the test library, f1 on Format 1 (with the settings of the sorted runs, the unit floors and the heap of the top-N: db.F1_ONLY), release on the
release library: a variant that sets a setting the library lacks is not run.

--check-variants first lists the variants each family declares and exits 1 when the library drops one for any reason but the format (a setting of Format 1
only) or the release library; a setting the test library does not register exits at once, wherever the fuzz names it, and --selftest checks the names against src/.

Needs the scripts/pgtest.sh cluster (SIFT_TMP, SIFT_PORT) installed and started. Exit 1 on a divergence, a crash, a timeout, a query the generator got wrong,
or a family (but those of registry.UNSERVED) of which sift served none of 100 or more variant runs.
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from diff.main import main

if __name__ == '__main__':
    sys.exit(main(__doc__))
