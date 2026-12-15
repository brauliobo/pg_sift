#!/usr/bin/env bash
# Native-precision float4 ALP compression: 0.00..5.00 hundredths compress to <= 1.35 B/row,
# 0.00..100.00 hundredths compress to <= 2.0 B/row, and decoded values match heap bit-for-bit.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7
node_init fp 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
statement_timeout = '30s'
autovacuum = off"
node_start fp || bail "start failed"

sql fp "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

sql fp \
	"CREATE TABLE facts_f4 (id int4 NOT NULL, v_small float4, v_wide float4, v_edge float4) USING sift_table" \
	"CREATE TABLE facts_heap (id int4 NOT NULL, v_small float4, v_wide float4, v_edge float4)" \
	"INSERT INTO facts_f4
	 SELECT g,
	        ((g * 37) % 501)::float4 / 100.0::float4,
	        ((g * 97) % 10001)::float4 / 100.0::float4,
	        CASE g % 200
	            WHEN 0 THEN 'NaN'::float4
	            WHEN 1 THEN '-0.0'::float4
	            WHEN 2 THEN 'Infinity'::float4
	            WHEN 3 THEN '-Infinity'::float4
	            WHEN 4 THEN NULL
	            ELSE ((g * 13) % 501)::float4 / 100.0::float4
	        END
	 FROM generate_series(1, 32768) g" \
	"INSERT INTO facts_heap SELECT * FROM facts_f4" \
	"SELECT sift.promote('facts_f4')" \
	"CREATE INDEX facts_col_idx ON facts_heap USING sift_col (id, v_small, v_wide, v_edge)" >/dev/null || bail "setup failed"

# Verify ALP encoding and bytes/row on sift_table (col 1 = v_small, col 2 = v_wide)
small_enc=$(sql fp "SELECT string_agg(enc, ',') FROM sift._test_f2_col_codec_stats('facts_f4') WHERE col = 1" | tail -n 1)
small_bpr=$(sql fp "SELECT round(sum(bytes)::numeric / sum(nrows), 4) FROM sift._test_f2_col_codec_stats('facts_f4') WHERE col = 1" | tail -n 1)
wide_bpr=$(sql fp "SELECT round(sum(bytes)::numeric / sum(nrows), 4) FROM sift._test_f2_col_codec_stats('facts_f4') WHERE col = 2" | tail -n 1)

out="small_enc=$small_enc small_bpr=$small_bpr"
check "float4 0..5 hundredths uses ALP" test "$small_enc" == "ALP"
check "float4 0..5 hundredths <= 1.35 B/row ($small_bpr)" awk -v v="$small_bpr" 'BEGIN { exit !(v + 0 > 0 && v + 0 <= 1.35) }'
out="wide_bpr=$wide_bpr"
check "float4 0..100 hundredths <= 2.0 B/row ($wide_bpr)" awk -v v="$wide_bpr" 'BEGIN { exit !(v + 0 > 0 && v + 0 <= 2.0) }'

# Also verify sift_col index uses ALP with <= 1.35 B/row on v_small
idx_bpr=$(sql fp "SELECT round(sum(bytes)::numeric / sum(nrows), 4) FROM sift._test_f2_col_codec_stats('facts_col_idx') WHERE col = 1" | tail -n 1)
out="idx_bpr=$idx_bpr"
check "sift_col float4 0..5 hundredths <= 1.35 B/row ($idx_bpr)" awk -v v="$idx_bpr" 'BEGIN { exit !(v + 0 > 0 && v + 0 <= 1.35) }'

# Exact binary parity (float4send) across all 32,768 rows including NaN, -0.0, +/-Inf, NULL
diff_cnt=$(sql fp "
	SELECT count(*) FROM facts_f4 a FULL OUTER JOIN facts_heap b USING (id)
	WHERE a.v_small IS DISTINCT FROM b.v_small
	   OR a.v_wide IS DISTINCT FROM b.v_wide
	   OR (a.v_edge IS NULL) <> (b.v_edge IS NULL)
	   OR (a.v_edge IS NOT NULL AND float4send(a.v_edge) <> float4send(b.v_edge))
" | tail -n 1)
out="diff_cnt=$diff_cnt"
check "sift_table float4 exact binary parity with heap" test "$diff_cnt" == "0"

# Predicate pushdown parity on sift_col index
idx_cnt=$(sql fp "SET enable_seqscan = off; SELECT count(*) FROM facts_heap WHERE v_small >= 2.50::float4 AND v_small <= 3.75::float4" | tail -n 1)
heap_cnt=$(sql fp "SET enable_seqscan = on; SET enable_bitmapscan = off; SET enable_indexscan = off; SET sift.enable_agg = off; SELECT count(*) FROM facts_heap WHERE v_small >= 2.50::float4 AND v_small <= 3.75::float4" | tail -n 1)
out="idx_cnt=$idx_cnt heap_cnt=$heap_cnt"
check "float4 ALP range predicate matches heap" test "$idx_cnt" == "$heap_cnt" -a "$idx_cnt" -gt 0

probs=$(sql fp "SELECT count(*) FROM sift.check('facts_col_idx')" | tail -n 1)
out="probs=$probs"
check "sift.check reports 0 problems" test "$probs" == "0"

finish
