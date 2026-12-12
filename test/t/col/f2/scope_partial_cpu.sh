#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 20
node_init partial 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
node_start partial || bail "start failed"
sql partial "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE pairs (member int, tenant int, PRIMARY KEY (member, tenant))" \
	"INSERT INTO pairs SELECT i, i % 2 FROM generate_series(1, 8) i" \
	"CREATE INDEX pairs_col ON pairs USING sift_col (member, tenant) WITH (track_changes = 'ctid')" \
	"CREATE TABLE facts AS SELECT i AS id, i % 8 + 1 AS member, date '2025-01-01' - i AS day,
		i % 3 AS kind, i % 97 AS amount,
		CASE WHEN g < 127 AND NOT mixed THEN i END AS a,
		CASE WHEN g < 124 AND NOT mixed THEN i END AS b,
		CASE WHEN g < 112 AND NOT mixed THEN i END AS c,
		CASE WHEN g >= 127 OR mixed THEN i END AS d,
		(CASE WHEN mixed THEN 'NaN'::numeric WHEN g = 127 THEN i END)::numeric(8,1) AS score
		FROM generate_series(0, 8191) i, LATERAL (SELECT i / 64 AS g, i / 64 = 42 AND i % 3 = 0 AS mixed) s" \
	"VACUUM (FREEZE, ANALYZE) facts, pairs" \
	"SET sift.test_limits = 'f2_granule_rows=64'" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, member, day, kind, amount, a, b, c, d, score)
		WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid')" >/dev/null || bail "setup failed"

parity() {
	local name=$1 query=$2 actual oracle
	actual=$(sql partial "SET sift.agg_force = on" "$query") || bail "summary query failed"
	oracle=$(sql partial "SET sift.enable_agg = off; SET sift.enable_scan = off" "$query") || bail "heap query failed"
	check "$name matches the heap" test -n "$oracle" -a "$actual" = "$oracle"
}

partial_build() {
	local pred=$1 expected=$2 calls=$3 stats query
	stats=$(sql partial "DROP INDEX IF EXISTS facts_scope" "CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
		WITH (pairs = 'pairs(member, tenant) using pairs_pkey', dims = 'kind', measures = 'amount')
		WHERE $pred" \
		"SELECT granules, skipped, row_decodes, qual_calls FROM sift._test_f2_scope_build_stats()") || bail "build failed"
	diag "$pred: granules|skipped|decodes|qual_calls = $stats"
	check "$pred decodes $expected granules and calls ExecQual $calls times" test "$stats" = "128|$((128 - expected))|$expected|$calls"
	query="SELECT count(*), sum(amount) FROM facts f JOIN pairs p USING (member) WHERE $pred
		AND p.tenant = 1"
	check "$pred reads the stored summary" grep -q 'Scope Source: Stored summary' \
		<<<"$(sql partial "SET sift.agg_force = on" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) $query")"
	parity "$pred" "$query"
}

partial_build 'a IS NULL AND amount > 10' 128 8192
partial_build 'd IS NOT NULL' 2 0
partial_build 'score IS NOT NULL' 2 0
partial_build 'c IS NULL' 17 0
partial_build 'b IS NULL' 5 0
partial_build 'a IS NULL' 2 0

parity 'newest rows in the mixed granule' "SELECT id, day, amount FROM facts
	WHERE a IS NULL AND member IN (SELECT member FROM pairs WHERE tenant = 1) ORDER BY day DESC LIMIT 8"
sql partial "DELETE FROM facts WHERE id IN (0, 2688, 2690, 8128)" \
	"INSERT INTO facts (id, member, day, kind, amount, a) VALUES
		(8192, 1, date '2025-01-01', 1, 999, NULL), (8193, 1, date '2025-01-02', 1, 999, 1)" || bail "writes failed"
parity 'mixed, rejected and passing rows after writes' "SELECT count(*), sum(amount)
	FROM facts f JOIN pairs p USING (member) WHERE a IS NULL AND p.tenant = 1"
finish
