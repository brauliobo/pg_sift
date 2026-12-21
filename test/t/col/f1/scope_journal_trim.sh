#!/usr/bin/env bash
# Format 1 scope journal trimming to the consumer stamp horizon:
# (a) after churn, consume, and VACUUM, journal blocks and records stay bounded;
# (b) a lagging second scope consumer still matches a plain query after trim;
# (c) an open REPEATABLE READ snapshot retains the journal records it needs.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 9

node_init n 40 "autovacuum = off
shared_preload_libraries = 'pg_sift'
max_worker_processes = 4
max_parallel_workers = 2
sift.async_maintenance = off"
node_start n || bail "start failed"
sql n "CREATE EXTENSION pg_sift" >/dev/null || bail "extension setup failed"

sql n \
	"CREATE TABLE mem1 (
		id bigserial PRIMARY KEY,
		entity_id int NOT NULL,
		grp_id int NOT NULL,
		deleted_at timestamptz
	)" \
	"CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (entity_id, grp_id) WHERE deleted_at IS NULL" \
	"CREATE TABLE facts (
		id bigserial PRIMARY KEY,
		entity_id int NOT NULL,
		k1 int NOT NULL,
		val int NOT NULL,
		ts date NOT NULL,
		deleted_at timestamptz
	)" \
	"INSERT INTO mem1 (entity_id, grp_id)
		SELECT g, (g % 50) + 1 FROM generate_series(1, 500) g" \
	"INSERT INTO facts (entity_id, k1, val, ts)
		SELECT ((g - 1) % 500) + 1, (g % 5) + 1, (g % 100), DATE '2025-01-01' + ((g % 30))
		FROM generate_series(1, 5000) g" \
	"SET sift.test_create_format1 = off" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, k1, val, ts, deleted_at)
		WITH (key_order = 'entity_id, ts', preagg = 'basic')" \
	"RESET sift.test_create_format1" \
	"CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
		WITH (
			base = 'facts_col',
			pairs = 'mem1(entity_id, grp_id) using mem1_active_pairs',
			dims = 'k1',
			measures = 'val'
		) WHERE deleted_at IS NULL" \
	"VACUUM ANALYZE facts, mem1" \
	"SELECT * FROM sift.maintain('facts_col')" \
	"SELECT * FROM sift.maintain('scope_a')" \
	>/dev/null || bail "setup failed"

jrnl="mem1_entity_id_grp_id_sift_journal"
jrnl_major=$(sql n "SELECT major FROM sift.index_format('$jrnl')")
check "auto-created scope journal is Format 1" test "$jrnl_major" == 1

jrnl_blocks() { sql n "SELECT relation_blocks FROM sift.space('$jrnl')"; }
jrnl_records() { sql n "SELECT coalesce(records, 0) FROM sift.col_connection_state('$jrnl')"; }

init_blk=$(jrnl_blocks)

# (a) Churn + consume + VACUUM keeps journal blocks and records bounded.
sql n \
	"DO \$\$
	DECLARE r int;
	BEGIN
		FOR r IN 1..20 LOOP
			INSERT INTO mem1 (entity_id, grp_id)
			SELECT ((g * 7 + r) % 500) + 1, ((g + r) % 50) + 1
			FROM generate_series(1, 300) g
			ON CONFLICT DO NOTHING;
			UPDATE mem1 SET deleted_at = now() WHERE id > 500 AND deleted_at IS NULL AND id % 2 = 0;
			DELETE FROM mem1 WHERE id > 500 AND deleted_at IS NOT NULL;
		END LOOP;
		DELETE FROM mem1 WHERE id > 500;
	END \$\$" \
	"INSERT INTO mem1 (entity_id, grp_id) VALUES (1, 901)" \
	>/dev/null || bail "churn failed"

churn_recs=$(jrnl_records)
check "churn appends journal records" test "$churn_recs" -gt 1000

sql n \
	"SELECT * FROM sift.maintain('scope_a')" \
	"VACUUM mem1" \
	"SELECT * FROM sift.maintain('$jrnl')" \
	>/dev/null || bail "maintain+vacuum failed"

after_recs=$(jrnl_records)
after_blk=$(jrnl_blocks)
after_used=$(sql n "SELECT used_blocks FROM sift.space('$jrnl')")
check "consumed journal records are trimmed (recs=$after_recs)" test "$after_recs" -eq 0
check "journal blocks stay bounded after trim (init=$init_blk after=$after_blk used=$after_used)" test "$after_blk" -le $((init_blk * 4))

# (b) Lagging consumer (scope_b) keeps its needed records until it maintains.
sql n \
	"CREATE INDEX scope_b ON facts USING sift_scope (entity_id, ts)
		WITH (
			base = 'facts_col',
			pairs = 'mem1(entity_id, grp_id) using mem1_active_pairs',
			dims = 'k1',
			measures = 'val'
		) WHERE deleted_at IS NULL" \
	"SELECT * FROM sift.maintain('scope_b')" \
	>/dev/null || bail "scope_b setup failed"

sql n \
	"INSERT INTO mem1 (entity_id, grp_id) VALUES (2, 902), (3, 902)" \
	"DELETE FROM mem1 WHERE entity_id = 4 AND deleted_at IS NULL" \
	"SELECT * FROM sift.maintain('scope_a')" \
	"VACUUM mem1" \
	>/dev/null || bail "lagging consumer churn failed"

lag_recs=$(jrnl_records)
check "lagging consumer prevents trimming its unconsumed records" test "$lag_recs" -gt 0

sql n "SELECT * FROM sift.maintain('scope_b')" >/dev/null || bail "scope_b maintain failed"
plain_sum=$(sql n "SELECT coalesce(sum(f.val), 0)::bigint FROM facts f JOIN mem1 m ON m.entity_id = f.entity_id WHERE m.deleted_at IS NULL AND m.grp_id = 902")
scope_sum=$(sql n "SET enable_seqscan = off; SELECT coalesce(sum(f.val), 0)::bigint FROM facts f WHERE f.entity_id IN (SELECT m.entity_id FROM mem1 m WHERE m.deleted_at IS NULL AND m.grp_id = 902)")
check "lagging consumer matches plain query after maintain" test "$scope_sum" == "$plain_sum" -a "$plain_sum" -gt 0

# (c) An open REPEATABLE READ snapshot retains the journal records it needs.
sql n "VACUUM mem1" >/dev/null || bail "vacuum after scope_b failed"
check "records trim once lagging consumer catches up" test "$(jrnl_records)" -eq 0

rr_dir="$SIFT_TMP/rr_snap"
rm -rf "$rr_dir"
mkdir -p "$rr_dir"
rr_out="$rr_dir/out"
mkfifo "$rr_dir/in"
psql -qAtX -h "$(node_sock n)" -p "$(port n)" -U postgres -d "$(node_db n)" <"$rr_dir/in" >"$rr_out" 2>&1 &
rr_pid=$!
exec 3>"$rr_dir/in"
echo "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM mem1;" >&3
wait_for 'test -s "$rr_out"' 50 || bail "repeatable read snapshot did not open"

sql n \
	"INSERT INTO mem1 (entity_id, grp_id) VALUES (5, 903)" \
	"SELECT * FROM sift.maintain('scope_a')" \
	"SELECT * FROM sift.maintain('scope_b')" \
	"VACUUM mem1" \
	>/dev/null || bail "vacuum under open snapshot failed"

snap_recs=$(jrnl_records)
check "open REPEATABLE READ snapshot keeps journal records" test "$snap_recs" -gt 0

echo "COMMIT;" >&3
exec 3>&-
wait "$rr_pid" || true

sql n "VACUUM mem1" >/dev/null || bail "vacuum after snapshot close failed"
check "records trim after REPEATABLE READ snapshot closes" test "$(jrnl_records)" -eq 0
