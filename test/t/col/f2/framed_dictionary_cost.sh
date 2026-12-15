#!/usr/bin/env bash
# Framed string layout eligibility for Zstd dictionary training:
# framed cold blocks in sift_table cannot consume part-level Zstd dicts, so 0 unused
# Zstd dicts are trained or stored on sift_table parts while data parity holds.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
node_init fdc 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
statement_timeout = '30s'
autovacuum = off"
node_start fdc || bail "start failed"

sql fdc "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# 16,384 rows (2 granules) of long repetitive text (~120 bytes avg: above FSST avg cap of 64,
# above SIFT_CODEC_ZSTD_MIN_BYTES, highly compressible with Zstd dicts).
sql fdc \
	"CREATE TABLE facts_framed (id int4 NOT NULL, body text NOT NULL) USING sift_table" \
	"CREATE TABLE facts_heap (id int4 NOT NULL, body text NOT NULL)" \
	"INSERT INTO facts_framed
	 SELECT g,
	        'event_type=metric_sample region=zone_' || (g % 16) ||
	        ' host=node-' || lpad((g % 64)::text, 3, '0') ||
	        ' status=ok_completed payload_seq=' || g::text ||
	        ' checksum=' || md5(g::text)
	 FROM generate_series(1, 16384) g" \
	"INSERT INTO facts_heap SELECT * FROM facts_framed" \
	"SELECT sift.promote('facts_framed')" \
	"VACUUM facts_framed" \
	"CREATE INDEX facts_unframed_idx ON facts_heap USING sift_col (id, body)" >/dev/null || bail "setup failed"

zcnt=$(sql fdc "SELECT sift._test_f2_zstd_dict_count('facts_framed')" | tail -n 1)
out="zcnt=$zcnt"
check "framed sift_table stores 0 unused Zstd dicts" test "$zcnt" == "0"

# Also check compacted L2 sift_table
sql fdc "SELECT sift.merge('facts_framed', true)" >/dev/null || bail "merge failed"
zcnt_after=$(sql fdc "SELECT sift._test_f2_zstd_dict_count('facts_framed')" | tail -n 1)
out="zcnt_after=$zcnt_after"
check "framed sift_table after compaction still has 0 unused Zstd dicts" test "$zcnt_after" == "0"

# Exact row parity with heap
diff_cnt=$(sql fdc "
	SELECT count(*) FROM facts_framed a FULL OUTER JOIN facts_heap b USING (id)
	WHERE a.body IS DISTINCT FROM b.body
" | tail -n 1)
out="diff_cnt=$diff_cnt"
check "framed sift_table matches heap exactly" test "$diff_cnt" == "0"

probs_tbl=$(sql fdc "SELECT count(*) FROM sift.check('facts_framed')" | tail -n 1)
out="probs_tbl=$probs_tbl"
check "sift.check on framed sift_table reports 0 problems" test "$probs_tbl" == "0"

probs_idx=$(sql fdc "SELECT count(*) FROM sift.check('facts_unframed_idx')" | tail -n 1)
out="probs_idx=$probs_idx"
check "sift.check on unframed sift_col reports 0 problems" test "$probs_idx" == "0"

finish
