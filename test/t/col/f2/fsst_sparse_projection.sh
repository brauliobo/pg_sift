#!/usr/bin/env bash
# Sparse FSST checkpoint-local decoding: an isolated filter or projection probe into an
# 8,192-row FSST granule decodes at most 256 length entries (1 checkpoint frame).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
node_init fsst 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
statement_timeout = '30s'
autovacuum = off"
node_start fsst || bail "start failed"

sql fsst "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# 16,384 rows (2 full 8,192-row granules) of high-cardinality hex strings (ideal for FSST)
# plus one isolated needle with unique length so the length filter yields 1 candidate row.
sql fsst \
	"CREATE TABLE facts_fsst (id int4 NOT NULL, payload text NOT NULL)" \
	"INSERT INTO facts_fsst
	 SELECT g,
	        CASE WHEN g = 5000 THEN 'deadbeefcafe00001111222233334444'
	             ELSE substr(md5(g::text), 1, 16)
	        END
	 FROM generate_series(1, 16384) g" \
	"CREATE INDEX facts_fsst_idx ON facts_fsst USING sift_col (id, payload) WITH (key_order = 'id')" >/dev/null || bail "setup failed"

enc=$(sql fsst "SELECT string_agg(enc, ',') FROM sift._test_f2_col_codec_stats('facts_fsst_idx') WHERE col = 1" | tail -n 1)
out="enc=$enc"
check "payload column uses FSST encoding" grep -q "STR_FSST" <<<"$enc"

# Isolated filter probe on the unique needle (unique coded length -> 1 candidate row in 1 checkpoint)
probe_out=$(sql fsst "
	SET enable_seqscan = off;
	SELECT sift._test_f2_fsst_len_decoded(true);
	SELECT count(*) FROM facts_fsst WHERE payload = 'deadbeefcafe00001111222233334444';
	SELECT sift._test_f2_fsst_len_decoded(false);
")
hit_cnt=$(sed -n '2p' <<<"$probe_out")
len_dec=$(sed -n '3p' <<<"$probe_out")
out="hit_cnt=$hit_cnt len_dec=$len_dec"
check "isolated FSST filter returns exact match" test "$hit_cnt" == "1"
check "isolated FSST filter decodes <= 256 length entries ($len_dec)" test "$len_dec" -gt 0 -a "$len_dec" -le 256

# Isolated projection probe by key (1 row projected from an 8,192-row FSST granule)
proj_out=$(sql fsst "
	SET enable_seqscan = off;
	SELECT sift._test_f2_fsst_len_decoded(true);
	SELECT payload FROM facts_fsst WHERE id = 5000;
	SELECT sift._test_f2_fsst_len_decoded(false);
")
proj_val=$(sed -n '2p' <<<"$proj_out")
proj_dec=$(sed -n '3p' <<<"$proj_out")
out="proj_val=$proj_val proj_dec=$proj_dec"
check "isolated FSST projection returns exact value" test "$proj_val" == "deadbeefcafe00001111222233334444"
check "isolated FSST projection decodes <= 256 length entries ($proj_dec)" test "$proj_dec" -le 256

finish
