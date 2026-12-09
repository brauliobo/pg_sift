#!/usr/bin/env bash
# Parallel reads of a streaming standby with hot_standby_feedback off while the primary writes and runs its maintenance: a scope aggregate, a projection scan and a scan of the deletion
# vectors of a Format 2 sift_col index, and a scan of a sift_table whose sealed parts carry column deltas. The writers keep every answer the same (they move amounts between rows of one
# key and delete and insert the same rows again), and VACUUM, the maintenance of the table and a forced merge remove what the standby's snapshots still see. A read of the standby
# either gives the answer or is cancelled for a conflict with recovery: no other error, no crash; once the primary stops, the standby answers as the primary does and its check is clean.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
ROUNDS=$(knob SIFT_HSF_ROUNDS 30 10)
plan 8

p=hsfp
s=hsfs
F2="SET sift.test_create_format1 = off"
node_init "$p" 4 "wal_level = replica
max_wal_senders = 4
autovacuum = off
sift.async_maintenance = off"
node_start "$p" || bail "primary start failed"
sql "$p" "CREATE EXTENSION pg_sift" "$F2" \
	"CREATE TABLE pr (dim_a_id int, group_id int, PRIMARY KEY (dim_a_id, group_id))" \
	"INSERT INTO pr SELECT m, 1 + m % 4 FROM generate_series(0, 99) m" \
	"CREATE INDEX pr_j ON pr USING sift_col (dim_a_id, group_id) WITH (track_changes = 'ctid')" \
	"CREATE TABLE f (id int PRIMARY KEY, dim_a_id int, n int, v int)" \
	"INSERT INTO f SELECT i, i % 100, i % 13, i % 50 FROM generate_series(1, 20000) i" \
	"CREATE INDEX f_col ON f USING sift_col (id, dim_a_id, n, v) WITH (scope = 'group_id: dim_a_id -> pr(dim_a_id, group_id)', key_order = 'id')" \
	"CREATE INDEX f_by_v ON f USING sift_proj (v, id) WITH (base = 'f_col')" \
	"CREATE TABLE t (id int PRIMARY KEY, n int, v int) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO t SELECT i, i % 13, i % 50 FROM generate_series(1, 20000) i" \
	"SELECT busy FROM sift.table_maintain('t')" "VACUUM (FREEZE, ANALYZE) f, pr, t" >/dev/null || bail "setup failed"
node_clone "$p" "$s" 5 "hot_standby_feedback = off
max_standby_streaming_delay = 50ms
max_worker_processes = 8
max_parallel_workers = 4"
node_start "$s" || bail "standby start failed"
sql "$p" "CHECKPOINT" >/dev/null
check "the standby caught up" catchup "$p" "$s"

PAR=("SET parallel_setup_cost = 0" "SET parallel_tuple_cost = 0" "SET min_parallel_table_scan_size = 0" "SET min_parallel_index_scan_size = 0"
	"SET max_parallel_workers_per_gather = 2")
# the reads: the settings of each (S) and its statement (Q)
declare -A S=([scope]="SET sift.agg_force = on" [proj]="SET enable_seqscan = off" [delvec]="SET enable_seqscan = off" [delta]="SET sift.enable_agg = on")
declare -A Q=(
	[scope]="SELECT count(*) || '/' || sum(f.n) FROM f JOIN pr ON pr.dim_a_id = f.dim_a_id WHERE pr.group_id = 2"
	[proj]="SELECT md5(string_agg(id::text, ',' ORDER BY v, id)) FROM (SELECT id, v FROM f WHERE v BETWEEN 10 AND 11 ORDER BY v, id LIMIT 40) q"
	[delvec]="SELECT count(*) || '/' || sum(n) FROM f WHERE dim_a_id < 50"
	[delta]="SELECT count(*) || '/' || sum(n) || '/' || sum(v) FROM t"
)
# ask NODE NAME: the answer of the read NAME with workers, or its error
ask() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(node_sock "$1")" -p "$(port "$1")" -U postgres -d postgres \
		"${PAR[@]/#/--command=}" -c "${S[$2]}" -c "${Q[$2]}" 2>&1
}
declare -A WANT
for k in "${!Q[@]}"; do WANT[$k]=$(ask "$p" "$k"); done
out=$(for k in "${!Q[@]}"; do echo "$k=${WANT[$k]} standby=$(ask "$s" "$k")"; done)
check "the standby answers as the primary before the writes" test -z "$(for k in "${!Q[@]}"; do [[ $(ask "$s" "$k") == "${WANT[$k]}" && ${WANT[$k]} != *ERROR* ]] || echo "$k"; done)"
out=$(sql "$s" "${S[scope]}" "${PAR[@]}" "EXPLAIN (COSTS OFF) ${Q[scope]}")
check "the scope read of the standby is a Sift scope node" grep -q 'Custom Scan (Sift Scope' <<<"$out"

# a repeatable read transaction of the standby holds its snapshot across the writes: its next read answers what it saw, or the transaction is cancelled for the conflict
sess_open "$s" rr
sess_say rr "BEGIN ISOLATION LEVEL REPEATABLE READ; ${S[scope]}; ${Q[scope]}; \\echo held"
wait_for "grep -q '^held$' '$(dir "$s")/rr.out'" 30 || bail "the standby snapshot was not taken"
D=$(dir "$p")
writer() { # amounts move between rows of one key; rows are deleted and inserted again; the maintenance removes what the standby still reads
	local r a
	for r in $(seq 1 100000); do
		[[ -f $D/stop ]] && return
		a=$((r % 97 + 1))
		sql "$p" "$F2" "BEGIN" \
			"UPDATE f SET n = n + 1 WHERE id = $((a * 100 + r % 100))" "UPDATE f SET n = n - 1 WHERE id = $((a * 100 + 100 + r % 100))" \
			"WITH d AS (DELETE FROM f WHERE id % 97 = $((r % 97)) AND id % 7 = 0 RETURNING *) INSERT INTO f SELECT * FROM d" \
			"UPDATE t SET n = n + 1 WHERE id = $((a * 100 + r % 100))" "UPDATE t SET n = n - 1 WHERE id = $((a * 100 + 100 + r % 100))" \
			"WITH d AS (DELETE FROM t WHERE id % 97 = $((r % 97)) AND id % 11 = 0 RETURNING *) INSERT INTO t SELECT * FROM d" "COMMIT" >/dev/null || return 1
		((r % 4)) || sql "$p" "$F2" "VACUUM f, t" >/dev/null || return 1
		((r % 7)) || sql "$p" "$F2" "SELECT busy FROM sift.table_maintain('t')" "SELECT sift.merge('f_col', true)" >/dev/null || return 1
		echo "$r" >"$D/writer.rounds"
	done
}
rm -f "$D/stop"
echo 0 >"$D/writer.rounds"
writer &
WPID=$!
declare -A GOT CANCELLED
bad=
for r in $(seq "$ROUNDS"); do
	for k in "${!Q[@]}"; do
		a=$(ask "$s" "$k")
		if [[ $a == "${WANT[$k]}" ]]; then GOT[$k]=$((${GOT[$k]:-0} + 1))
		elif [[ $a == *"conflict with recovery"* ]]; then CANCELLED[$k]=$((${CANCELLED[$k]:-0} + 1))
		else bad+="round $r $k: $(head -c 300 <<<"$a")"$'\n'
		fi
	done
done
touch "$D/stop"
wait "$WPID"
wrc=$?
wrounds=$(cat "$D/writer.rounds")
sess_say rr "${Q[scope]};"
sess_close rr
out=$(cat "$(dir "$s")/rr.out")
diag "held snapshot: $(tr "\n" " " <<<"$out" | cut -c1-200)"
check "the held snapshot of the standby answers what it saw or is cancelled" test "$(sed -n 1,2p <<<"$out" | paste -sd' ' -)" == "${WANT[scope]} held" -a \( "$(sed -n 3p <<<"$out")" == "${WANT[scope]}" -o -n "$(grep 'conflict with recovery' <<<"$out")" \)
diag "$(for k in "${!Q[@]}"; do echo "$k: ${GOT[$k]:-0} answers, ${CANCELLED[$k]:-0} cancelled"; done)"
check "the primary wrote and ran its maintenance all along ($wrounds rounds)" test "$wrc" -eq 0 -a "$wrounds" -ge 1
out=$bad
check "every read of the standby gave the answer or was cancelled for a conflict" test -z "$bad"
check "the standby catches up" catchup "$p" "$s"
out=$(for k in "${!Q[@]}"; do a=$(ask "$s" "$k"); b=$(ask "$p" "$k"); [[ $a == "$b" && $a == "${WANT[$k]}" ]] || echo "$k: standby=$a primary=$b want=${WANT[$k]}"; done
	sql "$s" "SELECT sift.verify('f_col')" "SELECT problem FROM sift.check('t')" 2>&1)
check "after the writes the standby answers as the primary and its check is clean" test -z "$out"
finish
