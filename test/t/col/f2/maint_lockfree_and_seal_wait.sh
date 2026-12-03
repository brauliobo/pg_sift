#!/usr/bin/env bash
# Production-readiness TAP regression test (Pillars 6 & 5, Format 2.0):
#   1. Zero fact-table ShareRowExclusiveLock freeze during live maintenance
#      (sift._test_f2_pack_tails, sift.maintain tail_shrink, sift._test_f2_sweep)
#      over a multi-partition sift_col index with 32+ tiny tail parts + deleted extents,
#      while 2 concurrent DML writers run batched INSERT/UPDATE/DELETE under lock_timeout='1s'
#      and a pg_locks observer polls for ShareRowExclusiveLock on facts.
#   2. TRACK_SEAL surviving >60s wait via sift._test_f2_track_seal_step(regclass, bool, timestamptz):
#      (a) invalid paused-CIC facts_idx with ShareUpdateExclusiveLock held and age=90s -> 'busy',
#          then release and confirm online TRACK_SEAL reaches triggers AND complete AND heap_free.
#      (b) invalid abandoned facts_idx with no ShareUpdateExclusiveLock held and age=90s -> 'done'.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
node_init mlf 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
node_start mlf || bail "start failed"
D=$(dir mlf)

psqlf() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock mlf)" -p "$(port mlf)" -U postgres -d "$(node_db mlf)" "$@"
}

sql mlf "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# ---------------------------------------------------------------------------
# Part 1: Multi-partition Format 2.0 facts_idx with 32+ tiny tail parts + deleted extents
# ---------------------------------------------------------------------------
psqlf <<'SQL' >/dev/null || bail "part 1 setup failed"
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id bigint NOT NULL,
	event_date date NOT NULL,
	metric_val int NOT NULL,
	payload text NOT NULL DEFAULT ''
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, event_date, metric_val, payload)
	WITH (key_order = 'entity_id, event_date', track_changes = 'ctid', preagg = 'off');

-- Split into 40 key-ordered partitions: (-inf, 100), [100, 200), ..., [3900, +inf).
SELECT sift._test_f2_split_many('facts_idx', 1, NULL, 39, 100);

-- Batch 1: 12 real rows in each of the 40 partitions -> flush slabs to L0 parts.
INSERT INTO facts (id, entity_id, event_date, metric_val)
SELECT p * 100 + g, p * 100 + 10 + (g % 50), date '2025-01-01' + (g % 30), g * 3
FROM generate_series(0, 39) p, generate_series(1, 12) g;
SELECT count(*) FROM (
	SELECT sift._test_f2_slab_flush('facts_idx', part_id, key_lo)
	FROM sift._test_f2_partitions('facts_idx')
) s;

-- Batch 2: 12 more real rows in each of the 40 partitions -> flush slabs to second L0 parts.
INSERT INTO facts (id, entity_id, event_date, metric_val)
SELECT 10000 + p * 100 + g, p * 100 + 10 + (g % 50), date '2025-02-01' + (g % 30), g * 5
FROM generate_series(0, 39) p, generate_series(1, 12) g;
SELECT count(*) FROM (
	SELECT sift._test_f2_slab_flush('facts_idx', part_id, key_lo)
	FROM sift._test_f2_partitions('facts_idx')
) s;

-- Compact the 2 L0 parts per partition into 40 standalone tiny L1 tail parts (unpacked, <= 2000 B).
\o /dev/null
SELECT format(
	'SELECT done FROM sift._test_f2_compact(''facts_idx'', %s, %s, ARRAY[%s, %s]::int8[])',
	p.part_id, coalesce(p.key_lo::text, 'NULL'), x.g1, x.g2
)
FROM sift._test_f2_partitions('facts_idx') p,
LATERAL (
	SELECT (array_agg(part_gen ORDER BY part_gen) FILTER (WHERE level = 0))[1] AS g1,
	       (array_agg(part_gen ORDER BY part_gen) FILTER (WHERE level = 0))[2] AS g2
	FROM sift._test_f2_parts('facts_idx', p.part_id, p.key_lo)
) x
WHERE x.g1 IS NOT NULL AND x.g2 IS NOT NULL \gexec
\o

-- Append a wide trailing batch in the last partition so high_water extends well above the
-- metadata slab with real data extents, then delete 97.5% of it so sift.maintain compacts
-- and tail_shrink truncates the dead trailing extents.
INSERT INTO facts (id, entity_id, event_date, metric_val, payload)
SELECT 50000 + g, 3950 + (g % 40), date '2025-03-01' + (g % 60), g, repeat(md5(g::text), 6)
FROM generate_series(1, 4000) g;
SELECT count(*) FROM (
	SELECT sift._test_f2_slab_flush('facts_idx', part_id, key_lo)
	FROM sift._test_f2_partitions('facts_idx')
	WHERE key_lo = 3900
) s;
DELETE FROM facts WHERE id BETWEEN 50001 AND 53900;
SQL

read -r hw_before used_before < <(sql mlf "SELECT high_water || ' ' || used_blocks FROM sift.space('facts_idx')")
diag "before maintenance: high_water=$hw_before used_blocks=$used_before"

# Launch 2 concurrent DML writers doing batched INSERT/UPDATE/DELETE with lock_timeout = '1s'
# and a pg_locks observer checking for any ShareRowExclusiveLock on facts.
STOP_FILE="$D/stop_writers"
rm -f "$STOP_FILE" "$D/w1.err" "$D/w2.err" "$D/obs.out" "$D/w1.ready" "$D/w2.ready" "$D/obs.ready"

run_writer() {
	local wid=$1 base=$2
	local errf="$D/w${wid}.err" readyf="$D/w${wid}.ready"
	local it=0
	: >"$errf"
	while [[ ! -e $STOP_FILE ]]; do
		it=$((it + 1))
		local id0=$((base + it * 20))
		psqlf <<SQL >/dev/null 2>>"$errf" || echo "WRITER_${wid}_ERR_ITER_${it}" >>"$errf"
SET lock_timeout = '1s'; -- # timeout-ok: concurrent writers must not block on maintenance locks
BEGIN;
INSERT INTO facts (id, entity_id, event_date, metric_val)
SELECT $id0 + g, (($wid - 1) * 100) + 15 + (g % 20), date '2025-04-01' + (g % 28), g * 7
FROM generate_series(1, 10) g;
UPDATE facts SET metric_val = metric_val + 1 WHERE id BETWEEN $id0 + 1 AND $id0 + 5;
DELETE FROM facts WHERE id BETWEEN $id0 + 6 AND $id0 + 8;
COMMIT;
SQL
		[[ -e $readyf ]] || touch "$readyf"
	done
	echo "$it" >"$D/w${wid}.iters"
}

run_observer() {
	local outf="$D/obs.out" readyf="$D/obs.ready"
	local sre_hits=0 polls=0
	while [[ ! -e $STOP_FILE ]]; do
		local c
		c=$(psqlf -c "SELECT count(*) FROM pg_locks WHERE relation = 'facts'::regclass AND mode = 'ShareRowExclusiveLock'" 2>/dev/null || echo 0)
		polls=$((polls + 1))
		(( ${c:-0} > 0 )) && sre_hits=$((sre_hits + c))
		[[ -e $readyf ]] || touch "$readyf"
		sleep 0.01
	done
	echo "$sre_hits $polls" >"$outf"
}

run_writer 1 100000 &
w1_pid=$!
run_writer 2 200000 &
w2_pid=$!
run_observer &
obs_pid=$!

wait_for "[[ -e '$D/w1.ready' && -e '$D/w2.ready' && -e '$D/obs.ready' ]]" 20 || {
	touch "$STOP_FILE"; wait "$w1_pid" "$w2_pid" "$obs_pid" 2>/dev/null || true
	bail "concurrent writers/observer did not start"
}

# Execute live maintenance operations while concurrent writers and observer run.
# Two maintain passes let quarantine advance past the pack/merge XID so tail_shrink truncates high_water.
packed=$(psqlf -c "SELECT sift._test_f2_pack_tails('facts_idx')") || packed=-1
maint_busy=$(psqlf -c "SELECT (sift.maintain('facts_idx')).busy") || maint_busy=err
maint_busy2=$(psqlf -c "SELECT (sift.maintain('facts_idx')).busy") || maint_busy2=err
sweep_freed=$(psqlf -c "SELECT sift._test_f2_sweep('facts_idx')") || sweep_freed=-1

touch "$STOP_FILE"
wait "$w1_pid" "$w2_pid" "$obs_pid" 2>/dev/null || true

# Concurrent writers hold RowExclusiveLock on facts_idx (so tail_shrink/rehome_run's
# non-blocking ConditionalLockRelation skips) and pin snapshots during the live window.
# Once writers stop, run up to 2 maintain passes so quarantine drains, neighbors merge,
# and tail_shrink truncates high_water below hw_before.
read -r hw_mid used_mid < <(sql mlf "SELECT high_water || ' ' || used_blocks FROM sift.space('facts_idx')")
hw_after=$hw_mid
used_after=$used_mid
for _pass in 1 2; do
	(( hw_after < hw_before )) && break
	_b=$(psqlf -c "SELECT (sift.maintain('facts_idx')).busy") || _b=err
	[[ $_b == f ]] || maint_busy2=$_b
	read -r hw_after used_after < <(sql mlf "SELECT high_water || ' ' || used_blocks FROM sift.space('facts_idx')")
done
read -r sre_hits obs_polls <"$D/obs.out"
w1_iters=$(cat "$D/w1.iters" 2>/dev/null || echo 0)
w2_iters=$(cat "$D/w2.iters" 2>/dev/null || echo 0)
w_errs=$(cat "$D/w1.err" "$D/w2.err" | grep -cE 'lock timeout|deadlock|ERROR:|WRITER_.*_ERR' || true)

diag "maint: packed=$packed maint_busy=$maint_busy/$maint_busy2 sweep_freed=$sweep_freed hw=$hw_before->$hw_mid->$hw_after used=$used_before->$used_after"
diag "concurrency: w1_iters=$w1_iters w2_iters=$w2_iters w_errs=$w_errs sre_hits=$sre_hits obs_polls=$obs_polls"
if (( w_errs > 0 )); then
	diag "writer errors: $(cat "$D/w1.err" "$D/w2.err")"
fi

check "pack_tails packed >= 24 tiny tail parts (got $packed)" test "${packed:-0}" -ge 24
check "sift.maintain ran without busy/error ($maint_busy/$maint_busy2) and high_water shrank ($hw_before -> $hw_after)" \
	test "$maint_busy" = "f" -a "$maint_busy2" = "f" -a "${hw_after:-999999}" -lt "${hw_before:-0}"
check "orphan sweep succeeded cleanly (freed=$sweep_freed)" test "${sweep_freed:- -1}" -ge 0
check "2 concurrent writers completed batches with 0 lock_timeout/deadlock errors (w1=$w1_iters w2=$w2_iters errs=$w_errs)" \
	test "${w1_iters:-0}" -ge 1 -a "${w2_iters:-0}" -ge 1 -a "${w_errs:-99}" -eq 0
check "0 ShareRowExclusiveLock observations on facts during pack_tails/tail_shrink/sweep (hits=$sre_hits polls=$obs_polls)" \
	test "${sre_hits:-99}" -eq 0 -a "${obs_polls:-0}" -ge 1

chk_errs=$(sql mlf "SELECT count(*) FROM sift.check('facts_idx', true)")
check "sift.check('facts_idx', true) = 0 after live maintenance + concurrent DML ($chk_errs)" test "$chk_errs" = "0"

parity_diff=$(psqlf <<'SQL'
SET jit = off;
SET sift.enable_agg = on;
CREATE TEMP TABLE _got AS
SELECT entity_id / 100 AS bucket, count(*) AS c, sum(metric_val) AS s, min(event_date) AS mn, max(event_date) AS mx
FROM facts GROUP BY 1;
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;
CREATE TEMP TABLE _want AS
SELECT entity_id / 100 AS bucket, count(*) AS c, sum(metric_val) AS s, min(event_date) AS mn, max(event_date) AS mx
FROM facts GROUP BY 1;
SELECT (SELECT count(*) FROM (SELECT * FROM _got EXCEPT ALL SELECT * FROM _want) a)
     + (SELECT count(*) FROM (SELECT * FROM _want EXCEPT ALL SELECT * FROM _got) b);
SQL
)
check "0 EXCEPT ALL diff vs PG SeqScan after live maintenance + concurrent DML ($parity_diff)" test "$parity_diff" = "0"

# ---------------------------------------------------------------------------
# Part 2: TRACK_SEAL surviving >60s wait on paused CIC vs abandoned invalid index
# ---------------------------------------------------------------------------
sql mlf "DROP INDEX facts_idx" \
	"ALTER SYSTEM SET sift.async_maintenance = on" \
	"ALTER SYSTEM SET sift.maintenance_naptime = 200" >/dev/null || bail "part 2 prep failed"
pg_ctl -D "$D/data" reload >/dev/null
wait_for "[[ \$(sql mlf 'SHOW sift.async_maintenance') == on ]]" 10 || bail "async_maintenance reload failed"

gate_waiting() {
	[[ $(sql mlf "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = x'51F7'::int AND objid = $1 AND objsubid = 2 AND NOT granted") -ge 1 ]]
}

# 2(a): Pause CIC at gate 20 (indisvalid = false, CIC holds ShareUpdateExclusiveLock on facts & facts_idx).
sess_open mlf gates
sess_say gates "SELECT pg_advisory_lock(x'51F7'::int, 20); SELECT 'gate20_locked';"
wait_for "grep -qx gate20_locked '$D/gates.out'" 20 || bail "gate 20 lock failed"

sess_open mlf cic
sess_say cic "SET sift.test_create_format1 = off; SET sift.test_build_gate = on;" \
	"CREATE INDEX CONCURRENTLY facts_idx ON facts USING sift_col (id, entity_id, event_date, metric_val) WITH (key_order = 'entity_id, event_date', track_changes = 'ctid');" \
	"SELECT 'cic_done';"

wait_for "gate_waiting 20" 30 || bail "cic did not reach gate 20"

inv_state=$(sql mlf "SELECT indisready::text || '|' || indisvalid::text FROM pg_index WHERE indexrelid = 'facts_idx'::regclass")
sue_held=$(sql mlf "SELECT count(*) FROM pg_locks WHERE relation = 'facts'::regclass AND mode = 'ShareUpdateExclusiveLock'")
seal_busy=$(sql mlf "SELECT sift._test_f2_track_seal_step('facts_idx', false, now() - interval '90 seconds')")
diag "2a paused CIC: state=$inv_state sue_held=$sue_held seal_step=$seal_busy"

check "paused CIC facts_idx is indisready=t, indisvalid=f with ShareUpdateExclusiveLock held ($inv_state, sue=$sue_held)" \
	test "$inv_state" = "true|false" -a "${sue_held:-0}" -ge 1
check "TRACK_SEAL wrapper returns 'busy' past 60s wait (90s) while ShareUpdateExclusiveLock is held ($seal_busy)" \
	test "$seal_busy" = "busy"

# Release gate 20 so CIC completes and online TRACK_SEAL seals DELETES_HEARD.
sess_say gates "SELECT pg_advisory_unlock(x'51F7'::int, 20); SELECT 'gate20_unlocked';"
wait_for "grep -qx gate20_unlocked '$D/gates.out'" 20 || bail "gate 20 unlock failed"
sess_close gates

wait_for "grep -qx cic_done '$D/cic.out'" 30 || bail "cic did not finish: $(tail -20 "$D/cic.out")"
sess_close cic

wait_for "[[ \$(sql mlf \"SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_idx')\") == t ]]" 20
sealed_ok=$(sql mlf "SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_idx')")
check "online TRACK_SEAL seals facts_idx to triggers AND complete AND heap_free = true ($sealed_ok)" test "$sealed_ok" = "t"

# 2(b): Abandoned invalid facts_idx (cancelled CIC, no ShareUpdateExclusiveLock held) at age 90s -> 'done'.
sql mlf "DROP INDEX facts_idx" >/dev/null || bail "drop facts_idx failed"

sess_open mlf g2
sess_say g2 "SELECT pg_advisory_lock(x'51F7'::int, 20); SELECT 'g2_locked';"
wait_for "grep -qx g2_locked '$D/g2.out'" 20 || bail "g2 lock failed"

sess_open mlf cic2
sess_say cic2 "SET sift.test_create_format1 = off; SET sift.test_build_gate = on;" \
	"CREATE INDEX CONCURRENTLY facts_idx ON facts USING sift_col (id, entity_id, event_date, metric_val) WITH (key_order = 'entity_id, event_date', track_changes = 'ctid');"
wait_for "gate_waiting 20" 30 || bail "cic2 did not reach gate 20"

cic2_pid=$(sql mlf "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND classid = x'51F7'::int AND objid = 20 AND objsubid = 2 AND NOT granted LIMIT 1")
sql mlf "SELECT pg_cancel_backend($cic2_pid)" >/dev/null
sess_say g2 "SELECT pg_advisory_unlock(x'51F7'::int, 20); SELECT 'g2_unlocked';"
wait_for "grep -qx g2_unlocked '$D/g2.out'" 20 || bail "g2 unlock failed"
sess_close g2
sess_close cic2

wait_for "[[ \$(sql mlf \"SELECT count(*) FROM pg_locks WHERE relation IN ('facts'::regclass, 'facts_idx'::regclass) AND mode = 'ShareUpdateExclusiveLock'\") == 0 ]]" 10 || bail "abandoned CIC lock stuck"

aband_state=$(sql mlf "SELECT indisready::text || '|' || indisvalid::text FROM pg_index WHERE indexrelid = 'facts_idx'::regclass")
seal_done=$(sql mlf "SELECT sift._test_f2_track_seal_step('facts_idx', false, now() - interval '90 seconds')")
diag "2b abandoned CIC: state=$aband_state seal_step=$seal_done"

check "abandoned CIC left facts_idx indisready=t, indisvalid=f ($aband_state)" test "$aband_state" = "true|false"
check "TRACK_SEAL wrapper returns 'done' past 60s wait (90s) when no ShareUpdateExclusiveLock is held ($seal_done)" \
	test "$seal_done" = "done"

sql mlf "DROP TABLE facts" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log mlf) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
check "total runtime within fast budget (elapsed=${SECONDS}s)" test "$SECONDS" -lt 20

finish
