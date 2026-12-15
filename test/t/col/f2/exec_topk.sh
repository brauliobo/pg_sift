#!/usr/bin/env bash
# Fast CI gate: SIMD-filtered Top-K leading keys and deferred secondary keys/TIDs/payloads on a 65,536-row fixture.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 11
node_init topk 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.enable_agg = on
max_parallel_workers_per_gather = 0
statement_timeout = '30s'
autovacuum = off"
node_start topk || bail "start failed"

sql topk "CREATE EXTENSION pg_sift" \
	"CREATE TABLE facts (id int NOT NULL, grp int NOT NULL, k0 bigint, k1 int, score double precision, tag text COLLATE \"C\", payload text)" \
	"INSERT INTO facts
	 SELECT g,
	        g % 32,
	        CASE WHEN g % 17 = 0 THEN NULL ELSE ((g * 2654435761::bigint) % 50000) END,
	        CASE WHEN g % 13 = 0 THEN NULL ELSE ((g * 1103515245::bigint) % 1000)::int END,
	        CASE WHEN g % 19 = 0 THEN NULL WHEN g % 997 = 0 THEN 'NaN'::float8 ELSE (((g * 48271::bigint) % 100000) - 50000) / 10.0 END,
	        CASE WHEN g % 23 = 0 THEN NULL ELSE 'lbl_' || lpad(((g * 7919) % 256)::text, 4, '0') END,
	        'payload_' || g || '_' || repeat('x', 40)
	 FROM generate_series(1, 65536) g" \
	"CREATE INDEX facts_sift ON facts USING sift_col (grp, k0, k1, score, tag, id, payload)" \
	"VACUUM (FREEZE, ANALYZE) facts" >/dev/null || bail "fixture setup failed"

parity() {
	local desc=$1 q=$2
	local diff
	diff=$(sql topk \
		"SET LOCAL sift.enable_agg = on; SET LOCAL enable_seqscan = off; CREATE TEMP TABLE res_sift AS SELECT * FROM ($q) q" \
		"SET LOCAL sift.enable_agg = off; CREATE TEMP TABLE res_heap AS SELECT * FROM ($q) q" \
		"SELECT (SELECT count(*) FROM (TABLE res_sift EXCEPT ALL TABLE res_heap) a) + (SELECT count(*) FROM (TABLE res_heap EXCEPT ALL TABLE res_sift) b)" | tail -n 1)
	out="diff=[$diff]"
	check "$desc: bidirectional EXCEPT ALL parity" test "$diff" == "0"
}

plan_out=$(sql topk "SET enable_seqscan = off" "EXPLAIN (ANALYZE, VERBOSE) SELECT k0, k1, payload FROM facts ORDER BY k0 DESC NULLS LAST, k1 ASC NULLS FIRST LIMIT 16")
simd_pruned=$(printf '%s\n' "$plan_out" | sed -n 's/.*Top-N SIMD Pruned Rows: \([0-9][0-9]*\).*/\1/p' | head -n 1)
key_rows=$(printf '%s\n' "$plan_out" | sed -n 's/.*Key Rows: \([0-9][0-9]*\).*/\1/p' | head -n 1)
sec_rows=$(printf '%s\n' "$plan_out" | sed -n 's/.*Secondary Key Rows Decoded: \([0-9][0-9]*\).*/\1/p' | head -n 1)
out="simd_pruned=[$simd_pruned] key_rows=[$key_rows] sec_rows=[$sec_rows]"
check "multi-key Top-N uses Sift Top-N with SIMD threshold pruning" test -n "$simd_pruned" -a "${simd_pruned:-0}" -gt 10000
check "multi-key Top-N defers secondary key decodes (${sec_rows:-?} < ${key_rows:-?})" test -n "$sec_rows" -a -n "$key_rows" -a "${sec_rows:-999999}" -lt "${key_rows:-0}"

qual_plan=$(sql topk "SET enable_seqscan = off" "EXPLAIN (ANALYZE, VERBOSE) SELECT k0, k1, payload FROM facts WHERE k1 > 200 ORDER BY k0 DESC NULLS LAST, k1 ASC LIMIT 16")
qual_sec=$(printf '%s\n' "$qual_plan" | sed -n 's/.*Secondary Key Rows Decoded: \([0-9][0-9]*\).*/\1/p' | head -n 1)
qual_key=$(printf '%s\n' "$qual_plan" | sed -n 's/.*Key Rows: \([0-9][0-9]*\).*/\1/p' | head -n 1)
out="qual_sec=[$qual_sec] qual_key=[$qual_key]"$'\n'"$qual_plan"
check "filtered multi-key Top-N defers secondary key decodes" test -n "$qual_sec" -a -n "$qual_key" -a "${qual_sec:-999999}" -lt "${qual_key:-0}"

parity "single-key int8 DESC NULLS LAST" "SELECT k0, id, payload FROM facts ORDER BY k0 DESC NULLS LAST, id ASC LIMIT 24"
parity "multi-key int8 DESC + int4 ASC NULLS FIRST" "SELECT k0, k1, id, payload FROM facts ORDER BY k0 DESC NULLS LAST, k1 ASC NULLS FIRST, id ASC LIMIT 24 OFFSET 8"
parity "multi-key int8 ASC NULLS FIRST" "SELECT k0, k1, id, payload FROM facts ORDER BY k0 ASC NULLS FIRST, k1 DESC NULLS LAST, id ASC LIMIT 24"
parity "float8 DESC with NaN and NULLs" "SELECT score, id, payload FROM facts ORDER BY score DESC NULLS LAST, id ASC LIMIT 32"
parity "float8 ASC NULLS FIRST with NaN" "SELECT score, id, payload FROM facts ORDER BY score ASC NULLS FIRST, id ASC LIMIT 32"
parity "filtered Top-N with WHERE qual" "SELECT k0, k1, id, payload FROM facts WHERE grp IN (3, 7, 11) ORDER BY k0 DESC NULLS LAST, k1 ASC, id ASC LIMIT 20"
parity "Top-N WITH TIES" "SELECT k0, k1, payload FROM facts ORDER BY k0 DESC NULLS LAST FETCH FIRST 12 ROWS WITH TIES"
parity "text leading key Top-N (encoded sort keys)" "SELECT tag, k1, id, payload FROM facts ORDER BY tag COLLATE \"C\" DESC NULLS LAST, k1 ASC, id ASC LIMIT 20"

finish
