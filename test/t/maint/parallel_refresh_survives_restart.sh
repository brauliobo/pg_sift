#!/usr/bin/env bash
# A parallel refresh of a preaggregate stopped at each point of its run, then a crash: a helper that errors, the leader cancelled before it
# collects the helpers' records, a cancel followed by a checkpoint, the root of the new ledger logged before the records it replaced are
# retired, and after they are. After the restart, with derived workers paused, the first check and a check from a second connection own
# every block with no omission notice and no incomplete count (orphans over half of the index are confirmed by a second walk in the same
# sweep), an explicit sweep finds nothing left, the owed refresh is found again with no new write, and it drains once the workers return.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

cases=(helper_error leader_cancel after_checkpoint root_logged retired)
plan $((8 * ${#cases[@]}))
gate=9350
query='SELECT grp,sum(val),count(*) FROM samples GROUP BY grp ORDER BY grp'

fixture() {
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
DELETE FROM samples WHERE id%512=0;
VACUUM (FREEZE,ANALYZE) samples;
ALTER INDEX roll SET (refresh='async');
CHECKPOINT;
SQL
}

# waiting WHO: the sessions of backend type WHO that wait on a gate
waiting() {
	sql replay "SELECT count(*) FROM pg_stat_activity WHERE backend_type='$1' AND wait_event='advisory'"
}
leader_at_gate() { [[ $(waiting 'sift maintenance') = 1 ]]; }
helper_at_gate() { [[ $(waiting 'parallel worker') -ge 1 ]]; }
retried() { [[ $(sql replay "SELECT attempts FROM sift._test_maint_rel_stats('roll')") -ge 2 ]] && "$1"; }
# stop_at GATE WHO: start the refresh with GATE held and wait until a session of WHO waits on it
stop_at() {
	tap_tx_hold replay fence "SELECT pg_advisory_lock($((gate + $(phase "$1"))))"
	sql replay "SELECT * FROM sift._test_maint_rel_stats('roll',true)" >/dev/null || bail "watch"
	sql replay "SELECT sift._test_maint_enqueue('roll',10)" >/dev/null || bail "enqueue"
	wait_for "$2" 30 || bail "$1: the refresh did not reach its gate"
}
interrupt() {
	case $1 in
		helper_error)
			stop_at SIFT_TEST_PHASE_DERIVED_RANGE_DONE helper_at_gate
			sql replay "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
			 WHERE backend_type='parallel worker' AND wait_event='advisory' LIMIT 1" >/dev/null
			wait_for "retried helper_at_gate" 30 || bail "$1: the refresh did not retry" ;;
		leader_cancel)
			stop_at SIFT_TEST_PHASE_DERIVED_COLLECT leader_at_gate
			sql replay "SELECT pg_cancel_backend(pid) FROM pg_stat_activity
			 WHERE backend_type='sift maintenance' AND wait_event='advisory'" >/dev/null
			wait_for "retried leader_at_gate" 30 || bail "$1: the refresh did not retry" ;;
		after_checkpoint)
			stop_at SIFT_TEST_PHASE_DERIVED_PART leader_at_gate
			sql replay "SELECT pg_cancel_backend(pid) FROM pg_stat_activity
			 WHERE backend_type='sift maintenance' AND wait_event='advisory'" >/dev/null
			wait_for "retried leader_at_gate" 30 || bail "$1: the refresh did not retry"
			sql replay "CHECKPOINT" >/dev/null || bail "$1: checkpoint" ;;
		root_logged) stop_at SIFT_TEST_PHASE_DERIVED_ROOT leader_at_gate ;;
		retired) stop_at SIFT_TEST_PHASE_DERIVED_RETIRED leader_at_gate ;;
	esac
}
# verify: the problem rows of sift.check('roll'), the notices of passes it left out and the session's incomplete count
verify() {
	sql replay "SET client_min_messages=notice" "SELECT count(*) FROM sift.check('roll',true)" \
		"SELECT coalesce(sum(value),0) FROM sift.stats(local => true) WHERE name='checks_incomplete'" 2>&1
}

for c in "${cases[@]}"; do
	fixture
	heap=$(sql replay "SET sift.enable_agg=off; SET sift.enable_scan=off" "$query") || bail "$c: heap"
	off=$(node_log replay | wc -l)
	interrupt "$c"
	launches=$(node_log replay | tail -n "+$((off+1))" | grep -c 'sift test: launched .* PG parallel helpers')
	check "$c: the parallel refresh launched helpers" test "$launches" -ge 1
	crash replay
	tap_tx_release fence
	node_conf replay "sift.max_derived_workers = 0"
	node_start replay || bail "$c: restart"
	published=$(sql replay "SELECT manifest_version FROM sift._test_f2_meta('roll')") || bail "$c: meta"
	first=$(verify) || bail "$c: check"
	diag "$c: first check problems|incomplete=${first//$'\n'/|}"
	check "$c: the first check after the restart is complete and clean" test "$first" = $'0\n0'
	check "$c: a read after the restart matches the heap" test "$(sql replay "SET sift.agg_force=on" "$query")" = "$heap"
	owed=$(sql replay "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation='roll'::regclass") || bail "$c: queue"
	diag "$c: rediscovered targets=$owed"
	check "$c: the owed refresh is rediscovered with no new write" test "$owed" = 1
	second=$(verify) || bail "$c: second check"
	check "$c: a check from a second connection is complete and clean" test "$second" = $'0\n0'
	freed=$(sql replay "SELECT sift._test_f2_sweep('roll')" "SELECT sift._test_f2_sweep('roll')") || bail "$c: sweep"
	diag "$c: stranded blocks=${freed//$'\n'/,}"
	check "$c: no orphan block is left for an explicit sweep" test "$freed" = $'0\n0'
	node_conf replay "sift.max_derived_workers = 1"
	sql replay "SELECT pg_reload_conf()" >/dev/null
	drained() {
		[[ $(sql replay "SELECT NOT EXISTS (SELECT FROM sift_internal.maint_queue() WHERE relation='roll'::regclass)
		 AND manifest_version>$published FROM sift._test_f2_meta('roll')") == t ]]
	}
	check "$c: the rediscovered refresh drains after reload" wait_for drained 30
	check "$c: the new publication is clean and matches the heap" test "$(verify)|$(sql replay "SET sift.agg_force=on" "$query")" = $'0\n0'"|$heap"
	node_stop replay
done
finish
