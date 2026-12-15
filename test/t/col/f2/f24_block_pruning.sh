#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP requires Format 2 testing'; exit 0; fi

plan 10
node_init f24b 0 "autovacuum = off
max_parallel_workers = 0"
node_start f24b || bail "start failed"

sql f24b <<'SQL' || bail "fixture failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;

CREATE FUNCTION f24b_except_cnt(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	diff_ab bigint;
	diff_ba bigint;
BEGIN
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('CREATE TEMP TABLE _f24b_idx ON COMMIT DROP AS %s', q);

	PERFORM set_config('enable_seqscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('CREATE TEMP TABLE _f24b_heap ON COMMIT DROP AS %s', q);

	SELECT count(*) INTO diff_ab FROM (SELECT * FROM _f24b_idx EXCEPT ALL SELECT * FROM _f24b_heap) x;
	SELECT count(*) INTO diff_ba FROM (SELECT * FROM _f24b_heap EXCEPT ALL SELECT * FROM _f24b_idx) x;
	DROP TABLE _f24b_idx, _f24b_heap;
	RETURN diff_ab + diff_ba;
END $$;

-- 128+ date-clustered SoA blocks: 75,000 distinct (ts, cat) cells in a single part-grain preagg
CREATE TABLE facts_dated (
	id int PRIMARY KEY,
	ts date NOT NULL,
	cat int NOT NULL,
	val bigint NOT NULL
);

INSERT INTO facts_dated
SELECT
	i,
	DATE '2020-01-01' + (2 * ((i - 1) / 32)),
	(i - 1) % 32,
	((i::bigint * 1103515245 + 12345) % 1000000000)
FROM generate_series(1, 65536) i;

CREATE INDEX facts_dated_col ON facts_dated USING sift_col (id, ts, cat, val)
	WITH (key_order = 'id', preagg = 'off');

CREATE INDEX facts_dated_pa ON facts_dated USING sift_preagg (ts, cat) INCLUDE (val)
	WITH (granularity = 'part');

-- Second date-clustered part (total >= 140 SoA blocks across 2020..2031)
INSERT INTO facts_dated
SELECT
	65536 + i,
	DATE '2020-01-02' + (2 * ((i - 1) / 32)),
	(i - 1) % 32,
	(((65536 + i)::bigint * 1103515245 + 12345) % 1000000000)
FROM generate_series(1, 65536) i;

SELECT sift.maintain('facts_dated_col');
SELECT sift.maintain('facts_dated_pa');

VACUUM (FREEZE, ANALYZE) facts_dated;
SQL

check "facts_dated_col sift.check = 0" test "$(sql f24b "SELECT count(*) FROM sift.check('facts_dated_col')")" = 0
check "facts_dated_pa sift.check = 0" test "$(sql f24b "SELECT count(*) FROM sift.check('facts_dated_pa')")" = 0

soa_info=$(sql f24b "SELECT version, total_blocks, total_cells FROM sift._test_f2_preagg_soa_info('facts_dated_pa') ORDER BY total_blocks DESC LIMIT 1")
diag "facts_dated_pa SoA info: $soa_info"
IFS='|' read -r ver nblocks ncells <<<"$soa_info"
check "facts_dated_pa uses PAG2 v8" test "$ver" = 8
check "facts_dated_pa has >= 128 SoA blocks" test "$nblocks" -ge 128

# 1-block selective date predicate (1 day out of 2048 days -> falls inside 1 SoA block)
prune_out=$(sql f24b <<'SQL'
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = on;
SET sift.enable_agg = on;
SELECT sift._test_f2_preagg_soa_stats(true);
SELECT cat, count(*), sum(val) FROM facts_dated WHERE ts = DATE '2022-06-15' GROUP BY cat ORDER BY cat LIMIT 1;
SELECT blocks_read, blocks_pruned, stream_bytes_decoded FROM sift._test_f2_preagg_soa_stats(true);
SQL
)
diag "1-block predicate stats: $prune_out"
pstats=$(awk 'NR == 3' <<<"$prune_out")
IFS='|' read -r bread bpruned sbytes <<<"$pstats"
check "1-block date predicate reads <= 2 blocks (got $bread)" test "$bread" -ge 1 -a "$bread" -le 2
check "1-block date predicate prunes >= 126 blocks (got $bpruned)" test "$bpruned" -ge 126
check "1-block date predicate decoded stream bytes > 0" test "$sbytes" -gt 0

# Bidirectional EXCEPT ALL parity for point, narrow range, and empty-match predicates
check "point date predicate parity" test "$(sql f24b "SELECT f24b_except_cnt('SELECT cat, count(*) AS c, sum(val) AS sv FROM facts_dated WHERE ts = DATE ''2022-06-15'' GROUP BY cat')")" = 0
check "narrow range predicate parity" test "$(sql f24b "SELECT f24b_except_cnt('SELECT ts, count(*) AS c, sum(val) AS sv FROM facts_dated WHERE ts BETWEEN DATE ''2022-06-10'' AND DATE ''2022-06-20'' GROUP BY ts')")" = 0
check "out-of-range empty predicate parity" test "$(sql f24b "SELECT f24b_except_cnt('SELECT cat, count(*) AS c, sum(val) AS sv FROM facts_dated WHERE ts = DATE ''2099-01-01'' GROUP BY cat')")" = 0

node_stop f24b
