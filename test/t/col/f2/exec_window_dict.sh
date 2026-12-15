#!/usr/bin/env bash
# Fast CI gate: partition-owned dictionary codes for repeated window text arguments on a 65,536-row fixture.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7
node_init windict 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.enable_agg = on
max_parallel_workers_per_gather = 0
statement_timeout = '30s'
autovacuum = off"
node_start windict || bail "start failed"

sql windict "CREATE EXTENSION pg_sift" \
	"CREATE TABLE facts (grp int NOT NULL, seq int NOT NULL, label text, note text)" \
	"INSERT INTO facts
	 SELECT (g - 1) / 4096,
	        g,
	        CASE WHEN g % 19 = 0 THEN NULL ELSE 'cat_' || lpad((g % 16)::text, 2, '0') || '_' || repeat('a', 96) END,
	        CASE WHEN g % 29 = 0 THEN NULL ELSE 'note_' || (g % 8) END
	 FROM generate_series(1, 65536) g" \
	"CREATE INDEX facts_sift ON facts USING sift_col (grp, seq, label, note) WITH (key_order = 'grp, seq')" \
	"VACUUM (FREEZE, ANALYZE) facts" >/dev/null || bail "fixture setup failed"

parity() {
	local desc=$1 workmem=$2 q=$3
	local diff
	diff=$(sql windict \
		"SET LOCAL work_mem = '$workmem'; SET LOCAL sift.enable_agg = on; SET LOCAL enable_seqscan = off; CREATE TEMP TABLE res_sift AS SELECT * FROM ($q) q" \
		"SET LOCAL work_mem = '$workmem'; SET LOCAL sift.enable_agg = off; CREATE TEMP TABLE res_heap AS SELECT * FROM ($q) q" \
		"SELECT (SELECT count(*) FROM (TABLE res_sift EXCEPT ALL TABLE res_heap) a) + (SELECT count(*) FROM (TABLE res_heap EXCEPT ALL TABLE res_sift) b)" | tail -n 1)
	out="diff=[$diff]"
	check "$desc: bidirectional EXCEPT ALL parity" test "$diff" == "0"
}

q_nav="SELECT grp, seq,
       first_value(label) OVER w AS fv,
       last_value(label) OVER w AS lv,
       nth_value(label, 3) OVER w AS nv,
       lag(note, 2) OVER w AS lg,
       lead(note, 2) OVER w AS ld
FROM facts
WINDOW w AS (PARTITION BY grp ORDER BY seq ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING)"

plan_out=$(sql windict "SET enable_seqscan = off" "EXPLAIN (ANALYZE, VERBOSE) $q_nav")
dict_hits=$(printf '%s\n' "$plan_out" | sed -n 's/.*Window Dict Hits: \([0-9][0-9]*\).*/\1/p' | head -n 1)
dict_entries=$(printf '%s\n' "$plan_out" | sed -n 's/.*Window Dict Entries: \([0-9][0-9]*\).*/\1/p' | head -n 1)
out="dict_hits=[$dict_hits] dict_entries=[$dict_entries]"$'\n'"$plan_out"
check "Sift Window runs with partition-owned dict-code reuse (hits > 50000)" test -n "$dict_hits" -a "${dict_hits:-0}" -gt 50000
check "window dict allocates only distinct entries per partition (entries <= 1024)" test -n "$dict_entries" -a "${dict_entries:-999999}" -le 1024

parity "navigation + sliding ROWS frame (in-memory dict)" "64MB" "$q_nav"
parity "whole-partition RANGE frame with repeated text" "64MB" \
	"SELECT grp, seq,
	        first_value(label) OVER (PARTITION BY grp ORDER BY seq RANGE BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS fv,
	        last_value(label) OVER (PARTITION BY grp ORDER BY seq RANGE BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS lv
	 FROM facts"
parity "EXCLUDE CURRENT ROW frame with repeated text" "64MB" \
	"SELECT grp, seq,
	        first_value(label) OVER (PARTITION BY grp ORDER BY seq ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING EXCLUDE CURRENT ROW) AS fv,
	        last_value(label) OVER (PARTITION BY grp ORDER BY seq ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING EXCLUDE CURRENT ROW) AS lv
	 FROM facts"
parity "navigation + sliding ROWS frame under tight work_mem spill" "64kB" "$q_nav"
parity "mixed short and long repeated text with NULLs" "64MB" \
	"SELECT grp, seq,
	        lag(label, 5) OVER (PARTITION BY grp ORDER BY seq) AS lg,
	        lead(label, 5) OVER (PARTITION BY grp ORDER BY seq) AS ld,
	        nth_value(note, 4) OVER (PARTITION BY grp ORDER BY seq ROWS BETWEEN 3 PRECEDING AND 3 FOLLOWING) AS nv
	 FROM facts"

finish
