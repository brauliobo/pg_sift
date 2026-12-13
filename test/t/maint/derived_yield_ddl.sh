#!/usr/bin/env bash
# tap: pooled
# Background derived_refresh on a derived index (sift_preagg) must yield promptly
# when a conflicting DDL (DROP INDEX / ALTER TABLE) waits for a lock on the base table,
# completing the DDL without lock timeout and keeping maint_failures at 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6
node_init yddl 13 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on"
node_start yddl || bail "start failed"
sql yddl "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"

# Create base table, sift_col index, an unrelated btree index to drop, and a ready sift_preagg index.
sql yddl \
	"SET sift.async_maintenance = off" \
	"CREATE TABLE items (id bigint, grp int, val int)" \
	"CREATE INDEX items_base ON items USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off')" \
	"CREATE INDEX items_other_idx ON items (id)" \
	"CREATE INDEX items_preagg ON items USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'async')" \
	"DO \$\$ BEGIN
		FOR b IN 0 .. 29 LOOP
			INSERT INTO items SELECT b * 4000 + i, i % 2000, i % 97 FROM generate_series(1, 4000) i;
			COMMIT;
		END LOOP;
	END \$\$" >/dev/null || bail "load failed"

# Slow maintenance pacing in this database so derived_refresh stays in flight across parts.
sql yddl \
	"ALTER DATABASE $(node_db yddl) SET sift.maintenance_cost_delay = 100" \
	"ALTER DATABASE $(node_db yddl) SET sift.maintenance_wal_rate = 64" >/dev/null || bail "pacing failed"

# One batch with async_maintenance on wakes background derived_refresh for all pending L1 parts.
sql yddl "INSERT INTO items SELECT 30 * 4000 + i, i % 2000, i % 97 FROM generate_series(1, 4000) i" >/dev/null || bail "trigger insert failed"

# Wait until the background maintenance worker is actively holding the lock on items_preagg.
active_worker() {
	sql yddl "SELECT count(*) FROM pg_locks l
		JOIN pg_stat_activity a ON a.pid = l.pid
		WHERE l.relation = 'items_preagg'::regclass
		  AND l.granted
		  AND a.datname = current_database()
		  AND a.backend_type LIKE 'sift %'"
}
wait_for "[[ \$(active_worker) -ge 1 ]]" 30 || bail "derived_refresh worker did not become active"

# Issue conflicting DDL (DROP INDEX on another index of the same table requires AccessExclusiveLock on items).
drop_out=$(sql yddl "SET lock_timeout = '1500ms'" "DROP INDEX items_other_idx" 2>&1) # timeout-ok: DDL must not block behind background maintenance
drop_rc=$?
diag "DROP INDEX rc=$drop_rc out=$drop_out"
check "DROP INDEX completes without waiting on derived_refresh" test "$drop_rc" -eq 0

# Restore fast pacing so the deferred derived_refresh finishes promptly after DDL.
sql yddl \
	"ALTER DATABASE $(node_db yddl) SET sift.maintenance_cost_delay = 0" \
	"ALTER DATABASE $(node_db yddl) SET sift.maintenance_wal_rate = 0" >/dev/null || bail "reset pacing failed"

# Check maint_failures is 0 and state is not quarantined.
check "maint_failures stays 0 after yielding to DDL" test "$(sql yddl "SELECT maint_failures FROM sift.status('items_preagg')")" == "0"
check "derived index is not quarantined" test "$(sql yddl "SELECT state <> 'quarantined' FROM sift.status('items_preagg')")" == "t"

# Wait for background derived_refresh to catch up after DDL.
check "derived_refresh catches up after DDL" wait_for "[[ \$(sql yddl \"SELECT maint_due FROM sift.status('items_preagg')\") == '' ]]" 60
check "maint_failures remains 0 after completion" test "$(sql yddl "SELECT maint_failures FROM sift.status('items_preagg')")" == "0"

# Verify SQL-level answer parity against stock PostgreSQL.
diff_cnt=$(sql yddl "SET sift.enable_agg = off;
	CREATE TEMP TABLE exp AS SELECT grp, sum(val) AS s, count(*) AS c FROM items GROUP BY grp;
	SET sift.enable_agg = on;
	SET sift.agg_force = on;
	SELECT count(*) FROM (
		(SELECT grp, sum(val) AS s, count(*) AS c FROM items GROUP BY grp)
		EXCEPT ALL TABLE exp
	) d" | tail -1)
check "derived preagg answers match stock PostgreSQL" test "$diff_cnt" == "0"

finish
