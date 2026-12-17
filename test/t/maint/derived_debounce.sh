#!/usr/bin/env bash
# tap: pooled
# Small mutations on a base sift_col index debounce automatic derived_refresh
# instead of immediately churning the worker, while explicit sift.maintain()
# refreshes immediately and a large dirty burst wakes background refresh promptly.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6
node_init deb 13 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on"
node_start deb || bail "start failed"
sql deb "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"
sql deb "SELECT sift._test_pacer_reset()" >/dev/null || bail "pacer reset failed"

sql deb \
	"SET sift.async_maintenance = off" \
	"CREATE TABLE events (id bigint, grp int, val int)" \
	"CREATE INDEX events_base ON events USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off')" \
	"INSERT INTO events SELECT i, i % 10, i % 50 FROM generate_series(1, 2000) i" \
	"CREATE INDEX events_preagg ON events USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'async')" >/dev/null || bail "setup failed"

# A single small insert flushes one L1 part and enqueues a debounced derived_refresh.
sql deb "INSERT INTO events SELECT 10000 + i, i % 10, i % 50 FROM generate_series(1, 200) i" >/dev/null || bail "small insert failed"

# The debounced job must stay queued (not immediately claimed/finished) across a 1s window.
stayed_queued() {
	! wait_for "[[ \$(sql deb \"SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'events_preagg'::regclass AND job = 'derived_refresh' AND queued\") == 0 ]]" 1
}
check "small update does not immediately churn derived_refresh" stayed_queued
queued_cnt=$(sql deb "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'events_preagg'::regclass AND job = 'derived_refresh' AND queued")
running_cnt=$(sql deb "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'events_preagg'::regclass AND job = 'derived_refresh' AND NOT queued")
diag "debounced queued=$queued_cnt running=$running_cnt"
check "small update keeps derived_refresh queued and not running" test "$queued_cnt" -ge 1 -a "$running_cnt" == "0"

# Explicit sift.maintain() refreshes immediately despite debounce.
sql deb "SELECT sift.maintain('events_preagg')" >/dev/null || bail "explicit maintain failed"
diff1=$(sql deb "SET sift.enable_agg = off;
	CREATE TEMP TABLE exp1 AS SELECT grp, sum(val) AS s, count(*) AS c FROM events GROUP BY grp;
	SET sift.enable_agg = on;
	SET sift.agg_force = on;
	SELECT count(*) FROM (
		(SELECT grp, sum(val) AS s, count(*) AS c FROM events GROUP BY grp)
		EXCEPT ALL TABLE exp1
	) d" | tail -1)
check "explicit sift.maintain refreshes immediately with parity" test "$diff1" == "0"

before_burst=$(sql deb "SELECT last_ok FROM sift.worker_history('events_preagg')") || bail "read refresh history"
# A large compressed dirty burst (>= SIFT_L0_TO_L1_DIRECT_ROWS per batch, crossing
# refresh_threshold + scale * live) bypasses debounce and wakes promptly without
# depending on background slab-flush batching or L0 compaction timing.
sql deb "DO \$\$ BEGIN
	FOR b IN 1 .. 4 LOOP
		INSERT INTO events SELECT 20000 + b * 2000 + i, i % 10, i % 50 FROM generate_series(1, 1200) i;
		COMMIT;
	END LOOP;
END \$\$" >/dev/null || bail "burst insert failed"

burst_refreshed() {
	sql deb "SELECT last_ok > '$before_burst' FROM sift.worker_history('events_preagg')"
}
check "large dirty burst wakes derived_refresh promptly" wait_for '[[ $(burst_refreshed) == t ]]' 15
check "refresh has no failures" test "$(sql deb "SELECT failures_total FROM sift.worker_history('events_preagg')")" == "0"

diff2=$(sql deb "SET sift.enable_agg = off;
	CREATE TEMP TABLE exp2 AS SELECT grp, sum(val) AS s, count(*) AS c FROM events GROUP BY grp;
	SET sift.enable_agg = on;
	SET sift.agg_force = on;
	SELECT count(*) FROM (
		(SELECT grp, sum(val) AS s, count(*) AS c FROM events GROUP BY grp)
		EXCEPT ALL TABLE exp2
	) d" | tail -1)
check "derived preagg answers match stock PostgreSQL after burst" test "$diff2" == "0"

finish
