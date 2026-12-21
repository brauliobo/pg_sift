#!/usr/bin/env bash
# tap: pooled
# A filter on a text column is evaluated once for each entry of the column's dictionary (agg/pred_in.c dict_lut) before the scan reads a row. The
# expression is the user's and can cost milliseconds an entry: the evaluation checks for interrupts, so a statement_timeout of 100 ms ends the statement
# in well under a second, not when the last of the 150,000 entries is done (levenshtein of a 192-character name against 250 characters, about 30 us each, several seconds).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Keep over a second of distinct slow dictionary predicates at roughly 30 us each.
ROWS=$(knob SIFT_INTERRUPT_DICT_ROWS 150000 50000)
plan 3
node_init idf 29 "autovacuum = off
max_parallel_workers_per_gather = 0"
node_start idf || bail "start failed"
sql idf "CREATE EXTENSION pg_sift" >/dev/null || bail "pg_sift"
sql idf "CREATE EXTENSION fuzzystrmatch" >/dev/null 2>&1 || { skip 3 "the fuzzystrmatch extension is not available"; finish; }
sql idf "CREATE TABLE lv (id int, g int, name text)" \
	"INSERT INTO lv SELECT i, i % 10, repeat(md5(i::text), 6) FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX lv_i ON lv USING sift_col (id, g, name)" "VACUUM (FREEZE, ANALYZE) lv" >/dev/null || bail "setup failed"

Q="SELECT g, count(*) FROM lv WHERE levenshtein(name, repeat('abcdefghij', 25)) < 100 GROUP BY g"
check "the filter is a pushed one" test "$(sql idf "EXPLAIN (COSTS OFF) $Q" | grep -c 'Pushed Filter: (levenshtein(name')" == 1

# Measure backend CPU time (ms) inside a single session via /proc/self/schedstat
# so psql startup and host load preemption do not inflate the 1 s interrupt gate;
# fall back to wall clock when /proc/self/schedstat is unavailable.
if [[ -r /proc/self/schedstat ]]; then
	TIME_MS="split_part(pg_read_file('/proc/self/schedstat', 0, 256), ' ', 1)::numeric / 1e6"
else
	TIME_MS="extract(epoch FROM clock_timestamp()) * 1000"
fi
TO_SQL="SET statement_timeout = 100"  # timeout-ok: the statement timeout is the interrupt the evaluation must honour
res=$(sql idf "$TO_SQL" \
	"CREATE FUNCTION pg_temp.run_timed(q text) RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE
	t0 numeric;
	t1 numeric;
BEGIN
	t0 := ${TIME_MS};
	BEGIN
		EXECUTE q;
		RETURN 'finished|0';
	EXCEPTION WHEN query_canceled THEN
		t1 := ${TIME_MS};
		RETURN 'canceled|' || round(t1 - t0, 1);
	END;
END \$\$" \
	"SELECT pg_temp.run_timed(\$\$${Q}\$\$)" 2>&1)  # timeout-ok: the statement timeout is the interrupt the evaluation must honour
res=$(printf '%s\n' "$res" | tail -n 1)
IFS='|' read -r status ms <<<"$res"
check "the statement timeout ends it" test "$status" == "canceled"
check "within a second (took $ms ms)" awk "BEGIN { exit !(${ms:-9999} < 1000) }"

finish
