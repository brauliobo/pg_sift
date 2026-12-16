#!/usr/bin/env bash
# Regression: bounded peak private allocations under fixed work_mem for wide-dim star-join Top-N pages.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6
node_init page_mem 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.enable_agg = on
max_parallel_workers_per_gather = 0
statement_timeout = '30s'
autovacuum = off"
node_start page_mem || bail "start failed"

# 2000 dim rows x 4KB wide text = ~8MB raw payload (exceeds 4MB work_mem if eagerly materialized in dim hash + Top-K heap)
sql page_mem "CREATE EXTENSION pg_sift" \
	"CREATE TABLE dims (id int NOT NULL, wide_doc text NOT NULL)" \
	"CREATE TABLE facts (id int NOT NULL, dim_id int NOT NULL, k0 bigint NOT NULL, payload text NOT NULL)" \
	"INSERT INTO dims SELECT g, 'doc_' || g || '_' || repeat('w', 4000) FROM generate_series(1, 2000) g" \
	"INSERT INTO facts
	 SELECT g,
	        1 + ((g * 7919) % 2000),
	        ((g * 2654435761::bigint) % 1000000),
	        'fact_' || g || '_' || repeat('f', 256)
	 FROM generate_series(1, 16384) g" \
	"CREATE INDEX facts_sift ON facts USING sift_col (dim_id, k0, id)" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"VACUUM (FREEZE, ANALYZE) dims" >/dev/null || bail "fixture setup failed"

parity() {
	local desc=$1 q=$2
	local diff
	diff=$(sql page_mem \
		"SET LOCAL work_mem = '4MB'; SET LOCAL sift.enable_agg = on; SET LOCAL sift.agg_force = on; SET LOCAL enable_seqscan = off; CREATE TEMP TABLE res_sift AS SELECT * FROM ($q) q" \
		"SET LOCAL work_mem = '4MB'; SET LOCAL sift.enable_agg = off; CREATE TEMP TABLE res_heap AS SELECT * FROM ($q) q" \
		"SELECT (SELECT count(*) FROM (TABLE res_sift EXCEPT ALL TABLE res_heap) a) + (SELECT count(*) FROM (TABLE res_heap EXCEPT ALL TABLE res_sift) b)" | tail -n 1)
	out="diff=[$diff]"
	check "$desc: bidirectional EXCEPT ALL parity" test "$diff" == "0"
}

q_mem="SELECT f.id, f.k0, f.payload, d.wide_doc FROM facts f JOIN dims d ON d.id = f.dim_id ORDER BY f.k0 DESC, f.id ASC LIMIT 20 OFFSET 200"

# Measure Sift Aggregate plan + backend memory contexts under fixed 4MB work_mem
plan_out=$(sql page_mem "SET work_mem = '4MB'" "SET sift.agg_force = on" "SET enable_seqscan = off" "EXPLAIN (ANALYZE, VERBOSE) $q_mem")
out="$plan_out"
check "wide-dim Top-N page uses Sift Ordered Scan under 4MB work_mem" grep -q "Sift Ordered Scan" <<<"$plan_out"

# Verify dim hash table did NOT spill to multiple passes (wide_doc kept as 8-byte row ref instead of 4KB text)
out="$plan_out"
check "wide-dim row ref avoids multi-pass dim spill under 4MB work_mem" test -z "$(grep -E 'Lookup Passes: [2-9]' <<<"$plan_out" || true)"

# Measure peak private memory inside backend via pg_backend_memory_contexts after executing the query
ctx_bytes=$(sql page_mem \
	"SET work_mem = '4MB'" \
	"SET sift.agg_force = on" \
	"SET enable_seqscan = off" \
	"SELECT count(*) FROM ($q_mem) t" \
	"SELECT coalesce(sum(total_bytes), 0) FROM pg_backend_memory_contexts WHERE name LIKE 'sift%'" | tail -n 1)
out="ctx_bytes=[$ctx_bytes]"
check "sift memory contexts stay bounded after wide-dim Top-N page (${ctx_bytes:-?} <= 4194304)" test -n "$ctx_bytes" -a "${ctx_bytes:-99999999}" -le 4194304

parity "wide-dim Top-N OFFSET 0 LIMIT 20" "SELECT f.id, f.k0, f.payload, d.wide_doc FROM facts f JOIN dims d ON d.id = f.dim_id ORDER BY f.k0 DESC, f.id ASC LIMIT 20 OFFSET 0"
parity "wide-dim Top-N OFFSET 200 LIMIT 20" "$q_mem"
parity "wide-dim Top-N OFFSET 500 LIMIT 20" "SELECT f.id, f.k0, f.payload, d.wide_doc FROM facts f JOIN dims d ON d.id = f.dim_id ORDER BY f.k0 DESC, f.id ASC LIMIT 20 OFFSET 500"

finish
