#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Concurrent backends cycling DISCARD ALL and sift.backend_cache_kb reductions
# under a shared sift.max_server_memory_usage cap maintain exact EXCEPT ALL parity.

plan 3
node_init cp 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
sift.test_create_format1 = off
sift.max_server_memory_usage = '8MB'
max_connections = 32"
node_start cp || bail "start failed"
sql cp "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"

sql cp <<'SQL' >/dev/null || bail "fixture failed"
CREATE TABLE parity_items (
	id int PRIMARY KEY,
	bucket date NOT NULL,
	grp int NOT NULL,
	tag text NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO parity_items
SELECT i, date '2025-01-01' + (i % 8), i % 16, 't_' || (i % 128), i % 313
FROM generate_series(1, 6000) i;
CREATE INDEX parity_items_col ON parity_items USING sift_col (id, bucket, grp, tag, val)
WITH (key_order = 'bucket, id', time_slice = '1 day');
DELETE FROM parity_items WHERE id % 19 = 0;
UPDATE parity_items SET val = val + 7 WHERE id % 23 = 0;
ANALYZE parity_items;

SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TABLE expected_agg AS
SELECT grp, count(*) AS n, sum(val) AS s FROM parity_items GROUP BY grp;
CREATE TABLE expected_filt AS
SELECT id, grp, tag, val FROM parity_items WHERE grp IN (1, 5, 9, 13) AND val > 100;
SQL

workers=6
iters=12
pids=()
rc_dir="$(dir cp)/wrc"
mkdir -p "$rc_dir"

for w in $(seq 0 $((workers - 1))); do
	(
		err_file="$rc_dir/w${w}.err"
		{
			for i in $(seq 1 "$iters"); do
				case $(((w + i) % 4)) in
					0) kb=0 ;;
					1) kb=64 ;;
					2) kb=256 ;;
					3) kb=2048 ;;
				esac
				cat <<SQL
SET enable_seqscan = off;
SET sift.backend_cache_kb = $kb;
DO \$\$
DECLARE
	diff_agg bigint;
	diff_filt bigint;
BEGIN
	SELECT count(*) INTO diff_agg FROM (
		(SELECT grp, count(*) AS n, sum(val) AS s FROM parity_items GROUP BY grp EXCEPT ALL TABLE expected_agg)
		UNION ALL
		(TABLE expected_agg EXCEPT ALL SELECT grp, count(*) AS n, sum(val) AS s FROM parity_items GROUP BY grp)
	) d;
	IF diff_agg <> 0 THEN
		RAISE EXCEPTION 'agg parity mismatch: %', diff_agg;
	END IF;
	SELECT count(*) INTO diff_filt FROM (
		(SELECT id, grp, tag, val FROM parity_items WHERE grp IN (1, 5, 9, 13) AND val > 100 EXCEPT ALL TABLE expected_filt)
		UNION ALL
		(TABLE expected_filt EXCEPT ALL SELECT id, grp, tag, val FROM parity_items WHERE grp IN (1, 5, 9, 13) AND val > 100)
	) d;
	IF diff_filt <> 0 THEN
		RAISE EXCEPTION 'filter parity mismatch: %', diff_filt;
	END IF;
END \$\$;
SQL
				if (((w + i) % 2 == 0)); then
					echo "DISCARD ALL;"
				fi
			done
		} | psql -XqAt -v ON_ERROR_STOP=1 -h "$(node_sock cp)" -p "$(port cp)" -U postgres -d "$(node_db cp)" >/dev/null 2>"$err_file"
		echo $? >"$rc_dir/w${w}.rc"
	) &
	pids+=($!)
done

failed=0
for pid in "${pids[@]}"; do
	wait "$pid" || failed=$((failed + 1))
done
for w in $(seq 0 $((workers - 1))); do
	rc=$(cat "$rc_dir/w${w}.rc" 2>/dev/null || echo 1)
	if [[ $rc -ne 0 ]]; then
		failed=$((failed + 1))
		diag "worker $w failed (rc=$rc): $(head -n 3 "$rc_dir/w${w}.err" 2>/dev/null)"
	fi
done

check "all $workers concurrent discard/budget workers kept exact EXCEPT ALL parity" test "$failed" -eq 0
check "sift.check reports zero errors" test "$(sql cp "SELECT count(*) FROM sift.check('parity_items_col'::regclass, true)")" -eq 0
bad_logs=$(node_log cp | grep -c "you don't own a lock\|ERROR:" || true)
check "server log has zero lock-ownership or query errors ($bad_logs)" test "$bad_logs" -eq 0

finish
