#!/usr/bin/env bash
# Regression: bounded heap block visits via winner block batching and no double heap fetch on dirty-page projection winners.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init heap_pg 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.enable_agg = on
max_parallel_workers_per_gather = 0
statement_timeout = '30s'
autovacuum = off"
node_start heap_pg || bail "start failed"

# Insert 4096 rows where the top 64 winners by k0 DESC are interleaved across only a few heap blocks
sql heap_pg "CREATE EXTENSION pg_sift" \
	"CREATE TABLE items (id int NOT NULL, k0 int NOT NULL, k1 int NOT NULL, payload text NOT NULL) WITH (fillfactor = 70)" \
	"INSERT INTO items
	 SELECT g,
	        CASE WHEN g <= 640 AND (g % 10) = 0 THEN 1000000 - ((g / 10) % 8) * 1000 - (g / 80) ELSE g END,
	        g % 17,
	        'item_' || g || '_' || repeat('x', 80)
	 FROM generate_series(1, 4096) g" \
	"CREATE INDEX items_sift ON items USING sift_col (k0, k1, id)" \
	"VACUUM (FREEZE, ANALYZE) items" >/dev/null || bail "fixture setup failed"

parity() {
	local desc=$1 q=$2
	local diff
	diff=$(sql heap_pg \
		"SET LOCAL sift.enable_agg = on; SET LOCAL enable_seqscan = off; CREATE TEMP TABLE res_sift AS SELECT * FROM ($q) q" \
		"SET LOCAL sift.enable_agg = off; CREATE TEMP TABLE res_heap AS SELECT * FROM ($q) q" \
		"SELECT (SELECT count(*) FROM (TABLE res_sift EXCEPT ALL TABLE res_heap) a) + (SELECT count(*) FROM (TABLE res_heap EXCEPT ALL TABLE res_sift) b)" | tail -n 1)
	out="diff=[$diff]"
	check "$desc: bidirectional EXCEPT ALL parity" test "$diff" == "0"
}

# 1. Sift Top-N winner block batching: 64 interleaved winners on ~8 heap blocks (delta vs LIMIT 1 cancels index open/scan hits)
topn_1=$(sql heap_pg "SET enable_seqscan = off" \
	"EXPLAIN (ANALYZE, BUFFERS) SELECT id, k0, payload FROM items ORDER BY k0 DESC, id ASC LIMIT 1" | \
	awk '/Custom Scan \(Sift/{f=1} f && /Buffers:/{for(i=1;i<=NF;i++) if($i~/^hit=/){sub("hit=","",$i); print $i; exit}}')
topn_plan=$(sql heap_pg "SET enable_seqscan = off" \
	"EXPLAIN (ANALYZE, BUFFERS) SELECT id, k0, payload FROM items ORDER BY k0 DESC, id ASC LIMIT 64")
topn_64=$(printf '%s\n' "$topn_plan" | awk '/Custom Scan \(Sift Top-N\)/{f=1} f && /Buffers:/{for(i=1;i<=NF;i++) if($i~/^hit=/){sub("hit=","",$i); print $i; exit}}')
topn_delta=$(( ${topn_64:-999} - ${topn_1:-0} ))
out="topn_1=[$topn_1] topn_64=[$topn_64] delta=[$topn_delta]"$'\n'"$topn_plan"
check "Sift Top-N winner block batching bounds heap block visits (delta ${topn_delta} <= 20 for 64 winners)" test -n "$topn_1" -a -n "$topn_64" -a "$topn_delta" -le 20
parity "Sift Top-N 64 interleaved winners" "SELECT id, k0, payload FROM items ORDER BY k0 DESC, id ASC LIMIT 64"

# 2. Sift Ordered Scan row Top-N with OFFSET + winner block batching
agg_1=$(sql heap_pg "SET enable_seqscan = off" \
	"EXPLAIN (ANALYZE, BUFFERS) SELECT id, k0, payload, count(*) OVER () FROM items ORDER BY k0 DESC, id ASC LIMIT 1 OFFSET 16" | \
	awk '/Custom Scan \(Sift/{f=1} f && /Buffers:/{for(i=1;i<=NF;i++) if($i~/^hit=/){sub("hit=","",$i); print $i; exit}}')
agg_plan=$(sql heap_pg "SET enable_seqscan = off" \
	"EXPLAIN (ANALYZE, BUFFERS) SELECT id, k0, payload, count(*) OVER () FROM items ORDER BY k0 DESC, id ASC LIMIT 48 OFFSET 16")
agg_48=$(printf '%s\n' "$agg_plan" | awk '/Custom Scan \(Sift/{f=1} f && /Buffers:/{for(i=1;i<=NF;i++) if($i~/^hit=/){sub("hit=","",$i); print $i; exit}}')
agg_delta=$(( ${agg_48:-999} - ${agg_1:-0} ))
out="agg_1=[$agg_1] agg_48=[$agg_48] delta=[$agg_delta]"$'\n'"$agg_plan"
check "Sift Ordered Scan row Top-N winner batching bounds heap visits (delta ${agg_delta} <= 20 for 48 winners)" test -n "$agg_1" -a -n "$agg_48" -a "$agg_delta" -le 20
parity "Sift Ordered Scan row Top-N OFFSET 16 LIMIT 48" "SELECT id, k0, payload, count(*) OVER () FROM items ORDER BY k0 DESC, id ASC LIMIT 48 OFFSET 16"

# 3. Dirty-page projection winners: create sift_proj then HOT-update non-indexed payload without VACUUM so VM bits are cleared
sql heap_pg "CREATE INDEX items_proj ON items USING sift_proj (k0, id) INCLUDE (k1) WITH (base = 'items_sift')" \
	"ANALYZE items" \
	"UPDATE items SET payload = payload || '_d' WHERE k0 >= 990000" >/dev/null || bail "dirty update failed"

proj_1=$(sql heap_pg "SET enable_seqscan = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off" \
	"EXPLAIN (ANALYZE, BUFFERS) SELECT id, k0, k1, payload FROM items WHERE length(payload) > 10 ORDER BY k0 DESC, id DESC LIMIT 1" | \
	awk '/Custom Scan \(Sift Projection Scan\)/{f=1} f && /Buffers:/{for(i=1;i<=NF;i++) if($i~/^hit=/){sub("hit=","",$i); print $i; exit}}')
proj_plan=$(sql heap_pg "SET enable_seqscan = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off" \
	"EXPLAIN (ANALYZE, BUFFERS) SELECT id, k0, k1, payload FROM items WHERE length(payload) > 10 ORDER BY k0 DESC, id DESC LIMIT 24")
proj_24=$(printf '%s\n' "$proj_plan" | awk '/Custom Scan \(Sift Projection Scan\)/{f=1} f && /Buffers:/{for(i=1;i<=NF;i++) if($i~/^hit=/){sub("hit=","",$i); print $i; exit}}')
proj_delta=$(( ${proj_24:-999} - ${proj_1:-0} ))
out="proj_1=[$proj_1] proj_24=[$proj_24] delta=[$proj_delta]"$'\n'"$proj_plan"
check "dirty-page projection scan uses Ordered projection" grep -q "Source: Ordered projection" <<<"$proj_plan"
check "dirty-page projection winners avoid double heap fetch (delta ${proj_delta} <= 30 for 24 dirty winners)" test -n "$proj_1" -a -n "$proj_24" -a "$proj_delta" -le 30
parity "dirty-page projection scan with residual qual" "SELECT id, k0, k1, payload FROM items WHERE length(payload) > 10 ORDER BY k0 DESC, id DESC LIMIT 24"
parity "dirty-page projection scan without residual qual" "SELECT id, k0, k1, payload FROM items ORDER BY k0 DESC, id DESC LIMIT 24 OFFSET 8"

finish
