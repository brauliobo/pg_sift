#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Sparse 1-month edit in a broad 64-partition derived scope:
# clean_payload_bytes_reencoded = 0, cold spans retain physical references,
# exact bidirectional parity & sift.check() = 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/scope_cow_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 5

node_init cowsparse 0 "autovacuum = off
sift.async_maintenance = off
sift.format_24_compat = 'base'
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start cowsparse || bail "start failed"

sql cowsparse "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"
scope_cow_build_fixture cowsparse sp 1 >/dev/null || bail "fixture failed"

out=$(sql cowsparse 2>&1 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TEMP TABLE before_parts AS
SELECT part_gen, kind, bytes FROM sift.parts('facts_sp_scope');

-- Change 1 month (Dec 2025) for 1 member in 1 partition.
INSERT INTO facts_sp VALUES
	(900001, 128, DATE '2025-12-15', 2, 1, 3, 2, 17, '{"a": 7.0, "b": 4.0}');
SELECT sift._test_f2_slab_flush('facts_sp_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_sp_base') WHERE has_slab;

SET client_min_messages = debug1;
SELECT 'maint_begin';
SELECT sift.maintain('facts_sp_scope');
SELECT 'maint_end';
RESET client_min_messages;

SELECT 'retained_chunks',
       count(*) FILTER (WHERE p.part_gen IN (SELECT part_gen FROM before_parts WHERE kind = 'scope_chunk')),
       count(*) FILTER (WHERE p.kind = 'scope_chunk'),
       count(*) FILTER (WHERE p.part_gen IN (SELECT part_gen FROM before_parts WHERE kind = 'scope_entity_month'))
FROM sift.parts('facts_sp_scope') p;
SQL
) || bail "refresh failed: $out"

maint=$(awk '/maint_begin/{p=1} /maint_end/{p=0} p' <<<"$out")
clean_reenc=$(scope_cow_extract "$maint" "scope derived cow:" "clean_reencoded")
early_spans=$(scope_cow_extract "$maint" "scope derived cow:" "early_spans")
reused_chunks=$(scope_cow_extract "$maint" "scope derived cow:" "reused_chunks")
total_chunks=$(scope_cow_extract "$maint" "scope derived cow:" "total_chunks")
ret_line=$(grep '^retained_chunks|' <<<"$out" | tail -n 1)
ret_chunk_parts=$(cut -d'|' -f2 <<<"$ret_line")
ret_em_parts=$(cut -d'|' -f4 <<<"$ret_line")

check "sparse 1-month edit: clean_payload_bytes_reencoded = 0 (got $clean_reenc)" test "$clean_reenc" -eq 0
check "sparse 1-month edit: early COW spans reused directly (early_spans=$early_spans)" test "$early_spans" -gt 0
check "sparse 1-month edit: clean chunks reused without re-encoding ($reused_chunks/$total_chunks)" test "$reused_chunks" -gt 0 -a "$reused_chunks" -lt "$total_chunks"
check "sparse 1-month edit: cold spans retain physical references (chunk_parts=$ret_chunk_parts em_parts=$ret_em_parts)" test "$ret_chunk_parts" -ge 1 -a "$ret_em_parts" -ge 1

parity=$(scope_cow_check_parity cowsparse sp 128 128) || bail "parity failed: $parity"
check "sparse 1-month edit: exact bidirectional parity and sift.check() = 0" grep -qx 'parity_sp|t|t|t' <<<"$parity"

finish
