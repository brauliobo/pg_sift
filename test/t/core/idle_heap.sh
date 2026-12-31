#!/usr/bin/env bash
# tap: pooled
# A session gives the memory of a large statement back once it runs small ones: no other statement of the session has to be large.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 3
[[ -n ${SIFT_TESTING-1} ]] || { skip 3 "the memory probes need the testing library"; finish; exit; }
node_init idle 0 "autovacuum = off"
node_start idle || bail "start failed"
sql idle "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE facts AS SELECT g AS id, g % 50000 AS tenant_id, (g::bigint * 7919) % 400000 AS counter_a FROM generate_series(1, 400000) g" \
	"CREATE INDEX facts_idx ON facts USING sift_col (tenant_id, counter_a)" "VACUUM ANALYZE facts" >/dev/null || bail "setup failed"

resident="SELECT sift._test_rss_peak_start() AS kb, sift._test_rss_peak_stop()"
session() {
	psql -XAtq -v ON_ERROR_STOP=1 -h "$(node_sock idle)" -p "$(port idle)" -U postgres -d "$(node_db idle)" <<-SQL
		SET work_mem = '4MB'; SET max_parallel_workers_per_gather = 0;
		\\o /dev/null
		SELECT sift._test_malloc_stats(true);
		$1;
		\\o
		$resident \\gset large_
		SELECT pg_sleep(16) /* # sleep-ok: the session looks at its unused memory at most every 15 s */ \\gset
		\\o /dev/null
		SELECT count(*) FROM facts WHERE tenant_id = 5;
		SELECT count(*) FROM facts WHERE tenant_id = 6;
		\\o
		$resident \\gset small_
		SELECT sift._test_malloc_stats(true) \\gset
		$resident \\gset least_
		SELECT :small_kb - :least_kb, :large_kb - :least_kb;
	SQL
}
declare -A OP=(
	[distinct]="SELECT count(DISTINCT counter_a) FROM facts"
	[group]="SELECT counter_a, count(*) FROM facts GROUP BY counter_a"
	[insert]="INSERT INTO facts SELECT g, g, g FROM generate_series(400001, 460000) g"
)
out=$(mktemp -d "$SIFT_TMP/idle_heap.XXXXXX")
for op in distinct group insert; do session "${OP[$op]}" >"$out/$op" 2>&1 & done
wait
for op in distinct group insert; do
	diag "$op: unused kB after the small statements and before them: $(<"$out/$op")"
	kept=$(cut -d'|' -f1 "$out/$op")
	check "$op: a small statement 16 s later leaves less than 1 MB of unused memory" test "${kept:-9999}" -lt 1024
done
rm -rf "$out"
sql idle "DROP TABLE facts" "DROP EXTENSION pg_sift_test" "DROP EXTENSION pg_sift" >/dev/null
finish
