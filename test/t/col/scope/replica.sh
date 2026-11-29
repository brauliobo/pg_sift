#!/usr/bin/env bash
# Physical streaming replica (pg_basebackup) of a sift_col index with a scope (test/t/col/index_replica.sh is the model): the primary inserts, updates and deletes facts, edits the pairs of the scope relation
# (inserts, deletes, moves an entity between keys: entities in 0 to 6 keys), vacuums, promotes and merges, while readers on the standby run REPEATABLE READ transactions that read one key through the scope path and
# through the plain join inside the same snapshot (they must agree; no failed transaction). After the replay the standby answers the scope forms (one key, a set counted once, per pair, top-N) as the primary's
# plain join does, the index verifies there, a REINDEX of the primary (the scope segments written again) replays to a standby that reads them (stored where the reader may, exact always), and the promoted
# standby takes fact and pair writes and its scope reads are the join. The reads are under the real verdict of the reader (the journal of the pairs says which entities changed; the first scope index of a relation
# is made again by a REINDEX to take its stamps). SIFT_COL_REPLICA_SECS sets the churn (15 s, 3 quick).
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/twohop.bash"
REPO=${SIFT_REPO:?}

SECS=$(knob SIFT_COL_REPLICA_SECS 15 3)
plan 19
FORMAT=${SIFT_FORMAT:-2}
node_init scp 1 "wal_level = replica
max_wal_senders = 4
wal_keep_size = $(knob SIFT_WAL_KEEP 1GB 256MB)
autovacuum = off"
node_start scp || bail "primary start failed"
sql scp "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO tenant_scope SELECT m, 1 + (m * 31 + j * 13) % 40 FROM generate_series(1, 600) m, generate_series(0, 5) j WHERE j < m % 7 AND m NOT BETWEEN 100 AND 109" \
	"CREATE INDEX tenant_scope_journal ON tenant_scope USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid')" \
	"CREATE TABLE events (id bigserial PRIMARY KEY, dim_a_id int, created_at timestamptz NOT NULL, v int NOT NULL, pad text) WITH (autovacuum_enabled = false, fillfactor = 80)" \
	"INSERT INTO events (dim_a_id, created_at, v, pad) SELECT CASE WHEN i % 97 = 0 THEN NULL WHEN i % 89 = 0 THEN 9999 ELSE 1 + (i * 7919) % 650 END,
		timestamptz '2026-01-01' + (i % 300) * interval '1 day', i % 10, repeat('x', 60) FROM generate_series(1, 30000) i" \
	"CREATE INDEX events_col ON events USING sift_col (id, dim_a_id, created_at, v) WITH (write_buffer_limit = 64, scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id) max_multiplicity(64)')" \
	"REINDEX INDEX events_col" \
	"VACUUM (FREEZE, ANALYZE) events, tenant_scope" \
	"CREATE FUNCTION scope_same(k int) RETURNS bool LANGUAGE plpgsql AS \$\$
	DECLARE a text; b text; c text; d text;
	BEGIN
		PERFORM set_config('sift.agg_force', 'on', true);
		PERFORM set_config('sift.enable_agg', 'on', true);
		SELECT count(*) || ':' || coalesce(sum(v), 0) || ':' || count(DISTINCT dim_a_id) INTO a FROM events e WHERE sift.in_scope('events_col'::regclass, 'tenant_id', e.dim_a_id, k);
		SELECT string_agg(id::text, ',' ORDER BY created_at DESC, id DESC) INTO c FROM (SELECT id, created_at FROM events e
			WHERE sift.in_scope('events_col'::regclass, 'tenant_id', e.dim_a_id, k) ORDER BY created_at DESC, id DESC LIMIT 20) t;
		PERFORM set_config('sift.enable_agg', 'off', true);
		SELECT count(*) || ':' || coalesce(sum(v), 0) || ':' || count(DISTINCT e.dim_a_id) INTO b FROM events e JOIN tenant_scope s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = k;
		SELECT string_agg(id::text, ',' ORDER BY created_at DESC, id DESC) INTO d FROM (SELECT id, created_at FROM events e
			WHERE e.dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = k) ORDER BY created_at DESC, id DESC LIMIT 20) t;
		IF a <> b OR c IS DISTINCT FROM d THEN RAISE EXCEPTION 'scope_same(%): scope % join %; top20 scope % join %', k, a, b, left(c, 60), left(d, 60); END IF;
		RETURN true;
	END \$\$" \
	"CREATE FUNCTION scope_set_same(ks int8[]) RETURNS bool LANGUAGE plpgsql AS \$\$
	DECLARE a text; b text;
	BEGIN
		PERFORM set_config('sift.agg_force', 'on', true);
		PERFORM set_config('sift.enable_agg', 'on', true);
		SELECT count(*) || ':' || coalesce(sum(v), 0) INTO a FROM events e WHERE sift.in_scope('events_col'::regclass, 'tenant_id', e.dim_a_id, ks);
		PERFORM set_config('sift.enable_agg', 'off', true);
		SELECT count(*) || ':' || coalesce(sum(v), 0) INTO b FROM events e WHERE EXISTS (SELECT 1 FROM tenant_scope s WHERE s.dim_a_id = e.dim_a_id AND s.tenant_id = ANY (ks));
		IF a <> b THEN RAISE EXCEPTION 'scope_set_same(%): scope % join %', ks, a, b; END IF;
		RETURN true;
	END \$\$" \
	>/dev/null || bail "setup failed"

node_clone scp scs 2 "hot_standby_feedback = on
wal_receiver_status_interval = 1s"
node_start scs || bail "standby start failed"
ok "standby streaming from a base backup"

# a phase with no edit of the pairs since the build
sql scp "SELECT 1" >/dev/null
catchup scp scs
check "a fresh standby reads one key as the join does" test "$(sql scs "SELECT scope_same(5) AND scope_same(17) AND scope_same(40) AND scope_set_same('{2,9,31}')")" == t

P=$(dir scp)
cat >"$P/ins.sql" <<'EOF'
INSERT INTO events (dim_a_id, created_at, v, pad) SELECT 1 + (random() * 660)::int, timestamptz '2026-06-01' + i * interval '1 minute', i % 10, 'y' FROM generate_series(1, 20) i;
EOF
cat >"$P/upd.sql" <<'EOF'
\set id random(1, 30000)
UPDATE events SET v = (v + 3) % 10 WHERE id BETWEEN :id AND :id + 150;
UPDATE events SET dim_a_id = 1 + (dim_a_id * 7 + id) % 600 WHERE id BETWEEN :id + 200 AND :id + 260 AND dim_a_id IS NOT NULL;
DELETE FROM events WHERE id BETWEEN :id + 1000 AND :id + 1015;
EOF
cat >"$P/pairs.sql" <<'EOF'
\set m random(1, 600)
BEGIN;
SELECT pg_advisory_xact_lock(1);
DELETE FROM tenant_scope WHERE dim_a_id = :m AND tenant_id = (SELECT min(tenant_id) FROM tenant_scope WHERE dim_a_id = :m);
INSERT INTO tenant_scope SELECT :m, 1 + (random() * 39)::int ON CONFLICT DO NOTHING;
UPDATE tenant_scope t SET tenant_id = 1 + tenant_id % 40 WHERE dim_a_id = :m + 1 AND tenant_id = (SELECT max(tenant_id) FROM tenant_scope WHERE dim_a_id = :m + 1)
	AND NOT EXISTS (SELECT 1 FROM tenant_scope s WHERE s.dim_a_id = :m + 1 AND s.tenant_id = 1 + t.tenant_id % 40);
COMMIT;
EOF
echo "VACUUM events;" >"$P/vac.sql"
cat >"$P/maint.sql" <<'EOF'
SELECT sift.col_promote('events_col');
SELECT sift.col_merge('events_col', random() < 0.3);
EOF
cat >"$P/read.sql" <<'EOF'
\set k random(1, 41)
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 1 / (scope_same(:k) AND scope_set_same(ARRAY[:k, 1 + :k % 40, 1 + (:k + 7) % 40]::int8[]))::int;
SELECT 1 / scope_same(1 + (:k * 3) % 40)::int;
COMMIT;
EOF
pgbench_bg scp 5 "$SECS" -f "$P/ins.sql@30" -f "$P/upd.sql@10" -f "$P/pairs.sql@20" -f "$P/vac.sql@1" -f "$P/maint.sql@2"
PRIMARY_PID=$PGBENCH_PID
pgbench -n -h "$(dir scs)/sock" -p "$(port scs)" -U postgres -c 2 -j 2 -T "$SECS" -f "$P/read.sql" postgres >"$P/reader.log" 2>&1 &
READER=$!
wait "$PRIMARY_PID"; PRC=$?
wait "$READER"; RRC=$?
clean_run() { ((${1} == 0)) && grep -q "number of failed transactions: 0 " "$2"; }   # an aborted client (an SQL error) ends pgbench with a status
check "churn of facts and pairs on the primary had no failed transaction" clean_run "$PRC" "$P/pgbench.log"
check "readers on the standby: the scope path and the join agree inside each snapshot, no failed transaction" clean_run "$RRC" "$P/reader.log"
catchup scp scs

ANS="SELECT string_agg(k || ':' || c, ' ' ORDER BY k) FROM (SELECT k, (SELECT count(*) FROM events e JOIN tenant_scope s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = k) AS c FROM generate_series(1, 41) k) x"
check "the standby's join per pair is the primary's" test "$(sql scs "$ANS")" == "$(sql scp "$ANS")"
SC="SELECT bool_and(scope_same(k)) FROM generate_series(1, 41) k"
check "the standby reads every key through the scope path as its join does" test "$(sql scs "$SC")" == t
check "the same for sets of keys counted once" test "$(sql scs "SELECT scope_set_same('{2,9,31}') AND scope_set_same('{1,2,3,4,5,6}') AND scope_set_same('{40,41}') AND scope_set_same('{}')")" == t
check "the standby reads as the primary does" test "$(sql scs "$SC")" == "$(sql scp "$SC")"
check "the index verifies on the standby" test -z "$(sql scs "SELECT sift.col_verify('events_col', true)" 2>&1)"
scope_storage() {
	local idx=$1 facts=$2 pairs=$3
	if [[ $FORMAT == 1 ]]; then
		scope_entries_are_join "$idx" "$facts" "$pairs"
	else
		echo "WITH stored AS (SELECT scope_key, rows FROM sift._test_f2_scope_keys('$idx', 0)),
			expected AS (SELECT tenant_id, count(*) AS rows FROM $facts JOIN $pairs USING (dim_a_id) GROUP BY tenant_id)
			SELECT NOT EXISTS (SELECT FROM stored FULL JOIN expected ON scope_key = tenant_id WHERE stored.rows IS DISTINCT FROM expected.rows)"
	fi
}
if [[ $FORMAT == 1 ]]; then
	ENT="SELECT EXISTS (SELECT FROM sift._test_col_scope_entries('events_col'))"
else
	ENT="SELECT EXISTS (SELECT FROM sift._test_f2_scope_dir('events_col'))"
fi
check "the standby holds stored scope data" test "$(sql scs "$ENT")" == t

# A HOT update leaves the scope entry at the root TID even after REINDEX.
hot=$(sql scp "INSERT INTO tenant_scope VALUES (5, 41)" \
	"INSERT INTO events (id, dim_a_id, created_at, v, pad) VALUES (0, 5, '2026-01-01', 1, 'x')" \
	"BEGIN" "UPDATE events SET pad = 'y' WHERE id = 0" \
	"SELECT n_tup_hot_upd FROM pg_stat_xact_user_tables WHERE relname = 'events'" "COMMIT") || bail "HOT update failed"
[[ $hot == 1 ]] || bail "expected one HOT update, got $hot"
sql scp "REINDEX INDEX events_col" >/dev/null || bail "REINDEX of events_col failed"
catchup scp scs || bail "the standby did not replay the REINDEX"
ENTJ=$(scope_storage events_col events tenant_scope)
entries_are_join() {
	out=$(sql scs "$ENTJ" 2>&1)
	[[ $out == t ]] && return 0
	out="standby: $out; primary: $(sql scp "$ENTJ" 2>&1); replayed $(sql scs "SELECT pg_last_wal_replay_lsn()") of $(sql scp "SELECT pg_current_wal_insert_lsn()")"
	return 1
}
check "after a REINDEX of the primary the stored scope data of the standby agrees with the join" entries_are_join
check "... and its reads are the join's" test "$(sql scs "$SC")" == t
check "the index verifies on the standby after the REINDEX" test -z "$(sql scs "SELECT sift.col_verify('events_col', true)" 2>&1)"

# the scope of two paths (lib/twohop.bash), made on the primary after the standby exists: edits of the three tables on the primary while readers of the standby compare the scope path and the join of the
# union inside each REPEATABLE READ snapshot
twohop_setup scp || bail "the fixtures of the scope of two paths failed"
catchup scp scs
FILES=($(twohop_files scp))
cat >"$P/hop_read.sql" <<'EOF'
\set k random(1, 17)
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 1 / hop_same(:k)::int;
SELECT 1 / hop_same(1 + (:k * 3) % 16)::int;
COMMIT;
EOF
pgbench_bg scp 5 "$SECS" "${FILES[@]}"
PRIMARY_PID=$PGBENCH_PID
pgbench -n -h "$(dir scs)/sock" -p "$(port scs)" -U postgres -c 2 -j 2 -T "$SECS" -f "$P/hop_read.sql" postgres >"$P/hop_reader.log" 2>&1 &
READER=$!
wait "$PRIMARY_PID"; PRC=$?
wait "$READER"; RRC=$?
check "two paths: edits of the grants, the memberships and the facts on the primary had no failed transaction" clean_run "$PRC" "$P/pgbench.log"
check "two paths: readers on the standby, the scope path and the join of the union agree inside each snapshot, no failed transaction" clean_run "$RRC" "$P/hop_reader.log"
catchup scp scs
check "two paths: the standby reads as the join of the union, and as the primary does" test "$(twohop_reads scs)|$(sql scs "SELECT bool_and(hop_same(k)) FROM generate_series(1, 17) k")" == "same|t" \
	-a "$(sql scs "$TWOHOP_Q_PAIR")" == "$(sql scp "$TWOHOP_Q_PAIR")"
if [[ $FORMAT == 1 ]]; then
	diag "two paths: the standby says $(twohop_why scs); stamps $(twohop_vouch scs)"
else
	diag "two paths: the standby says $(twohop_why scs)"
fi
horizon_past scp scs || bail "standby feedback held the churn snapshot"
sql scp "INSERT INTO grants (tenant_id, dim_a_id) VALUES (18, 5)" \
	"INSERT INTO hop_events VALUES (0, 5, '2026-01-01', 1, 'x')" >/dev/null || bail "setup of the retained row failed"
tap_tx_hold scp hop_snapshot "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT pg_current_snapshot()"
sql scp "DELETE FROM hop_events WHERE id = 0" >/dev/null || bail "delete of the retained row failed"
sql scp "REINDEX INDEX hop_col" >/dev/null || bail "REINDEX of hop_col failed"
tap_tx_release hop_snapshot
catchup scp scs || bail "the standby did not replay the REINDEX"
HOP_ENTJ=$(scope_storage hop_col hop_events hop_pairs)
hop_after_reindex() {
	out="entries $(sql scs "$HOP_ENTJ"), reads $(twohop_reads scs), verify: $(sql scs "SELECT sift.col_verify('hop_col', true)" "SELECT sift.col_verify('grants_by_member', true)" "SELECT sift.col_verify('grants_by_group', true)" "SELECT sift.col_verify('memberships_by_member', true)" 2>&1)"
	[[ $out == "entries t, reads same, verify: " ]]
}
check "two paths: after a REINDEX of the primary the stored scope data of the standby agrees with the join, its reads are the join's and the indexes verify" hop_after_reindex

node_promote scs
for _ in $(seq 100); do [[ $(sql scs "SELECT pg_is_in_recovery()") == f ]] && break; sleep 0.1; done
sql scs "INSERT INTO events (dim_a_id, created_at, v, pad) SELECT 1 + i % 600, timestamptz '2026-07-01' + i * interval '1 minute', i % 10, 'z' FROM generate_series(1, 700) i" \
	"UPDATE tenant_scope SET tenant_id = 1 + tenant_id % 40 WHERE dim_a_id % 9 = 4 AND tenant_id < 40 AND NOT EXISTS (SELECT 1 FROM tenant_scope s WHERE s.dim_a_id = tenant_scope.dim_a_id AND s.tenant_id = 1 + tenant_scope.tenant_id % 40)" \
	"INSERT INTO tenant_scope VALUES (1, 41), (2, 41), (601, 41) ON CONFLICT DO NOTHING" \
	"SELECT sift.col_promote('events_col')" "SELECT sift.col_merge('events_col', true)" "VACUUM events" >/dev/null
check "the promoted standby takes writes: its index verifies and its scope reads are the join" \
	test -z "$(sql scs "SELECT sift.col_verify('events_col', true)" 2>&1)" -a "$(sql scs "$SC")" == t
sql scs "INSERT INTO grants (tenant_id, group_id) VALUES (3, 6), (4, 7) ON CONFLICT DO NOTHING" "UPDATE memberships SET deleted_at = now() WHERE group_id = 6 AND dim_a_id % 3 = 0" \
	"UPDATE grants SET deleted_at = now() WHERE dim_a_id % 11 = 0" "INSERT INTO hop_events SELECT 200000 + i, 1 + i % 210, now(), i % 10, 'p' FROM generate_series(1, 300) i" \
	"SELECT sift.col_promote('hop_col')" "SELECT sift.col_merge('hop_col', true)" >/dev/null
check "the promoted standby takes writes of the three relations of the scope of two paths: its reads are the join and its indexes verify" test "$(twohop_reads scs)" == same \
	-a -z "$(sql scs "SELECT sift.col_verify('hop_col', true)" "SELECT sift.col_verify('grants_by_member', true)" 2>&1)"
finish
