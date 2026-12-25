-- The four surfaces that tell the state of a database: sift.indexes (one row per relation, to read), sift.status (one row of numbers per relation, to scrape), sift.health (what to do, with the
-- statement) and sift.activity (what runs now). Each lists a relation of Format 1, a quarantined one, an invalid one and a locked one as a row, and none of them fails on those.
-- A relation of Format Major 1 is fully supported: it is reported calmly (state ready, severity info) and never as an error.

-- The declared paths of the sift_tables (5.0) and the named projections (5.0) are dumped like the other per-table definitions: a row of a table that is gone (a stale OID prints as a number) is never written
SELECT pg_catalog.pg_extension_config_dump('sift.table_paths', 'WHERE relid::pg_catalog.oid IN (SELECT oid FROM pg_catalog.pg_class)');
SELECT pg_catalog.pg_extension_config_dump('sift.projections', 'WHERE pg_catalog.to_regclass(source) IS NOT NULL');
COMMENT ON TABLE sift.projections IS '@deprecated Use sift_proj and sift_preagg indexes for new projections and rollups.';

-- Whether a part of a sift_table of Format 2.0 was written before the key_order or the paths the table has now: the options apply to new writes at once and to the parts as they are rewritten
CREATE OR REPLACE FUNCTION sift_internal.table_options_unapplied(rel regclass) RETURNS bool
	AS 'MODULE_PATHNAME', 'sift_table_options_unapplied' LANGUAGE C STABLE STRICT SECURITY INVOKER SET search_path = pg_catalog, sift, pg_temp;
COMMENT ON FUNCTION sift_internal.table_options_unapplied(regclass) IS 'Internal: true when a part of the sift_table was written before the key_order or the paths it has now (a table that is locked or not of Format 2.0 is false)';

CREATE OR REPLACE FUNCTION sift_internal.l0_backlog_due(rel regclass) RETURNS bool
	AS 'MODULE_PATHNAME', 'sift_l0_backlog_due' LANGUAGE C STABLE STRICT SECURITY INVOKER SET search_path = pg_catalog, sift, pg_temp;
COMMENT ON FUNCTION sift_internal.l0_backlog_due(regclass) IS 'Internal: true when a partition of the Format 2.0 sift_col index satisfies sift_compact_l0_due()';

CREATE OR REPLACE FUNCTION sift_internal.derived_lag(rel regclass) RETURNS text
	AS 'MODULE_PATHNAME', 'sift_derived_lag' LANGUAGE C STABLE STRICT SECURITY INVOKER SET search_path = pg_catalog, pg_temp;
COMMENT ON FUNCTION sift_internal.derived_lag(regclass) IS 'Internal: describes base or pairs changes awaiting refresh for a readable derived index';

-- What sift.health and sift.activity say of the shared memory is for the roles that may read it (pg_read_all_stats); for another role the pool rows are not there, as the sift.shared_memory functions refuse it
CREATE OR REPLACE FUNCTION sift_internal.shared_memory_pools_visible(OUT pool text, OUT limit_bytes int8, OUT used_bytes int8, OUT peak_bytes int8, OUT util_pct numeric(5,2), OUT evictions int8,
																	 OUT refusals int8, OUT shared bool, OUT reason text)
	RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_shared_memory_pools_visible' LANGUAGE C STABLE;
COMMENT ON FUNCTION sift_internal.shared_memory_pools_visible() IS 'Internal: the rows of sift.shared_memory_pools() for a member of pg_read_all_stats, none for another role';

CREATE OR REPLACE FUNCTION sift_internal.maint_blocker() RETURNS text
	AS 'MODULE_PATHNAME', 'sift_maint_blocker' LANGUAGE C STABLE;

CREATE OR REPLACE FUNCTION sift_internal.runtime_capabilities(
	OUT shared_preloaded bool, OUT custom_wal_rmgr bool, OUT vm_wal_rmgr bool,
	OUT table_wal_rmgr bool, OUT maint_launcher bool, OUT in_recovery bool)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_runtime_capabilities' LANGUAGE C STABLE;
COMMENT ON FUNCTION sift_internal.runtime_capabilities() IS 'Internal: actual runtime preload, custom WAL resource manager, maintenance launcher, and recovery state';

CREATE OR REPLACE FUNCTION sift_internal.status_health(rel regclass DEFAULT NULL)
RETURNS TABLE (relation regclass, table_name regclass, am text, format_major int2, format_minor int2, format_note text, state text, quarantined bool, quarantine_reason text,
			   live_rows int8, dead_rows int8, dirty_rows int8, dead_pct numeric(5,2),
			   size_bytes int8, heap_bytes int8, b_per_row numeric(8,2), compression_ratio numeric(6,2), util_pct numeric(5,2),
			   data_bytes int8, meta_bytes int8, scope_bytes int8, skip_bytes int8, free_bytes int8, reusable_bytes int8, slack_bytes int8,
			   partitions int4, l0_slabs int4, l0_parts int4, l1_parts int4, l2_parts int4, hot_parts int4, cold_parts int4, granules int8, scopes int2, vblocks_left int8,
			   maint_running bool, maint_due text, maint_failures int4, last_maint_at timestamptz, last_shrink_at timestamptz, shrink_blocked_by text,
			   shm_manifest_cached bool, shm_manifest_bytes int8, shm_hit_pct numeric(5,2), dirty_granules int8, stale_scopes int2, struct_pending_blocks int8, derived_lag text)
	AS 'MODULE_PATHNAME', 'sift_status_health' LANGUAGE C STABLE;
COMMENT ON FUNCTION sift_internal.status_health(regclass) IS 'Internal: sift.status plus derived lag collected in one pass per relation, for sift.health and sift.indexes';

-- sift.health: one row per thing to do, error first, then warn, then info; no row when everything is as it should be. action_sql is a statement to run (or a setting to change).
-- Format 1 is never an error: a sift_col index or sift_table of Format 1 is listed once as info, with the optional upgrade.
-- The checks of sift.health over the rows of sift.status given as jsonb (one object per relation, relation and table_name as oids), so that a caller that has the rows already (sift.indexes) reads
-- them once. rel names the relation the rows are of (NULL: every one), which is what the two checks that are not of a relation ask.
CREATE OR REPLACE FUNCTION sift_internal.maint_is_healthy_recent(async_off bool, maint_failures int4, last_maint_at timestamptz) RETURNS bool
	LANGUAGE sql STABLE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $fn$
	SELECT NOT async_off
	   AND coalesce(maint_failures, 0) = 0
	   AND coalesce(last_maint_at, '-infinity') >= now() - interval '10 minutes'
$fn$;
COMMENT ON FUNCTION sift_internal.maint_is_healthy_recent(bool, int4, timestamptz) IS 'Internal: true when async maintenance is enabled, has no consecutive failures, and ran within the grace window';

CREATE OR REPLACE FUNCTION sift_internal.health_over(statuses jsonb, rel regclass DEFAULT NULL)
RETURNS TABLE (relation regclass, severity text, check_name text, detail text, action_sql text)
	LANGUAGE sql STABLE SECURITY INVOKER SET search_path = pg_catalog, sift, pg_temp AS $fn$
	WITH cfg AS (
		SELECT coalesce((SELECT setting FROM pg_settings WHERE name = 'sift.async_maintenance'), 'on') = 'off' AS async_off,
			   sift_internal.maint_blocker() AS maint_blocker,
			   coalesce((SELECT setting::int8 FROM pg_settings WHERE name = 'sift.shared_cache_kb'), 131072) AS shared_kb,
			   coalesce((SELECT setting::int8 FROM pg_settings WHERE name = 'sift.derived_refresh_threshold'), 1000) AS refresh_threshold,
			   coalesce((SELECT setting::float8 FROM pg_settings WHERE name = 'sift.derived_refresh_scale_factor'), 0.01) AS refresh_scale
	), st AS MATERIALIZED (
		SELECT s.relation::regclass AS relation, s.table_name::regclass AS table_name, s.am, s.state, s.format_major, s.format_note, s.size_bytes, s.quarantined, s.quarantine_reason, s.vblocks_left,
			   s.maint_failures, s.free_bytes, s.reusable_bytes, s.shrink_blocked_by, s.dead_pct, s.dead_rows, s.dirty_rows, s.live_rows, s.last_maint_at, s.l0_parts, s.l0_slabs, s.scopes, s.stale_scopes, s.maint_due,
			   s.dirty_granules, s.derived_lag, (j.elem ? 'derived_lag') AS has_derived_lag,
			   i.indisvalid AND i.indisready AS is_valid, h.relpages, h.relallvisible, w.error_code, w.last_error, w.next_retry,
			   s.live_rows + s.dead_rows AS total_rows
		FROM jsonb_array_elements(statuses) AS j(elem)
		CROSS JOIN LATERAL jsonb_to_record(j.elem) AS s(relation oid, table_name oid, am text, state text, format_major int2, format_note text, size_bytes int8, quarantined bool, quarantine_reason text, vblocks_left int8,
										 maint_failures int4, free_bytes int8, reusable_bytes int8, shrink_blocked_by text, dead_pct numeric, dead_rows int8, dirty_rows int8, live_rows int8, last_maint_at timestamptz,
										 l0_parts int4, l0_slabs int4, scopes int2, stale_scopes int2, maint_due text, dirty_granules int8, derived_lag text)
		LEFT JOIN pg_index i ON i.indexrelid = s.relation
		LEFT JOIN pg_class h ON h.oid = s.table_name
		LEFT JOIN LATERAL sift.worker_state(CASE WHEN s.maint_failures > 0 AND s.am IN ('sift', 'sift_col', 'sift_table', 'sift_proj', 'sift_preagg', 'sift_scope') THEN s.relation END) w ON true
	), found AS (
		SELECT s.relation, 'info' AS severity, 'format_upgrade_available' AS check_name,
			   'Format 1.x (fully supported; optional REINDEX INDEX CONCURRENTLY upgrades to Format 2.0)' AS detail,
			   format('REINDEX INDEX CONCURRENTLY %s;', s.relation) AS action_sql
		FROM st s WHERE s.am = 'sift_col' AND s.format_major < 2 AND s.size_bytes > 0 AND s.is_valid
		  AND NOT EXISTS (SELECT 1 FROM pg_depend d JOIN pg_class u ON u.oid = d.objid AND u.relkind = 'i'
						  JOIN pg_am a ON a.oid = u.relam
						  LEFT JOIN pg_index ui ON ui.indexrelid = u.oid
						  WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_class'::regclass AND d.refobjid = s.relation::oid AND d.objsubid = 0 AND d.deptype = 'n'
							AND (EXISTS (SELECT 1 FROM unnest(u.reloptions) o WHERE o LIKE 'scope=%')
								 OR (a.amname = 'sift_scope' AND ui.indrelid <> s.table_name::oid)))
		UNION ALL
		SELECT s.relation, 'info', 'format_upgrade_available', 'Format 1.x (fully supported; optional upgrade to Format 2.0)',
			   format('SELECT * FROM sift.upgrade_table(%L);', s.relation::text)
		FROM st s WHERE s.am = 'sift_table' AND s.format_major < 2 AND s.size_bytes > 0
		UNION ALL
		SELECT s.relation, 'error', 'index_quarantined', 'Quarantined: ' || coalesce(s.quarantine_reason, 'out of service'),
			   CASE WHEN s.am = 'sift_table' THEN format('SELECT * FROM sift.check(%L);', s.relation::text)
					ELSE format('REINDEX INDEX CONCURRENTLY %s;', s.relation) END
		FROM st s WHERE s.quarantined
		UNION ALL
		SELECT s.relation, 'warn', 'derived_detached', 'No covering Format 2 base is bound. Create or identify a covering sift_col index, then bind it.',
			   format('ALTER INDEX %s SET (base = %L);', s.relation, 'auto')
		FROM st s WHERE s.state = 'detached'
		UNION ALL
		SELECT s.relation, 'warn', 'derived_stale', 'The derived index was built for a different base or definition and needs a refresh',
			   format('SELECT * FROM sift.maintain(%L);', s.relation::text)
		FROM st s WHERE s.state = 'stale'
		UNION ALL
		SELECT s.relation, 'error', 'derived_failing',
			   coalesce(s.format_note, 'The derived index could not be read'),
			   format('SELECT * FROM sift.maintain(%L);', s.relation::text)
		FROM st s WHERE s.state = 'failing' AND s.maint_failures = 0
		UNION ALL
		SELECT s.relation, 'warn', 'derived_building_starved',
			   'Asynchronous population has no maintenance workers',
			   format('SELECT * FROM sift.maintain(%L);', s.relation::text)
		FROM st s CROSS JOIN cfg c
		WHERE s.state = 'building' AND s.is_valid AND s.am IN ('sift_proj', 'sift_preagg', 'sift_scope')
		  AND c.maint_blocker IN ('async_disabled', 'workers_disabled', 'launcher_unavailable')
		UNION ALL
		SELECT s.relation,
			   CASE WHEN NOT sift_internal.maint_is_healthy_recent(false, s.maint_failures, s.last_maint_at)
			          OR coalesce(s.dirty_rows, 0) > c.refresh_threshold + c.refresh_scale * greatest(s.live_rows, 0)
			        THEN 'warn' ELSE 'info' END,
			   'derived_lag', d.detail,
			   format('SELECT * FROM sift.maintain(%L);', s.relation::text)
		FROM st s CROSS JOIN cfg c CROSS JOIN LATERAL (
			SELECT CASE WHEN s.has_derived_lag THEN s.derived_lag
						WHEN s.state IN ('ready', 'failing') AND s.am IN ('sift_proj', 'sift_preagg', 'sift_scope') THEN sift_internal.derived_lag(s.relation) END AS detail
		) d
		WHERE d.detail IS NOT NULL
		UNION ALL
		SELECT s.relation, 'error', 'index_invalid', 'Interrupted concurrent index build left an invalid index',
			   format('DROP INDEX CONCURRENTLY %s;', s.relation)
		FROM st s WHERE NOT s.is_valid AND s.state = 'invalid'
		UNION ALL
		SELECT s.relation, CASE WHEN s.vblocks_left < 85899345 THEN 'error' ELSE 'warn' END, 'vblocks_low',
			   format('Only %s%% of virtual TID blocks remain (%s left)', round(100.0 * s.vblocks_left / 4294967294, 1), s.vblocks_left),
			   format('VACUUM %s;', s.relation)
		FROM st s WHERE s.am = 'sift_table' AND s.vblocks_left < 429496729
		UNION ALL
		SELECT s.relation, CASE WHEN s.maint_failures >= 5 THEN 'error' ELSE 'warn' END, 'worker_failing',
			   format('%s consecutive failures (last: %s, next retry %s)', s.maint_failures, coalesce(nullif(concat_ws(' ', s.error_code, s.last_error), ''), 'no error recorded'),
					  coalesce(s.next_retry::text, 'not scheduled')),
			   format('SELECT * FROM sift.maintain(%L);', s.relation::text)
		FROM st s WHERE s.maint_failures > 0
		UNION ALL
		SELECT s.relation, 'warn', 'table_options_unapplied', 'Parts written before the sort key or the declared paths the table has now (a restore loads the rows before the options and the key)',
			   format('VACUUM FULL %s;', s.relation)
		FROM st s WHERE s.am = 'sift_table' AND s.format_major >= 2 AND NOT s.quarantined AND sift_internal.table_options_unapplied(s.relation)
		UNION ALL
		SELECT s.relation, 'warn', 'tail_shrink_blocked',
			   format('%s (%s%%) free space blocked by %s', pg_size_pretty(s.free_bytes), round(100.0 * s.free_bytes / s.size_bytes, 1), coalesce(b.what, s.shrink_blocked_by)),
			   coalesce(b.action, format('SELECT * FROM sift.maintain(%L);', s.relation::text))
		FROM st s LEFT JOIN LATERAL sift_internal.shrink_blocker(CASE WHEN s.format_major >= 2 AND NOT s.quarantined AND s.am IN ('sift_col', 'sift_table', 'sift_proj', 'sift_preagg', 'sift_scope') THEN s.relation END) b ON true
		WHERE s.shrink_blocked_by IS NOT NULL
		  AND ((s.free_bytes >= 4194304 AND s.free_bytes * 100 >= s.size_bytes * 15)
		       OR (s.shrink_blocked_by IN ('tail_pinned', 'meta_slab_pinned')
		           AND coalesce(s.reusable_bytes, 0) >= 262144
		           AND coalesce(s.reusable_bytes, 0) * 100 >= s.size_bytes * 50))
		UNION ALL
		SELECT s.relation, 'warn', 'high_dead_rows', format('%s%% dead rows (%s rows)', s.dead_pct, s.dead_rows),
			   CASE WHEN c.async_off THEN 'ALTER SYSTEM SET sift.async_maintenance = on; SELECT pg_reload_conf();'
					ELSE format('SELECT sift.merge(%L);', s.relation::text) END
		FROM st s CROSS JOIN cfg c
		WHERE s.dead_pct >= 25 AND (c.async_off OR (s.total_rows >= 10000 AND NOT sift_internal.maint_is_healthy_recent(c.async_off, s.maint_failures, s.last_maint_at)))
		UNION ALL
		SELECT s.relation, 'warn', 'l0_backlog', format('Write backlog: %s L0 parts, %s slabs awaiting compaction', coalesce(s.l0_parts, 0), coalesce(s.l0_slabs, 0)),
			   format('SELECT sift.promote(%L);', s.relation::text)
		FROM st s WHERE s.l0_slabs >= 32 OR (s.am = 'sift_col' AND s.format_major >= 2 AND NOT s.quarantined AND sift_internal.l0_backlog_due(s.relation))
		UNION ALL
		SELECT s.relation,
			   CASE WHEN s.am = 'sift_scope'
			          AND s.state <> 'stale'
			          AND sift_internal.maint_is_healthy_recent(false, s.maint_failures, s.last_maint_at)
			          AND coalesce(s.dirty_rows, 0) <= c.refresh_threshold + c.refresh_scale * greatest(s.live_rows, 0)
			        THEN 'info' ELSE 'warn' END,
			   'stale_scope', format('%s of %s scope summaries wait for a refresh of their dirty keys', s.stale_scopes, s.scopes),
			   format('SELECT * FROM sift.maintain(%L);', s.relation::text)
		FROM st s CROSS JOIN cfg c WHERE s.stale_scopes > 0
		UNION ALL
		SELECT s.relation, 'info', 'heap_visibility_low',
			   format('Only %s%% of heap pages all-visible; scans perform extra heap vetting', round(100.0 * s.relallvisible / s.relpages)),
			   format('VACUUM %s;', s.table_name)
		FROM st s WHERE s.am = 'sift_col' AND s.relpages >= 64 AND s.relallvisible::numeric / s.relpages < 0.5
		UNION ALL
		SELECT s.relation, 'info', 'parallel_gather_disabled',
			   format('max_parallel_workers_per_gather = 0: every scan of these %s runs in one process', pg_size_pretty(s.size_bytes)),
			   'ALTER SYSTEM SET max_parallel_workers_per_gather = 2; SELECT pg_reload_conf();'
		FROM st s WHERE s.format_major >= 2 AND s.size_bytes > 104857600 AND current_setting('max_parallel_workers_per_gather')::int = 0
		UNION ALL
		SELECT s.relation, 'info', 'deprecated_reloptions',
			   format('Options of Format 1 that Format 2.0 no longer documents: %s', string_agg(format('%s (%s)', o.name, o.successor), ', ' ORDER BY o.name)),
			   format('ALTER INDEX %s RESET (%s);', s.relation, string_agg(o.name, ', ' ORDER BY o.name))
		FROM st s JOIN pg_class c ON c.oid = s.relation
		CROSS JOIN LATERAL (SELECT split_part(x, '=', 1) AS name, sift_internal.removed_col_options() ->> split_part(x, '=', 1) AS successor,
								   split_part(x, '=', 2) ~ '^auto(:|$)' AS built FROM unnest(c.reloptions) x) o
		WHERE s.am = 'sift_col' AND s.format_major >= 2 AND o.successor IS NOT NULL AND NOT o.built
		GROUP BY s.relation
		UNION ALL
		SELECT NULL::regclass, 'warn', 'shared_cache_pressure',
			   format('Shared cache pool %s (%s) at %s%% utilization (%s evictions, %s refusals%s)', p.pool, pg_size_pretty(p.limit_bytes), p.util_pct, p.evictions, p.refusals,
					  CASE WHEN NOT p.shared THEN ', not shared: ' || coalesce(p.reason, 'no shared memory') ELSE '' END),
			   format('ALTER SYSTEM SET sift.shared_cache_kb = %L; SELECT pg_reload_conf();', (SELECT shared_kb * 2 FROM cfg) || 'kB')
		FROM sift_internal.shared_memory_pools_visible() p
		WHERE rel IS NULL AND p.limit_bytes > 0 AND (p.util_pct >= 90 OR p.refusals > 0 OR NOT p.shared)
		UNION ALL
		SELECT NULL::regclass, 'warn', 'maint_workers_starved',
			   b.reason,
			   'SHOW sift.max_maint_workers; SHOW max_worker_processes;'
		FROM cfg c CROSS JOIN LATERAL sift_internal.maint_worker_blocker() b(reason)
		WHERE rel IS NULL AND NOT c.async_off AND b.reason IS NOT NULL
		UNION ALL
		SELECT NULL::regclass, 'warn', 'shared_preload_missing',
			   'pg_sift is not in shared_preload_libraries: the maintenance launcher that starts with the server and the heartbeat of the standby horizon are off (sessions start the workers they need); restart the server after the change',
			   format('ALTER SYSTEM SET shared_preload_libraries = %L;', concat_ws(', ', nullif(current_setting('shared_preload_libraries'), ''), 'pg_sift'))
		WHERE rel IS NULL AND sift_internal.preloads('shared_preload_libraries') IS NOT NULL
		  AND NOT (SELECT shared_preloaded FROM sift_internal.runtime_capabilities())
		UNION ALL
		SELECT NULL::regclass, 'info', 'extension_not_preloaded', 'pg_sift is not preloaded; the first statement of each session is planned twice', sift_internal.preload_hint()
		WHERE rel IS NULL AND sift_internal.preload_hint() IS NOT NULL
	)
	SELECT f.relation, f.severity, f.check_name, f.detail, f.action_sql
	FROM found f
$fn$;
COMMENT ON FUNCTION sift_internal.health_over(jsonb, regclass) IS 'Internal: the checks of sift.health over the rows of sift.status (jsonb), unordered';

CREATE OR REPLACE FUNCTION sift.health(rel regclass DEFAULT NULL)
RETURNS TABLE (relation regclass, severity text, check_name text, detail text, action_sql text)
	LANGUAGE sql STABLE SECURITY INVOKER SET search_path = pg_catalog, sift, pg_temp AS $fn$
	SELECT f.relation, f.severity, f.check_name, f.detail, f.action_sql
	FROM sift_internal.health_over((SELECT coalesce(jsonb_agg(to_jsonb(s) || jsonb_build_object('relation', s.relation::oid, 'table_name', s.table_name::oid)), '[]') FROM sift_internal.status_health(rel) s), rel) f
	ORDER BY CASE f.severity WHEN 'error' THEN 0 WHEN 'warn' THEN 1 ELSE 2 END, f.relation::text NULLS LAST, f.check_name
$fn$;
COMMENT ON FUNCTION sift.health(regclass) IS 'What to do about the sift indexes and tables of the database (or about one), a row each, errors first: severity (error, warn, info), a stable check_name, the numbers behind it and action_sql, a statement to run. Reports lagging, stale and detached derived indexes. No row when all is well. A relation of Format 1 is listed as info (format_upgrade_available), never as an error.';

-- What holds the free space of a relation of Format 2.0 in the quarantine of its allocator, in O(1): its blocks, the oldest transaction that released an extent of its head page, the horizons a
-- reclaim compares it with, whether a VACUUM reads the index, the legacy cause, the active tail-shrink policy, and the structured reclaim blocker.
DO $$ BEGIN
	IF EXISTS (SELECT FROM pg_proc WHERE oid = to_regprocedure('sift_internal.shrink_detail(regclass)') AND NOT ARRAY['tail_policy', 'reclaim_blocker'] <@ proargnames) THEN
		DROP FUNCTION sift_internal.shrink_detail(regclass);
	END IF;
END $$;
CREATE OR REPLACE FUNCTION sift_internal.shrink_detail(rel regclass, OUT quarantine_blocks int8, OUT quarantine_min_safexid xid8, OUT horizon_xid xid8, OUT standby_horizon_xid xid8,
													   OUT vacuum_reading bool, OUT block_cause text, OUT tail_policy text, OUT reclaim_blocker text)
	RETURNS record AS 'MODULE_PATHNAME', 'sift_shrink_detail' LANGUAGE C STRICT VOLATILE;
COMMENT ON FUNCTION sift_internal.shrink_detail(regclass) IS 'Internal: the quarantine of the allocator of a relation of Format 2.0, its tail_policy, and its reclaim_blocker (snapshot, feedback_xmin, safety_window, structural_reader, replay_floor or none), for sift.health';

-- Who holds a quarantine back, named: the oldest backend, replication slot or prepared transaction whose horizon is no newer than the quarantine (snapshot), standby feedback_xmin,
-- standby safety_window, structural_reader, replay_floor, or the lock of the cut; action is the statement that releases a named holder, NULL for the others. No row when nothing holds it.
CREATE OR REPLACE FUNCTION sift_internal.shrink_blocker(rel regclass) RETURNS TABLE (what text, action text)
	LANGUAGE sql STABLE STRICT SECURITY INVOKER SET search_path = pg_catalog, sift, pg_temp AS $fn$
	SELECT CASE
				WHEN d.reclaim_blocker = 'snapshot' THEN coalesce(h.what, format('a snapshot older than transaction %s', d.quarantine_min_safexid))
				WHEN d.reclaim_blocker = 'feedback_xmin' THEN format('a standby hot_standby_feedback xmin (horizon %s, quarantine from %s)', d.horizon_xid, d.quarantine_min_safexid)
				WHEN d.reclaim_blocker = 'safety_window' THEN format('the standby safety window (effective horizon %s, raw horizon %s, quarantine from %s)', d.standby_horizon_xid, d.horizon_xid, d.quarantine_min_safexid)
				WHEN d.reclaim_blocker = 'structural_reader' THEN 'a reader holding a structural or VACUUM pin (released when it ends)'
				WHEN d.reclaim_blocker = 'replay_floor' THEN 'a standby replay floor behind structural retirements'
				WHEN d.tail_policy = 'standby_deferred' THEN 'standby tail-shrink deferral (sift.standby_conflicts = on)'
				WHEN d.block_cause = 'tail_pinned' THEN 'a live extent pinning the tail of the file (interior free space)'
				WHEN d.block_cause = 'meta_slab_pinned' THEN 'a metadata slab pinning the tail of the file (interior free space)'
				WHEN d.block_cause = 'below_threshold' THEN 'a free tail below the truncation threshold'
				ELSE 'the lock that cuts the file (sessions use the relation)' END,
		   CASE
				WHEN d.block_cause IN ('tail_pinned', 'meta_slab_pinned') THEN format('SELECT sift.merge(%L, true);', rel::text)
				ELSE h.action END
	FROM sift_internal.shrink_detail(rel) d
	LEFT JOIN LATERAL (
		SELECT x.what, x.action FROM (
			SELECT format('backend pid %s (xmin age %s, %s since %s)', a.pid, greatest(age(a.backend_xmin), age(a.backend_xid)), coalesce(a.state, 'unknown'),
						  coalesce(a.xact_start, a.backend_start)) AS what,
				   format('SELECT pg_terminate_backend(%s);', a.pid) AS action, greatest(age(a.backend_xmin), age(a.backend_xid)) AS age
			FROM pg_stat_activity a WHERE (a.backend_xmin IS NOT NULL OR a.backend_xid IS NOT NULL) AND a.pid <> pg_backend_pid()
			UNION ALL
			SELECT format('replication slot %s (xmin age %s)', r.slot_name, greatest(age(r.xmin), age(r.catalog_xmin))), format('SELECT pg_drop_replication_slot(%L);', r.slot_name),
				   greatest(age(r.xmin), age(r.catalog_xmin))
			FROM pg_replication_slots r WHERE r.xmin IS NOT NULL OR r.catalog_xmin IS NOT NULL
			UNION ALL
			SELECT format('prepared transaction %s (age %s, since %s)', p.gid, age(p.transaction), p.prepared), format('ROLLBACK PREPARED %L;', p.gid), age(p.transaction)
			FROM pg_prepared_xacts p
		) x WHERE x.age >= age(xid(d.quarantine_min_safexid)) ORDER BY x.age DESC LIMIT 1
	) h ON d.reclaim_blocker = 'snapshot'
	WHERE d.block_cause <> 'none' OR d.reclaim_blocker <> 'none'
$fn$;
COMMENT ON FUNCTION sift_internal.shrink_blocker(regclass) IS 'Internal: who holds the quarantine of a relation of Format 2.0 back (snapshot, feedback_xmin, safety_window, structural_reader, replay_floor or lock) and the statement that releases a named holder, for sift.health';

-- sift.activity: what the background maintenance and the foreground jobs do now. kind: worker (a job that runs), queued (a job that waits) or summary (one row: the workers, the pace the
-- maintenance keeps so as not to slow the statements of the database, and the shared memory). The columns of the summary are repeated on the other rows.
DO $$ BEGIN
	IF EXISTS (SELECT FROM pg_proc WHERE oid = to_regprocedure('sift.activity()') AND NOT ARRAY['last_skip', 'last_sqlstate', 'blocker'] <@ proargnames) THEN
		DROP FUNCTION sift.activity();
	END IF;
	IF EXISTS (SELECT FROM pg_proc WHERE oid = to_regprocedure('sift.activity(boolean)') AND NOT ARRAY['blocker'] <@ proargnames) THEN
		DROP FUNCTION sift.activity(boolean);
	END IF;
END $$;
DO $$ BEGIN
	IF EXISTS (SELECT FROM pg_proc WHERE oid = to_regprocedure('sift_internal.maint_queue_progress()') AND NOT ARRAY['next_run_at', 'blocker'] <@ proargnames) THEN
		DROP FUNCTION sift_internal.maint_queue_progress();
	END IF;
END $$;
CREATE OR REPLACE FUNCTION sift_internal.maint_queue_progress(OUT pid int4, OUT relation oid, OUT part_id int8, OUT job text, OUT phase text, OUT priority int4,
						 OUT done int8, OUT total int8, OUT bytes_written int8, OUT started_at timestamptz, OUT queued bool, OUT last_skip text, OUT last_sqlstate text,
						 OUT wal_bytes int8, OUT object_bytes int8, OUT pool text, OUT aux_workers int4, OUT next_run_at timestamptz,
						 OUT blocker text, OUT blocked_until timestamptz, OUT first_due timestamptz, OUT claims int8, OUT committed_steps int8, OUT idle_steps int8,
						 OUT coalesced int8, OUT reruns int8, OUT last_outcome text, OUT step_wal_bytes int8)
	RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_maint_queue' LANGUAGE C STABLE;

CREATE OR REPLACE FUNCTION sift.activity(include_jobs boolean)
RETURNS TABLE (kind text, pid int4, relation regclass, part_id int8, job text, phase text, priority int4, done int8, total int8, progress_pct numeric,
			   bytes_written int8, elapsed_ms int8, throughput_mb_s numeric, eta_s numeric, started_at timestamptz, wait_event text,
			   workers_active int4, workers_max int4, pacer_mode text, pacer_delay_ms int4, oltp_active_backends int4,
			   shm_used_bytes int8, shm_limit_bytes int8, shm_util_pct numeric, shm_refusals int8, last_skip text, last_sqlstate text,
			   wal_bytes int8, object_bytes int8, pool text, aux_workers int4, blocker text, blocked_until timestamptz)
	LANGUAGE sql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, sift, pg_temp AS $fn$
	WITH pc AS (
		SELECT * FROM sift_internal.maint_pacer()
	), shm AS (
		SELECT sum(p.used_bytes)::int8 AS used, CASE WHEN count(p.pool) > 0 THEN (SELECT setting::int8 * 1024 FROM pg_settings WHERE name = 'sift.shared_cache_kb') END AS lim,
			   sum(p.refusals)::int8 AS refusals
		FROM sift_internal.shared_memory_pools_visible() p
	), q AS (
		SELECT j.*, greatest(extract(epoch FROM clock_timestamp() - j.started_at), 0) AS elapsed_s, a.wait_event
		FROM sift_internal.maint_queue_progress() j
		LEFT JOIN pg_index i ON i.indexrelid = j.relation
		LEFT JOIN pg_stat_activity a ON a.pid = j.pid
		WHERE include_jobs AND sift._may_inspect(coalesce(i.indrelid, j.relation)::regclass)
	)
	SELECT CASE WHEN q.queued THEN 'queued' WHEN q.pid IS NULL THEN 'completed' ELSE 'worker' END, q.pid, q.relation::regclass, q.part_id, q.job, q.phase, q.priority, q.done, q.total,
		   round(100.0 * q.done / NULLIF(q.total, 0), 2),
		   q.bytes_written, CASE WHEN q.pid IS NOT NULL THEN (q.elapsed_s * 1000)::int8 END,
		   CASE WHEN q.pid IS NOT NULL THEN round(q.bytes_written / 1048576.0 / NULLIF(q.elapsed_s, 0), 2) END,
		   CASE WHEN q.pid IS NOT NULL AND q.done > 0 THEN round((q.elapsed_s * greatest(q.total - q.done, 0) / q.done)::numeric, 1) END,
		   q.started_at, q.wait_event,
		   pc.workers_active, pc.workers_max, pc.pacer_mode, pc.pacer_delay_ms, pc.oltp_active_backends,
		   shm.used, shm.lim, round(100.0 * shm.used / NULLIF(shm.lim, 0), 2), shm.refusals, q.last_skip, q.last_sqlstate,
		   q.wal_bytes, q.object_bytes, q.pool, q.aux_workers, q.blocker, q.blocked_until
	FROM q CROSS JOIN pc CROSS JOIN shm
	UNION ALL
	SELECT 'summary', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
		   pc.workers_active, pc.workers_max, pc.pacer_mode, pc.pacer_delay_ms, pc.oltp_active_backends,
		   shm.used, shm.lim, round(100.0 * shm.used / NULLIF(shm.lim, 0), 2), shm.refusals, sift_internal.maint_blocker(), NULL,
		   NULL, NULL, NULL, NULL, NULL, NULL
	FROM pc CROSS JOIN shm
$fn$;

COMMENT ON FUNCTION sift.activity(boolean) IS 'Live maintenance progress with WAL bytes, object bytes, worker pool and auxiliary workers. Pass false for the cluster summary.';

CREATE OR REPLACE FUNCTION sift.activity()
RETURNS TABLE (kind text, pid int4, relation regclass, part_id int8, job text, phase text, priority int4, done int8, total int8, progress_pct numeric,
			   bytes_written int8, elapsed_ms int8, throughput_mb_s numeric, eta_s numeric, started_at timestamptz, wait_event text,
			   workers_active int4, workers_max int4, pacer_mode text, pacer_delay_ms int4, oltp_active_backends int4,
			   shm_used_bytes int8, shm_limit_bytes int8, shm_util_pct numeric, shm_refusals int8, last_skip text, last_sqlstate text,
			   blocker text, blocked_until timestamptz)
	LANGUAGE sql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, sift, pg_temp AS $fn$
	SELECT a.kind, a.pid, a.relation, a.part_id, a.job, a.phase, a.priority, a.done, a.total, a.progress_pct,
		   a.bytes_written, a.elapsed_ms, a.throughput_mb_s, a.eta_s, a.started_at, a.wait_event,
		   a.workers_active, a.workers_max, a.pacer_mode, a.pacer_delay_ms, a.oltp_active_backends,
		   a.shm_used_bytes, a.shm_limit_bytes, a.shm_util_pct, a.shm_refusals, a.last_skip, a.last_sqlstate,
		   a.blocker, a.blocked_until
	FROM sift.activity(true) a
	WHERE a.kind <> 'completed'
$fn$;
COMMENT ON FUNCTION sift.activity() IS 'The maintenance jobs that run and wait now (kind worker and queued: relation, job, phase, priority, progress, bytes written, elapsed time, throughput, the time left, the wait event, why its last step did not end well, its SQLSTATE, why a queued job waits now and until when) and one summary row (workers, pace, shared memory), whose columns are on every row. Times are in ms and s, sizes in bytes.';

-- sift.indexes: the columns of 5.1 first (kind, table and bytes keep their names), then the 6.0 columns. size is for the eye, size_bytes for a program; a ratio is NULL when its denominator is 0.
CREATE OR REPLACE VIEW sift.indexes AS
	WITH st AS MATERIALIZED (
		SELECT s.* FROM sift_internal.status_health(NULL) s
	), hl AS (
		SELECT k.relation, CASE WHEN bool_or(k.severity = 'error') THEN 'error' WHEN bool_or(k.severity = 'warn') THEN 'warn' ELSE 'info' END AS health
		FROM sift_internal.health_over((SELECT coalesce(jsonb_agg(to_jsonb(s) || jsonb_build_object('relation', s.relation::oid, 'table_name', s.table_name::oid)), '[]') FROM st s)) k
		WHERE k.relation IS NOT NULL GROUP BY k.relation
	)
	SELECT l.relation, l.kind, l."table", l.bytes, l.segments, l.format, l.state,
		   l."table" AS table_name, l.kind AS am, coalesce(h.health, 'ok') AS health,
		   s.live_rows + s.dead_rows AS rows, s.dead_pct, pg_size_pretty(l.bytes) AS size, l.bytes AS size_bytes,
		   s.b_per_row, s.compression_ratio, s.util_pct,
		   CASE WHEN s.format_major >= 2 AND l.kind IN ('sift_col', 'sift_table') THEN format('L0:%s L1:%s L2:%s (%s partns)', s.l0_parts, s.l1_parts, s.l2_parts, s.partitions)
				WHEN l.kind = 'sift' THEN format('%s segs (%s sealed)', s.l1_parts, s.l0_parts)
				WHEN s.format_major IS NOT NULL AND l.kind NOT IN ('sift_preagg', 'sift_scope', 'sift_proj') THEN format('%s segs, %s units (F1)', l.segments, coalesce(s.granules, 0)) END AS structure,
		   coalesce(s.scopes, 0)::int2 AS scopes, coalesce(s.quarantined, l.state = 'quarantined') AS quarantined, s.format_note
	FROM st s
	CROSS JOIN LATERAL (SELECT s.relation, s.am COLLATE "C" AS kind, s.table_name AS "table", s.format_major || '.' || s.format_minor AS format, s.state,
							   coalesce(s.size_bytes, CASE WHEN s.state = 'invalid' THEN pg_relation_size(s.relation) END) AS bytes,
							   CASE WHEN s.format_major >= 2 THEN s.l0_parts + s.l1_parts + s.l2_parts ELSE s.l0_slabs + s.l0_parts + s.l1_parts END AS segments) l
	LEFT JOIN hl h ON h.relation = l.relation;
COMMENT ON VIEW sift.indexes IS 'Sift relations the caller can read, including sift_proj, sift_preagg and sift_scope. Reports format, state (including building, stale and detached for derived indexes), worst health severity, size, rows, compression, utilization, parts and scopes. kind, table and bytes are the 5.1 columns.';
GRANT SELECT ON sift.indexes TO PUBLIC;

-- sift.locks: the page locks of a sift index or sift_table named. A Format 2.0 relation locks virtual blocks at the top of the block range (the key of a unique index, the rows of a transaction, a partition
-- stripe, the relation, a bulk load, a worker, a split, a compaction); pg_locks.page is a signed int4, so a block above 2^31 is read back unsigned.
-- The ranges are those of core/part_lock.h, table/f2/lock/esc.h and table/f2/lock/2pc.h.
CREATE OR REPLACE FUNCTION sift_internal.lock_block(blk int8) RETURNS TABLE (kind text, detail text)
	LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $fn$
	SELECT CASE WHEN blk BETWEEN 4294934528 AND 4294950911 THEN 'unique key'
				WHEN blk BETWEEN 4294955008 AND 4294959103 THEN 'row key'
				WHEN blk BETWEEN 4294959104 AND 4294963199 THEN 'row lock'
				WHEN blk BETWEEN 4294926336 AND 4294930431 THEN 'partition'
				WHEN blk BETWEEN 4294930432 AND 4294934527 THEN 'slab flush'
				WHEN blk = 4294965248 THEN 'maintenance' WHEN blk = 4294965249 THEN 'load' WHEN blk = 4294965250 THEN 'worker' WHEN blk = 4294965251 THEN 'split'
				WHEN blk = 4294965252 THEN 'vacuum read' WHEN blk = 4294965264 THEN 'prepared row lock'
				WHEN blk BETWEEN 4294966272 AND 4294967294 THEN 'compaction'
				ELSE CASE blk WHEN 0 THEN 'maintenance' WHEN 2 THEN 'active segment' WHEN 3 THEN 'worker' WHEN 4 THEN 'tombstones' WHEN 5 THEN 'load' ELSE 'page' END END,
		   CASE WHEN blk BETWEEN 4294934528 AND 4294950911 THEN 'stripe ' || (blk - 4294934528)
				WHEN blk = 4294955008 THEN 'relation' WHEN blk BETWEEN 4294955009 AND 4294959103 THEN 'partition stripe ' || (blk - 4294955009)
				WHEN blk = 4294959104 THEN 'relation' WHEN blk BETWEEN 4294959105 AND 4294963199 THEN 'partition stripe ' || (blk - 4294959105)
				WHEN blk BETWEEN 4294926336 AND 4294930431 THEN 'stripe ' || (blk - 4294926336)
				WHEN blk BETWEEN 4294930432 AND 4294934527 THEN 'stripe ' || (blk - 4294930432)
				WHEN blk = 4294965248 THEN 'format2 relation' WHEN blk = 4294965249 THEN 'bulk load' WHEN blk = 4294965250 THEN 'maint worker' WHEN blk = 4294965251 THEN 'partition split / scopedir'
				WHEN blk = 4294965252 THEN 'manifest readers of VACUUM' WHEN blk = 4294965264 THEN 'PREPARE TRANSACTION'
				WHEN blk BETWEEN 4294966272 AND 4294967294 THEN 'stripe ' || (blk - 4294966272)
				ELSE 'block ' || blk END
$fn$;
COMMENT ON FUNCTION sift_internal.lock_block(int8) IS 'Internal: the kind and the detail that sift.locks gives to the block (unsigned) of a page lock of a sift relation';

CREATE OR REPLACE VIEW sift.locks AS
	SELECT c.oid::regclass AS relation, coalesce(p.kind, k.kind) AS kind,
		   CASE WHEN p.kind IS NULL THEN k.detail ELSE 'partition ' || l.objid::text END AS detail,
		   l.mode, l.granted, l.waitstart AS waiting_since, l.pid
	FROM pg_locks l
	-- In the tags defined by core/part_lock.h, objsubid encodes the partition lock kind. classid and objid identify the relation and partition.
	LEFT JOIN (VALUES (20986, 'partition'), (20987, 'slab flush'), (20988, 'compaction')) p(tag, kind)
		ON l.locktype = 'advisory' AND l.objsubid = p.tag
	JOIN pg_class c ON c.oid = coalesce(l.relation, l.classid)
	JOIN pg_am a ON a.oid = c.relam AND a.amname IN ('sift', 'sift_col', 'sift_table', 'sift_proj', 'sift_preagg', 'sift_scope')
	LEFT JOIN pg_index i ON i.indexrelid = c.oid
	LEFT JOIN LATERAL sift_internal.lock_block(l.page::int8 + CASE WHEN l.page < 0 THEN 4294967296 ELSE 0 END) k ON l.locktype = 'page'
	WHERE (l.locktype = 'page' OR p.tag IS NOT NULL)
	  AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) AND sift._may_inspect(COALESCE(i.indrelid, c.oid))
	UNION ALL
	SELECT CASE WHEN l.classid = 20984 AND l.objsubid = 3 THEN l.objid::regclass END, k.kind, k.detail, l.mode, l.granted, l.waitstart, l.pid
	FROM pg_locks l
	CROSS JOIN LATERAL (SELECT CASE WHEN l.objsubid = 2 AND l.classid = 20983 AND l.objid >= 1397948416::oid AND l.objid < 1397948480::oid THEN 'rewrite slot'
									WHEN l.classid = 20984 AND l.objsubid = 3 THEN 'table vacuum'
									WHEN l.objsubid = 2 AND l.classid = 20984 AND l.objid = 1::oid THEN 'orphan sweep' END AS kind,
							   CASE WHEN l.classid = 20983 THEN 'slot ' || (l.objid::text::int8 - 1397948416) END AS detail) k
	WHERE l.locktype = 'advisory' AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) AND k.kind IS NOT NULL
	  AND (l.classid <> 20984 OR l.objsubid <> 3 OR sift._may_inspect(l.objid::regclass));
COMMENT ON VIEW sift.locks IS 'The page and advisory locks of pg_sift held or waited for now, each named by what it protects (maintenance, worker, load, a unique key, a partition, a slab flush, a split, a compaction, a rewrite slot, a table vacuum), with the mode, whether it is granted, since when a session waits and which one holds it.';
