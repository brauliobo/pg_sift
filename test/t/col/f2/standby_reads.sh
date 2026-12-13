#!/usr/bin/env bash
# A streaming hot standby reads every Format 2.0 kind as the primary's heap answers: a sift_col index with a map (paths), its column deltas (UPDATE of one scalar after VACUUM), a
# scope index over a tracked journal, a sift_table with an ORDER BY and a GROUP BY projection, through the node and with the plans a standby picks. Three rounds of writes on the primary
# (INSERT, DELETE, UPDATE, edits of the pairs, a projection dropped and made again, VACUUM, sift.maintain) are replayed and read again. sift.cache_stats() answers on the standby and counts
# the reads that went past a shared pool during recovery (standby_bypassed), which the primary never does.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
ROWS=$(knob SIFT_STANDBY_ROWS 20000 6000)
ROUNDS=3

p=sbf2_primary
s=sbf2_standby
node_init "$p" 46 "wal_level = replica
max_wal_senders = 4
autovacuum = off"
node_start "$p" || bail "primary start failed"
sql "$p" "CREATE EXTENSION pg_sift" \
	"DO \$\$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END \$\$" \
	"CREATE TABLE ks (parent_id int, tenant_id int, PRIMARY KEY (parent_id, tenant_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO ks SELECT i, 1 + i % 4 FROM generate_series(1, 60) i" \
	"CREATE INDEX ks_col ON ks USING sift_col (parent_id, tenant_id) WITH (track_changes = 'ctid')" \
	"CREATE TABLE ev (id int PRIMARY KEY, parent_id int, g int, v int, m jsonb) WITH (autovacuum_enabled = false)" \
	"INSERT INTO ev SELECT i, 1 + (i * 7) % 60, i % 9, i % 100, jsonb_build_object('a', i % 5, 'b', i % 3) FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX ev_col ON ev USING sift_col (id, parent_id, g, v, m) WITH (paths = 'm.* int8')" \
	"CREATE TABLE sc (id int PRIMARY KEY, parent_id int, v int) WITH (autovacuum_enabled = false)" \
	"INSERT INTO sc SELECT i, 1 + (i * 13) % 60, i % 50 FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX sc_col ON sc USING sift_col (id, parent_id, v) WITH (scope = 'tenant_id: parent_id -> ks(parent_id, tenant_id) cols(v)')" \
	"CREATE TABLE st (id int, g int, k int, v int) USING sift_table WITH (autovacuum_enabled = false)" \
	"SELECT sift.table_set_option('st', 'preagg', 'off')" \
	"INSERT INTO st SELECT i, i % 13, (i * 7919) % 1009, i % 50 FROM generate_series(1, $ROWS) i" \
	"VACUUM (FREEZE, ANALYZE) ks, ev, sc, st" \
	"CREATE INDEX st_by_k ON st USING sift_proj (k, id) INCLUDE (v)" \
	"CREATE INDEX st_by_g ON st USING sift_preagg (g) INCLUDE (v) WITH (granularity = 'granule')" >/dev/null || bail "setup failed"
node_clone "$p" "$s" 47 "hot_standby_feedback = on"
node_start "$s" || bail "standby start failed"

QS=(
	"SELECT g, count(*), sum(v) FROM ev GROUP BY g"
	"SELECT x.key, count(*), sum(x.value::int8) FROM ev, jsonb_each_text(ev.m) x GROUP BY x.key"
	"SELECT id, v FROM ev WHERE g = 3 ORDER BY v DESC, id LIMIT 30"
	"SELECT count(*), sum(v) FROM sc WHERE parent_id IN (SELECT parent_id FROM ks WHERE tenant_id = 2)"
	"SELECT k.tenant_id, count(*), sum(s.v) FROM sc s JOIN ks k USING (parent_id) GROUP BY 1"
	"SELECT g, count(*), sum(v) FROM st GROUP BY g"
	"SELECT k, id, v FROM st ORDER BY k, id LIMIT 40"
	"SELECT count(*), sum(v), min(k), max(k) FROM st WHERE k BETWEEN 100 AND 400"
)
# answers NODE SETTING...: the md5 of the sorted rows of every query, one line each; nothing when a statement fails
answers() {
	local n=$1 q out
	shift
	local -a stmts=("$@")
	for q in "${QS[@]}"; do stmts+=("SELECT md5(coalesce(string_agg(r::text, '|' ORDER BY r::text), '')) FROM ($q) r"); done
	out=$(sql "$n" "${stmts[@]}") && [[ $(grep -cE '^[0-9a-f]{32}$' <<<"$out")/$(wc -l <<<"$out" | tr -d ' ') == "${#QS[@]}/${#QS[@]}" ]] && echo "$out"
}
HEAP=("SET sift.enable_agg = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off" "SET enable_indexonlyscan = off")
SIFT=("SET sift.agg_force = on")

writes() {
	local r=$1 lo=$((ROWS + r * 1000))
	sql "$p" "INSERT INTO ev SELECT i, 1 + (i * 7) % 60, i % 9, i % 100, jsonb_build_object('a', i % 5, 'c', $r) FROM generate_series($lo, $lo + 799) i" \
		"UPDATE ev SET v = v + 1 WHERE id % 37 = $r" "DELETE FROM ev WHERE id % 101 = $r" \
		"INSERT INTO ks VALUES ($r + 61, 2), ($r, 3) ON CONFLICT DO NOTHING" "DELETE FROM ks WHERE parent_id = $((r + 10))" \
		"UPDATE sc SET v = v + 1 WHERE id % 29 = $r" "INSERT INTO sc SELECT i, 1 + i % 70, i % 50 FROM generate_series($lo, $lo + 499) i" \
		"INSERT INTO st SELECT i, i % 13, (i * 7919) % 1009, i % 50 FROM generate_series($lo, $lo + 799) i" "DELETE FROM st WHERE id % 53 = $r" \
		"DROP INDEX st_by_g" "CREATE INDEX st_by_g ON st USING sift_preagg (g) INCLUDE (v) WITH (granularity = 'granule')" \
		"VACUUM ev, sc, st, ks" "SELECT count(*) >= 0 FROM sift.maintain('ev_col')" "SELECT count(*) >= 0 FROM sift.maintain('st')" >/dev/null
}

plan $((4 + 2 * (ROUNDS + 1)))
check "the standby catches up" catchup "$p" "$s"
for r in $(seq 0 "$ROUNDS"); do
	((r == 0)) || { writes "$r" || bail "writes of round $r failed"; catchup "$p" "$s" || bail "the standby did not catch up after round $r"; }
	want=$(answers "$p" "${HEAP[@]}") || bail "round $r: the heap answers of the primary failed"
	out=$(answers "$p" "${SIFT[@]}")
	check "round $r: the primary answers through sift as its heap" test "$out" == "$want"
	out=$(answers "$s" "${SIFT[@]}")
	check "round $r: the standby answers through sift as the primary's heap" test "$out" == "$want"
done
out=$(for q in "${QS[@]}"; do sql "$s" "${SIFT[@]}" "EXPLAIN (COSTS OFF) $q" | grep -c 'Custom Scan (Sift'; done | grep -cv '^[1-9]')
check "the standby plans a Sift node for every query" test "$out" == 0
out=$(sql "$s" "${SIFT[@]}" "${QS[0]}" "SELECT count(*) > 0, coalesce(sum(standby_bypassed), 0) = 0 FROM sift.cache_stats()" 2>&1 | tail -n 1)
check "sift.cache_stats() answers on the standby with no shared pool bypasses" test "$out" == "t|t"
out=$(sql "$p" "SELECT coalesce(sum(standby_bypassed), 0) FROM sift.cache_stats()" 2>&1)
check "the primary never bypasses a pool" test "$out" == 0
finish
