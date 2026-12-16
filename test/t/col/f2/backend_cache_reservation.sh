#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

# Shared admission cache reservations reconcile immediately after tx-end eviction,
# sift.backend_cache_kb reductions, and sift.max_server_memory_usage changes.

plan 7
node_init res 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
sift.test_create_format1 = off
sift.max_server_memory_usage = '16MB'
sift.backend_cache_kb = 4096"
node_start res || bail "start failed"
sql res "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

sql res <<'SQL' >/dev/null || bail "fixture failed"
CREATE TABLE ledger_data (
	id int NOT NULL,
	bucket date NOT NULL,
	grp int NOT NULL,
	tag text NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO ledger_data
SELECT i, date '2025-01-01' + (i % 16), i % 32, 'tag_' || (i % 512), i % 1000
FROM generate_series(1, 16000) i;
CREATE INDEX ledger_data_col ON ledger_data USING sift_col (id, bucket, grp, tag, val)
WITH (key_order = 'bucket, id', time_slice = '1 day');
ANALYZE ledger_data;
SQL

out=$(psql -XqAt -v ON_ERROR_STOP=1 -h "$(node_sock res)" -p "$(port res)" -U postgres -d "$(node_db res)" <<'SQL'
CREATE FUNCTION pg_temp.cache_res() RETURNS int8[]
AS '$libdir/pg_sift', 'sift_test_cache_reservation' LANGUAGE C;

SET enable_seqscan = off;
SELECT count(*), sum(val) FROM ledger_data WHERE tag <> '' \g /dev/null
SELECT grp, count(*), sum(val) FROM ledger_data GROUP BY grp \g /dev/null

SELECT 'warm', r[1], r[2], r[3] FROM pg_temp.cache_res() r;

-- 1) GUC budget reduction must reconcile shared reservation immediately.
SET sift.backend_cache_kb = 128;
SELECT 'guc_reduce', r[1], r[2], r[3] FROM pg_temp.cache_res() r;

-- 2) GUC reduction to 0 must evict and reconcile immediately.
SET sift.backend_cache_kb = 0;
SELECT 'guc_zero', r[1], r[2], r[3] FROM pg_temp.cache_res() r;

-- 3) Tx-end eviction: pin entries in a cursor, reduce budget inside tx, then commit.
SET sift.backend_cache_kb = 4096;
SELECT count(*), sum(val) FROM ledger_data WHERE tag <> '' \g /dev/null
SELECT 'rewarm', r[1], r[2], r[3] FROM pg_temp.cache_res() r;

BEGIN;
DECLARE c CURSOR FOR SELECT id, tag, val FROM ledger_data WHERE tag <> '';
FETCH 10 FROM c \g /dev/null
SET sift.backend_cache_kb = 64;
SELECT 'pinned_in_tx', r[1], r[2], r[3] FROM pg_temp.cache_res() r;
CLOSE c;
COMMIT;

SELECT 'post_commit', r[1], r[2], r[3] FROM pg_temp.cache_res() r;

-- 4) Disabling max_server_memory_usage releases local reservation immediately.
SET sift.backend_cache_kb = 4096;
SELECT count(*), sum(val) FROM ledger_data WHERE tag <> '' \g /dev/null
SELECT 'before_off', r[1], r[2], r[3] FROM pg_temp.cache_res() r;
SET sift.max_server_memory_usage = 0;
SELECT 'after_off', r[1], r[2], r[3] FROM pg_temp.cache_res() r;
SQL
) || bail "session failed"

IFS='|' read -r _ w_tot w_res w_srv < <(awk -F'|' '$1 == "warm" { print }' <<<"$out")
IFS='|' read -r _ g_tot g_res g_srv < <(awk -F'|' '$1 == "guc_reduce" { print }' <<<"$out")
IFS='|' read -r _ z_tot z_res z_srv < <(awk -F'|' '$1 == "guc_zero" { print }' <<<"$out")
IFS='|' read -r _ r_tot r_res r_srv < <(awk -F'|' '$1 == "rewarm" { print }' <<<"$out")
IFS='|' read -r _ p_tot p_res p_srv < <(awk -F'|' '$1 == "post_commit" { print }' <<<"$out")
IFS='|' read -r _ bo_tot bo_res bo_srv < <(awk -F'|' '$1 == "before_off" { print }' <<<"$out")
IFS='|' read -r _ ao_tot ao_res ao_srv < <(awk -F'|' '$1 == "after_off" { print }' <<<"$out")
diag "cache_reservation warm($w_tot,$w_res,$w_srv) guc_reduce($g_tot,$g_res,$g_srv) guc_zero($z_tot,$z_res,$z_srv) rewarm($r_tot,$r_res,$r_srv) post_commit($p_tot,$p_res,$p_srv) off($bo_res->$ao_res,$bo_srv->$ao_srv)"

check "warm cache reserves shared admission bytes (tot=$w_tot res=$w_res srv=$w_srv)" test "$w_res" -gt 65536 -a "$w_res" -eq "$w_tot" -a "$w_srv" -ge "$w_res"
check "GUC budget reduction reconciles reservation immediately (res $w_res -> $g_res, tot=$g_tot)" test "$g_res" -lt "$w_res" -a "$g_res" -eq "$g_tot"
check "GUC budget reduction immediately returns bytes to shared ledger (srv $w_srv -> $g_srv)" test "$g_srv" -lt "$w_srv"
check "GUC budget 0 reconciles reservation immediately (res=$z_res tot=$z_tot)" test "$z_res" -eq "$z_tot" -a "$z_res" -le "$g_res"
check "tx-end eviction reconciles reservation immediately after commit (res $r_res -> $p_res, tot=$p_tot)" test "$p_res" -lt "$r_res" -a "$p_res" -eq "$p_tot"
check "server ledger drops after tx-end eviction (srv $r_srv -> $p_srv)" test "$p_srv" -lt "$r_srv"
check "setting max_server_memory_usage=0 releases reservation immediately (res $bo_res -> $ao_res, srv $bo_srv -> $ao_srv)" test "$bo_res" -gt 0 -a "$ao_res" -eq 0 -a "$ao_srv" -eq 0

finish
