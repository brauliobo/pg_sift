#!/usr/bin/env bash
# Regression: Scope Top-N OFFSET late enrichment, parameterized OFFSET, and bounded continuation beyond the 64-row ring.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 19
node_init scope_off 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.enable_agg = on
max_parallel_workers_per_gather = 0
statement_timeout = '30s'
autovacuum = off"
node_start scope_off || bail "start failed"

sql scope_off "CREATE EXTENSION pg_sift" \
	"CREATE TABLE pairs (scope_id int NOT NULL, entity_id int NOT NULL, PRIMARY KEY (entity_id, scope_id))" \
	"CREATE TABLE dims (id int PRIMARY KEY, label text NOT NULL, detail text NOT NULL)" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, dim_id int NOT NULL, ts timestamptz NOT NULL, val int NOT NULL, payload text NOT NULL)" \
	"INSERT INTO pairs SELECT 1, g FROM generate_series(1, 8) g" \
	"INSERT INTO pairs SELECT 2, g FROM generate_series(9, 16) g" \
	"INSERT INTO dims SELECT g, 'dim_' || g, 'detail_' || g || '_' || repeat('d', 40) FROM generate_series(1, 20) g" \
	"INSERT INTO facts
	 SELECT g,
	        1 + (g % 8),
	        1 + (g % 20),
	        CASE
	          WHEN g BETWEEN 231 AND 242 THEN timestamptz '2025-06-01 00:00:00+00' + interval '235 hours'
	          ELSE timestamptz '2025-06-01 00:00:00+00' + (g || ' hours')::interval
	        END,
	        (g * 17) % 100,
	        'payload_' || g || '_' || repeat('p', 48)
	 FROM generate_series(1, 300) g" \
	"CREATE INDEX facts_sift ON facts USING sift_col (entity_id, ts, id, dim_id, val)" \
	"CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, ts) WITH (pairs = 'pairs(entity_id, scope_id)', measures = 'val', topk = 64)" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"VACUUM (FREEZE, ANALYZE) pairs" \
	"VACUUM (FREEZE, ANALYZE) dims" >/dev/null || bail "fixture setup failed"

parity() {
	local desc=$1 q=$2
	local diff
	diff=$(sql scope_off \
		"SET LOCAL sift.enable_agg = on; SET LOCAL sift.agg_force = on; CREATE TEMP TABLE res_sift AS SELECT * FROM ($q) q" \
		"SET LOCAL sift.enable_agg = off; CREATE TEMP TABLE res_heap AS SELECT * FROM ($q) q" \
		"SELECT (SELECT count(*) FROM (TABLE res_sift EXCEPT ALL TABLE res_heap) a) + (SELECT count(*) FROM (TABLE res_heap EXCEPT ALL TABLE res_sift) b)" | tail -n 1)
	out="diff=[$diff]"
	check "$desc: bidirectional EXCEPT ALL parity" test "$diff" == "0"
}

check_plan() {
	local desc=$1 q=$2 max_fetches=$3
	local plan src fetches
	plan=$(sql scope_off "SET sift.agg_force = on" "EXPLAIN (ANALYZE) $q")
	src=$(printf '%s\n' "$plan" | sed -n 's/.*Scope Source: \(.*\)/\1/p' | head -n 1)
	fetches=$(printf '%s\n' "$plan" | sed -n 's/.*Heap Fetches: \([0-9][0-9]*\).*/\1/p' | head -n 1)
	out="src=[$src] fetches=[$fetches] max=[$max_fetches]"$'\n'"$plan"
	check "$desc: Stored Top-N with <= $max_fetches heap fetches" test "$src" = "Stored Top-N" -a -n "$fetches" -a "${fetches:-9999}" -le "$max_fetches"
}

for off in 0 48 64 128; do
	q="SELECT f.id, f.ts, f.payload, d.label FROM facts f JOIN pairs p ON p.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim_id WHERE p.scope_id = 1 ORDER BY f.ts DESC, f.id DESC LIMIT 16 OFFSET $off"
	check_plan "LEFT JOIN offset $off" "$q" 16
	parity "LEFT JOIN offset $off" "$q"
done

# Ring-boundary tie check crossing rank 64 (g=231..242 share identical ts)
q_tie="SELECT f.id, f.ts, f.payload, d.detail FROM facts f JOIN pairs p ON p.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim_id WHERE p.scope_id = 1 ORDER BY f.ts DESC, f.id ASC LIMIT 16 OFFSET 56"
check_plan "ring-boundary ties LEFT JOIN offset 56" "$q_tie" 16
parity "ring-boundary ties LEFT JOIN offset 56" "$q_tie"

# Prepared statement with parameterized LIMIT and OFFSET across 0, 48, 64, 128 and out-of-bounds fallback
prep_out=$(sql scope_off \
	"SET sift.agg_force = on" \
	"SET plan_cache_mode = force_generic_plan" \
	"PREPARE p_topk(bigint, bigint) AS SELECT f.id, f.ts, f.payload, d.label FROM facts f JOIN pairs p ON p.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim_id WHERE p.scope_id = 1 ORDER BY f.ts DESC, f.id DESC LIMIT \$1 OFFSET \$2" \
	"EXPLAIN (ANALYZE) EXECUTE p_topk(16, 0)" \
	"EXPLAIN (ANALYZE) EXECUTE p_topk(16, 48)" \
	"EXPLAIN (ANALYZE) EXECUTE p_topk(16, 64)" \
	"EXPLAIN (ANALYZE) EXECUTE p_topk(16, 128)" \
	"EXPLAIN (ANALYZE) EXECUTE p_topk(16, 1200)")

for idx in 1 2 3 4; do
	src=$(printf '%s\n' "$prep_out" | sed -n 's/.*Scope Source: \(.*\)/\1/p' | sed -n "${idx}p")
	fetches=$(printf '%s\n' "$prep_out" | sed -n 's/.*Heap Fetches: \([0-9][0-9]*\).*/\1/p' | sed -n "${idx}p")
	out="idx=$idx src=[$src] fetches=[$fetches]"
	check "prepared generic plan #$idx uses Stored Top-N with <= 16 heap fetches" test "$src" = "Stored Top-N" -a -n "$fetches" -a "${fetches:-9999}" -le 16
done

fb_src=$(printf '%s\n' "$prep_out" | sed -n 's/.*Scope Source: \(.*\)/\1/p' | sed -n '5p')
out="fb_src=[$fb_src]"
check "prepared out-of-bounds OFFSET 1200 falls back to Join" test "$fb_src" = "Join"

for off in 0 48 64 128; do
	diff=$(sql scope_off \
		"SET plan_cache_mode = force_generic_plan" \
		"PREPARE p_chk(bigint, bigint) AS SELECT f.id, f.ts, f.payload, d.label FROM facts f JOIN pairs p ON p.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim_id WHERE p.scope_id = 1 ORDER BY f.ts DESC, f.id DESC LIMIT \$1 OFFSET \$2" \
		"SET LOCAL sift.enable_agg = on; SET LOCAL sift.agg_force = on; CREATE TEMP TABLE r_s AS EXECUTE p_chk(16, $off)" \
		"SET LOCAL sift.enable_agg = off; CREATE TEMP TABLE r_h AS EXECUTE p_chk(16, $off)" \
		"SELECT (SELECT count(*) FROM (TABLE r_s EXCEPT ALL TABLE r_h) a) + (SELECT count(*) FROM (TABLE r_h EXCEPT ALL TABLE r_s) b)" | tail -n 1)
	out="off=$off diff=[$diff]"
	check "prepared generic plan offset $off: bidirectional EXCEPT ALL parity" test "$diff" == "0"
done

finish
