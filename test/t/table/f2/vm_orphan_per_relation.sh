#!/usr/bin/env bash
# The orphan count of a table is its own (table/f2/vm/orphan_count.c): the VACUUM of another table never reads or clears it. The counts were once 4096 slots by the hash
# of the locator, and VACUUM vb cleared the slot va shared, so VACUUM va skipped the sweep of the entry a lost speculative insertion left in its index; once the TID came
# back, an index scan answered a row the table does not have. va and vb are two tables that shared such a slot.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init vo 1 "shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
autovacuum = off
max_parallel_workers_per_gather = 0
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start vo || bail "start failed"
D=$(dir vo)
sql vo "CREATE EXTENSION pg_sift" "CREATE EXTENSION pgstattuple" \
	"CREATE FUNCTION slow(v int) RETURNS int IMMUTABLE LANGUAGE sql AS \$\$ SELECT v + length(CASE WHEN v = 4242 THEN pg_advisory_xact_lock(20984, 1)::text ELSE '' END) \$\$" \
	>/dev/null || bail "extension setup failed"
sql vo "SET client_min_messages = warning" \
	"CREATE FUNCTION pg_temp.hash_bytes(bytea) RETURNS int LANGUAGE internal IMMUTABLE STRICT AS 'hashvarlena'" \
	"CREATE FUNCTION pg_temp.le32(int) RETURNS bytea LANGUAGE sql IMMUTABLE STRICT AS \$\$ SELECT decode(string_agg(substr(lpad(to_hex(\$1::bigint & 4294967295), 8, '0'), i, 2), '' ORDER BY i DESC), 'hex') FROM generate_series(1, 7, 2) i \$\$" \
	"CREATE FUNCTION pg_temp.old_slot(t regclass) RETURNS int LANGUAGE sql AS \$\$ SELECT pg_temp.hash_bytes(pg_temp.le32(dattablespace::int) || pg_temp.le32(oid::int) || pg_temp.le32(pg_relation_filenode(t)::int)) & 4095 FROM pg_database WHERE datname = current_database() \$\$" \
	"DO \$\$ DECLARE owner text[] := array_fill(NULL::text, ARRAY[4096]); tbl text; slot int;
	BEGIN
		FOR i IN 1..4097 LOOP
			tbl := format('vo_%s', i);
			EXECUTE format('CREATE TABLE %I (id int, v int) USING sift_table', tbl);
			slot := 1 + pg_temp.old_slot(tbl::regclass);
			IF owner[slot] IS NOT NULL THEN
				EXECUTE format('ALTER TABLE %I RENAME TO vb', owner[slot]);
				EXECUTE format('ALTER TABLE %I RENAME TO va', tbl);
				EXIT;
			END IF;
			owner[slot] := tbl;
		END LOOP;
		FOR tbl IN SELECT relname FROM pg_class WHERE relname ~ '^vo_[0-9]+\$' AND relkind = 'r' LOOP EXECUTE format('DROP TABLE %I', tbl); END LOOP;
	END \$\$" \
	"CREATE INDEX va_slow ON va (slow(v))" "CREATE UNIQUE INDEX va_id ON va (id)" "CREATE UNIQUE INDEX vb_id ON vb (id)" >/dev/null || bail "collision setup failed"
sql vo "ALTER FUNCTION slow(int) VOLATILE" "INSERT INTO vb SELECT g, g FROM generate_series(1, 100) g" "VACUUM vb" \
	"INSERT INTO va SELECT g, g FROM generate_series(1, 1000) g" "VACUUM va" >/dev/null || bail "fill failed"

# The speculative insertion of (5002, 4242) waits in slow() while (5002, 7) takes the key: it loses, and its entry stays in va_slow
{ echo "SELECT pg_advisory_lock(20984, 1);"; echo "\\! touch '$D/locked'"; echo "\\! while [ ! -e '$D/release' ]; do sleep 0.05; done"; } | sql vo >/dev/null &
hp=$!
until [[ -e $D/locked ]]; do sleep 0.05; done
sql vo "INSERT INTO va VALUES (5002, 4242) ON CONFLICT (id) DO NOTHING" >/dev/null &
up=$!
until [[ $(sql vo "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted") -ge 1 ]]; do sleep 0.05; done
sql vo "INSERT INTO va VALUES (5002, 7)" >/dev/null
touch "$D/release"; wait "$hp" "$up"
entries() { sql vo "SELECT tuple_count + dead_tuple_count FROM pgstattuple('va_slow')"; }
check "the lost speculative insertion left an entry in va_slow" test "$(entries)" = 1002

sql vo "DELETE FROM vb WHERE id % 3 = 0" "VACUUM vb" "VACUUM va" >/dev/null || bail "vacuum failed"
check "VACUUM vb leaves the orphan count of va: VACUUM va sweeps its entry" test "$(entries)" = 1001
check "sift.check finds nothing" test "$(sql vo "SELECT count(*) FROM sift.check('va')")" = 0
sql vo "DELETE FROM va WHERE id <= 1000" "VACUUM va" "VACUUM va" "INSERT INTO va SELECT g, g FROM generate_series(20001, 24000) g" "VACUUM va" >/dev/null || bail "reuse failed"
check "an index scan answers no row once the TID is used again" \
	test "$(sql vo "SET enable_seqscan = off" "SET enable_bitmapscan = off" "SELECT count(*) FROM va WHERE slow(v) = 4242")" = 0

finish
