#!/usr/bin/env bash
# Regression: bounded JSONB payload fetches as qualifying rows scale, for single-table and wide-dim star-join Top-N.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init jsonb_pay 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.enable_agg = on
max_parallel_workers_per_gather = 0
statement_timeout = '30s'
autovacuum = off"
node_start jsonb_pay || bail "start failed"

sql jsonb_pay "CREATE EXTENSION pg_sift" \
	"CREATE TABLE dims (id int NOT NULL, grp int NOT NULL, meta jsonb NOT NULL)" \
	"CREATE TABLE facts (id int NOT NULL, grp int NOT NULL, dim_id int NOT NULL, k0 bigint NOT NULL, payload jsonb NOT NULL)" \
	"INSERT INTO dims
	 SELECT g, g % 8, jsonb_build_object('dim', g, 'blob', repeat('m', 1200))
	 FROM generate_series(1, 200) g" \
	"INSERT INTO dims
	 SELECT g, g % 8, jsonb_build_object('dim_dup', g, 'blob', repeat('n', 1200))
	 FROM generate_series(1, 20) g" \
	"INSERT INTO facts
	 SELECT g,
	        g % 16,
	        1 + (g % 210),
	        ((g * 2654435761::bigint) % 1000000),
	        jsonb_build_object('id', g, 'doc', repeat('p', 1200))
	 FROM generate_series(1, 16384) g" \
	"CREATE INDEX facts_sift ON facts USING sift_col (grp, dim_id, k0, id)" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"VACUUM (FREEZE, ANALYZE) dims" >/dev/null || bail "fixture setup failed"

parity() {
	local desc=$1 q=$2
	local diff
	diff=$(sql jsonb_pay \
		"SET LOCAL sift.enable_agg = on; SET LOCAL enable_seqscan = off; CREATE TEMP TABLE res_sift AS SELECT * FROM ($q) q" \
		"SET LOCAL sift.enable_agg = off; CREATE TEMP TABLE res_heap AS SELECT * FROM ($q) q" \
		"SELECT (SELECT count(*) FROM (TABLE res_sift EXCEPT ALL TABLE res_heap) a) + (SELECT count(*) FROM (TABLE res_heap EXCEPT ALL TABLE res_sift) b)" | tail -n 1)
	out="diff=[$diff]"
	check "$desc: bidirectional EXCEPT ALL parity" test "$diff" == "0"
}

hits_of() {
	local q=$1
	sql jsonb_pay "SET enable_seqscan = off" "SET sift.agg_force = on" "EXPLAIN (ANALYZE, BUFFERS) $q" | \
		awk '/Custom Scan/{f=1} f && /Buffers:/{for(i=1;i<=NF;i++) if($i~/^hit=/){sub("hit=","",$i); print $i; exit}}'
}

# 1. Single-table JSONB payload: scale qualifying rows 8x (grp < 2 -> ~2K vs grp < 16 -> 16K)
q_s1="SELECT id, k0, payload FROM facts WHERE grp < 2 ORDER BY k0 DESC, id ASC LIMIT 16 OFFSET 64"
q_s8="SELECT id, k0, payload FROM facts WHERE grp < 16 ORDER BY k0 DESC, id ASC LIMIT 16 OFFSET 64"
h_s1=$(hits_of "$q_s1")
h_s8=$(hits_of "$q_s8")
out="h_s1=[$h_s1] h_s8=[$h_s8]"
check "single-table JSONB payload hits stay bounded at 8x scale (${h_s1:-?} -> ${h_s8:-?})" test -n "$h_s1" -a -n "$h_s8" -a "${h_s8:-99999}" -le $(( h_s1 * 3 + 64 ))
parity "single-table JSONB payload grp < 2" "$q_s1"
parity "single-table JSONB payload grp < 16" "$q_s8"

# 2. Star-join wide JSONB dim row ref: scale qualifying rows 8x, with duplicate dim keys (multiplicity) and LEFT JOIN NULLs
q_j1="SELECT f.id, f.k0, f.payload, d.meta FROM facts f JOIN dims d ON d.id = f.dim_id WHERE f.grp < 2 ORDER BY f.k0 DESC, f.id ASC, d.meta::text ASC LIMIT 16 OFFSET 32"
q_j8="SELECT f.id, f.k0, f.payload, d.meta FROM facts f JOIN dims d ON d.id = f.dim_id WHERE f.grp < 16 ORDER BY f.k0 DESC, f.id ASC, d.meta::text ASC LIMIT 16 OFFSET 32"
# Output-only dim.meta (not in ORDER BY) uses wide dim row ref
q_r1="SELECT f.id, f.k0, f.payload, d.meta FROM facts f JOIN dims d ON d.id = f.dim_id WHERE f.grp < 2 ORDER BY f.k0 DESC, f.id ASC LIMIT 16 OFFSET 32"
q_r8="SELECT f.id, f.k0, f.payload, d.meta FROM facts f JOIN dims d ON d.id = f.dim_id WHERE f.grp < 16 ORDER BY f.k0 DESC, f.id ASC LIMIT 16 OFFSET 32"
h_r1=$(hits_of "$q_r1")
h_r8=$(hits_of "$q_r8")
out="h_r1=[$h_r1] h_r8=[$h_r8]"
check "star-join wide dim JSONB hits stay bounded at 8x scale (${h_r1:-?} -> ${h_r8:-?})" test -n "$h_r1" -a -n "$h_r8" -a "${h_r8:-99999}" -le $(( h_r1 * 3 + 128 ))
parity "star-join wide dim INNER JOIN with multiplicity (grp < 2)" "$q_r1"
parity "star-join wide dim INNER JOIN with multiplicity (grp < 16)" "$q_r8"
parity "star-join wide dim LEFT JOIN with unmatched NULLs" "SELECT f.id, f.k0, f.payload, d.meta FROM facts f LEFT JOIN dims d ON d.id = f.dim_id WHERE f.grp < 8 ORDER BY f.k0 DESC, f.id ASC LIMIT 24 OFFSET 48"
parity "star-join wide dim ORDER BY dim payload fallback" "$q_j1"

finish
