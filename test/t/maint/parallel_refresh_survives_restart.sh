#!/usr/bin/env bash
# A parallel refresh of a preaggregate cancelled before it publishes, then a crash: after the restart, with derived workers paused, the
# first check and a check from a second connection own every block with no omission notice (the orphans, over half of the index, are
# confirmed by a second walk in the same sweep), the owed refresh is found again with no new write, and it drains once the workers return.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 16
gate=9350
node_init replay 3 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 1
sift.maintenance_naptime = 200
sift.derived_refresh_delay = '30min'
sift.test_phase_gate = $gate
sift.test_limits = 'f2_granule_rows=64'
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 0
log_min_messages = debug1"
node_start replay || bail "start"
sql replay <<'SQL' >/dev/null || bail "fixture"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
CREATE TABLE samples(id int PRIMARY KEY, grp int, val int) WITH(parallel_workers=2);
CREATE INDEX source_idx ON samples USING sift_col(id,grp,val)
 WITH(key_order='id',preagg='off',track_changes='ctid');
SELECT sift._test_f2_split_many('source_idx',1,NULL,31,2048);
INSERT INTO samples SELECT i,i%8,i%19 FROM generate_series(0,65535) i;
VACUUM (FREEZE,ANALYZE,INDEX_CLEANUP off) samples;
SELECT sift._test_f2_slab_flush('source_idx',part_id,key_lo)
 FROM sift._test_f2_partitions('source_idx') WHERE has_slab;
SELECT c.done FROM sift._test_f2_partitions('source_idx') p
 CROSS JOIN LATERAL sift._test_f2_compact('source_idx',p.part_id,p.key_lo,
 ARRAY(SELECT part_gen FROM sift._test_f2_parts('source_idx',p.part_id,p.key_lo) WHERE level=0)) c
 WHERE p.l0_parts>0;
CREATE INDEX roll ON samples USING sift_preagg(grp) INCLUDE(val)
 WITH(granularity='granule',refresh='manual');
CREATE TABLE original AS SELECT manifest_version FROM sift._test_f2_meta('roll');
DELETE FROM samples WHERE id%512=0;
VACUUM (FREEZE,ANALYZE) samples;
ALTER INDEX roll SET (refresh='async');
CHECKPOINT;
SQL
query='SELECT grp,sum(val),count(*) FROM samples GROUP BY grp ORDER BY grp'
heap=$(sql replay "SET sift.enable_agg=off; SET sift.enable_scan=off" "$query") || bail "heap"
tap_tx_hold replay fence "SELECT pg_advisory_lock($((gate+$(phase SIFT_TEST_PHASE_DERIVED_PART))))"
sql replay "SELECT * FROM sift._test_maint_rel_stats('roll',true)" >/dev/null || bail "watch"
off=$(node_log replay | wc -l)
sql replay "SELECT sift._test_maint_enqueue('roll',10)" >/dev/null || bail "enqueue"
at_gate() {
	[[ $(sql replay "SELECT count(*) FROM pg_stat_activity WHERE backend_type='sift maintenance'
	 AND wait_event='advisory'") = 1 ]]
}
wait_for at_gate 30 || bail "no completed batch"
launches=$(node_log replay | tail -n "+$((off+1))" | grep -c 'sift test: launched .* PG parallel helpers')
check "parallel batch reached prepublication gate" test "$launches" -ge 1
check "cancel an unfinished parallel publication" test "$(sql replay "SELECT pg_cancel_backend(pid)
 FROM pg_stat_activity WHERE backend_type='sift maintenance' AND wait_event='advisory'")" = t
retried() {
	[[ $(sql replay "SELECT attempts FROM sift._test_maint_rel_stats('roll')") -ge 2 ]] && at_gate
}
wait_for retried 30 || bail "cancel did not retry"
check "cancel preserves the published ledger" test "$(sql replay "SELECT m.manifest_version=o.manifest_version
 FROM sift._test_f2_meta('roll') m CROSS JOIN original o")" = t
check "read during retry matches heap" test "$(sql replay "SET sift.agg_force=on" "$query")" = "$heap"
check "cancel leaves no reported errors during retry" test "$(sql replay "SELECT count(*) FROM sift.check('roll',true)")" = 0
sql replay "CHECKPOINT" >/dev/null || bail "persist unfinished batch"
crash replay
tap_tx_release fence
node_conf replay "sift.max_derived_workers = 0"
node_start replay || bail "restart"
check "previous ledger is still published" test "$(sql replay "SELECT m.manifest_version=o.manifest_version
 FROM sift._test_f2_meta('roll') m CROSS JOIN original o")" = t
check "base is check-clean before repair" test "$(sql replay "SET client_min_messages=notice" "SELECT count(*) FROM sift.check('source_idx',true)" 2>&1)" = 0
verify_roll() {
	sql replay "SET client_min_messages=notice" "SELECT count(*) FROM sift.check('roll',true)" 2>&1
}
report=$(verify_roll) || bail "check failed"
diag "initial check errors=${report##*$'\n'} omitted=$(grep -c 'were not checked' <<<"$report")"
check "rollup has no reported errors before repair" test "${report##*$'\n'}" = 0
check "restart check includes unowned blocks" test "$report" = 0
check "read after restart matches heap" test "$(sql replay "SET sift.agg_force=on" "$query")" = "$heap"
diag "post-restart pending|dirty=$(sql replay "SELECT pending,coalesce(dirty_granules::text,'unknown') FROM sift._test_maint_stats(),sift.status('roll')")"
check "dirty work is rediscovered before a new write" test "$(sql replay "SELECT EXISTS
 (SELECT FROM sift_internal.maint_queue() WHERE relation='roll'::regclass)")" = t
second=$(verify_roll) || bail "independent check"
diag "second connection omitted=$(grep -c 'were not checked' <<<"$second")"
check "rechecking on a fresh connection completes the sweep" test "$second" = 0
freed=$(sql replay "SELECT sift._test_f2_sweep('roll')" "SELECT sift._test_f2_sweep('roll')") || bail "sweep"
diag "same connection reclaimed blocks=${freed//$'\n'/,}"
check "no orphan blocks left for an explicit sweep" test "$freed" = $'0\n0'
node_conf replay "sift.max_derived_workers = 1"
sql replay "SELECT pg_reload_conf()" >/dev/null
current() {
	[[ $(sql replay "SELECT pending=0 AND m.manifest_version>o.manifest_version
	 FROM sift._test_maint_stats(),sift._test_f2_meta('roll') m,original o") == t ]]
}
check "the rediscovered refresh drains after reload" wait_for current 30
check "new publication checks clean" test "$(verify_roll)" = 0
check "new publication matches heap" test "$(sql replay "SET sift.agg_force=on" "$query")" = "$heap"
finish
