-- Per-index cumulative maintenance cost, derived batch churn, refresh trigger, debounce next_run_at, and preagg serving counters.
CREATE OR REPLACE FUNCTION sift_internal.rel_observability(
	rel regclass,
	OUT runs int8,
	OUT total_bytes_written int8,
	OUT last_bytes_written int8,
	OUT total_ms int8,
	OUT reused_batches int8,
	OUT rebuilt_batches int8,
	OUT last_trigger text,
	OUT next_run_at timestamptz,
	OUT preagg_scans int8,
	OUT delta_rows_overlaid int8,
	OUT base_fallbacks int8)
	RETURNS record
	AS 'MODULE_PATHNAME', 'sift_rel_observability' LANGUAGE C STRICT STABLE SET search_path = pg_catalog, pg_temp;
COMMENT ON FUNCTION sift_internal.rel_observability(regclass) IS 'Internal: per-relation cumulative maintenance cost, derived batch churn, last refresh trigger, next scheduled run, and preagg hit/overlay/fallback counters';

CREATE OR REPLACE FUNCTION sift_internal.maint_rss(
	OUT checks int8,
	OUT trim_count int8,
	OUT released_bytes int8,
	OUT peak_rss_bytes int8,
	OUT last_rss_before int8,
	OUT last_rss_after int8,
	OUT last_budget_bytes int8)
	RETURNS record
	AS 'MODULE_PATHNAME', 'sift_maint_rss' LANGUAGE C STABLE SET search_path = pg_catalog, pg_temp;
COMMENT ON FUNCTION sift_internal.maint_rss() IS 'Internal: maintenance worker-wide RssAnon envelope checks, trim count, cumulative released bytes, peak RSS, and last trim before/after/budget bytes';

CREATE OR REPLACE VIEW sift.workers AS
	SELECT c.oid::regclass AS index, a.amname::text AS kind, w.segments, w.sealed, w.running, w.failures, w.failed_at, w.next_retry,
		   w.error_code, w.last_error,
		   CASE
			   WHEN a.amname = 'sift_col' THEN sift.col_maintenance_due(r.oid)
			   WHEN a.amname IN ('sift_proj', 'sift_preagg', 'sift_scope') THEN (SELECT st.maint_due FROM sift.status(r.oid) st)
		   END AS due,
		   c.oid::regclass AS relation, i.indrelid::regclass AS "table",
		   h.last_ok, h.last_job, h.last_ms, h.failures_total,
		   qs.quarantined, qs.since AS quarantined_since, qs.reason AS quarantine_reason,
		   o.runs, o.total_bytes_written, o.last_bytes_written, o.total_ms,
		   o.reused_batches, o.rebuilt_batches, o.last_trigger, o.next_run_at,
		   o.preagg_scans, o.delta_rows_overlaid, o.base_fallbacks
	FROM pg_catalog.pg_class c
	JOIN pg_catalog.pg_am a ON a.oid = c.relam AND a.amname IN ('sift', 'sift_col', 'sift_proj', 'sift_preagg', 'sift_scope')
	JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid AND i.indisready
	CROSS JOIN LATERAL sift._quarantine_state(c.oid) qs
	LEFT JOIN LATERAL (SELECT c.oid WHERE NOT qs.quarantined) r ON true
	LEFT JOIN LATERAL sift.worker_state(r.oid) w ON true
	LEFT JOIN LATERAL sift.worker_history(r.oid) h ON true
	LEFT JOIN LATERAL sift_internal.rel_observability(r.oid) o ON true
	WHERE c.relkind = 'i' AND sift._may_inspect(i.indrelid) AND (w.segments IS NOT NULL OR qs.quarantined)
	UNION ALL
	SELECT c.oid::regclass, a.amname::text, w.segments, w.sealed, w.running, w.failures, w.failed_at, w.next_retry,
		   w.error_code, w.last_error, (SELECT st.maint_due FROM sift.status(c.oid) st), c.oid::regclass, c.oid::regclass,
		   h.last_ok, h.last_job, h.last_ms, h.failures_total, false, NULL::timestamptz, NULL::text,
		   o.runs, o.total_bytes_written, o.last_bytes_written, o.total_ms,
		   o.reused_batches, o.rebuilt_batches, o.last_trigger, o.next_run_at,
		   o.preagg_scans, o.delta_rows_overlaid, o.base_fallbacks
	FROM pg_catalog.pg_class c
	JOIN pg_catalog.pg_am a ON a.oid = c.relam AND a.amname = 'sift_table'
	CROSS JOIN LATERAL sift.worker_state(c.oid) w
	LEFT JOIN LATERAL sift.worker_history(c.oid) h ON true
	LEFT JOIN LATERAL sift_internal.rel_observability(c.oid) o ON true
	WHERE c.relkind IN ('r', 'm') AND sift._may_inspect(c.oid) AND w.segments IS NOT NULL;
COMMENT ON VIEW sift.workers IS 'One row per sift, sift_col, sift_proj, sift_preagg and sift_scope index and per sift_table the caller can look at: segments, write buffers, whether maintenance runs, failures, next retry, last error, due reason, last ok step, quarantine state, cumulative maintenance cost, derived batch churn, last refresh trigger, next scheduled run, and preagg hit/overlay/fallback counters.';
GRANT SELECT ON sift.workers TO PUBLIC;

CREATE OR REPLACE FUNCTION sift.maint_history(rel regclass DEFAULT NULL)
RETURNS TABLE (
	relation regclass,
	am text,
	job text,
	status text,
	trigger_reason text,
	started_at timestamptz,
	finished_at timestamptz,
	duration_ms int8,
	scanned_rows int8,
	copied_rows int8,
	carried_rows int8,
	bytes_written int8,
	wal_bytes int8,
	blocks_before int8,
	blocks_after int8,
	blocks_shrunk int8,
	rebuild_reasons text,
	shrink_skip_reason text,
	sqlstate text
)
AS 'MODULE_PATHNAME', 'sift_maint_history'
LANGUAGE C STABLE SET search_path = pg_catalog, pg_temp;
GRANT EXECUTE ON FUNCTION sift.maint_history(regclass) TO PUBLIC;
COMMENT ON FUNCTION sift.maint_history(regclass) IS 'Recent completed manual and background maintenance runs from shared memory (newest first), filtered to relations the caller may inspect.';
