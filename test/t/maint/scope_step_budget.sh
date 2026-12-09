#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init sc 1 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = off
autovacuum = off"
node_start sc || bail "start failed"
sql sc "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE EXTENSION pg_buffercache" "CREATE EXTENSION pg_walinspect" \
	"CREATE FUNCTION budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint)
	 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step'" \
	"CREATE FUNCTION dirty_blocks(regclass) RETURNS bigint LANGUAGE sql AS
	 'SELECT count(*) FROM pg_buffercache WHERE relfilenode = pg_relation_filenode(\$1)
	   AND reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
	   AND relforknumber = 0 AND isdirty'" >/dev/null || bail "budget probe setup failed"

for kind in logged unlogged; do
	persistence=
	dates=200
	rows=1000
	headroom=16448
	if [[ $kind == unlogged ]]; then
		persistence=UNLOGGED
		dates=3
		rows=400
		headroom=8192
	fi
	sql sc "CREATE $persistence TABLE members (id int, g int, PRIMARY KEY (id, g))" \
		"INSERT INTO members SELECT i, i % 2 FROM generate_series(1, 10) i" \
		"CREATE $persistence TABLE facts (id int, member int, day date, score int)" \
		"INSERT INTO facts SELECT i, 1 + i % 10, date '2025-01-01' + i % $dates, i % 7 FROM generate_series(1, $rows) i" \
		"CREATE INDEX facts_base ON facts USING sift_col (id, member, day, score)
		 WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid')" \
		"CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
		 WITH (base = 'facts_base', pairs = 'members(id, g)', measures = 'score', refresh = 'manual')" \
		"UPDATE members SET g = 2 WHERE id = 1" "VACUUM FREEZE members" "CHECKPOINT" >/dev/null || bail "$kind setup failed"
	before=$(sql sc "SELECT manifest_version FROM sift._test_f2_meta('facts_scope')")
	seed=$(((64 << 20) - headroom))
	dirty=$(sql sc "SELECT dirty_blocks('facts_scope')")
	deferred=$(sql sc "SELECT more, step_bytes <= (64 << 20), step_bytes - wal_bytes = $seed
		FROM budgeted_step('facts_scope', 10, $seed)") || bail "$kind deferred step failed"
	check "$kind tight headroom defers within the cap" test "$deferred" = 't|t|t'
	check "$kind deferral leaves the manifest and dirty buffer count unchanged" test "$(sql sc \
		"SELECT manifest_version, dirty_blocks('facts_scope') FROM sift._test_f2_meta('facts_scope')")" = "$before|$dirty"

	node_stop sc
	node_start sc || bail "$kind restart failed"
	lsn=$(sql sc "SELECT pg_current_wal_insert_lsn()")
	cold_deferred=$(sql sc "SELECT more, step_bytes <= (64 << 20), step_bytes - wal_bytes = $seed, wal_bytes = 0
		FROM budgeted_step('facts_scope', 10, $seed)") || bail "$kind cold deferred step failed"
	index_wal=$(sql sc "SELECT CASE WHEN '$lsn'::pg_lsn >= pg_current_wal_flush_lsn() THEN '0' ELSE
		(SELECT count(*)::text FROM pg_get_wal_block_info('$lsn', pg_current_wal_flush_lsn(), false)
		 WHERE relfilenode = pg_relation_filenode('facts_scope')) END") || bail "$kind wal probe failed"
	check "$kind cold-lease tight headroom defers with zero dirty blocks and zero index WAL" \
		test "$cold_deferred|$(sql sc "SELECT manifest_version, dirty_blocks('facts_scope') FROM sift._test_f2_meta('facts_scope')")|$index_wal" = "t|t|t|t|$before|0|0"

	dirty=$(sql sc "SELECT dirty_blocks('facts_scope')")
	seed=$(((64 << 20) - (1 << 20)))
	admitted=$(sql sc "SELECT NOT more AND step_bytes <= (64 << 20),
		(step_bytes - wal_bytes - $seed) / current_setting('block_size')::int >= dirty_blocks('facts_scope') - $dirty,
		$([[ $kind == unlogged ]] && echo 'wal_bytes = 0' || echo 'wal_bytes > 0')
		FROM budgeted_step('facts_scope', 10, $seed)" \
		"SELECT manifest_version > $before AND NOT EXISTS (SELECT FROM sift.check('facts_scope', true))
		 FROM sift._test_f2_meta('facts_scope')") || bail "$kind admitted step failed"
	check "$kind admission charges the dirty buffers and publishes a clean summary within the cap" test "$admitted" = $'t|t|t\nt'
	sql sc "DROP TABLE facts, members" >/dev/null || bail "cleanup failed"
done
finish
