#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Regression test: concurrently retiring & recycling SIFT_PT_PART_TAIL pages
# across multiple partitions (flush + struct_q reclaim + SIFT_PT_PEND_DEL
# allocation in other partitions) while concurrent readers execute repeated
# SELECT scans using cached SiftPlanSnapshots (plan_tails) must never hit
# XX002 page-type mismatches or falsely quarantine the index.

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 6
node_init tailrec 2 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
statement_timeout = '15s'
max_connections = 40"
node_start tailrec || bail "start failed"
sql tailrec "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension setup failed"

sql tailrec <<'SQL' >/dev/null || bail "table setup failed"
CREATE TABLE items (
	id int PRIMARY KEY,
	k int NOT NULL,
	val int NOT NULL,
	payload text NOT NULL DEFAULT ''
) WITH (autovacuum_enabled = false);

CREATE INDEX items_col ON items USING sift_col (id, k, val, payload)
	WITH (key_order = 'k', track_changes = 'ctid', preagg = 'off');

-- 16 key-ordered partitions: (-inf, 100), [100, 200), ..., [1500, +inf).
SELECT sift._test_f2_split_many('items_col', 1, NULL, 15, 100);

INSERT INTO items (id, k, val, payload)
SELECT p * 100 + g, p * 100 + g, g, repeat('x', 40)
FROM generate_series(0, 15) p, generate_series(1, 30) g;

SELECT count(*) FROM (
	SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo)
	FROM sift._test_f2_partitions('items_col')
) s;
ANALYZE items;
SQL

rc_dir="$(dir tailrec)/wrc"
mkdir -p "$rc_dir"
pids=()

# Writer A: updates/inserts in partitions 0..7, flushes slabs (retiring old
# SIFT_PT_PART_TAIL pages to struct_q), and sweeps struct_q back into FSM.
(
	err_file="$rc_dir/wa.err"
	{
		for i in $(seq 1 12); do
			p=$((i % 8))
			id=$((p * 100 + (i % 25) + 1))
			echo "UPDATE items SET val = val + 1 WHERE id = ${id};"
			echo "INSERT INTO items (id, k, val, payload) VALUES ($((10000 + i)), $((p * 100 + 50)), ${i}, 'w');"
			echo "SELECT count(*) FROM (SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo) FROM sift._test_f2_partitions('items_col') WHERE has_slab) s;"
			echo "SELECT sift._test_f2_sweep('items_col');"
		done
	} | psql -XqAt -v ON_ERROR_STOP=1 -h "$(node_sock tailrec)" -p "$(port tailrec)" -U postgres -d "$(node_db tailrec)" >/dev/null 2>"$err_file"
	echo $? > "$rc_dir/wa.rc"
) &
pids+=($!)

# Writer B: deletes and updates in partitions 8..15 to allocate SIFT_PT_PEND_DEL
# pages from FSM (recycling the retired SIFT_PT_PART_TAIL blocks).
(
	err_file="$rc_dir/wb.err"
	{
		for i in $(seq 1 20); do
			p=$((8 + (i % 8)))
			id=$((p * 100 + (i % 25) + 1))
			echo "UPDATE items SET val = val + 2 WHERE id = ${id};"
			echo "DELETE FROM items WHERE id = $((p * 100 + 26 + (i % 4)));"
		done
	} | psql -XqAt -v ON_ERROR_STOP=1 -h "$(node_sock tailrec)" -p "$(port tailrec)" -U postgres -d "$(node_db tailrec)" >/dev/null 2>"$err_file"
	echo $? > "$rc_dir/wb.rc"
) &
pids+=($!)

# 4 persistent reader sessions hitting cached SiftPlanSnapshots (plan_tails).
for r in 0 1 2 3; do
	(
		err_file="$rc_dir/r${r}.err"
		{
			echo "SET enable_seqscan = off;"
			for i in $(seq 1 40); do
				echo "SELECT count(*), sum(val) FROM items;"
				echo "SELECT count(*) FROM items WHERE k >= $(((i % 16) * 100)) AND k < $((((i % 16) + 1) * 100));"
			done
		} | psql -XqAt -v ON_ERROR_STOP=1 -h "$(node_sock tailrec)" -p "$(port tailrec)" -U postgres -d "$(node_db tailrec)" >/dev/null 2>"$err_file"
		echo $? > "$rc_dir/r${r}.rc"
	) &
	pids+=($!)
done

failed=0
for pid in "${pids[@]}"; do
	wait "$pid" || failed=$((failed + 1))
done
for f in wa wb r0 r1 r2 r3; do
	rc=$(cat "$rc_dir/${f}.rc" 2>/dev/null || echo 1)
	if [[ $rc -ne 0 ]]; then
		failed=$((failed + 1))
		diag "worker $f failed (rc=$rc): $(head -n 3 "$rc_dir/${f}.err" 2>/dev/null)"
	fi
done
check "all concurrent tail-recycle writers and cached-plan readers succeeded" test "$failed" -eq 0

quar=$(sql tailrec "SELECT count(*) FROM sift._quarantine()") || bail "quarantine query failed"
check "sift._quarantine() is empty ($quar)" test "$quar" -eq 0

xx002=$(node_log tailrec | grep -c "XX002\|expected page type\|quarantin" || true)
check "server log has zero XX002 or quarantine errors ($xx002)" test "$xx002" -eq 0

sift_res=$(sql tailrec "SET enable_seqscan = off; SELECT count(*) || '|' || sum(val) FROM items") || bail "sift query failed"
heap_res=$(sql tailrec "SET enable_indexscan = off; SET enable_bitmapscan = off; SELECT count(*) || '|' || sum(val) FROM items") || bail "heap query failed"
check "sift_col count and sum match heap ($sift_res == $heap_res)" test "$sift_res" = "$heap_res"

check "sift.check reports zero errors" test "$(sql tailrec "SELECT count(*) FROM sift.check('items_col'::regclass, true)")" = 0

nparts=$(sql tailrec "SELECT count(*) FROM sift._test_f2_partitions('items_col')") || bail "partitions query failed"
check "index remained multi-partition ($nparts >= 16)" test "$nparts" -ge 16

finish
