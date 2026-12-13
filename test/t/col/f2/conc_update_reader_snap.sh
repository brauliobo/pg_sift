#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Concurrent single-row UPDATEs on a tracked F2 sift_col table under a
# long-lived reader snapshot and a small sift.shared_cache_kb must complete
# quickly with exact answers and zero LWLock hangs or lock-ownership warnings.

plan 7
node_init upd 2 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.shared_cache_kb = '128kB'
statement_timeout = '15s'
max_connections = 40"
node_start upd || bail "start failed"
sql upd "CREATE EXTENSION pg_sift" >/dev/null || bail "extension setup failed"

sql upd <<'SQL' >/dev/null || bail "table setup failed"
CREATE TABLE items (
	id int PRIMARY KEY,
	grp int NOT NULL,
	val int NOT NULL,
	payload text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO items
SELECT g, g % 16, g, repeat(md5(g::text), 32)
FROM generate_series(1, 2000) g;
CREATE INDEX items_col ON items USING sift_col (id, grp, val, payload);
ANALYZE items;
SQL

sum_before=$(sql upd "SELECT sum(val) FROM items") || bail "initial sum failed"

# Hold a long-lived REPEATABLE READ snapshot while concurrent updaters run.
coproc READER {
	exec psql -XqAt -v ON_ERROR_STOP=1 -h "$(node_sock upd)" -p "$(port upd)" -U postgres -d "$(node_db upd)"
}
reader_pid=$READER_PID
exec {r_in}>&"${READER[1]}"
exec {r_out}<&"${READER[0]}"
cat >&"$r_in" <<'SQL'
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET enable_seqscan = off;
SELECT 'snap_open', count(*), sum(val) FROM items;
SQL
IFS='|' read -r tag snap_cnt snap_sum <&"$r_out"
[[ $tag == snap_open ]] || bail "reader failed to open snapshot ($tag)"
check "reader snapshot sees initial rows" test "$snap_cnt" = 2000 -a "$snap_sum" = "$sum_before"

# Launch 8 concurrent sessions doing single-row UPDATEs on disjoint rows + reads.
workers=8
iters=25
pids=()
rc_dir="$(dir upd)/wrc"
mkdir -p "$rc_dir"
for w in $(seq 0 $((workers - 1))); do
	(
		err_file="$rc_dir/w${w}.err"
		{
			echo "SET enable_seqscan = off;"
			for i in $(seq 1 "$iters"); do
				id=$((w * 100 + i))
				echo "UPDATE items SET val = val + 1, payload = repeat(md5('${w}_${i}_' || val::text), 8) WHERE id = ${id};"
				echo "SELECT count(*) FROM items WHERE grp = $((i % 16));"
			done
		} | psql -XqAt -v ON_ERROR_STOP=1 -h "$(node_sock upd)" -p "$(port upd)" -U postgres -d "$(node_db upd)" >/dev/null 2>"$err_file"
		echo $? > "$rc_dir/w${w}.rc"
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
check "all $workers concurrent single-row UPDATE sessions completed" test "$failed" -eq 0

# Reader still sees its consistent snapshot before COMMIT.
cat >&"$r_in" <<'SQL'
SELECT 'snap_end', count(*), sum(val) FROM items;
COMMIT;
\q
SQL
IFS='|' read -r tag2 snap_cnt2 snap_sum2 <&"$r_out"
exec {r_in}>&-
exec {r_out}<&-
wait "$reader_pid" || bail "reader failed to exit"
check "long-lived reader snapshot stayed consistent" test "$tag2" = snap_end -a "$snap_cnt2" = 2000 -a "$snap_sum2" = "$sum_before"

expected_sum=$((sum_before + workers * iters))
actual_sum=$(sql upd "SET enable_seqscan = off; SELECT sum(val) FROM items") || bail "final sum failed"
heap_sum=$(sql upd "SET enable_indexscan = off; SET enable_bitmapscan = off; SELECT sum(val) FROM items") || bail "heap sum failed"
check "post-update sift_col sum matches heap and expected ($actual_sum == $heap_sum == $expected_sum)" \
	test "$actual_sum" = "$expected_sum" -a "$heap_sum" = "$expected_sum"

check "sift.check reports zero errors" test "$(sql upd "SELECT count(*) FROM sift.check('items_col'::regclass, true)")" = 0

bad_locks=$(node_log upd | grep -c "you don't own a lock\|statement timeout" || true)
check "server log has zero lock-ownership warnings or statement timeouts" test "$bad_locks" -eq 0

shm_caches=$(sql upd "SELECT count(*) FROM sift.shared_memory() WHERE name IN ('sift_shm_block_cache', 'sift_col_dict_ring', 'sift_col_leaf_stats', 'manifest', 'col_dict', 'col_leaf')") || bail "shared_memory query failed"
check "no SHM cache pools are active even when sift.shared_cache_kb > 0 ($shm_caches)" test "$shm_caches" -eq 0

finish
