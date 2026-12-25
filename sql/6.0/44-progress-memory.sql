-- Live build memory, budget, spill count, temp bytes, subphase, copy/carry counts and refresh reasons in sift.progress (active builds + maintenance jobs).
DO $$ BEGIN
	IF EXISTS (SELECT FROM pg_proc WHERE oid = to_regprocedure('sift._progress()') AND NOT ARRAY['mem_bytes', 'mem_budget', 'spills', 'temp_bytes', 'subphase', 'rows_copied', 'rows_carried', 'rebuild_reasons', 'defer_reasons'] <@ proargnames) THEN
		DROP VIEW IF EXISTS sift.progress;
		DROP FUNCTION sift._progress();
	END IF;
END $$;

CREATE OR REPLACE FUNCTION sift._progress(
	OUT pid int4, OUT index oid, OUT job text, OUT phase text,
	OUT segments_done int8, OUT segments_total int8, OUT bytes_written int8, OUT started timestamptz,
	OUT mem_bytes int8, OUT mem_budget int8, OUT spills int8, OUT temp_bytes int8,
	OUT subphase text, OUT rows_copied int8, OUT rows_carried int8,
	OUT rebuild_reasons text, OUT defer_reasons text
)
	RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_progress_rows' LANGUAGE C STABLE
	SET search_path = pg_catalog, pg_temp;

CREATE OR REPLACE VIEW sift.progress AS
	SELECT p.pid, p.index::regclass AS index, p.job, p.phase, p.segments_done, p.segments_total,
	       p.bytes_written, p.started, p.mem_bytes, p.mem_budget, p.spills, p.temp_bytes,
	       p.subphase, p.rows_copied, p.rows_carried, p.rebuild_reasons, p.defer_reasons
	FROM sift._progress() p
	LEFT JOIN pg_index i ON i.indexrelid = p.index
	WHERE sift._may_inspect(COALESCE(i.indrelid, p.index));

COMMENT ON VIEW sift.progress IS 'Active index builds and maintenance jobs visible to the caller: pid, job, phase, subphase, progress counts, bytes written, start time, live memory, spills, temp bytes, rows copied/carried and refresh reasons.';
GRANT SELECT ON sift.progress TO PUBLIC;
