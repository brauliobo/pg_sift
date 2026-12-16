#!/usr/bin/env bash
# Fast CI gate: Best-first part/granule frontier for joined Top-K on a 65,536-row ascending fixture.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 15
node_init jtopk 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.enable_agg = on
max_parallel_workers_per_gather = 0
statement_timeout = '30s'
autovacuum = off"
node_start jtopk || bail "start failed"

sql jtopk "CREATE EXTENSION pg_sift" \
	"CREATE TABLE dims (dim_id int NOT NULL, slot int NOT NULL, label text NOT NULL)" \
	"INSERT INTO dims
	 SELECT d, s, 'dim_' || d || '_' || s
	 FROM generate_series(0, 63) d
	 CROSS JOIN generate_series(1, CASE WHEN d % 5 = 0 THEN 3 WHEN d % 3 = 0 THEN 2 ELSE 1 END) s
	 WHERE d % 7 <> 0" \
	"ANALYZE dims" \
	"CREATE TABLE facts (id int NOT NULL, event_date date, dim_id int NOT NULL, metric int NOT NULL, payload text NOT NULL)" \
	"INSERT INTO facts
	 SELECT g,
	        CASE WHEN g IN (10, 20, 30, 40, 50) THEN NULL ELSE DATE '2020-01-01' + (g / 16) END,
	        g % 64,
	        (g * 17) % 1000,
	        'p_' || g
	 FROM generate_series(1, 49152) g" \
	"CREATE INDEX facts_sift ON facts USING sift_col (event_date, dim_id, id, metric, payload)" \
	"INSERT INTO facts
	 SELECT g,
	        DATE '2020-01-01' + (g / 16),
	        g % 64,
	        (g * 17) % 1000,
	        'p_' || g
	 FROM generate_series(49153, 57344) g" \
	"INSERT INTO facts
	 SELECT g,
	        DATE '2020-01-01' + (g / 16),
	        g % 64,
	        (g * 17) % 1000,
	        'p_' || g
	 FROM generate_series(57345, 65536) g" \
	"DELETE FROM facts WHERE id >= 65520 OR (id % 31 = 0 AND id > 60000) OR (id <= 12 AND id % 2 = 0)" \
	"VACUUM ANALYZE facts" \
	"CREATE TABLE facts_mp (id int NOT NULL, grp int NOT NULL, seq_num bigint, dim_id int NOT NULL, payload text NOT NULL)" \
	"CREATE INDEX facts_mp_sift ON facts_mp USING sift_col (grp, seq_num, dim_id, id, payload)" \
	"INSERT INTO facts_mp SELECT g, 1, CASE WHEN g IN (1, 2, 3, 4, 5, 6) THEN NULL ELSE g::bigint END, g % 64, 'm_' || g FROM generate_series(1, 16384) g" \
	"INSERT INTO facts_mp SELECT g, 1, g::bigint, g % 64, 'm_' || g FROM generate_series(16385, 32768) g" \
	"INSERT INTO facts_mp SELECT g, 1, g::bigint, g % 64, 'm_' || g FROM generate_series(32769, 49152) g" \
	"INSERT INTO facts_mp SELECT g, 1, g::bigint, g % 64, 'm_' || g FROM generate_series(49153, 65536) g" \
	"DELETE FROM facts_mp WHERE id >= 65520" \
	"ANALYZE facts_mp" >/dev/null || bail "fixture setup failed"

parity() {
	local desc=$1 q=$2
	local diff
	diff=$(sql jtopk \
		"SET LOCAL sift.enable_agg = on; SET LOCAL enable_seqscan = off; CREATE TEMP TABLE res_sift AS SELECT * FROM ($q) q" \
		"SET LOCAL sift.enable_agg = off; CREATE TEMP TABLE res_heap AS SELECT * FROM ($q) q" \
		"SELECT (SELECT count(*) FROM (TABLE res_sift EXCEPT ALL TABLE res_heap) a) + (SELECT count(*) FROM (TABLE res_heap EXCEPT ALL TABLE res_sift) b)" | tail -n 1)
	out="diff=[$diff]"
	check "$desc: bidirectional EXCEPT ALL parity" test "$diff" == "0"
}

grans_of() {
	local plan_out=$1
	printf '%s\n' "$plan_out" | sed -n 's/.*Granules: \([0-9][0-9]*\) scanned.*/\1/p' | head -n 1
}

pruned_of() {
	local plan_out=$1
	printf '%s\n' "$plan_out" | sed -n 's/.*Granules:.* \([0-9][0-9]*\) pruned by zone map.*/\1/p' | head -n 1
}

desc_plan=$(sql jtopk "SET enable_seqscan = off" \
	"EXPLAIN (ANALYZE, VERBOSE) SELECT f.event_date, f.id, d.label FROM facts f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.event_date DESC NULLS LAST, f.id ASC LIMIT 20")
desc_scanned=$(grans_of "$desc_plan")
desc_pruned=$(pruned_of "$desc_plan")
out="desc_scanned=[$desc_scanned] desc_pruned=[$desc_pruned]"$'\n'"$desc_plan"
check "joined DESC NULLS LAST LIMIT 20 scans <= 2 granules (was 8)" \
	test -n "$desc_scanned" -a "${desc_scanned:-999}" -le 2
check "joined DESC NULLS LAST LIMIT 20 prunes >= 6 granules by zone map" \
	test -n "$desc_pruned" -a "${desc_pruned:-0}" -ge 6

asc_plan=$(sql jtopk "SET enable_seqscan = off" \
	"EXPLAIN (ANALYZE, VERBOSE) SELECT f.event_date, f.id, d.label FROM facts f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.event_date ASC NULLS LAST, f.id ASC LIMIT 20")
asc_scanned=$(grans_of "$asc_plan")
asc_pruned=$(pruned_of "$asc_plan")
out="asc_scanned=[$asc_scanned] asc_pruned=[$asc_pruned]"$'\n'"$asc_plan"
check "joined ASC NULLS LAST LIMIT 20 scans <= 2 granules" \
	test -n "$asc_scanned" -a "${asc_scanned:-999}" -le 2

nf_plan=$(sql jtopk "SET enable_seqscan = off" \
	"EXPLAIN (ANALYZE, VERBOSE) SELECT f.event_date, f.id, d.label FROM facts f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.event_date DESC NULLS FIRST, f.id ASC LIMIT 20")
nf_scanned=$(grans_of "$nf_plan")
out="nf_scanned=[$nf_scanned]"$'\n'"$nf_plan"
check "joined DESC NULLS FIRST LIMIT 20 visits NULL granule + newest prefix (<= 3 granules)" \
	test -n "$nf_scanned" -a "${nf_scanned:-999}" -le 3

mp_desc_plan=$(sql jtopk "SET enable_seqscan = off" \
	"EXPLAIN (ANALYZE, VERBOSE) SELECT f.seq_num, f.id, d.label FROM facts_mp f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.seq_num DESC NULLS LAST, f.id ASC LIMIT 20")
mp_desc_scanned=$(grans_of "$mp_desc_plan")
mp_desc_pruned=$(pruned_of "$mp_desc_plan")
out="mp_desc_scanned=[$mp_desc_scanned] mp_desc_pruned=[$mp_desc_pruned]"$'\n'"$mp_desc_plan"
check "multi-part non-lead-key DESC NULLS LAST LIMIT 20 scans <= 2 granules" \
	test -n "$mp_desc_scanned" -a "${mp_desc_scanned:-999}" -le 2
check "multi-part non-lead-key DESC NULLS LAST LIMIT 20 prunes >= 6 granules" \
	test -n "$mp_desc_pruned" -a "${mp_desc_pruned:-0}" -ge 6

mp_nf_plan=$(sql jtopk "SET enable_seqscan = off" \
	"EXPLAIN (ANALYZE, VERBOSE) SELECT f.seq_num, f.id, d.label FROM facts_mp f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.seq_num DESC NULLS FIRST, f.id ASC LIMIT 5")
mp_nf_scanned=$(grans_of "$mp_nf_plan")
out="mp_nf_scanned=[$mp_nf_scanned]"$'\n'"$mp_nf_plan"
check "multi-part DESC NULLS FIRST LIMIT 5 filled by NULLs stops without scanning non-NULL parts (<= 2 granules)" \
	test -n "$mp_nf_scanned" -a "${mp_nf_scanned:-999}" -le 2

parity "joined DESC NULLS LAST LIMIT 20 with deletes and duplicate dim matches" \
	"SELECT f.event_date, f.id, d.label, d.slot FROM facts f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.event_date DESC NULLS LAST, f.id ASC, d.slot ASC LIMIT 20"
parity "joined DESC NULLS FIRST LIMIT 20 with NULLs, deletes, duplicate dims" \
	"SELECT f.event_date, f.id, d.label, d.slot FROM facts f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.event_date DESC NULLS FIRST, f.id ASC, d.slot ASC LIMIT 20"
parity "joined ASC NULLS FIRST LIMIT 20" \
	"SELECT f.event_date, f.id, d.label, d.slot FROM facts f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.event_date ASC NULLS FIRST, f.id ASC, d.slot ASC LIMIT 20"
parity "joined ASC NULLS LAST LIMIT 20" \
	"SELECT f.event_date, f.id, d.label, d.slot FROM facts f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.event_date ASC NULLS LAST, f.id ASC, d.slot ASC LIMIT 20"
parity "joined DESC NULLS LAST WITH TIES" \
	"SELECT f.event_date, f.id, d.label, d.slot FROM facts f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.event_date DESC NULLS LAST FETCH FIRST 20 ROWS WITH TIES"
parity "joined DESC NULLS LAST LIMIT 20 OFFSET 15" \
	"SELECT f.event_date, f.id, d.label, d.slot FROM facts f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.event_date DESC NULLS LAST, f.id ASC, d.slot ASC LIMIT 20 OFFSET 15"
parity "multi-part non-lead-key DESC NULLS LAST LIMIT 20" \
	"SELECT f.seq_num, f.id, d.label, d.slot FROM facts_mp f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.seq_num DESC NULLS LAST, f.id ASC, d.slot ASC LIMIT 20"
parity "multi-part non-lead-key DESC NULLS FIRST LIMIT 5" \
	"SELECT f.seq_num, f.id, d.label, d.slot FROM facts_mp f JOIN dims d ON d.dim_id = f.dim_id ORDER BY f.seq_num DESC NULLS FIRST, f.id ASC, d.slot ASC LIMIT 5"

finish
