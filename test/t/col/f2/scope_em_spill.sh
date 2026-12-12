#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
plan 7
[[ -n ${SIFT_TESTING:-} ]] || { skip 7 "needs pg_sift_test"; finish; }

node_init em 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0"
node_start em || bail "start failed"
D=$(dir em)
base=7400
gate=$((base + $(phase SIFT_F2_GATE_SCOPE_EM)))
settings="SET maintenance_work_mem = '1MB'; SET sift.test_limits = 'scope_em_budget=2600,f2_granule_rows=128';"
spec="USING sift_col (id, entity_id, happened, doc) WITH (
	key_order = 'entity_id, happened',
	paths = 'doc.items[]{cat astext, score float8}',
	list_lookup = 'doc.items: entity_id -> entities(id, kind) | labels(kind, cat=cat) -> (label)',
	scope = 'grp: entity_id -> entities(id, grp)')"
ddl="CREATE INDEX CONCURRENTLY facts_idx ON facts $spec"

sql em >/dev/null <<'SQL' || bail "fixture failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE entities (id int PRIMARY KEY, kind text NOT NULL, grp int NOT NULL);
CREATE UNIQUE INDEX entities_scope ON entities (id, grp);
CREATE TABLE labels (id int PRIMARY KEY, kind text, cat text, label text);
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, happened date NOT NULL, doc jsonb NOT NULL);
INSERT INTO entities SELECT i, 'a', i % 8 FROM generate_series(1, 192) i;
INSERT INTO labels VALUES (1, 'a', 'x', 'mapped');
INSERT INTO facts
SELECT i, (i - 1) % 192 + 1, DATE '2025-01-01', '{"items":[{"cat":"x","score":8}]}'
FROM generate_series(1, 192 * 128) i;
CREATE INDEX entities_journal ON entities USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX labels_journal ON labels USING sift_col (id) WITH (track_changes = 'id');
ANALYZE facts;
SQL

sess_open em gate
sess_say gate "SELECT pg_advisory_lock($gate); \echo @@held"
wait_for "grep -q '^@@held$' '$D/gate.out'" 30 || bail "gate lock failed"
sess_open em build
sess_say build "SET application_name = 'em_build'; $settings SET sift.test_phase_gate = $base; $ddl; \echo @@done"
wait_for "[[ \$(sess_count em em_build \"wait_event = 'advisory'\") == 1 ]] || grep -q '^@@done$' '$D/build.out'" 30 || bail "CIC did not reach spill compaction"
[[ $(sess_count em em_build "wait_event = 'advisory'") == 1 ]] || bail "$(tail -8 "$D/build.out")"
phase=$(sql em "
	SELECT p.phase FROM pg_stat_progress_create_index p JOIN pg_stat_activity a USING (pid)
	WHERE a.application_name = 'em_build'")
check "CIC reached compaction while writing parts ($phase)" test "$phase" = "building index: writing parts"
sql em "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name = 'em_build'" >/dev/null || bail "could not cancel"
wait_for "grep -q '^@@done$' '$D/build.out'" 2 || bail "CIC did not cancel while the compaction gate was held" # cancellation needs no progress from the gate holder
check "CIC canceled inside spill compaction" grep -q 'canceling statement due to user request' "$D/build.out"
sess_close build
sess_close gate
check "canceled spill files are gone" test "$(sql em 'SELECT count(*) FROM pg_ls_tmpdir()')" = 0

sql em "DROP INDEX facts_idx" "$settings SET client_min_messages = debug1;" "$ddl" >"$D/rebuild.out" 2>&1 || bail "$(tail -12 "$D/rebuild.out")"
read -r spills records bytes segments < <(awk '/sift entity-month spill:/ {n++; rows+=$5; segments+=$7; bytes+=$9} END {print n+0,rows+0,bytes+0,segments+0}' "$D/rebuild.out")
check "rebuild spilled many entity-month batches ($spills)" test "$spills" -ge 64
check "spill writes stay within the fixture bound ($records records, $bytes bytes)" \
	test "$records" -le $((192 * 4)) -a "$bytes" -gt 0 -a "$bytes" -le 32768 -a "$segments" -eq 0
track_seal em facts_idx
check "rebuild verifies" test "$(sql em "SELECT count(*) FROM sift.check('facts_idx', true)")" = 0
check "indexed scope counts equal the heap join" test "$(sql em "SET sift.enable_agg = off" "
	WITH summary AS (SELECT scope_key, rows FROM sift._test_f2_scope_keys('facts_idx', 0)),
	     truth AS (SELECT grp AS scope_key, count(*) AS rows FROM facts JOIN entities ON entities.id = facts.entity_id GROUP BY grp)
	SELECT NOT EXISTS (SELECT * FROM summary FULL JOIN truth USING (scope_key) WHERE summary.rows IS DISTINCT FROM truth.rows)")" = t

finish
