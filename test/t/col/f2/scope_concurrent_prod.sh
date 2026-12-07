#!/usr/bin/env bash
# tap: pooled
# Production-readiness concurrent multi-session regression test covering:
#   (a) Parallel CREATE INDEX CONCURRENTLY (max_parallel_maintenance_workers = 2) on a scoped
#       sift_col index while concurrent sessions execute INSERT/DELETE on facts and entity_groups:
#       zero writer block, zero holds() discard (fused >= 1, declined = 0, reread_granules = 0),
#       valid TRACK_SEAL online completion, zero blackout, and bit-exact parity vs PG SeqScan.
#   (b) Concurrent L0 slab flush + compaction + live scoped queries across sessions:
#       0 unexpected fallback queries and 0 dropped/double-counted rows (exact REPEATABLE READ
#       differential parity vs PG SeqScan).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 17
node_init scp 0 "autovacuum = off
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.test_create_format1 = off
max_parallel_maintenance_workers = 2
min_parallel_table_scan_size = 0"
node_start scp || bail "start failed"
D=$(dir scp)

sql scp "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE FUNCTION _track_seal_step(regclass, int8) RETURNS text AS 'pg_sift', 'sift_test_f2_track_seal_step' LANGUAGE C STRICT" \
	"CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO entity_groups SELECT e, 1 + ((e - 1) * 16) / 400 FROM generate_series(1, 400) e" \
	"CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid')" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, metrics int NOT NULL) WITH (autovacuum_enabled = false, parallel_workers = 2)" \
	"INSERT INTO facts SELECT i, 1 + ((i * 521) % 400), timestamptz '2026-01-01 00:00:00+00' + (i % 180) * interval '1 day' + (i % 86400) * interval '1 second', i % 500 FROM generate_series(1, 32000) i" \
	"VACUUM (FREEZE, ANALYZE) facts, entity_groups" >/dev/null || bail "setup failed"

gate_waiting() {
	[[ $(sql scp "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = x'51F7'::int AND objid = $1 AND objsubid = 2 AND NOT granted") -ge 1 ]]
}

# ============================================================================
# Part (a): Parallel CIC + concurrent INSERT/DELETE on facts & entity_groups
# ============================================================================
sess_open scp gates
sess_say gates "SELECT pg_advisory_lock(x'51F7'::int, 8), pg_advisory_lock(x'51F7'::int, 20); SELECT 'gates_locked';"
wait_for "grep -qx gates_locked '$D/gates.out'" 20 || bail "gates lock failed"

sess_open scp cic
sess_say cic "SET sift.test_create_format1 = off; SET sift.test_build_gate = on;" \
	"SET maintenance_work_mem = '2MB'; SET max_parallel_maintenance_workers = 2; SET min_parallel_table_scan_size = 0;" \
	"SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL;" \
	"CREATE INDEX CONCURRENTLY facts_cic ON facts USING sift_col (id, entity_id, event_date, metrics) WITH (key_order = 'entity_id, event_date', track_changes = 'ctid', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');" \
	"SELECT 'BSTATS:' || workers_launched || '|' || parts_written FROM sift._test_build_stats();" \
	"SELECT 'INFO:' || sift._test_f2_scope_info('facts_cic', 0);" \
	"SELECT 'cic_done';"

# Gate 8: Phase 1 parts + fused summary finished, BEFORE track_install (no ShareRowExclusiveLock yet).
wait_for "gate_waiting 8" 30 || bail "cic did not reach gate 8"

sre_count=$(sql scp "SELECT count(*) FROM pg_locks WHERE relation = 'facts'::regclass AND mode = 'ShareRowExclusiveLock'")
check "no ShareRowExclusiveLock on facts at gate 8 (got $sre_count)" test "$sre_count" = "0"

# Concurrent writers on facts and entity_groups must not block at gate 8.
sql scp "SET lock_timeout = '2s'" "INSERT INTO facts SELECT 50000 + g, 1 + (g % 400), timestamptz '2026-06-01 00:00:00+00' + g * interval '1 minute', 40 + (g % 50) FROM generate_series(1, 60) g; DELETE FROM facts WHERE id BETWEEN 101 AND 140; SELECT 'ok'" >"$D/w1_facts.out" 2>"$D/w1_facts.err" &  # timeout-ok: concurrent DML must not wait for CIC before track_install; the lock_timeout makes a wait an error
wf1=$!
sql scp "SET lock_timeout = '2s'" "INSERT INTO entity_groups VALUES (401, 1), (402, 2); DELETE FROM entity_groups WHERE entity_id = 400 AND group_id = 16; SELECT 'ok'" >"$D/w1_groups.out" 2>"$D/w1_groups.err" &  # timeout-ok: concurrent entity_groups DML must not wait for CIC; the lock_timeout makes a wait an error
wg1=$!
wait "$wf1"; wf1_rc=$?
wait "$wg1"; wg1_rc=$?
check "concurrent facts INSERT/DELETE succeeds without blocking at gate 8" test "$wf1_rc" -eq 0 -a "$(tail -n 1 "$D/w1_facts.out")" = "ok"
check "concurrent entity_groups INSERT/DELETE succeeds without blocking at gate 8" test "$wg1_rc" -eq 0 -a "$(tail -n 1 "$D/w1_groups.out")" = "ok"

sess_say gates "SELECT pg_advisory_unlock(x'51F7'::int, 8); SELECT 'gate8_unlocked';"
wait_for "grep -qx gate8_unlocked '$D/gates.out'" 20 || bail "gate 8 unlock failed"

# Gate 20: Phase 2 validation (indisready=t, indisvalid=f, ShareUpdateExclusiveLock held by CIC).
wait_for "gate_waiting 20" 30 || bail "cic did not reach gate 20"

seal_busy=$(sql scp "SELECT _track_seal_step('facts_cic', 120)")
check "TRACK_SEAL stays busy while parallel CIC holds ShareUpdateExclusiveLock (got $seal_busy)" test "$seal_busy" = "busy"

# Concurrent writers on facts and entity_groups must not block during Phase 2 validation.
sql scp "SET lock_timeout = '2s'" "INSERT INTO facts SELECT 51000 + g, 1 + (g % 402), timestamptz '2026-06-15 00:00:00+00' + g * interval '1 minute', 80 + (g % 50) FROM generate_series(1, 60) g; DELETE FROM facts WHERE id BETWEEN 201 AND 240; SELECT 'ok'" >"$D/w2_facts.out" 2>"$D/w2_facts.err" &  # timeout-ok: concurrent DML must not wait for CIC during Phase 2; the lock_timeout makes a wait an error
wf2=$!
sql scp "SET lock_timeout = '2s'" "INSERT INTO entity_groups VALUES (403, 3), (404, 4); DELETE FROM entity_groups WHERE entity_id = 399 AND group_id = 16; SELECT 'ok'" >"$D/w2_groups.out" 2>"$D/w2_groups.err" &  # timeout-ok: concurrent entity_groups DML must not wait for CIC during Phase 2; the lock_timeout makes a wait an error
wg2=$!
wait "$wf2"; wf2_rc=$?
wait "$wg2"; wg2_rc=$?
check "concurrent facts INSERT/DELETE succeeds without blocking at gate 20" test "$wf2_rc" -eq 0 -a "$(tail -n 1 "$D/w2_facts.out")" = "ok"
check "concurrent entity_groups INSERT/DELETE succeeds without blocking at gate 20" test "$wg2_rc" -eq 0 -a "$(tail -n 1 "$D/w2_groups.out")" = "ok"

sess_say gates "SELECT pg_advisory_unlock(x'51F7'::int, 20); SELECT 'gate20_unlocked';"
wait_for "grep -qx gate20_unlocked '$D/gates.out'" 20 || bail "gate 20 unlock failed"
sess_close gates

wait_for "grep -qx cic_done '$D/cic.out'" 45 || bail "cic did not finish: $(tail -20 "$D/cic.out")"
BSTATS_LINE=$(sed -n 's/^BSTATS://p' "$D/cic.out" | tail -n 1)
INFO_LINE=$(sed -n 's/^INFO://p' "$D/cic.out" | tail -n 1)
sess_close cic

IFS='|' read -r b_workers b_parts <<<"$BSTATS_LINE"
fused_cnt=$(sed -n 's/.*fused=\([0-9]*\).*/\1/p' <<<"$INFO_LINE")
declined_cnt=$(sed -n 's/.*declined=\([0-9]*\).*/\1/p' <<<"$INFO_LINE")
reread_cnt=$(sed -n 's/.*reread_granules=\([0-9]*\).*/\1/p' <<<"$INFO_LINE")
prebuilt_str=$(sed -n 's/.*prebuilt=\([0-9/]*\).*/\1/p' <<<"$INFO_LINE")
diag "parallel CIC: workers=$b_workers parts=$b_parts fused=$fused_cnt declined=$declined_cnt reread=$reread_cnt prebuilt=$prebuilt_str"

check "parallel CIC index is valid and ready" \
	test "$(sql scp "SELECT indisvalid AND indisready FROM pg_index WHERE indexrelid = 'facts_cic'::regclass")" = "t"
check "parallel CIC launched workers (got ${b_workers:-0} >= 1)" \
	test "${b_workers:-0}" -ge 1
check "parallel CIC fused scope had zero holds() discard (fused=${fused_cnt:-0} declined=${declined_cnt:-9} reread=${reread_cnt:-9})" \
	test "${fused_cnt:-0}" -ge 1 -a "${declined_cnt:-9}" -eq 0 -a "${reread_cnt:-9}" -eq 0
check "parallel CIC patched prebuilt summary cleanly (prebuilt=$prebuilt_str)" \
	test "$prebuilt_str" = "0/1/0"

wait_for "[[ \$(sql scp \"SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_cic')\") == t ]]" 20
check "TRACK_SEAL sealed facts_cic online after parallel CIC" \
	test "$(sql scp "SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_cic')")" = "t"

parity_check() {
	local q=$1
	sql scp "BEGIN ISOLATION LEVEL REPEATABLE READ;
		SET LOCAL sift.enable_agg = on; SET LOCAL sift.agg_force = on;
		CREATE TEMP TABLE _a ON COMMIT DROP AS $q;
		SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off; SET LOCAL enable_indexonlyscan = off;
		CREATE TEMP TABLE _b ON COMMIT DROP AS $q;
		SELECT CASE WHEN (SELECT coalesce(string_agg(r::text, '|' ORDER BY r::text), '') FROM _a r)
		               = (SELECT coalesce(string_agg(r::text, '|' ORDER BY r::text), '') FROM _b r)
		            AND (SELECT count(*) FROM _b) > 0 THEN 'same' ELSE 'diff' END;
		COMMIT;" | tail -n 1
}

check "post-CIC bit-exact parity vs PG SeqScan (grouped + filtered)" \
	test "$(parity_check "SELECT g.group_id, count(*), sum(f.metrics), min(f.id), max(f.id) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id GROUP BY 1 ORDER BY 1")" = "same"
check "post-CIC sift.check(heapallindexed => true) reports 0 problems" \
	test "$(sql scp "SELECT count(*) FROM sift.check('facts_cic', true, 50)")" = "0"

# ============================================================================
# Part (b): Concurrent L0 flush + compaction + live scoped queries
# ============================================================================
# Writer session:
#   Rounds 1..3: INSERT + DELETE + entity_groups edit + L0 slab flush (unnamed flushed parts + live overlay).
#   Fold (kind 2) + Rounds 4..6: INSERT (live L0 slab overlay) + compaction (kind 3) merging named + unnamed parts
#   under the compaction bridge concurrently with live scoped queries.
sql scp <<'SQL' >"$D/writer.out" 2>"$D/writer.err" &
\set ON_ERROR_STOP on
DO $$
DECLARE
	r int;
	pid bigint;
	klo bigint;
BEGIN
	FOR r IN 1..3 LOOP
		INSERT INTO facts
		SELECT 60000 + r * 1000 + g, 1 + ((g * 13 + r) % 404),
		       timestamptz '2026-07-01 00:00:00+00' + (r * 10 + g) * interval '1 minute',
		       100 + ((g * 7 + r) % 400)
		FROM generate_series(1, 200) g;
		DELETE FROM facts WHERE id BETWEEN (r * 400 + 1) AND (r * 400 + 150);
		IF r % 2 = 1 THEN
			INSERT INTO entity_groups VALUES (404 + r, 1 + (r % 16)) ON CONFLICT DO NOTHING;
		ELSE
			DELETE FROM entity_groups WHERE entity_id = 404 + (r - 1);
		END IF;
		COMMIT;
		FOR pid, klo IN SELECT part_id, key_lo FROM sift._test_f2_partitions('facts_cic') LOOP
			PERFORM sift._test_f2_slab_flush('facts_cic', pid, klo);
		END LOOP;
		COMMIT;
	END LOOP;
	PERFORM sift._test_maint_enqueue('facts_cic', 2);
	COMMIT;
	FOR r IN 4..6 LOOP
		INSERT INTO facts
		SELECT 60000 + r * 1000 + g, 1 + ((g * 13 + r) % 404),
		       timestamptz '2026-07-15 00:00:00+00' + (r * 10 + g) * interval '1 minute',
		       100 + ((g * 7 + r) % 400)
		FROM generate_series(1, 40) g;
		COMMIT;
		PERFORM sift._test_maint_enqueue('facts_cic', 3);
		COMMIT;
	END LOOP;
END $$;
SELECT 'writer_done';
SQL
writer_pid=$!

# Reader session: runs concurrently with writer + async fold/compaction, checking zero fallback and
# exact REPEATABLE READ differential parity vs PG SeqScan on every iteration.
{
	cat <<'SQL'
\set ON_ERROR_STOP on
CREATE TEMP TABLE _rstats (fallbacks int, mismatches int, iters int, reasons text);
INSERT INTO _rstats VALUES (0, 0, 0, '');
SQL
	for _ in $(seq 1 18); do
		cat <<'SQL'
BEGIN ISOLATION LEVEL REPEATABLE READ;
DO $$
DECLARE
	q_sum text := 'SELECT count(*) AS n, coalesce(sum(f.metrics), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1';
	q_scan text := 'SELECT g.group_id, count(*) AS n, coalesce(sum(f.metrics), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (2, 3, 4) AND f.metrics >= 100 GROUP BY 1 ORDER BY 1';
	j1 jsonb; j2 jsonb;
	a1 text; b1 text; a2 text; b2 text;
	fb int := 0; mm int := 0;
	rs text := '';
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q_sum INTO j1;
	IF NOT (jsonb_path_exists(j1, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
	        AND jsonb_path_exists(j1, '$.**."Scope Source" ? (@ == "Stored summary")')
	        AND NOT jsonb_path_exists(j1, '$.**."Scope Fallback"')) THEN
		rs := rs || ' [q_sum:' || coalesce(j1->0->'Plan'->>'Custom Plan Provider', '?') || '/' || coalesce(j1->0->'Plan'->>'Scope Source', '?') || '/' || coalesce(j1->0->'Plan'->>'Scope Fallback', '?') || ']';
		fb := fb + 1;
	END IF;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q_scan INTO j2;
	IF NOT (jsonb_path_exists(j2, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Scan" || @ == "Sift Scope Summary" || @ == "Sift Aggregate")')
	        AND NOT jsonb_path_exists(j2, '$.**."Scope Fallback"')) THEN
		rs := rs || ' [q_scan:' || coalesce(j2->0->'Plan'->>'Custom Plan Provider', '?') || '/' || coalesce(j2->0->'Plan'->>'Scope Source', '?') || '/' || coalesce(j2->0->'Plan'->>'Scope Fallback', '?') || ']';
		fb := fb + 1;
	END IF;
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''') FROM (' || q_sum || ') r' INTO a1;
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''') FROM (' || q_scan || ') r' INTO a2;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''') FROM (' || q_sum || ') r' INTO b1;
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''') FROM (' || q_scan || ') r' INTO b2;
	IF a1 IS DISTINCT FROM b1 OR a2 IS DISTINCT FROM b2 THEN
		mm := mm + 1;
	END IF;
	UPDATE _rstats SET fallbacks = fallbacks + fb, mismatches = mismatches + mm, iters = iters + 1, reasons = reasons || rs;
END $$;
COMMIT;
SQL
	done
	echo "SELECT 'READER:' || iters || '|' || fallbacks || '|' || mismatches || '|' || reasons FROM _rstats;"
} | sql scp >"$D/reader.out" 2>"$D/reader.err" &
reader_pid=$!

wait "$writer_pid"; writer_rc=$?
wait "$reader_pid"; reader_rc=$?
[[ $writer_rc -eq 0 ]] || diag "writer err: $(cat "$D/writer.err")"
[[ $reader_rc -eq 0 ]] || diag "reader err: $(cat "$D/reader.err")"
wait_stable scp "SELECT count(*) FROM sift.parts('facts_cic')" 20 || bail "maint workers did not settle: $(sql scp 'SELECT * FROM sift._test_maint_stats()')"

READER_LINE=$(sed -n 's/^READER://p' "$D/reader.out" | tail -n 1)
IFS='|' read -r r_iters r_fallbacks r_mismatches r_reasons <<<"$READER_LINE"
diag "concurrent flush/compact/query: writer_rc=$writer_rc reader_rc=$reader_rc iters=$r_iters fallbacks=$r_fallbacks mismatches=$r_mismatches reasons=$r_reasons"

check "concurrent writer + L0 flush + compaction completed cleanly" \
	test "$writer_rc" -eq 0 -a "$(tail -n 1 "$D/writer.out")" = "writer_done"
check "concurrent live scoped queries had 0 fallbacks and 0 parity mismatches ($READER_LINE)" \
	test "$reader_rc" -eq 0 -a "${r_iters:-0}" -eq 18 -a "${r_fallbacks:-9}" -eq 0 -a "${r_mismatches:-9}" -eq 0
check "final post-compaction parity and sift.check clean" \
	test "$(parity_check "SELECT g.group_id, count(*), sum(f.metrics) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id GROUP BY 1 ORDER BY 1")" = "same" \
	-a "$(sql scp "SELECT count(*) FROM sift.check('facts_cic', true, 50)")" = "0"

step_plan=$(sql scp <<'SQL'
\set ON_ERROR_STOP on
SET sift.async_maintenance = off;
CREATE TABLE split_facts (id int, entity_id int NOT NULL, event_date timestamptz, metrics int);
CREATE INDEX split_facts_scope ON split_facts USING sift_col (id, entity_id, event_date, metrics)
	WITH (key_order = 'entity_id, event_date', track_changes = 'ctid', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
SELECT sift._test_f2_split_many('split_facts_scope', 1, NULL, 1, 100);
DO $$
BEGIN
	FOR batch IN 0..1 LOOP
		INSERT INTO split_facts
		SELECT i, CASE i % 2 WHEN 0 THEN 1 ELSE 101 END, timestamptz '2026-01-01 00:00:00+00' + i * interval '1 second', i
		FROM generate_series(1 + batch * 100, (batch + 1) * 100) i;
		COMMIT;
		PERFORM sift._test_f2_slab_flush('split_facts_scope', part_id, key_lo)
		FROM sift._test_f2_partitions('split_facts_scope') WHERE has_slab;
		COMMIT;
	END LOOP;
END $$;
INSERT INTO entity_groups VALUES (500, 1);
SELECT sift._test_f2_scope_refresh('split_facts_scope');
SET sift.test_limits = 'compact_l0_max=2';
SELECT sift._test_f2_compact_step('split_facts_scope', 0, 1);
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF)
SELECT count(*), sum(f.metrics) FROM split_facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1;
SQL
) || bail "split compaction setup failed"
step=$(grep -x more <<<"$step_plan")
source=$(sed -n 's/^ *Scope Source: //p' <<<"$step_plan")
check "scope summary stays readable after an unfinished compaction step ($step|$source)" \
	test "$step" = more -a "$source" = "Stored summary"

finish
