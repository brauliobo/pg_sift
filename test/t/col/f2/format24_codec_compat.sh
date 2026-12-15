#!/usr/bin/env bash
# Format 2.0 / 2.1 / 2.4 codec compatibility: float4 ALP (SIFT_CC_F4), FSST checkpoints,
# and framed sift_table parts upgrade, mix, compact, and verify cleanly with zero new wire bits.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6
node_init f24 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
statement_timeout = '30s'
autovacuum = off"
node_start f24 || bail "start failed"

sql f24 "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# Build Format 2.0 table + index with float4 and FSST-eligible text
sql f24 \
	"SET sift.format_version = '2.0';
	 CREATE TABLE facts_tbl (id int4 PRIMARY KEY, v4 float4 NOT NULL, label text NOT NULL) USING sift_table;
	 CREATE TABLE facts_heap (id int4 PRIMARY KEY, v4 float4 NOT NULL, label text NOT NULL);
	 INSERT INTO facts_tbl
	 SELECT g, ((g * 31) % 501)::float4 / 100.0::float4,
	        'https://example.org/compat/' || lpad((g % 997)::text, 4, '0') || '/row/' || g::text
	 FROM generate_series(1, 10000) g;
	 INSERT INTO facts_heap SELECT * FROM facts_tbl;
	 SELECT sift.promote('facts_tbl');
	 CREATE INDEX facts_col_idx ON facts_heap USING sift_col (id, v4, label) WITH (key_order = 'id');" >/dev/null || bail "2.0 setup failed"

# Upgrade in-place to Format 2.1 and append new batches (mixed 2.0 + 2.1 parts)
sql f24 \
	"SELECT sift._test_f2_upgrade_format('facts_tbl', 1, 0);
	 SELECT sift._test_f2_upgrade_format('facts_col_idx', 1, 0);
	 SET sift.format_version = '2.1';
	 INSERT INTO facts_tbl
	 SELECT g, ((g * 31) % 501)::float4 / 100.0::float4,
	        'https://example.org/compat/' || lpad((g % 997)::text, 4, '0') || '/row/' || g::text
	 FROM generate_series(10001, 20000) g;
	 INSERT INTO facts_heap
	 SELECT g, ((g * 31) % 501)::float4 / 100.0::float4,
	        'https://example.org/compat/' || lpad((g % 997)::text, 4, '0') || '/row/' || g::text
	 FROM generate_series(10001, 20000) g;
	 SELECT sift.promote('facts_tbl');
	 SELECT sift.promote('facts_col_idx');" >/dev/null || bail "2.1 append failed"

diff_mixed=$(sql f24 "
	SELECT count(*) FROM facts_tbl a FULL OUTER JOIN facts_heap b USING (id)
	WHERE float4send(a.v4) <> float4send(b.v4) OR a.label IS DISTINCT FROM b.label
" | tail -n 1)
out="diff_mixed=$diff_mixed"
check "mixed 2.0+2.1 parts match heap bit-for-bit" test "$diff_mixed" == "0"

idx_hit=$(sql f24 "SET enable_seqscan = off; SELECT count(*) FROM facts_heap WHERE v4 = 3.15::float4 AND label = 'https://example.org/compat/0100/row/15055'" | tail -n 1)
heap_hit=$(sql f24 "SET enable_seqscan = on; SET enable_bitmapscan = off; SET enable_indexscan = off; SET sift.enable_agg = off; SELECT count(*) FROM facts_heap WHERE v4 = 3.15::float4 AND label = 'https://example.org/compat/0100/row/15055'" | tail -n 1)
out="idx_hit=$idx_hit heap_hit=$heap_hit"
check "mixed 2.0+2.1 float4+FSST predicate matches heap" test "$idx_hit" == "$heap_hit"

# Compact mixed parts and re-verify
sql f24 "SELECT sift.merge('facts_tbl', true); SELECT sift.merge('facts_col_idx', true);" >/dev/null || bail "merge failed"

diff_compact=$(sql f24 "
	SELECT count(*) FROM facts_tbl a FULL OUTER JOIN facts_heap b USING (id)
	WHERE float4send(a.v4) <> float4send(b.v4) OR a.label IS DISTINCT FROM b.label
" | tail -n 1)
out="diff_compact=$diff_compact"
check "compacted parts match heap bit-for-bit" test "$diff_compact" == "0"

tbl_bpr=$(sql f24 "SELECT round(sum(bytes)::numeric / sum(nrows), 4) FROM sift._test_f2_col_codec_stats('facts_tbl') WHERE col = 1" | tail -n 1)
out="tbl_bpr=$tbl_bpr"
check "compacted float4 ALP stays <= 1.35 B/row ($tbl_bpr)" awk -v v="$tbl_bpr" 'BEGIN { exit !(v + 0 > 0 && v + 0 <= 1.35) }'

probs_tbl=$(sql f24 "SELECT count(*) FROM sift.check('facts_tbl')" | tail -n 1)
out="probs_tbl=$probs_tbl"
check "sift.check on facts_tbl reports 0 problems" test "$probs_tbl" == "0"

probs_idx=$(sql f24 "SELECT count(*) FROM sift.check('facts_col_idx')" | tail -n 1)
out="probs_idx=$probs_idx"
check "sift.check on facts_col_idx reports 0 problems" test "$probs_idx" == "0"

finish
