#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 12
node_init demand 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 1
sift.derived_refresh_delay = '30min'
sift.maintenance_naptime = 200
max_parallel_maintenance_workers = 0
max_prepared_transactions = 2
log_min_messages = debug1"
node_start demand || bail "start"
sql demand "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension"
# watched INDEX DDL SQL...: the new refresh requests the SQL leaves for INDEX, made by DDL just before it
watched() {
	local index=$1 ddl=$2 out
	shift 2
	sql demand "SET sift.async_maintenance=off" "DROP INDEX IF EXISTS $index" "$ddl" \
		"SELECT FROM sift._test_maint_rel_stats('$index',true)" >/dev/null || bail "$index"
	out=$(sql demand "SET sift.async_maintenance=on" "$@" "SELECT enqueued FROM sift._test_maint_rel_stats('$index',false)") || bail "$1"
	echo "${out##*$'\n'}"
}

sql demand <<'SQL' >/dev/null || bail "moved fixture"
SET sift.async_maintenance = off;
CREATE TABLE moved (id bigint PRIMARY KEY, k bigint NOT NULL, amount bigint);
CREATE INDEX moved_base ON moved USING sift_col (k, id, amount) WITH (key_order = 'k', track_changes = 'id');
SELECT * FROM sift._test_f2_alloc('moved_base', 1024) \gset
SELECT sift._test_f2_split_many('moved_base', 1, NULL, 79, 1);
INSERT INTO moved SELECT g, g, g % 97 FROM generate_series(0, 79) g;
SELECT sift._test_f2_slab_flush('moved_base', part_id, key_lo) FROM sift._test_f2_partitions('moved_base');
SELECT sift._test_f2_pack_tails('moved_base');
SELECT sift._test_f2_release('moved_base', :start, :nblocks_out, 'old');
SELECT sift._test_f2_reclaim('moved_base');
SQL
moved=$(watched moved_roll "CREATE INDEX moved_roll ON moved USING sift_preagg (k) INCLUDE (amount)
 WITH (granularity = 'granule', refresh = 'async')" "SELECT sift._test_f2_tail_relocate('moved_base')" \
	"DO \$\$BEGIN IF (SELECT moved FROM sift._test_f2_rehome_stats()) = 0 THEN RAISE 'no part moved'; END IF; END\$\$")
diag "parts moved down the file: requests=$moved"
check "moving parts asks for one refresh" test "$moved" -eq 1

sql demand <<'SQL' >/dev/null || bail "lookup fixture"
SET sift.async_maintenance = off;
CREATE TABLE owners (entity_id int PRIMARY KEY, etype text NOT NULL);
CREATE TABLE mappings (id int PRIMARY KEY, etype text NOT NULL, raw_k1 text NOT NULL, raw_k2 text NOT NULL, mapped_k1 text, mapped_k2 text);
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL);
CREATE INDEX owners_j ON owners USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX mappings_j ON mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX mappings_key ON mappings (etype, raw_k1, raw_k2);
INSERT INTO owners SELECT g, 't0' FROM generate_series(1, 4) g;
INSERT INTO mappings SELECT g + 1, 't0', 'k_g' || g, 's0', 'out_g' || (g % 8), 'sub_' || (g % 4) FROM generate_series(0, 31) g;
INSERT INTO facts SELECT i, 1 + i % 4, DATE '2025-02-01', jsonb_build_object('items', jsonb_build_array(
	jsonb_build_object('raw_k1', 'k_g' || (i % 32), 'raw_k2', 's0', 'score', ((i % 5) + 1)::float8)))
FROM generate_series(1, 512) i;
VACUUM (FREEZE, ANALYZE) owners, mappings, facts;
CREATE INDEX facts_col ON facts USING sift_col (event_date, entity_id, id, doc)
WITH (key_order = 'entity_id, event_date', time_slice = '1 day', paths = 'doc.items[]{raw_k1 astext, raw_k2 astext, score float8}',
	preagg = 'off', track_changes = 'ctid');
SQL
roll="CREATE INDEX facts_roll ON facts USING sift_preagg (entity_id)
 WITH (unnest = 'doc.items', dims = 'mapped_k1, mapped_k2', measures = 'count(score), sum(score)', granularity = 'part', refresh = 'async',
 list_lookup = 'entity_id -> owners(entity_id, etype) | mappings(etype, raw_k1=raw_k1, raw_k2=raw_k2) -> (mapped_k1, mapped_k2)')"
journal=$(watched facts_roll "$roll" "UPDATE mappings SET mapped_k1 = 'out_x' WHERE id = 3")
diag "lookup row changed, base untouched: requests=$journal"
check "a lookup change alone asks its derived index for one refresh" test "$journal" -eq 1
undone=$(watched facts_roll "$roll" "BEGIN; SAVEPOINT a; UPDATE mappings SET mapped_k1 = 'out_y' WHERE id = 4; ROLLBACK TO a; COMMIT;")
diag "lookup change rolled back: requests=$undone"
check "a rolled-back lookup change asks for no refresh" test "$undone" -eq 0

sql demand <<'SQL' >/dev/null || bail "table fixture"
SET sift.async_maintenance = off;
CREATE TABLE stored (id int PRIMARY KEY, ts timestamp NOT NULL, grp int, val int) USING sift_table;
INSERT INTO stored SELECT i, localtimestamp - i * interval '1 minute', i % 8, i % 17 FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) stored;
VACUUM stored;
SQL
roll="CREATE INDEX stored_roll ON stored USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'async')"
vacuumed=$(watched stored_roll "$roll" "VACUUM stored")
diag "VACUUM of an unchanged table: requests=$vacuumed"
check "a VACUUM that changes nothing asks for no refresh" test "$vacuumed" -eq 0
tierdir="$(sql demand "SHOW data_directory")/sift_tier_store"
mkdir -p "$tierdir"
sql demand "SELECT sift.set_tier_policy('stored', 'file://$tierdir', '30 days')" "SELECT sift.set_ttl('stored', 'ts', '1 year')" \
	"SET sift.async_maintenance=off" "VACUUM stored" >/dev/null || bail "policies"
idle=$(watched stored_roll "$roll" "VACUUM stored")
diag "tier and TTL steps with nothing old enough: requests=$idle"
check "tier and TTL steps that move and drop nothing ask for no refresh" test "$idle" -eq 0
check "no part left for the object store" test "$(sql demand "SELECT count(*) FROM sift.tier_status")" = 0
deleted=$(watched stored_roll "$roll" "DELETE FROM stored WHERE id <= 64" "VACUUM stored")
diag "rows deleted then vacuumed: requests=$deleted"
check "deleted rows still ask for one refresh" test "$deleted" -eq 1

sql demand "ALTER SYSTEM SET sift.derived_refresh_delay = 0" "SELECT pg_reload_conf()" >/dev/null || bail "delay"
prepared=$(watched stored_roll "$roll" "BEGIN; DELETE FROM stored WHERE id BETWEEN 65 AND 128; PREPARE TRANSACTION 'undone';" "ROLLBACK PREPARED 'undone'")
case_oid=$(sql demand "SELECT 'stored_roll'::regclass::oid")
diag "prepared then rolled back: queued=$prepared"
drained() {
	[[ $(sql demand "SELECT NOT EXISTS (SELECT FROM sift_internal.maint_queue() WHERE relation = 'stored_roll'::regclass)") == t ]]
}
wait_for drained 30 || bail "prepared request drain"
claims=$(node_log demand | grep -c "sift derived claim=$case_oid ")
diag "refresh steps run for the rolled-back prepared transaction=$claims"
check "a rolled-back prepared transaction runs no refresh" test "$claims" -eq 0
check "derived indexes check clean" test "$(sql demand "SELECT count(*) FROM sift.check('moved_roll',true)
 UNION ALL SELECT count(*) FROM sift.check('facts_roll',true) UNION ALL SELECT count(*) FROM sift.check('stored_roll',true)" | sort -u)" = 0
check "rows match after the rollback" test "$(sql demand "SELECT count(*) FROM stored")" = 4032
expired=$(watched stored_roll "$roll" "SELECT sift.set_ttl('stored', 'ts', '1 hour')" "VACUUM stored")
diag "TTL dropped old parts: requests=$expired"
check "the TTL dropped old rows" test "$(sql demand "SELECT count(*) < 4032 FROM stored")" = t
check "dropping expired parts asks for one refresh" test "$expired" -eq 1
finish
