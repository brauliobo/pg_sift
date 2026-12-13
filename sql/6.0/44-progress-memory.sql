-- Live build memory, budget, spill count and temp bytes in sift.progress (active builds + maintenance jobs).
DO $$ BEGIN
	IF EXISTS (SELECT FROM pg_proc WHERE oid = to_regprocedure('sift._progress()') AND NOT ARRAY['mem_bytes', 'mem_budget', 'spills', 'temp_bytes'] <@ proargnames) THEN
		DROP VIEW IF EXISTS sift.progress;
		DROP FUNCTION sift._progress();
	END IF;
END $$;

CREATE OR REPLACE FUNCTION sift._progress(
	OUT pid int4, OUT index oid, OUT job text, OUT phase text,
	OUT segments_done int8, OUT segments_total int8, OUT bytes_written int8, OUT started timestamptz,
	OUT mem_bytes int8, OUT mem_budget int8, OUT spills int8, OUT temp_bytes int8
)
	RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_progress_rows' LANGUAGE C STABLE
	SET search_path = pg_catalog, pg_temp;

CREATE OR REPLACE VIEW sift.progress AS
	SELECT p.pid, p.index::regclass AS index, p.job, p.phase, p.segments_done, p.segments_total,
	       p.bytes_written, p.started, p.mem_bytes, p.mem_budget, p.spills, p.temp_bytes
	FROM sift._progress() p
	LEFT JOIN pg_index i ON i.indexrelid = p.index
	WHERE sift._may_inspect(COALESCE(i.indrelid, p.index));

COMMENT ON VIEW sift.progress IS 'The maintenance jobs and active index builds of the database on an index the caller can look at: pid, job, phase, segments, bytes written, start time, and live build memory, budget, spills and temp bytes.';
GRANT SELECT ON sift.progress TO PUBLIC;
