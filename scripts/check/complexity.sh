#!/usr/bin/env bash
# Complexity anti-patterns of the C sources that a lexical scan can decide (needs no PostgreSQL and no build), the family of the O(N^2) findings of the 6.0 sweep (Spec 66):
#   repalloc-additive    repalloc whose size adds to the old one (n + 1, n + sizeof) with no geometric growth beside it: a copy of the array per element
#   qsort-in-loop        qsort, qsort_arg or pg_qsort inside a loop: the same data sorted once per outer round
#   hash-seq-hot         hash_seq_search nested in another loop, or in a function that is not a teardown, a statistic or an invalidation: a table walk per row
#   memmove-in-loop      memmove of a dynamic array inside a loop: an insertion or a delete that shifts the tail per element
#   manifest-unbounded   sift_manifest_read_range(rel, lo, NULL): the whole tail of the manifest, a read of every partition per operation
#   mem-alloc-hot        recursive MemoryContextMemAllocated in a scan, slot, fetch or per-row function, or in a loop without a stride
#   spinlock-loop        a for or while loop (bound over 8) between SpinLockAcquire and SpinLockRelease: work proportional to the data under a spinlock
#   foreach-node-raw     foreach_node(Node, ...): castNode(Node, ...) has no T_Node, so it crashes under --enable-cassert (no row of the allow list is accepted)
#   bit-by-bit-u64       a 64-iteration loop testing one bit of a mask per pass: walk the set bits with sift_ctz64
#   bsearch-in-seq-loop  bsearch or sift_dv_find per element of a loop that walks its input in order: a two-pointer cursor is O(R + D)
# A site that is bounded some other way is counted in scripts/check/complexity.allow: RULE, PATH, COUNT, REASON, a tab between them. A file over its COUNT fails, and so does
# a file under it (the row is lowered or deleted when the code is fixed), so the list shrinks with the code. One site that is bounded for a reason that fits a line says so
# in a comment on the line or the line above: `check-complexity: allow RULE: why`.
#
#   scripts/check/complexity.sh              every C source of src, sqlite and mariadb
#   scripts/check/complexity.sh --diff [BASE]  only the sources that differ from BASE (default HEAD, staged and unstaged): the pre-commit hook
#   scripts/check/complexity.sh --ast-selftest   exercise the ten Clang contracts used on changed sources
#   scripts/check/complexity.sh --list       scripts/check/complexity.allow as the tree would need it (reasons kept): `--list > scripts/check/complexity.allow` refreshes it
#   scripts/check/complexity.sh --selftest   a mutant and a clean source for every rule, the ratchet in both directions, the zero row of foreach-node-raw, --diff
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
exec python3 -I "$ROOT/scripts/check/complexity_lint.py" "$@"
