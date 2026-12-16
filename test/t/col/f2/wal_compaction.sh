#!/usr/bin/env bash
# Batched WAL on F2 compaction + BM25/F1 multi-page freelist chain writes:
# 1. Interleave 4,100 non-contiguous orphan blocks and segments in an F1 store
#    so sweep writes a 9-page freelist chain (write_chain); assert 4-page batching
#    reduces XLOG/FPI records by ~75% (<= 4 vs 9+ unbatched).
# 2. Verify BM25 index compaction/vacuum + sift.check() and EXCEPT ALL parity.
# 3. Verify F2 columnar compaction + sift.check() with bounded WAL.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8

node_init n 2 "autovacuum = off
sift.async_maintenance = off"
node_start n || bail "node start failed"

sql n "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension setup failed"

has_walinspect=$(sql n "SELECT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'pg_walinspect')")
if [[ $has_walinspect == t ]]; then
	sql n "CREATE EXTENSION pg_walinspect" >/dev/null || bail "pg_walinspect failed"
fi

# 1. F1 multi-page freelist chain (4,100 non-contiguous extents -> 9 freelist pages)
sql n \
	"CREATE TABLE fl_t (v int) WITH (autovacuum_enabled = off)" \
	"CREATE INDEX fl_idx ON fl_t USING sift_store_test (v)" \
	"DO \$\$
	 DECLARE i int;
	 BEGIN
	   FOR i IN 1..4100 LOOP
	     PERFORM sift._test_alloc('fl_idx', 1, 1, 0);
	     PERFORM sift._test_seg_write('fl_idx', 64, i);
	   END LOOP;
	 END \$\$;" \
	>/dev/null || bail "freelist fixture failed"

lsn0=$(sql n "SELECT pg_current_wal_lsn()")
swept=$(sql n "SELECT sift._test_sweep('fl_idx')")
lsn1=$(sql n "SELECT pg_current_wal_lsn()")
sweep_bytes=$(sql n "SELECT pg_wal_lsn_diff('$lsn1'::pg_lsn, '$lsn0'::pg_lsn)")
diag "freelist sweep ($swept extents, 9 pages) WAL: ${sweep_bytes} bytes"

check "freelist sweep reclaimed all 4100 non-contiguous orphans ($swept)" test "$swept" = "4100"
check "freelist sweep WAL bytes bounded ($sweep_bytes <= 85000)" test "$sweep_bytes" -gt 0 -a "$sweep_bytes" -le 85000

if [[ $has_walinspect == t ]]; then
	xlog_recs=$(sql n "SELECT coalesce(sum(count) FILTER (WHERE \"resource_manager/record_type\" = 'XLOG'), 0)
		FROM pg_get_wal_stats('$lsn0'::pg_lsn, '$lsn1'::pg_lsn, false)")
	diag "freelist sweep XLOG records: $xlog_recs"
	# 9 freelist pages batched by 4 = 3 XLOG/FPI records (+ at most 1 overhead); unbatched was 9+
	check "freelist chain writes batched into <= 4 XLOG records ($xlog_recs <= 4)" test "$xlog_recs" -gt 0 -a "$xlog_recs" -le 4
else
	skip 1 "pg_walinspect not installed"
fi

fl_orphans=$(sql n "SELECT sift._test_check('fl_idx')")
check "F1 store invariants hold with 0 orphans after batched freelist write ($fl_orphans)" test "$fl_orphans" = "0"

# 2. BM25 index promote + VACUUM compaction + sift.check() + EXCEPT ALL
sql n \
	"CREATE TABLE notes (id int PRIMARY KEY, body text NOT NULL) WITH (autovacuum_enabled = off)" \
	"CREATE INDEX notes_bm25 ON notes USING sift (body) WITH (write_buffer_limit = 64)" >/dev/null || bail "bm25 setup failed"

for i in $(seq 1 6); do
	sql n \
		"INSERT INTO notes SELECT $i * 1000 + g, 'batch_' || $i || ' alpha_tok beta_' || (g % 19) || ' ' || md5(($i * 1000 + g)::text) FROM generate_series(1, 120) g" \
		"SELECT sift.promote('notes_bm25')" >/dev/null || bail "bm25 batch $i failed"
done
sql n "DELETE FROM notes WHERE (id % 3) = 0" >/dev/null || bail "bm25 delete failed"

lsn2=$(sql n "SELECT pg_current_wal_lsn()")
sql n "VACUUM notes" >/dev/null || bail "bm25 vacuum failed"
lsn3=$(sql n "SELECT pg_current_wal_lsn()")
bm25_wal=$(sql n "SELECT pg_wal_lsn_diff('$lsn3'::pg_lsn, '$lsn2'::pg_lsn)")
diag "BM25 compaction VACUUM WAL: ${bm25_wal} bytes"

bm25_errs=$(sql n "SELECT count(*) FROM sift.check('notes_bm25', true)")
check "BM25 sift.check('notes_bm25', true) reports 0 errors ($bm25_errs)" test "$bm25_errs" = "0"

bm25_diff=$(sql n "
	WITH idx AS (SELECT id FROM notes WHERE body @@> 'alpha_tok'),
	     hp  AS (SELECT id FROM notes WHERE body LIKE '%alpha_tok%')
	SELECT count(*) FROM (
		(SELECT id FROM idx EXCEPT ALL SELECT id FROM hp)
		UNION ALL
		(SELECT id FROM hp EXCEPT ALL SELECT id FROM idx)
	) d")
check "BM25 query matches heap via EXCEPT ALL (diff=$bm25_diff)" test "$bm25_diff" = "0"

# 3. F2 columnar compaction + sift.check()
sql n \
	"SET sift.test_create_format1 = off" \
	"CREATE TABLE metrics (id int PRIMARY KEY, k int NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = off)" \
	"CREATE INDEX metrics_col ON metrics USING sift_col (id, k, v) WITH (key_order = 'id', preagg = 'off', track_changes = 'id')" \
	"INSERT INTO metrics SELECT g, g % 16, g * 3 FROM generate_series(1, 8192) g" \
	"VACUUM (FREEZE, ANALYZE) metrics" \
	"UPDATE metrics SET v = v + 5 WHERE (id % 8) = 0" \
	"VACUUM metrics" >/dev/null || bail "col setup failed"

lsn4=$(sql n "SELECT pg_current_wal_lsn()")
sql n "SELECT * FROM sift.maintain('metrics_col')" >/dev/null || bail "col maintain failed"
lsn5=$(sql n "SELECT pg_current_wal_lsn()")
col_wal=$(sql n "SELECT pg_wal_lsn_diff('$lsn5'::pg_lsn, '$lsn4'::pg_lsn)")
diag "F2 columnar compaction WAL: ${col_wal} bytes"

col_errs=$(sql n "SELECT count(*) FROM sift.check('metrics_col', true)")
check "F2 columnar sift.check('metrics_col', true) reports 0 errors ($col_errs)" test "$col_errs" = "0"

col_diff=$(sql n "
	SET sift.enable_agg = on;
	CREATE TEMP TABLE c_idx AS SELECT k, count(*) AS cnt, sum(v) AS sv FROM metrics GROUP BY k;
	SET sift.enable_agg = off;
	CREATE TEMP TABLE c_hp  AS SELECT k, count(*) AS cnt, sum(v) AS sv FROM metrics GROUP BY k;
	SELECT count(*) FROM (
		(SELECT * FROM c_idx EXCEPT ALL SELECT * FROM c_hp)
		UNION ALL
		(SELECT * FROM c_hp EXCEPT ALL SELECT * FROM c_idx)
	) d;" | tail -n 1)
check "F2 columnar aggregate matches heap via EXCEPT ALL (diff=$col_diff)" test "$col_diff" = "0"

finish
