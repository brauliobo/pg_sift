#!/usr/bin/env bash
# Adaptive per-granule codec selection under regime drift: a multi-regime table whose
# distribution shifts across granules stays within <= 105% of per-regime single-regime
# oracle tables (no stale whole-part encoder pins).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
node_init drift 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
statement_timeout = '30s'
autovacuum = off"
node_start drift || bail "start failed"

sql drift "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# 6 granules (49,152 rows):
#   granules 0..1 (1..16384):     constant/RLE ints + noisy float8 (BSS)
#   granules 2..3 (16385..32768): wide random ints + decimal float8 (ALP)
#   granules 4..5 (32769..49152): constant/RLE ints + noisy float8 (BSS)
# First and last granules share the same regime (previously triggered whole-part pinning!).
sql drift \
	"CREATE TABLE facts_drift (id int4 NOT NULL, v_int int8 NOT NULL, v_f8 float8 NOT NULL)" \
	"INSERT INTO facts_drift
	 SELECT g,
	        CASE
	            WHEN g <= 16384 OR g > 32768 THEN (g / 512)::int8
	            ELSE ((g::int8 * 2654435761) & 4294967295)
	        END,
	        CASE
	            WHEN g <= 16384 OR g > 32768 THEN sin(g::float8 * 0.1234567) * 1000.0 + cos(g::float8 * 0.7654321)
	            ELSE ((g * 37) % 5000)::float8 / 100.0
	        END
	 FROM generate_series(1, 49152) g" \
	"CREATE INDEX facts_drift_idx ON facts_drift USING sift_col (id, v_int, v_f8) WITH (key_order = 'id')" \
	"CREATE TABLE oracle_r1 AS SELECT * FROM facts_drift WHERE id <= 16384" \
	"CREATE TABLE oracle_r2 AS SELECT * FROM facts_drift WHERE id > 16384 AND id <= 32768" \
	"CREATE TABLE oracle_r3 AS SELECT * FROM facts_drift WHERE id > 32768" \
	"CREATE INDEX oracle_r1_idx ON oracle_r1 USING sift_col (id, v_int, v_f8) WITH (key_order = 'id')" \
	"CREATE INDEX oracle_r2_idx ON oracle_r2 USING sift_col (id, v_int, v_f8) WITH (key_order = 'id')" \
	"CREATE INDEX oracle_r3_idx ON oracle_r3 USING sift_col (id, v_int, v_f8) WITH (key_order = 'id')" >/dev/null || bail "setup failed"

# Check float8 column (col 2) adapts per granule (must have both ALP and non-ALP encodings)
f8_encs=$(sql drift "SELECT count(DISTINCT enc) FROM sift._test_f2_col_codec_stats('facts_drift_idx') WHERE col = 2" | tail -n 1)
out="f8_encs=$f8_encs"
check "drifting float8 column picks distinct per-granule codecs" test "$f8_encs" -ge 2

drift_f8=$(sql drift "SELECT sum(bytes) FROM sift._test_f2_col_codec_stats('facts_drift_idx') WHERE col = 2" | tail -n 1)
oracle_f8=$(sql drift "
	SELECT (SELECT sum(bytes) FROM sift._test_f2_col_codec_stats('oracle_r1_idx') WHERE col = 2)
	     + (SELECT sum(bytes) FROM sift._test_f2_col_codec_stats('oracle_r2_idx') WHERE col = 2)
	     + (SELECT sum(bytes) FROM sift._test_f2_col_codec_stats('oracle_r3_idx') WHERE col = 2)
" | tail -n 1)
out="drift_f8=$drift_f8 oracle_f8=$oracle_f8"
check "drifting float8 bytes <= 105% of oracle ($drift_f8 vs $oracle_f8)" awk -v d="$drift_f8" -v o="$oracle_f8" 'BEGIN { exit !(d + 0 <= (o + 0) * 1.05) }'

drift_int=$(sql drift "SELECT sum(bytes) FROM sift._test_f2_col_codec_stats('facts_drift_idx') WHERE col = 1" | tail -n 1)
oracle_int=$(sql drift "
	SELECT (SELECT sum(bytes) FROM sift._test_f2_col_codec_stats('oracle_r1_idx') WHERE col = 1)
	     + (SELECT sum(bytes) FROM sift._test_f2_col_codec_stats('oracle_r2_idx') WHERE col = 1)
	     + (SELECT sum(bytes) FROM sift._test_f2_col_codec_stats('oracle_r3_idx') WHERE col = 1)
" | tail -n 1)
out="drift_int=$drift_int oracle_int=$oracle_int"
check "drifting int8 bytes <= 105% of oracle ($drift_int vs $oracle_int)" awk -v d="$drift_int" -v o="$oracle_int" 'BEGIN { exit !(d + 0 <= (o + 0) * 1.05) }'

# Query parity
idx_sum=$(sql drift "SET enable_seqscan = off; SELECT count(*), round(sum(v_f8)::numeric, 4) FROM facts_drift WHERE v_int > 1000" | tail -n 1)
heap_sum=$(sql drift "SET enable_seqscan = on; SET enable_bitmapscan = off; SET enable_indexscan = off; SET sift.enable_agg = off; SELECT count(*), round(sum(v_f8)::numeric, 4) FROM facts_drift WHERE v_int > 1000" | tail -n 1)
out="idx_sum=$idx_sum heap_sum=$heap_sum"
check "drifting index query parity with heap" test "$idx_sum" == "$heap_sum"

probs=$(sql drift "SELECT count(*) FROM sift.check('facts_drift_idx')" | tail -n 1)
out="probs=$probs"
check "sift.check reports 0 problems" test "$probs" == "0"

finish
