#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Insert near the start of the key range:
# clean chunk boundaries are preserved with no cascading boundary-drift rewrite,
# exact bidirectional parity & sift.check() = 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/scope_cow_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 5

node_init cowbound 0 "autovacuum = off
sift.async_maintenance = off
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start cowbound || bail "start failed"

sql cowbound "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"
scope_cow_build_fixture cowbound bg 1 >/dev/null || bail "fixture failed"

out=$(sql cowbound 2>&1 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
-- Insert a brand-new key (k = 0) before the start of the key range (1..256), plus facts for it.
INSERT INTO pairs_bg VALUES (0, 0);
INSERT INTO facts_bg
SELECT 910000 + i, 0, DATE '2025-06-01' + (i % 20), i % 5, i % 3, i % 7, i % 4, 11, '{"a": 6.0, "b": 3.0}'
FROM generate_series(1, 64) i;
SELECT sift._test_f2_slab_flush('facts_bg_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_bg_base') WHERE has_slab;

SET client_min_messages = debug1;
SELECT 'maint_begin';
SELECT sift.maintain('facts_bg_scope');
SELECT 'maint_end';
RESET client_min_messages;
SQL
) || bail "refresh failed: $out"

maint=$(awk '/maint_begin/{p=1} /maint_end/{p=0} p' <<<"$out")
clean_reenc=$(scope_cow_extract "$maint" "scope derived cow:" "clean_reencoded")
early_spans=$(scope_cow_extract "$maint" "scope derived cow:" "early_spans")
reused_chunks=$(scope_cow_extract "$maint" "scope derived cow:" "reused_chunks")
total_chunks=$(scope_cow_extract "$maint" "scope derived cow:" "total_chunks")
rewritten_chunks=$(scope_cow_extract "$maint" "scope derived cow:" "rewritten_chunks")

check "boundary growth at start of key range: clean_payload_bytes_reencoded = 0 (got $clean_reenc)" test "$clean_reenc" -eq 0
check "boundary growth at start of key range: clean chunk boundaries preserved (reused=$reused_chunks total=$total_chunks)" test "$total_chunks" -ge 8 -a "$((reused_chunks * 100))" -ge "$((total_chunks * 75))"
check "boundary growth at start of key range: no cascading rewrite (rewritten=$rewritten_chunks total=$total_chunks)" test "$rewritten_chunks" -gt 0 -a "$((rewritten_chunks * 4))" -le "$total_chunks"
check "boundary growth at start of key range: early COW spans preserved (early_spans=$early_spans)" test "$early_spans" -gt 0

parity=$(scope_cow_check_parity cowbound bg 0 0) || bail "parity failed: $parity"
check "boundary growth at start of key range: exact bidirectional parity and sift.check() = 0" grep -qx 'parity_bg|t|t|t' <<<"$parity"

finish
