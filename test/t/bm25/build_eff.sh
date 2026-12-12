#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 100
peak_in_budget() { [[ $1 -gt 0 && $1 -le $2 ]]; }

rows=16000
gate=7910
node_init be 2 "autovacuum = off
sift.async_maintenance = off
sift.format_version = '2.1'
max_worker_processes = 132
max_parallel_workers = 128
max_parallel_maintenance_workers = 2
maintenance_work_mem = '32MB'"
node_start be || bail "start failed"
sql be "CREATE EXTENSION pg_sift" \
	"CREATE TABLE docs (id int, title text, body text, grp bigint) WITH (parallel_workers = 2)" \
	"INSERT INTO docs SELECT i, CASE WHEN i % 4 = 0 THEN 'ordered' ELSE 'pending' END, CASE WHEN i % 2 = 0 THEN 'item ' ELSE 'event ' END || 'token' || i, CASE WHEN i % 11 <> 0 THEN i % 19 - 9 END FROM generate_series(1, $rows) i" \
	"CREATE TABLE items USING sift_table AS SELECT * FROM docs" \
	"ALTER TABLE items SET (parallel_workers = 2)" >/dev/null || bail "setup failed"

sql be "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE samples (id int, body text) WITH (parallel_workers = 2)" >/dev/null || bail "sample setup failed"
reset_ranges="SET sift.test_par_workers = 0; SET sift.test_range_pieces = 0; SET sift.test_build_peak = 0"
ranked="SELECT id, sift.score(ctid) AS score FROM samples WHERE body @@> 'common OR token00001' ORDER BY score DESC, id"
file_ranges() {
	(( workers == 2 && writers > 0 && writers <= workers && runs >= 2 && runs <= 256 &&
		disk == runs && cuts > 0 && pieces == cuts + 1 && pieces <= 64 && count >= runs && trailer > 0 ))
}
sample_work() {
	local depth=1
	while (( 1 << depth < runs )); do ((depth++)); done
	(( live > 0 && live <= 2 * runs && decodes >= count && decodes <= 2 * count + runs * pieces &&
		comparisons > 0 && comparisons <= (2 * depth + 3) * count + runs * pieces &&
		(previous == 0 || decodes <= 5 * previous) ))
}
sample_io() {
	local cap=$((2 * trailer + 32 * runs * pieces))
	(( reads >= trailer && reads <= cap && writes > 0 && writes <= cap ))
}
# A fan-in of seven leaves multiple runs even if one participant scans all 4, 16 or 64 runs.
previous=0
for n in 2048 8192 32768; do
	sql be "TRUNCATE samples" "INSERT INTO samples SELECT i, 'common token' || lpad(i::text, 5, '0')
		FROM generate_series(1, $n) i" "VACUUM (FREEZE, ANALYZE) samples" >/dev/null || bail "sample fixture failed"
	out=$(sql be "$reset_ranges" "SET sift.test_limits = 'run_resident_bytes=0'" \
		"SET sift.test_run_docs = 512" "SET sift.test_range_bytes = 256" "SET sift.test_merge_fanin = 7" \
		"SET client_min_messages = debug1" \
		"CREATE INDEX samples_idx ON samples USING sift (body)" \
		"SELECT current_setting('sift.test_par_workers'), current_setting('sift.test_range_pieces'),
			pg_size_bytes(current_setting('sift.test_build_peak'))" 2>&1) || bail "$out"
	IFS='|' read -r workers pieces peak <<<"$(tail -1 <<<"$out")"
	stats=$(sed -n 's/^.*sift run cuts: //p' <<<"$out")
	diag "$n docs, $workers workers, $pieces ranges, $peak bytes. Run cuts (writers runs disk cuts samples live decodes comparisons trailer read written peak): $stats"
	read -r writers runs disk cuts count live decodes comparisons trailer reads writes bytes <<<"$stats"
	out=$stats
	check "$n docs split file runs with nonempty disk trailers" file_ranges
	check "$n docs bound live samples, decodes and comparisons" sample_work
	previous=$decodes
	check "$n docs bound trailer and predecessor I/O" sample_io
	check "$n docs fit the cut budget" peak_in_budget "$bytes" 2097152
	check "$n docs fit maintenance_work_mem" peak_in_budget "$peak" 33554432
	check "$n docs include every posting exactly once" test "$(sql be "WITH want AS (
			SELECT unnest(string_to_array(body, ' ')) AS term, ctid AS tid, 1 AS tf, 2 AS dl FROM samples
		), got AS (SELECT term, tid, tf, dl FROM sift._test_postings('samples_idx'))
		SELECT NOT EXISTS ((TABLE want EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE want))
			AND NOT EXISTS (SELECT FROM sift.check('samples_idx', true))")" = t
	if ((n == 8192)); then
		out=$(sql be "SET enable_seqscan = off" "CREATE TEMP TABLE ranked AS $ranked" "DROP INDEX samples_idx" \
			"$reset_ranges" "SET max_parallel_maintenance_workers = 0" "SET sift.test_run_docs = 4096" \
			"CREATE INDEX samples_idx ON samples USING sift (body)" \
			"SELECT current_setting('sift.test_par_workers')::int = 0 AND current_setting('sift.test_range_pieces')::int = 0
				AND (SELECT count(score) = $n AND min(score) > 0 FROM ranked)
				AND (SELECT array_agg((id,score) ORDER BY score DESC, id) FROM ranked) =
					(SELECT array_agg((id,score) ORDER BY score DESC, id) FROM ($ranked) r)") || bail "serial control failed"
		check "serial and ranged builds return identical ordered scores" test "$out" = t
	fi
	sql be "DROP INDEX samples_idx" >/dev/null || bail "drop sample index failed"
done
sql be "DROP TABLE samples" >/dev/null || bail "drop sample fixture failed"

plain_io=$(sql be "SELECT pg_stat_reset()" "$reset_ranges" "SET sift.test_run_docs = 4096" \
	"SET temp_file_limit = '0'" \
	"CREATE INDEX docs_plain ON docs USING sift (body)" "SELECT pg_stat_force_next_flush()" \
	"SELECT current_setting('sift.test_par_workers'), pg_stat_get_blocks_fetched('docs'::regclass),
		(SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database())" | tail -n 1)
IFS='|' read -r workers plain_blocks temp_bytes <<<"$plain_io"
diag "plain build: $workers workers, $plain_blocks table buffer accesses, $temp_bytes temporary bytes"
check "plain BM25 starts two workers" test "$workers" -eq 2
check "small runs stay in memory with temp_file_limit zero" test "$temp_bytes" -eq 0
check "the in-memory build writes one segment" test "$(sql be "SELECT count(*) FROM sift.segments('docs_plain')")" -eq 1
check "plain BM25 finds all matching documents" test "$(sql be "SET enable_seqscan = off" "SELECT count(*) FROM docs WHERE body @@> 'item'")" -eq "$((rows / 2))"
check "plain BM25 passes the index check" test "$(sql be "SELECT count(*) FROM sift.check('docs_plain', true)")" -eq 0
sql be "DROP INDEX docs_plain" >/dev/null || bail "drop failed"
table_plain=$(sql be "SELECT pg_stat_reset()" "SET temp_file_limit = '0'" "CREATE INDEX items_plain ON items USING sift (body)" \
	"SELECT pg_stat_force_next_flush()" "SELECT pg_stat_get_blocks_fetched('items'::regclass)" | tail -n 1)
sql be "DROP INDEX items_plain" >/dev/null || bail "drop failed"

sess_open be guards
sess_say guards "SELECT pg_advisory_lock($((gate + $(phase SIFT_TEST_PHASE_BM25_ATTR_SOURCE)))); \\echo attr_locked"
wait_for "grep -q '^attr_locked$' $(dir be)/guards.out" 10 || bail "attribute guard failed"
attr_timeout="SET lock_timeout = '2s'" # timeout-ok: the guard holds the attribute lookup lock until the build returns
for rel in docs items; do
	build=$(sql be "$attr_timeout" "SET sift.test_phase_gate = $gate" "SET sift.test_par_workers = 0" \
		"SELECT pg_stat_reset()" "CREATE INDEX ${rel}_inc ON $rel USING sift (body) INCLUDE (grp)" "SELECT pg_stat_force_next_flush()" \
		"SELECT current_setting('sift.test_par_workers'), pg_stat_get_blocks_fetched('$rel'::regclass) AS table_blks_fetched" | tail -n 1)
	IFS='|' read -r workers blocks <<<"$build"
	diag "$rel INCLUDE build: $workers workers, $blocks table buffer accesses"
	check "$rel INCLUDE build completes without opening a second attribute source" test "${workers:-0}" -eq 2
	check "$rel INCLUDE filters agree with the fixture and the index passes the index check" test "$(sql be "SET enable_seqscan = off" \
		"SELECT (SELECT count(*) FROM sift.check('${rel}_inc', true)) = 0 AND
			(SELECT count(*) FROM $rel WHERE body @@> 'item' AND grp < 0) =
			(SELECT count(*) FROM generate_series(1, $rows) i WHERE i % 2 = 0 AND i % 11 <> 0 AND i % 19 < 9)")" = t
	baseline=$plain_blocks
	[[ $rel == docs ]] || baseline=$table_plain
	diag "$rel plain build: $baseline table buffer accesses"
	check "$rel INCLUDE adds at most four table buffer accesses" test "$blocks" -le "$((baseline + 4))"
done
sess_say guards "SELECT pg_advisory_unlock($((gate + $(phase SIFT_TEST_PHASE_BM25_ATTR_SOURCE))));"

fields=$(sql be "SET sift.test_range_bytes = 4096" "SET sift.test_run_docs = 4096" "SET sift.test_range_pieces = 0" \
	"CREATE INDEX docs_fields ON docs USING sift (sift.sections(title, body)) INCLUDE (grp) WITH (fields = 'title,body', prefix_index = 3)" \
	"SELECT current_setting('sift.test_range_pieces')" | tail -n 1)
diag "fields and prefix build: $fields term ranges"
check "fields and prefix build uses multiple term ranges" test "$fields" -gt 1
check "field prefix lookup and index check agree with the fixture" test "$(sql be "SET enable_seqscan = off" \
	"SELECT (SELECT count(*) FROM sift.check('docs_fields', true)) = 0 AND
		(SELECT count(*) FROM docs WHERE sift.sections(title, body) @@> 'title:orde*') = $((rows / 4))")" = t

sql be "CREATE TABLE fitting WITH (parallel_workers = 2) AS SELECT i, 'term' || md5(i::text) AS body FROM generate_series(1, 40000) i" \
	"CREATE TABLE distinct_keys WITH (parallel_workers = 2) AS SELECT 'token' || i AS body FROM generate_series(1, 50000) i" \
	"CREATE TABLE wide WITH (parallel_workers = 2) AS SELECT body, id::bigint a, grp b, id::bigint c, grp d, id::bigint e, grp f, id::bigint g, grp h FROM docs" \
	>/dev/null || bail "budget fixtures failed"
for range_bytes in 0 4096; do
	fits=$(sql be "SET temp_file_limit = 0" "SET sift.test_run_docs = 4096" "SET sift.test_range_bytes = $range_bytes" \
		"CREATE INDEX fitting_idx ON fitting USING sift (body)" \
		"SELECT current_setting('sift.test_par_workers')::int = 2 AND (SELECT count(*) FROM sift.check('fitting_idx', true)) = 0
			AND (SELECT count(*) FROM sift.segments('fitting_idx')) = 1 AND current_setting('sift.test_range_pieces')::int > 1
			AND ($range_bytes > 0 OR current_setting('sift.test_build_worker_postings')::int > 0)" | tail -n 1)
	check "40000 rows fit at 32 MiB and zero temp bytes (range size $range_bytes)" test "$fits" = t
	sql be "DROP INDEX IF EXISTS fitting_idx" >/dev/null || bail "drop failed"
done
sql be "CREATE TABLE big WITH (parallel_workers = 2) AS SELECT 'token' || left(md5(i::text), 18) AS body, i::bigint AS grp FROM generate_series(1, 110000) i" \
	>/dev/null || bail "big fixture failed"
for range_bytes in 0 4096; do
	big=$(sql be "SET temp_file_limit = 0" "SET maintenance_work_mem = '32MB'" "SET sift.test_build_peak = 0" \
		"SET sift.test_run_docs = 4096" "SET sift.test_range_bytes = $range_bytes" \
		"CREATE INDEX big_idx ON big USING sift (body)" \
		"SELECT current_setting('sift.test_par_workers')::int = 2 AND (SELECT count(*) FROM sift.check('big_idx', true)) = 0
			AND current_setting('sift.test_range_pieces')::int > 1
			AND ($range_bytes > 0 OR current_setting('sift.test_build_worker_postings')::int > 0),
			pg_size_bytes(current_setting('sift.test_build_peak')) / 1024")
	IFS='|' read -r fit peak <<<"$big"
	check "110000 rows fit at 32 MiB and zero temp bytes (range size $range_bytes)" test "$fit" = t
	check "110000-row build records a positive peak within 32 MiB (range size $range_bytes)" peak_in_budget "$peak" 32768
	sql be "DROP INDEX IF EXISTS big_idx" >/dev/null || bail "drop failed"
done
dense=$(sql be "SET temp_file_limit = 0" "SET maintenance_work_mem = '32MB'" "SET sift.test_build_peak = 0" \
	"SET sift.test_run_docs = 4096" "SET sift.test_range_bytes = 4096" \
	"CREATE INDEX big_inc ON big USING sift (body) INCLUDE (grp)" \
	"SELECT current_setting('sift.test_par_workers')::int = 2 AND current_setting('sift.test_range_pieces')::int > 1
		AND (SELECT count(*) FROM sift.check('big_inc', true)) = 0, pg_size_bytes(current_setting('sift.test_build_peak')) / 1024")
IFS='|' read -r fit peak <<<"$dense"
check "dense INCLUDE with ranges fits at 32 MiB and zero temp bytes" test "$fit" = t
check "dense INCLUDE build records a positive peak within 32 MiB" peak_in_budget "$peak" 32768
sql be "DROP INDEX IF EXISTS big_inc" >/dev/null || bail "drop failed"
legacy=$(sql be "SET temp_file_limit = 0" "SET sift.test_create_format1 = on" "SET sift.test_run_docs = 4096" \
	"SET sift.test_range_bytes = 4096" "CREATE INDEX big_legacy ON big USING sift (body)" \
	"SELECT current_setting('sift.test_par_workers')::int = 2 AND current_setting('sift.test_range_pieces')::int > 1
		AND (SELECT count(*) FROM sift.check('big_legacy', true)) = 0")
check "Format 1 ranged build does not request an external FST" test "$legacy" = t
sql be "DROP INDEX IF EXISTS big_legacy" >/dev/null || bail "drop failed"
sql be "CREATE TABLE wide_payload WITH (parallel_workers = 2) AS
	SELECT body, hashtextextended(grp::text, 1) a, hashtextextended(grp::text, 2) b,
		hashtextextended(grp::text, 3) c, hashtextextended(grp::text, 4) d,
		hashtextextended(grp::text, 5) e, hashtextextended(grp::text, 6) f,
		hashtextextended(grp::text, 7) g, hashtextextended(grp::text, 8) h FROM big" >/dev/null || bail "wide fixture failed"
for range_bytes in 0 4096; do
	fit=$(sql be "SET temp_file_limit = 0" "SET sift.test_run_docs = 4096" "SET sift.test_range_bytes = $range_bytes" \
		"CREATE INDEX wide_payload_idx ON wide_payload USING sift (body) INCLUDE (a, b, c, d, e, f, g, h)" \
		"SELECT current_setting('sift.test_par_workers'), pg_size_bytes(current_setting('sift.test_build_peak')) / 1024,
			current_setting('sift.test_range_pieces'), current_setting('sift.test_build_worker_postings'),
			(SELECT count(*) FROM sift.check('wide_payload_idx', true))")
	diag "wide payload build (workers, peak kB, ranges, worker postings, check): $fit"
	check "110000 rows with eight bigint INCLUDE columns fit at 32 MiB (range size $range_bytes)" bash -c \
		'[[ $1 =~ ^2\|([1-9][0-9]*)\|([0-9]+)\|([0-9]+)\|0$ && ${BASH_REMATCH[1]} -le 32768 && ${BASH_REMATCH[2]} -gt 1 &&
			($2 > 0 || ${BASH_REMATCH[3]} > 0) ]]' _ "$fit" "$range_bytes"
	sql be "DROP INDEX IF EXISTS wide_payload_idx" >/dev/null || bail "drop failed"
done

sql be "ALTER TABLE docs SET (parallel_workers = 128)" >/dev/null || bail "worker fixture failed"
while read -r mem requested min_workers max_workers; do
	fit=$(sql be "SET maintenance_work_mem = '${mem}kB'" "SET max_parallel_maintenance_workers = $requested" \
		"CREATE INDEX docs_workers_idx ON docs USING sift (body)" \
		"SELECT current_setting('sift.test_par_workers'), pg_size_bytes(current_setting('sift.test_build_peak')) / 1024,
			(SELECT count(*) FROM sift.check('docs_workers_idx', true))")
	diag "$requested requested workers at ${mem} KiB (workers, peak kB, check): $fit"
	check "16000 rows build at ${mem} KiB with $requested requested workers" bash -c \
		'[[ $1 =~ ^([0-9]+)\|([1-9][0-9]*)\|0$ && ${BASH_REMATCH[2]} -le $4 &&
			${BASH_REMATCH[1]} -ge $2 && ${BASH_REMATCH[1]} -le $3 ]]' _ "$fit" "$min_workers" "$max_workers" "$mem"
	sql be "DROP INDEX IF EXISTS docs_workers_idx" >/dev/null || bail "drop failed"
done <<'EOF'
1024    0  0   0
1024  128  1   3
2048  128  2   7
16384 128  8 128
EOF

sql be "ALTER TABLE wide SET (parallel_workers = 128)" \
	"ALTER TABLE wide ADD j bigint DEFAULT 0, ADD k bigint DEFAULT 0, ADD l bigint DEFAULT 0, ADD m bigint DEFAULT 0,
		ADD n bigint DEFAULT 0, ADD o bigint DEFAULT 0, ADD p bigint DEFAULT 0, ADD q bigint DEFAULT 0" \
	"CREATE TABLE wide_text WITH (parallel_workers = 128) AS
		SELECT w.*, body || repeat('internationalization localization ', 60) AS long_body FROM wide w" \
	"CREATE TABLE toasted_text WITH (parallel_workers = 128) AS
		SELECT body || repeat('internationalization localization ', 1920) AS body FROM docs WHERE id <= 4000" \
	>/dev/null || bail "serial fixtures failed"
while IFS='|' read -r mem variant build; do
	rejected=$(sql be "SET maintenance_work_mem = '${mem}kB'" "SET max_parallel_maintenance_workers = 128" \
		"DO \$block\$ BEGIN $build; RAISE EXCEPTION 'build unexpectedly started';
		EXCEPTION WHEN SQLSTATE '53000' THEN NULL; END \$block\$" \
		"SELECT current_setting('sift.test_par_workers'), pg_size_bytes(current_setting('sift.test_build_peak')) / 1024,
			to_regclass('small_idx') IS NULL")
	diag "$variant at ${mem} KiB (workers, peak kB, index absent): $rejected"
	check "$variant is rejected before building at ${mem} KiB" test "$rejected" = '0|0|t'
done <<'EOF'
64|plain|CREATE INDEX small_idx ON docs USING sift (body)
64|wide text|CREATE INDEX small_idx ON wide_text USING sift (long_body)
64|UNIQUE with eight INCLUDE columns|CREATE UNIQUE INDEX small_idx ON wide USING sift (body) INCLUDE (a, b, c, d, e, f, g, h)
64|UNIQUE with sixteen INCLUDE columns|CREATE UNIQUE INDEX small_idx ON wide USING sift (body) INCLUDE (a, b, c, d, e, f, g, h, j, k, l, m, n, o, p, q)
64|UNIQUE with eight INCLUDE columns|CREATE UNIQUE INDEX small_idx ON wide USING sift (body) INCLUDE (a, b, c, d, e, f, g, h)
EOF
while IFS='|' read -r mem expected variant build; do
	fit=$(sql be "SET maintenance_work_mem = '${mem}kB'" "SET max_parallel_maintenance_workers = 128" \
		"$build" "SELECT current_setting('sift.test_par_workers'), pg_size_bytes(current_setting('sift.test_build_peak')) / 1024,
			(SELECT count(*) FROM sift.check('small_idx', true))")
	diag "$variant at $mem KiB with 128 requested workers (workers, peak kB, check): $fit"
	check "$variant fits at $mem KiB with $expected workers" bash -c \
		'[[ $1 =~ ^([0-9]+)\|([1-9][0-9]*)\|0$ && ${BASH_REMATCH[1]} -eq $2 && ${BASH_REMATCH[2]} -le $3 ]]' \
		_ "$fit" "$expected" "$mem"
	sql be "DROP INDEX IF EXISTS small_idx" >/dev/null || bail "drop failed"
done <<'EOF'
512|0|plain|CREATE INDEX small_idx ON docs USING sift (body)
512|0|wide text|CREATE INDEX small_idx ON wide_text USING sift (long_body)
512|0|UNIQUE with eight INCLUDE columns|CREATE UNIQUE INDEX small_idx ON wide USING sift (body) INCLUDE (a, b, c, d, e, f, g, h)
512|0|UNIQUE with sixteen INCLUDE columns|CREATE UNIQUE INDEX small_idx ON wide USING sift (body) INCLUDE (a, b, c, d, e, f, g, h, j, k, l, m, n, o, p, q)
1024|1|UNIQUE with eight INCLUDE columns|CREATE UNIQUE INDEX small_idx ON wide USING sift (body) INCLUDE (a, b, c, d, e, f, g, h)
EOF
while IFS='|' read -r mem variant build; do
	fit=$(sql be "SET maintenance_work_mem = '${mem}kB'" "SET max_parallel_maintenance_workers = 0" \
		"$build" "SELECT current_setting('sift.test_par_workers'), pg_size_bytes(current_setting('sift.test_build_peak')) / 1024,
			(SELECT count(*) FROM sift.check('small_idx', true))")
	diag "serial $variant at ${mem} KiB (workers, peak kB, check): $fit"
	check "$variant builds within ${mem} KiB in serial" \
		bash -c '[[ $1 =~ ^0\|([1-9][0-9]*)\|0$ && ${BASH_REMATCH[1]} -le $2 ]]' _ "$fit" "$mem"
	sql be "DROP INDEX small_idx" >/dev/null || bail "drop failed"
done <<'EOF'
1024|wide text|CREATE INDEX small_idx ON wide_text USING sift (long_body)
1280|UNIQUE with eight INCLUDE columns|CREATE UNIQUE INDEX small_idx ON wide USING sift (body) INCLUDE (a, b, c, d, e, f, g, h)
1280|UNIQUE with sixteen INCLUDE columns|CREATE UNIQUE INDEX small_idx ON wide USING sift (body) INCLUDE (a, b, c, d, e, f, g, h, j, k, l, m, n, o, p, q)
EOF
while IFS='|' read -r mem requested variant index_tail; do
	fit=$(sql be "SET maintenance_work_mem = '${mem}kB'" "SET max_parallel_maintenance_workers = $requested" \
		"CREATE $index_tail" "SELECT current_setting('sift.test_par_workers'), pg_size_bytes(current_setting('sift.test_build_peak')) / 1024,
			(SELECT count(*) FROM sift.check('wide_text_idx', true))")
	diag "$variant at ${mem} KiB with $requested requested workers (workers, peak kB, check): $fit"
	check "$variant stays within ${mem} KiB with $requested requested workers" \
		bash -c '[[ $1 =~ ^([0-9]+)\|([1-9][0-9]*)\|0$ && ${BASH_REMATCH[2]} -le $2 &&
			${BASH_REMATCH[1]} -le $3 && ($3 -eq 0 || ${BASH_REMATCH[1]} -gt 0) ]]' _ "$fit" "$mem" "$requested"
	sql be "DROP INDEX wide_text_idx" >/dev/null || bail "drop failed"
done <<'EOF'
1024|128|wide text|INDEX wide_text_idx ON wide_text USING sift (long_body)
2048|128|wide text|INDEX wide_text_idx ON wide_text USING sift (long_body)
1280|128|toasted text|INDEX wide_text_idx ON toasted_text USING sift (body)
2048|128|UNIQUE wide text with INCLUDE|UNIQUE INDEX wide_text_idx ON wide_text USING sift (long_body) INCLUDE (a, b, c, d, e, f, g, h, j, k, l, m, n, o, p, q)
1024|0|wide text with INCLUDE|INDEX wide_text_idx ON wide_text USING sift (long_body) INCLUDE (a, b, c, d, e, f, g, h, j, k, l, m, n, o, p, q)
1280|0|wide text with INCLUDE|INDEX wide_text_idx ON wide_text USING sift (long_body) INCLUDE (a, b, c, d, e, f, g, h, j, k, l, m, n, o, p, q)
EOF
sql be "CREATE TABLE long_docs WITH (parallel_workers = 128) AS
		SELECT 'token' || i || repeat(' internationalization localization', 7680) AS body FROM generate_series(1, 4000) i" \
	"CREATE TABLE very_long_docs AS SELECT repeat('internationalization localization ', 32768) AS body" \
	"CREATE TABLE late_long_docs AS SELECT body FROM docs WHERE id <= 512" \
	"INSERT INTO late_long_docs SELECT body FROM very_long_docs" \
	>/dev/null || bail "long fixtures failed"
for spec in 'long_docs 128' 'very_long_docs 0' 'late_long_docs 0'; do
	read -r rel requested <<<"$spec"
	fit=$(sql be "SET maintenance_work_mem = '1024kB'" "SET max_parallel_maintenance_workers = $requested" \
		"CREATE INDEX long_doc_idx ON $rel USING sift (body)" \
		"SELECT current_setting('sift.test_par_workers'), pg_size_bytes(current_setting('sift.test_build_peak')) / 1024, \
			(SELECT count(*) FROM sift.check('long_doc_idx', true))")
	diag "$rel at 1024 KiB with $requested requested workers (workers, peak kB, check): $fit"
	check "$rel builds within 1024 KiB" bash -c \
		'[[ $1 =~ ^([0-9]+)\|([1-9][0-9]*)\|0$ && ${BASH_REMATCH[2]} -le 1024 && \
			(($2 == 0 && ${BASH_REMATCH[1]} == 0) || ($2 > 0 && ${BASH_REMATCH[1]} > 0)) ]]' _ "$fit" "$requested"
	sql be "DROP INDEX IF EXISTS long_doc_idx" >/dev/null || bail "drop failed"
done
sql be "ALTER TABLE docs SET (parallel_workers = 2)" >/dev/null || bail "worker fixture cleanup failed"

sql be "CREATE TABLE review_heap (body text) WITH (parallel_workers = 2)" \
	"INSERT INTO review_heap SELECT repeat('tok ', 89600) FROM generate_series(1, 16)" \
	"CREATE TABLE review_table USING sift_table AS SELECT * FROM review_heap" \
	"ALTER TABLE review_table SET (parallel_workers = 2)" \
	"CREATE TABLE review_medium (body text) WITH (parallel_workers = 2)" \
	"INSERT INTO review_medium SELECT 'tok ' || i || repeat(' tok', 51200) FROM generate_series(1, 4000) i" \
	"CREATE TABLE review_late (body text) WITH (parallel_workers = 2)" \
	"INSERT INTO review_late SELECT 'tok ' || i FROM generate_series(1, 3157) i" \
	"INSERT INTO review_late VALUES (repeat('tok ', 262144))" >/dev/null || bail "wide build fixtures failed"
while IFS='|' read -r mem requested label tail; do
	fit=$(sql be "SET maintenance_work_mem = '${mem}kB'" "SET max_parallel_maintenance_workers = $requested" \
		"CREATE INDEX review_idx ON $tail" \
		"SELECT current_setting('sift.test_par_workers'), pg_size_bytes(current_setting('sift.test_build_peak')) / 1024,
			(SELECT count(*) FROM sift.check('review_idx', true))")
	diag "$label at $mem KiB with $requested workers requested (workers, peak kB, check): $fit"
	check "$label builds within $mem KiB with $requested workers" bash -c \
		'[[ $1 =~ ^([0-9]+)\|([1-9][0-9]*)\|0$ && ${BASH_REMATCH[1]} -eq $2 && ${BASH_REMATCH[2]} -le $3 ]]' \
		_ "$fit" "$requested" "$mem"
	sql be "DROP INDEX IF EXISTS review_idx" >/dev/null || bail "drop failed"
done <<'EOF'
4096|0|350 KiB heap|review_heap USING sift (body)
4096|0|350 KiB sift_table|review_table USING sift (body)
1024|0|350 KiB heap|review_heap USING sift (body)
1152|0|350 KiB heap|review_heap USING sift (body)
1024|0|350 KiB sift_table|review_table USING sift (body)
16384|2|350 KiB heap|review_heap USING sift (body)
16384|2|350 KiB sift_table|review_table USING sift (body)
16384|2|4000 rows of 200 KiB each|review_medium USING sift (body)
1024|0|late 1 MiB row with a predicate|review_late USING sift (body) WHERE body IS NOT NULL
1024|0|late 1 MiB row with an expression|review_late USING sift ((coalesce(body, '')))
2048|0|late 1 MiB row with a length predicate|review_late USING sift (body) WHERE length(body) > 0
3072|0|late 1 MiB row with a concatenation expression|review_late USING sift ((body || ''))
EOF
sql be "CREATE TABLE review_lz4 (body text)" \
	"ALTER TABLE review_lz4 ALTER COLUMN body SET COMPRESSION lz4" \
	"INSERT INTO review_lz4 VALUES (repeat('élan tok ', 140000))" >/dev/null || bail "LZ4 fixture failed"
fit=$(sql be "SET maintenance_work_mem = '1024kB'" "SET max_parallel_maintenance_workers = 0" \
	"CREATE INDEX review_lz4_idx ON review_lz4 USING sift (body)" \
	"SELECT pg_size_bytes(current_setting('sift.test_build_peak')) / 1024, (SELECT count(*) FROM sift.check('review_lz4_idx', true))")
diag "LZ4 document at 1024 KiB with no workers requested (peak, check): $fit"
check "LZ4 document builds within 1024 KiB" bash -c \
	'[[ $1 =~ ^([1-9][0-9]*)\|0$ && ${BASH_REMATCH[1]} -le 1024 ]]' _ "$fit"

unique_fit=$(sql be "SET temp_file_limit = 0" "SET sift.test_run_docs = 2000" \
	"CREATE UNIQUE INDEX distinct_idx ON distinct_keys USING sift (body)" \
	"SELECT current_setting('sift.test_par_workers')::int = 2 AND (SELECT count(*) FROM sift.check('distinct_idx', true)) = 0" | tail -n 1)
check "50000 UNIQUE rows fit at 32 MiB and zero temp bytes" test "$unique_fit" = t
for requested in 2 128; do
	sql be "ALTER TABLE wide SET (parallel_workers = $requested)" >/dev/null || bail "wide worker fixture failed"
	wide_fit=$(sql be "SET maintenance_work_mem = '2MB'" "SET max_parallel_maintenance_workers = 128" \
		"CREATE UNIQUE INDEX wide_idx ON wide USING sift (body) INCLUDE (a, b, c, d, e, f, g, h)" \
		"SELECT current_setting('sift.test_par_workers'), pg_size_bytes(current_setting('sift.test_build_peak')) / 1024,
			(SELECT count(*) FROM sift.check('wide_idx', true))")
	diag "wide INCLUDE with $requested requested workers (workers, peak kB, check): $wide_fit"
	check "eight INCLUDE columns and UNIQUE fit in 2 MiB with $requested workers requested" bash -c \
		'[[ $1 =~ ^([0-9]+)\|([1-9][0-9]*)\|0$ && ${BASH_REMATCH[2]} -le 2048 &&
			${BASH_REMATCH[1]} -ge 2 && ${BASH_REMATCH[1]} -le $2 ]]' _ "$wide_fit" "$requested"
	sql be "DROP INDEX IF EXISTS wide_idx" >/dev/null || bail "drop failed"
done

workers=$(sql be "SET sift.test_par_workers = 0" "SET temp_file_limit = '0'" "CREATE UNIQUE INDEX docs_unique ON docs USING sift (body)" \
	"SELECT current_setting('sift.test_par_workers')" | tail -n 1)
check "unique BM25 starts parallel workers" test "${workers:-0}" -ge 1
check "unique BM25 passes the index check" test "$(sql be "SELECT count(*) FROM sift.check('docs_unique', true)")" -eq 0
table_unique=$(sql be "SET sift.test_par_workers = 0" "SET temp_file_limit = '0'" \
	"CREATE UNIQUE INDEX items_unique ON items USING sift (body)" \
	"SELECT current_setting('sift.test_par_workers')::int >= 1 AND (SELECT count(*) FROM sift.check('items_unique', true)) = 0" | tail -n 1)
check "sift_table unique BM25 builds in parallel with no temporary files" test "$table_unique" = t
sql be "INSERT INTO docs VALUES (0, 'ordered', 'item token2', -1)" >/dev/null 2>&1 &&
	bail "the unique index accepted a duplicate"
sql be "DROP INDEX docs_unique" "INSERT INTO docs VALUES (0, 'ordered', 'item token2', -1)" >/dev/null || bail "duplicate fixture failed"
sess_say guards "SELECT pg_advisory_lock($((gate + $(phase SIFT_TEST_PHASE_BM25_WRITE)))); \echo write_locked"
wait_for "grep -q '^write_locked$' $(dir be)/guards.out" 10 || bail "write guard failed"
sess_open be unique
sess_say unique "SET sift.test_phase_gate = $gate; SET sift.test_par_workers = 0; SET maintenance_work_mem = '2MB'; CREATE UNIQUE INDEX docs_duplicate ON docs USING sift (body); \echo unique_state :SQLSTATE"
sess_say unique "SELECT 'unique_workers ' || current_setting('sift.test_par_workers');"
wait_for "grep -q '^unique_workers ' $(dir be)/unique.out" 10 || bail "unique build reached the segment writer"
check "parallel unique build rejects duplicates with SQLSTATE 23505" grep -qx 'unique_state 23505' "$(dir be)/unique.out"
check "the duplicate build launched workers and aborted before writing any segment" \
	bash -c 'grep -Eq "^unique_workers [1-9][0-9]*$" "$1" && [[ $2 == t ]]' _ "$(dir be)/unique.out" \
	"$(sql be "SELECT to_regclass('docs_duplicate') IS NULL")"
sess_close unique
sess_say guards "SELECT pg_advisory_unlock($((gate + $(phase SIFT_TEST_PHASE_BM25_WRITE))));"
sql be "DELETE FROM docs WHERE id = 0" >/dev/null || bail "duplicate fixture cleanup failed"

sess_say guards "SELECT pg_advisory_lock($((gate + $(phase SIFT_TEST_PHASE_BM25_MERGE_PROGRESS)))), pg_advisory_lock($((gate + $(phase SIFT_TEST_PHASE_BM25_MERGE_DONE)))); \echo merge_locked"
wait_for "grep -q '^merge_locked$' $(dir be)/guards.out" 10 || bail "merge guard failed"
sess_open be shrink
sess_say shrink "SET sift.test_phase_gate = $gate; SET max_parallel_maintenance_workers = 0; SET sift.test_run_docs = 1300; SET sift.test_merge_fanin = 2; CREATE INDEX fitting_shrink ON fitting USING sift (body); \echo shrink_state :SQLSTATE"
merging="SELECT tuples_done, tuples_total FROM pg_stat_progress_create_index WHERE phase LIKE '%merging runs'"
wait_for '[[ $(sql be "$merging AND tuples_done = 1024") == 1024\|* ]]' 10 || bail "run shrinking did not report live progress"
IFS='|' read -r done total <<<"$(sql be "$merging")"
diag "early merge progress: $done/$total"
check "shrinking runs reports its first batch within five percent" test "$((done * 20))" -le "$total"
sess_say guards "SELECT pg_advisory_unlock($((gate + $(phase SIFT_TEST_PHASE_BM25_MERGE_PROGRESS))));"
wait_for '[[ -n $(sql be "$merging AND tuples_done = tuples_total AND tuples_total > 0") ]]' 10 || bail "run shrinking did not report completion"
out=$(sql be "$merging")
diag "final merge progress: $out"
check "subsequent merge passes finish against the initial total" test "$out" = "$total|$total"
sess_say guards "SELECT pg_advisory_unlock($((gate + $(phase SIFT_TEST_PHASE_BM25_MERGE_DONE))));"
wait_for "grep -q '^shrink_state 00000$' $(dir be)/shrink.out" 10 || bail "run shrinking failed"
sess_close shrink
sql be "DROP INDEX fitting_shrink" >/dev/null || bail "drop failed"

sess_say guards "SELECT pg_advisory_lock($((gate + $(phase SIFT_TEST_PHASE_BM25_FST_PROGRESS)))); \echo fst_locked"
wait_for "grep -q '^fst_locked$' $(dir be)/guards.out" 10 || bail "FST guard failed"
sess_open be fst
sess_say fst "$reset_ranges; SET application_name = 'build_fst_abort'; SET sift.test_phase_gate = $gate;
	SET sift.test_limits = 'run_resident_bytes=0'; SET sift.test_run_docs = 512; SET sift.test_range_bytes = 256;
	CREATE INDEX docs_fst_abort ON docs USING sift (body); \echo fst_state :SQLSTATE"
fst_wait="SELECT w.pid FROM pg_stat_activity w JOIN pg_stat_activity l ON l.pid = w.leader_pid WHERE l.application_name = 'build_fst_abort' AND w.wait_event = 'advisory'"
wait_for '[[ -n $(sql be "$fst_wait") ]]' 10 || bail "FST worker did not reach the gate"
check "range publication has open temporary files" test "$(sql be "SELECT EXISTS (SELECT FROM pg_ls_dir('base/pgsql_tmp', true, false))")" = t
sql be "SELECT pg_cancel_backend(pid) FROM ($fst_wait) w" >/dev/null || bail "FST worker cancellation failed"
wait_for "grep -q '^fst_state ' $(dir be)/fst.out" 10 || bail "FST cancellation did not finish"
check "FST worker cancellation cleans up the aborted index and its temporary files" \
	bash -c 'grep -qx "fst_state 57014" "$1" && [[ $2 == t ]]' _ "$(dir be)/fst.out" \
	"$(sql be "SELECT to_regclass('docs_fst_abort') IS NULL AND NOT EXISTS (SELECT 1 FROM pg_ls_dir('base/pgsql_tmp', true, false))")"
sess_close fst
sess_say guards "SELECT pg_advisory_unlock($((gate + $(phase SIFT_TEST_PHASE_BM25_FST_PROGRESS))));"

sess_say guards "SELECT pg_advisory_lock($((gate + $(phase SIFT_TEST_PHASE_BM25_SCAN)))), pg_advisory_lock($((gate + $(phase SIFT_TEST_PHASE_BM25_SCAN_DONE)))), pg_advisory_lock($((gate + $(phase SIFT_TEST_PHASE_BM25_WRITE_PROGRESS)))); \\echo progress_locked"
wait_for "grep -q '^progress_locked$' $(dir be)/guards.out" 10 || bail "progress guard failed"
sess_open be builder
sess_say builder "SET sift.test_phase_gate = $gate; CREATE INDEX CONCURRENTLY docs_cic ON docs USING sift (body) INCLUDE (grp); \\echo built :SQLSTATE"
scan="SELECT pid, tuples_done FROM pg_stat_progress_create_index WHERE relid = 'docs'::regclass AND phase LIKE '%scanning table'"
workers_done="SELECT count(*) FROM pg_stat_activity w JOIN ($scan) p ON p.pid = w.leader_pid WHERE w.wait_event = 'ParallelCreateIndexScan'"
wait_for '[[ $(sql be "$workers_done") == 2 ]]' 10 || bail "workers did not finish the scan while the leader was gated"
sess_say guards "SELECT pg_advisory_unlock($((gate + $(phase SIFT_TEST_PHASE_BM25_SCAN))));"
scan_done="SELECT p.tuples_done FROM ($scan) p JOIN pg_locks l USING (pid)
	WHERE l.locktype = 'advisory' AND l.classid = 0 AND l.objid = $((gate + $(phase SIFT_TEST_PHASE_BM25_SCAN_DONE))) AND l.objsubid = 1 AND NOT l.granted"
wait_for '[[ -n $(sql be "$scan_done") ]]' 10 || bail "scan progress did not reach the gate"
out=$(sql be "$scan_done")
diag "final scan progress: $out / $rows"
check "the leader reports every document scanned by the workers" test "$out" = "$rows"
sess_say guards "SELECT pg_advisory_unlock($((gate + $(phase SIFT_TEST_PHASE_BM25_SCAN_DONE))));"
progress="SELECT tuples_done, tuples_total, blocks_total > 0 AND blocks_done <= blocks_total FROM pg_stat_progress_create_index WHERE command = 'CREATE INDEX CONCURRENTLY' AND phase LIKE '%writing segments' AND tuples_done BETWEEN 1 AND tuples_total - 1"
wait_for "[[ -n \$(sql be \"$progress\") ]]" 10 || bail "write progress did not reach the gate"
out=$(sql be "$progress")
diag "live write progress: $out"
check "single-segment concurrent build reports partial write progress" test "$out" = "1024|$rows|t"
check "the CIC index is unready during the build" test "$(sql be "SELECT NOT indisready FROM pg_index WHERE indexrelid = 'docs_cic'::regclass")" = t
writer_timeout="SET lock_timeout = '200ms'" # timeout-ok: the paused concurrent build must leave row writers unblocked
sql be "$writer_timeout" "INSERT INTO docs VALUES ($((rows + 1)), 'ordered', 'item', -1)" \
	"UPDATE docs SET grp = 99 WHERE id = 2" "DELETE FROM docs WHERE id = 4" >/dev/null || bail "unready CIC blocked writers"
sess_open be blocker
sess_say blocker "BEGIN; LOCK TABLE docs IN ROW EXCLUSIVE MODE; \echo writer_locked"
wait_for "grep -q '^writer_locked$' $(dir be)/blocker.out" 10 || bail "writer guard failed"
sess_say guards "SELECT pg_advisory_unlock($((gate + $(phase SIFT_TEST_PHASE_BM25_WRITE_PROGRESS))));"
ready="SELECT indisready AND NOT indisvalid FROM pg_index WHERE indexrelid = 'docs_cic'::regclass"
wait_for '[[ $(sql be "$ready") == t ]]' 10 || bail "CIC index did not become ready"
sql be "$writer_timeout" "INSERT INTO docs VALUES ($((rows + 2)), 'ordered', 'item', -1)" \
	"UPDATE docs SET grp = 99 WHERE id = 6" "DELETE FROM docs WHERE id = 8" >/dev/null || bail "ready CIC blocked writers"
check "writes during the ready phase reach the CIC write buffer" test "$(sql be \
	"SELECT EXISTS (SELECT 1 FROM sift.segments('docs_cic') WHERE kind = 'buffer' AND ndocs > 0)")" = t
sess_say blocker "COMMIT;"
sess_close blocker
wait_for "grep -q '^built 00000$' $(dir be)/builder.out" 10 || bail "concurrent build failed"
sess_close builder
sess_close guards
check "CIC publishes a valid index" test "$(sql be "SELECT indisvalid FROM pg_index WHERE indexrelid = 'docs_cic'::regclass")" = t
sql be "DROP INDEX docs_inc" >/dev/null || bail "drop failed"
check "concurrent build passes the index check and sees the committed writes" test "$(sql be "SET enable_seqscan = off" \
	"SELECT (SELECT count(*) FROM sift.check('docs_cic', true)) = 0 AND
		(SELECT array_agg(id ORDER BY id) FROM docs WHERE body @@> 'item' AND grp < 0 AND id IN (2, 4, 6, 8, $((rows + 1)), $((rows + 2)))) = ARRAY[$((rows + 1)), $((rows + 2))]")" = t
finish
