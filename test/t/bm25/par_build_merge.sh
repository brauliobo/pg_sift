#!/usr/bin/env bash
# Four workers encode at least half of a build's postings and leave the leader at most half of the CPU time of a serial build.
# The segment merge also uses posting ranges and logs the output pages in batches.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 22
ROWS=$(knob SIFT_PBM_ROWS 200000 80000)

node_init pbm 3 "autovacuum = off
sift.async_maintenance = off
max_worker_processes = 16
max_parallel_workers = 8
shared_buffers = 256MB
max_wal_size = 4GB"
node_start pbm || bail "start failed"
term_pair="'w' || ((i::bigint * 7919 + j * 104729 + i * j) % 300007) || ' x' || ((i + j) % 997)"
sql pbm "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_walinspect" "CREATE EXTENSION pageinspect" \
	"CREATE TABLE d (id int, body text) WITH (autovacuum_enabled = off, parallel_workers = 4)" \
	"INSERT INTO d SELECT i, (SELECT string_agg($term_pair, ' ') FROM generate_series(1, 25) j) FROM generate_series(1, $ROWS) i" \
	"VACUUM (INDEX_CLEANUP off, TRUNCATE off) d" >/dev/null || bail "setup failed"

digest="SELECT md5(string_agg(md5(substring(get_raw_page('d_i', n::int) FROM 11)), '' ORDER BY n))
	FROM generate_series(0, pg_relation_size('d_i') / 8192 - 1) n"
build_sample() {
	local now="SELECT sum(f::int8) FROM unnest((string_to_array(pg_read_file('/proc/' || pg_backend_pid() || '/stat'), ' '))[14:15]) f"
	sql pbm "SET maintenance_work_mem = '32MB'" "SET max_parallel_maintenance_workers = $1" \
		"$now" "CREATE INDEX d_i ON d USING sift (body)" "$now" \
		"SELECT current_setting('sift.test_par_workers'), current_setting('sift.test_build_worker_postings'),
			current_setting('sift.test_range_pieces')" "$digest" |
		awk -F'|' 'NR == 1 { start = $1 } NR == 2 { ticks = $1 - start } NR == 3 { workers = $1; posts = $2; ranges = $3 }
			NR == 4 { print ticks, workers, posts, ranges, $1 }'
}
serial_sample=$(build_sample 0) || bail "serial build failed"
sql pbm "DROP INDEX d_i" >/dev/null || bail "drop failed"
parallel_sample=$(build_sample 4) || bail "parallel build failed"
read -r serial _ _ _ serial_digest <<<"$serial_sample"
read -r par workers postings ranges parallel_digest <<<"$parallel_sample"
diag "build of $ROWS docs: CPU ticks $serial serial and $par parallel, $workers workers encoded $postings postings in $ranges ranges"
out="workers $workers, worker postings $postings, ranges $ranges"
check "the build starts four workers" test "$workers" -eq 4
check "a build with 4 workers leaves the leader at most half of the CPU time of the build alone" test "$((par * 2))" -le "$serial"
check "workers encode at least half the postings" test "$((postings * 2))" -ge "$((ROWS * 50))"
check "the build uses multiple posting ranges" test "$ranges" -gt 1
check "serial and parallel builds write identical index pages" test "$parallel_digest" = "$serial_digest"
check "the index of the build with workers verifies" test "$(sql pbm "SELECT sift.verify('d_i', true)")" == ""

sql pbm "DROP INDEX d_i" "CREATE TABLE fitting (LIKE d) WITH (parallel_workers = 4)" >/dev/null || bail "resident fixture setup failed"
while read -r rows words memory peak_limit; do
	sql pbm "TRUNCATE fitting" \
		"INSERT INTO fitting SELECT i, (SELECT string_agg($term_pair, ' ') FROM generate_series(1, $words) j) FROM generate_series(1, $rows) i" \
		"ANALYZE fitting" >/dev/null || bail "resident fixture failed"
	out=$(sql pbm "SET maintenance_work_mem = '${memory}MB'" "SET temp_file_limit = 0" "SET sift.test_run_docs = 1800" \
		"SET max_parallel_maintenance_workers = 4" "SELECT pg_stat_reset()" \
		"CREATE INDEX fitting_i ON fitting USING sift (body)" "SELECT pg_stat_force_next_flush()" \
		"SELECT pg_size_bytes(current_setting('sift.test_build_peak')) / 1024,
			current_setting('sift.test_build_worker_postings'), temp_bytes
			FROM pg_stat_database WHERE datname = current_database()" | tail -n 1) || bail "resident build failed at $rows rows and $memory MiB"
	IFS='|' read -r peak postings temp <<<"$out"
	diag "resident build $rows/$memory: ${peak}kB peak, $postings worker postings, $temp temp bytes"
	check "the $rows-row build uses worker ranges, zero temp bytes and at most $peak_limit KiB" \
		bash -c '(( $1 > 0 && $1 <= $2 && $3 > 0 && $4 == 0 ))' _ "$peak" "$peak_limit" "$postings" "$temp"
	sql pbm "DROP INDEX fitting_i" >/dev/null || bail "resident index drop failed"
done <<'EOF'
22000 25 32  15360
24000 25 32  15360
24000 25 64  21504
26000 25 32  16384
26000 25 128 33792
32000 25 32  17408
32000 25 256 37888
26000 7  32  10240
60000 7  16  10240
EOF
sql pbm "TRUNCATE fitting" \
	"INSERT INTO fitting SELECT i, (SELECT string_agg($term_pair, ' ') FROM generate_series(1, 25) j) FROM generate_series(1, 22000) i" \
	"INSERT INTO fitting VALUES (0, repeat('lateposition ', 160000) || 'anchor')" \
	"ANALYZE fitting" >/dev/null || bail "wide posting fixture failed"
out=$(sql pbm "SET maintenance_work_mem = '64MB'" "SET sift.test_run_docs = 1800" \
	"SET max_parallel_maintenance_workers = 4" \
	"CREATE INDEX fitting_i ON fitting USING sift (body) WITH (positions = on)" \
	"SELECT current_setting('sift.test_build_worker_postings'), current_setting('sift.test_range_pieces')" \
	"SET enable_seqscan = off" \
	"SELECT id FROM fitting WHERE body @@> '\"lateposition anchor\"'" \
	"SELECT count(*) FROM sift.check('fitting_i', true)") || bail "wide posting build failed"
IFS='|' read -r postings ranges <<<"$(head -n 1 <<<"$out")"
check "the wide posting build uses worker ranges" bash -c '(( $1 > 0 && $2 > 1 ))' _ "$postings" "$ranges"
check "the index preserves the phrase at the end of the wide posting" test "$(tail -n 2 <<<"$out")" = $'0\n0'
sql pbm "DROP TABLE fitting" >/dev/null || bail "resident fixture cleanup failed"

sql pbm "CREATE TABLE m AS SELECT * FROM d WHERE id <= 32000" \
	"CREATE INDEX d_m ON m USING sift (body) WITH (build_segments = 4, merge_fanin = 4)" >/dev/null || bail "index of the merge failed"
SEGS=$(sql pbm "SELECT count(*) FROM sift.segments('d_m')")
BYTES=$(sql pbm "SELECT sum(bytes) FROM sift.segments('d_m')")
diag "segments to merge: $SEGS, $BYTES bytes"
read -r pieces big_records big_pages pages merged < <(sql pbm <<EOF | tr '|' ' '
SET maintenance_work_mem = '16MB';
SET max_parallel_maintenance_workers = 4;
SET sift.test_range_pieces = 0;
SELECT pg_current_wal_insert_lsn() AS from_lsn \gset
SELECT sift.merge('d_m', true) AS merged \gset
SELECT current_setting('sift.test_range_pieces')::int AS pieces \gset
SELECT pg_current_wal_insert_lsn() AS to_lsn \gset
SELECT :pieces, count(*) FILTER (WHERE n >= 8), coalesce(sum(n) FILTER (WHERE n >= 8), 0),
	(SELECT (sum(bytes) / 8192)::int FROM sift.segments('d_m') WHERE kind = 'immutable'), :merged
FROM (SELECT count(*) n FROM pg_get_wal_block_info(:'from_lsn', :'to_lsn') GROUP BY start_lsn) b;
EOF
)
diag "merge: $merged merged, $pieces ranges, $big_pages of $pages pages in $big_records records of 8 pages or more"
out="ranges $pieces, pages in records of 8 or more $big_pages of $pages in $big_records records"
check "the segments were merged" test "$merged" -ge 1
check "a merge of segments under maintenance_work_mem = 16MB is cut into ranges for the workers" test "$pieces" -gt 1
check "at least 80% of the pages of the merged segment are logged 8 or more to a record" test $((big_pages * 5)) -ge $((pages * 4))
check "the merged index verifies" test "$(sql pbm "SELECT sift.verify('d_m', true)")" == ""
check "the merge left one segment" test "$(sql pbm "SELECT count(*) FROM sift.segments('d_m') WHERE kind = 'immutable'")" -eq 1
finish
