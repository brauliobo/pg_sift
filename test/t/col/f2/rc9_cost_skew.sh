#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP requires Format 2 testing'; exit 0; fi

plan 10
node_init skew 0 "autovacuum = off
sift.format_version = '2.4'"
node_start skew || bail "start failed"

sql skew <<'SQL' || bail "fixture failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE TABLE records (
	id int PRIMARY KEY,
	acct_id int NOT NULL,
	region_id int NOT NULL,
	zone_id int NOT NULL,
	bucket_id int NOT NULL,
	metric int NOT NULL,
	tag text NOT NULL
);

-- Hot key acct_id = 1 (70% of 10000 rows), cold keys 100..1599 (~2 rows each).
-- region_id (0..15) functionally determines zone_id (region_id % 4); bucket_id (0..15) is independent.
INSERT INTO records
SELECT
	i,
	CASE WHEN i <= 7000 THEN 1 ELSE 100 + ((i - 7001) % 1500) END,
	(i % 16),
	(i % 16) % 4,
	((i * 7 + 3) % 16),
	(i * 13) % 500,
	CASE WHEN i <= 6000 THEN 'hot' ELSE 'rare-' || (i % 500) END
FROM generate_series(1, 10000) i;

CREATE INDEX records_acct_btree ON records (acct_id);
CREATE INDEX records_col ON records USING sift_col (id, acct_id, region_id, zone_id, bucket_id, metric, tag)
	WITH (key_order = 'acct_id, region_id');
VACUUM (FREEZE, ANALYZE) records;

-- Two BM25 corpora for generic-plan selectivity comparison:
-- sparse_docs: short documents, high vocabulary diversity
-- dense_docs: long documents, low vocabulary diversity
CREATE TABLE sparse_docs (id int PRIMARY KEY, body text NOT NULL);
INSERT INTO sparse_docs
SELECT i, 'tok' || i || ' u' || (i * 3) || ' v' || (i * 5)
FROM generate_series(1, 1000) i;
CREATE INDEX sparse_docs_bm25 ON sparse_docs USING sift (body);

CREATE TABLE dense_docs (id int PRIMARY KEY, body text NOT NULL);
INSERT INTO dense_docs
SELECT i, repeat('alpha beta gamma delta epsilon zeta eta theta ', 12) || 'k' || (i % 10)
FROM generate_series(1, 1000) i;
CREATE INDEX dense_docs_bm25 ON dense_docs USING sift (body);
VACUUM (FREEZE, ANALYZE) sparse_docs, dense_docs;
SQL

plan_rows() {
	sql skew "EXPLAIN (FORMAT JSON) $1" | python3 -c "import json,sys; d=json.load(sys.stdin)[0]['Plan']; print(int(round(d['Plan Rows'])))"
}

plan_text() {
	sql skew "EXPLAIN (COSTS OFF) $1"
}

# 1. Hot key vs cold key selectivity (MCV + mergeable NDV)
hot_rows=$(plan_rows "SELECT * FROM records WHERE acct_id = 1")
cold_rows=$(plan_rows "SELECT * FROM records WHERE acct_id = 500")
diag "hot_rows=$hot_rows cold_rows=$cold_rows"
check "hot key estimated rows exceeds cold key by >10x" test "$hot_rows" -gt $((cold_rows * 10 + 100))

# 2. Narrow cold-key point lookup prefers B-tree while broad aggregation uses sift_col
narrow_plan=$(plan_text "SELECT id, metric FROM records WHERE acct_id = 500")
broad_plan=$(plan_text "SELECT region_id, sum(metric) FROM records WHERE acct_id = 1 GROUP BY region_id")
diag "narrow_plan=$narrow_plan"
diag "broad_plan=$broad_plan"
check "narrow cold-key lookup chooses B-tree" bash -c "grep -q 'records_acct_btree' <<<\"\$1\"" _ "$narrow_plan"
check "broad skewed aggregation chooses Sift aggregate" bash -c "grep -q 'Sift' <<<\"\$1\"" _ "$broad_plan"

# 3. Correlated predicates vs independent predicates (joint NDV stats)
corr_rows=$(sql skew "EXPLAIN (FORMAT JSON) SELECT * FROM records WHERE region_id = 2 AND zone_id = 2" | python3 -c "import json,sys; print(int(round(json.load(sys.stdin)[0]['Plan']['Plan Rows'])))")
indep_rows=$(sql skew "EXPLAIN (FORMAT JSON) SELECT * FROM records WHERE region_id = 2 AND bucket_id = 2" | python3 -c "import json,sys; print(int(round(json.load(sys.stdin)[0]['Plan']['Plan Rows'])))")
diag "corr_rows=$corr_rows indep_rows=$indep_rows"
check "correlated predicate estimate exceeds independent estimate" test "$corr_rows" -gt "$indep_rows"

# 4. Skewed text equality MCV parity
hot_tag_cnt=$(sql skew "SELECT count(*) FROM records WHERE tag = 'hot'")
check "skewed text equality exact count" test "$hot_tag_cnt" = "6000"

# 5. Multi-part compaction preserves merged NDV (disjoint keys across parts)
sql skew <<'SQL' || bail "append + merge failed"
INSERT INTO records
SELECT
	10000 + i,
	5000 + i,
	i % 16,
	(i % 16) % 4,
	(i * 5) % 16,
	i % 200,
	'batch2-' || i
FROM generate_series(1, 2000) i;
SELECT sift.promote('records_col');
SELECT sift.merge('records_col', true);
SQL

check_errs=$(sql skew "SELECT count(*) FROM sift.check('records_col', true)")
check "compacted Format 2.4 index passes sift.check" test "$check_errs" = "0"

# 6. Result parity vs heap after compaction
idx_sum=$(sql skew "SET enable_seqscan = off; SELECT sum(metric) FROM records WHERE acct_id = 1")
heap_sum=$(sql skew "SET enable_indexscan = off; SET enable_bitmapscan = off; SET sift.enable_agg = off; SELECT sum(metric) FROM records WHERE acct_id = 1")
check "hot-key aggregation parity vs heap" test "$idx_sum" = "$heap_sum"

idx_corr=$(sql skew "SET enable_seqscan = off; SELECT count(*), sum(metric) FROM records WHERE region_id = 2 AND zone_id = 2")
heap_corr=$(sql skew "SET enable_indexscan = off; SET enable_bitmapscan = off; SET sift.enable_agg = off; SELECT count(*), sum(metric) FROM records WHERE region_id = 2 AND zone_id = 2")
check "correlated predicate parity vs heap" test "$idx_corr" = "$heap_corr"

# 7. Generic BM25 parameterized plan uses corpus stats (dense > sparse cost/docs)
sparse_cost=$(sql skew "SET plan_cache_mode = force_generic_plan; PREPARE q_s(text) AS SELECT id FROM sparse_docs WHERE body @@> \$1; EXPLAIN (FORMAT JSON) EXECUTE q_s('tok1');" | python3 -c "import json,sys; print(json.load(sys.stdin)[0]['Plan']['Total Cost'])")
dense_cost=$(sql skew "SET plan_cache_mode = force_generic_plan; PREPARE q_d(text) AS SELECT id FROM dense_docs WHERE body @@> \$1; EXPLAIN (FORMAT JSON) EXECUTE q_d('alpha');" | python3 -c "import json,sys; print(json.load(sys.stdin)[0]['Plan']['Total Cost'])")
diag "sparse_cost=$sparse_cost dense_cost=$dense_cost"
check "generic BM25 plan prices dense corpus higher than sparse corpus" python3 -c "import sys; sys.exit(0 if float(sys.argv[1]) > float(sys.argv[2]) else 1)" "$dense_cost" "$sparse_cost"

# 8. Cold-key lookup parity vs heap
idx_cold=$(sql skew "SELECT count(*), coalesce(sum(metric),0) FROM records WHERE acct_id = 500")
heap_cold=$(sql skew "SET enable_indexscan = off; SET enable_bitmapscan = off; SET sift.enable_agg = off; SELECT count(*), coalesce(sum(metric),0) FROM records WHERE acct_id = 500")
check "cold-key lookup parity vs heap" test "$idx_cold" = "$heap_cold"

node_stop skew
