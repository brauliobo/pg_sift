#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Localized entity-month edit on a 64-partition scope (16 EM member ranges):
# 0 unrelated EM cube reconstruction, clean EM spans reused early,
# exact bidirectional parity & sift.check() = 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/scope_cow_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 5

node_init cowem 0 "autovacuum = off
sift.async_maintenance = off
sift.format_24_compat = 'base'
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start cowem || bail "start failed"

sql cowem "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"
scope_cow_build_fixture cowem em 1 >/dev/null || bail "fixture failed"

out=$(sql cowem 2>&1 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
-- Edit 1 member (m = 100, inside 1 of 16 EM member ranges) in 1 month.
INSERT INTO facts_em VALUES
	(960001, 100, DATE '2025-08-10', 3, 2, 1, 0, 23, '{"a": 9.0, "b": 1.0}');
SELECT sift._test_f2_slab_flush('facts_em_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_em_base') WHERE has_slab;

SET client_min_messages = debug1;
SELECT 'maint_begin';
SELECT sift.maintain('facts_em_scope');
SELECT 'maint_end';
RESET client_min_messages;
SQL
) || bail "refresh failed: $out"

maint=$(awk '/maint_begin/{p=1} /maint_end/{p=0} p' <<<"$out")
em_reused=$(scope_cow_extract "$maint" "scope derived cow:" "em_reused")
em_cubes_reenc=$(scope_cow_extract "$maint" "scope derived cow:" "em_cubes_reencoded")
clean_reenc=$(scope_cow_extract "$maint" "scope derived cow:" "clean_reencoded")

# 256 members / 64 per range = 4 EM member ranges: only 1 affected range's cube span should be re-encoded.
check "localized EM edit: 0 unrelated EM cube spans reconstructed (em_cubes_reencoded=$em_cubes_reenc)" test "$em_cubes_reenc" -eq 1
check "localized EM edit: untouched EM spans reused early (em_reused=$em_reused)" test "$em_reused" -ge 3
check "localized EM edit: clean_payload_bytes_reencoded = 0 (got $clean_reenc)" test "$clean_reenc" -eq 0

p_dirty=$(scope_cow_check_parity cowem em 100 100) || bail "dirty parity failed: $p_dirty"
p_clean=$(scope_cow_check_parity cowem em 200 200) || bail "clean parity failed: $p_clean"
check "localized EM edit: dirty member/key exact parity and sift.check() = 0" grep -qx 'parity_em|t|t|t' <<<"$p_dirty"
check "localized EM edit: unrelated clean member/key exact parity and sift.check() = 0" grep -qx 'parity_em|t|t|t' <<<"$p_clean"

finish
