#!/usr/bin/env bash
# With sift.max_maint_workers = 2, slow derived_refresh jobs on two derived indexes
# must not starve P0 work (pend_del / slab_flush) on the base sift_col index:
# at most one worker runs derived_refresh when limit = 2, P0 drains promptly,
# and maint_failures remains 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7
node_init p0prio 13 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200"
node_start p0prio || bail "start failed"
sql p0prio "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"

# Create base table, sift_col index, and two ready sift_preagg derived indexes.
sql p0prio \
	"SET sift.async_maintenance = off" \
	"CREATE TABLE metrics (id bigint, grp int, cat int, val int)" \
	"CREATE INDEX metrics_base ON metrics USING sift_col (id, grp, cat, val) WITH (key_order = 'id', preagg = 'off')" \
	"CREATE INDEX metrics_pa1 ON metrics USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'async')" \
	"CREATE INDEX metrics_pa2 ON metrics USING sift_preagg (cat) INCLUDE (val) WITH (granularity = 'part', refresh = 'async')" \
	"DO \$\$ BEGIN
		FOR b IN 0 .. 29 LOOP
			INSERT INTO metrics SELECT b * 4000 + i, i % 2000, (i * 7) % 2000, i % 97 FROM generate_series(1, 4000) i;
			COMMIT;
		END LOOP;
	END \$\$" >/dev/null || bail "load failed"

# Slow pacing so derived_refresh stays in flight across multiple parts.
sql p0prio \
	"ALTER DATABASE $(node_db p0prio) SET sift.maintenance_cost_delay = 100" \
	"ALTER DATABASE $(node_db p0prio) SET sift.maintenance_wal_rate = 64" >/dev/null || bail "pacing failed"

# Trigger derived_refresh on both derived indexes.
sql p0prio "INSERT INTO metrics SELECT 30 * 4000 + i, i % 2000, (i * 7) % 2000, i % 97 FROM generate_series(1, 4000) i" >/dev/null || bail "trigger insert failed"

active_derived() {
	sql p0prio "SELECT count(DISTINCT l.relation) FROM pg_locks l
		JOIN pg_stat_activity a ON a.pid = l.pid
		WHERE l.relation IN ('metrics_pa1'::regclass, 'metrics_pa2'::regclass)
		  AND l.granted
		  AND a.datname = current_database()
		  AND a.backend_type LIKE 'sift %'"
}
wait_for "[[ \$(active_derived) -ge 1 ]]" 30 || bail "derived_refresh did not become active"
# Give the launcher a nap cycle so a buggy P1 tier would spawn a second derived_refresh worker.
wait_for "[[ \$(active_derived) -ge 2 ]]" 1 || true

# Enqueue P0 pend_del work on the base sift_col index while derived_refresh is running.
sql p0prio "DELETE FROM metrics WHERE id <= 500" >/dev/null || bail "delete failed"

# With max_maint_workers = 2, at most 1 worker may run derived_refresh so P0 has a worker.
n_derived=$(active_derived)
diag "active derived_refresh indexes while P0 queued: $n_derived"
check "at most 1 worker runs derived_refresh when max_maint_workers = 2" test "$n_derived" -le 1

# P0 pend_del must drain promptly without waiting for slow derived_refresh.
p0_queued() {
	sql p0prio "SELECT count(*) FROM sift_internal.maint_queue() WHERE job IN ('pend_del', 'slab_flush') AND relation = 'metrics_base'::regclass"
}
check "P0 pend_del drains promptly while derived_refresh is slow" wait_for "[[ \$(p0_queued) == 0 ]]" 2

# Restore fast pacing so both derived refreshes finish cleanly.
sql p0prio \
	"ALTER DATABASE $(node_db p0prio) SET sift.maintenance_cost_delay = 0" \
	"ALTER DATABASE $(node_db p0prio) SET sift.maintenance_wal_rate = 0" >/dev/null || bail "reset pacing failed"

check "metrics_pa1 catches up after P0 drain" wait_for "[[ \$(sql p0prio \"SELECT maint_due FROM sift.status('metrics_pa1')\") == '' ]]" 60
check "metrics_pa2 catches up after P0 drain" wait_for "[[ \$(sql p0prio \"SELECT maint_due FROM sift.status('metrics_pa2')\") == '' ]]" 60
check "maint_failures stays 0 on metrics_pa1" test "$(sql p0prio "SELECT maint_failures FROM sift.status('metrics_pa1')")" == "0"
check "maint_failures stays 0 on metrics_pa2" test "$(sql p0prio "SELECT maint_failures FROM sift.status('metrics_pa2')")" == "0"

# Verify SQL-level answer parity against stock PostgreSQL.
diff_cnt=$(sql p0prio "SET sift.enable_agg = off;
	CREATE TEMP TABLE exp AS SELECT grp, sum(val) AS s, count(*) AS c FROM metrics GROUP BY grp;
	SET sift.enable_agg = on;
	SET sift.agg_force = on;
	SELECT count(*) FROM (
		(SELECT grp, sum(val) AS s, count(*) AS c FROM metrics GROUP BY grp)
		EXCEPT ALL TABLE exp
	) d" | tail -1)
check "derived preagg answers match stock PostgreSQL after P0 delete" test "$diff_cnt" == "0"

finish
