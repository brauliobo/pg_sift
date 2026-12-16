#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Part pins and plan snapshots release cleanly across runtime errors, aborted
# cursor transactions, and query cancellations; DISCARD ALL tears down all
# empty containers afterward and leakcheck passes cleanly.

plan 6
node_init pin 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
sift.test_create_format1 = off"
node_start pin || bail "start failed"
sql pin "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"

sql pin <<'SQL' >/dev/null || bail "fixture failed"
CREATE TABLE pin_items (
	id int NOT NULL,
	bucket date NOT NULL,
	grp int NOT NULL,
	tag text NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO pin_items
SELECT i, date '2025-01-01' + (i % 8), i % 16, 'k_' || (i % 128), i % 500
FROM generate_series(1, 8000) i;
CREATE INDEX pin_items_col ON pin_items USING sift_col (id, bucket, grp, tag, val)
WITH (key_order = 'bucket, id', time_slice = '1 day');
ANALYZE pin_items;
SQL

# 1) Runtime errors mid-scan and aborted cursor transactions in one backend.
out=$(psql -XqAt -h "$(node_sock pin)" -p "$(port pin)" -U postgres -d "$(node_db pin)" <<'SQL' 2>/dev/null
SET enable_seqscan = off;
SET sift.backend_cache_kb = 4096;

-- Trigger mid-scan division-by-zero errors across several scans.
SELECT 1 / CASE WHEN id = 400 THEN 0 ELSE 1 END FROM pin_items WHERE tag <> '';
SELECT 1 / CASE WHEN id = 1200 THEN 0 ELSE 1 END FROM pin_items WHERE grp = 4;
SELECT 1 / CASE WHEN id = 2500 THEN 0 ELSE 1 END FROM pin_items WHERE bucket >= date '2025-01-02';

-- Open cursors that pin parts and snapshots, then abort.
BEGIN;
DECLARE c1 CURSOR FOR SELECT id, tag, val FROM pin_items WHERE tag <> '';
FETCH 25 FROM c1 \g /dev/null
ROLLBACK;

BEGIN;
DECLARE c2 CURSOR FOR SELECT grp, sum(val) FROM pin_items GROUP BY grp;
FETCH 2 FROM c2 \g /dev/null
ROLLBACK;

DISCARD ALL;

SELECT 'after_err_abort',
	count(*) FILTER (WHERE name = 'sift cache f2 table part pins' AND level = 4),
	count(*) FILTER (WHERE name = 'sift cache f2 table part pins by relation'),
	count(*) FILTER (WHERE name = 'sift cache plan snapshots' AND level = 4)
FROM pg_backend_memory_contexts;
SQL
) || bail "error/abort session failed"

IFS='|' read -r _ e_pin e_rel e_plan < <(awk -F'|' '$1 == "after_err_abort" { print }' <<<"$out")
check "errors and cursor rollbacks leave zero pinned part-pin containers ($e_pin, $e_rel)" test "$e_pin" -eq 0 -a "$e_rel" -eq 0
check "errors and cursor rollbacks leave zero pinned plan-snapshot containers ($e_plan)" test "$e_plan" -eq 0

# 2) Cancel a live sift_col scan via pg_cancel_backend, then verify clean teardown.
coproc VICTIM {
	exec psql -XqAt -h "$(node_sock pin)" -p "$(port pin)" -U postgres -d "$(node_db pin)" 2>"$(dir pin)/cancel.err"
}
v_pid=$VICTIM_PID
exec {v_in}>&"${VICTIM[1]}"
exec {v_out}<&"${VICTIM[0]}"

cat >&"$v_in" <<'SQL'
SELECT 'pid', pg_backend_pid();
SET enable_seqscan = off;
SET sift.backend_cache_kb = 4096;
SELECT count(*) FROM pin_items WHERE tag <> '' AND pg_sleep(0.002) IS NOT NULL;
SELECT 'post_cancel_ok';
SQL
IFS='|' read -r tag be_pid <&"$v_out"
[[ $tag == pid ]] || bail "victim did not report pid ($tag)"

wait_for "[[ \$(sql pin \"SELECT count(*) FROM pg_stat_activity WHERE pid = $be_pid AND state = 'active' AND query LIKE '%pin_items%'\") -eq 1 ]]" 15 || bail "victim query not active"
sql pin "SELECT pg_cancel_backend($be_pid)" >/dev/null || bail "cancel failed"

IFS='|' read -r pc_tag <&"$v_out"
check "canceled backend recovered and stayed usable ($pc_tag)" test "$pc_tag" = post_cancel_ok
check "server reported query cancellation" grep -q "canceling statement due to user request" "$(dir pin)/cancel.err"

cat >&"$v_in" <<'SQL'
DISCARD ALL;
SELECT 'after_cancel',
	count(*) FILTER (WHERE name = 'sift cache f2 table part pins' AND level = 4),
	count(*) FILTER (WHERE name = 'sift cache plan snapshots' AND level = 4)
FROM pg_backend_memory_contexts;
\q
SQL
IFS='|' read -r _ c_pin c_plan <&"$v_out"
exec {v_in}>&-
exec {v_out}<&-
wait "$v_pid" || bail "victim exit failed"

check "canceled scan left zero leaked pins after DISCARD ALL (pin=$c_pin plan=$c_plan)" test "$c_pin" -eq 0 -a "$c_plan" -eq 0

# 3) Exact parity check after all error/abort/cancel cycles.
parity=$(sql pin <<'SQL'
SET enable_seqscan = off;
CREATE TEMP TABLE via_sift AS SELECT grp, count(*) AS n, sum(val) AS s FROM pin_items GROUP BY grp;
SET enable_seqscan = on;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE via_heap AS SELECT grp, count(*) AS n, sum(val) AS s FROM pin_items GROUP BY grp;
SELECT count(*) FROM ((TABLE via_sift EXCEPT ALL TABLE via_heap) UNION ALL (TABLE via_heap EXCEPT ALL TABLE via_sift)) d;
SQL
) || bail "parity check failed"
check "post-cleanup query matches heap with exact EXCEPT ALL parity ($parity)" test "$parity" -eq 0

finish
