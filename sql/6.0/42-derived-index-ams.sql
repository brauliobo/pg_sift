CREATE OR REPLACE FUNCTION sift.proj_handler(internal) RETURNS index_am_handler
AS 'MODULE_PATHNAME', 'sift_proj_handler' LANGUAGE C STRICT;
CREATE OR REPLACE FUNCTION sift.preagg_handler(internal) RETURNS index_am_handler
AS 'MODULE_PATHNAME', 'sift_preagg_handler' LANGUAGE C STRICT;
CREATE OR REPLACE FUNCTION sift.scope_handler(internal) RETURNS index_am_handler
AS 'MODULE_PATHNAME', 'sift_scope_handler' LANGUAGE C STRICT;

DO $$ BEGIN
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_am WHERE amname = 'sift_proj') THEN
		CREATE ACCESS METHOD sift_proj TYPE INDEX HANDLER sift.proj_handler;
	END IF;
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_am WHERE amname = 'sift_preagg') THEN
		CREATE ACCESS METHOD sift_preagg TYPE INDEX HANDLER sift.preagg_handler;
	END IF;
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_am WHERE amname = 'sift_scope') THEN
		CREATE ACCESS METHOD sift_scope TYPE INDEX HANDLER sift.scope_handler;
	END IF;
END $$;

DO $$ BEGIN
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_opclass WHERE opcname = 'proj_ops' AND opcnamespace = 'sift'::regnamespace) THEN
		CREATE OPERATOR CLASS sift.proj_ops DEFAULT FOR TYPE anyelement USING sift_proj
		AS STORAGE anyelement;
	END IF;
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_opclass WHERE opcname = 'preagg_ops' AND opcnamespace = 'sift'::regnamespace) THEN
		CREATE OPERATOR CLASS sift.preagg_ops DEFAULT FOR TYPE anyelement USING sift_preagg
		AS STORAGE anyelement;
	END IF;
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_opclass WHERE opcname = 'scope_ops' AND opcnamespace = 'sift'::regnamespace) THEN
		CREATE OPERATOR CLASS sift.scope_ops DEFAULT FOR TYPE anyelement USING sift_scope
		AS STORAGE anyelement;
	END IF;
END $$;

COMMENT ON ACCESS METHOD sift_preagg IS 'Stores aggregate summaries by part, granule, or across parts.';

COMMENT ON OPERATOR CLASS sift.proj_ops USING sift_proj IS 'Default operator class for ordered projections.';
COMMENT ON OPERATOR CLASS sift.preagg_ops USING sift_preagg IS 'Default operator class for pre-aggregated summaries.';
COMMENT ON OPERATOR CLASS sift.scope_ops USING sift_scope IS 'Default operator class for scoped summaries.';

CREATE OR REPLACE FUNCTION sift_internal.derived_ddl() RETURNS event_trigger
AS 'MODULE_PATHNAME', 'sift_derived_ddl' LANGUAGE C;
REVOKE ALL ON FUNCTION sift_internal.derived_ddl() FROM PUBLIC;

DO $$ BEGIN
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_event_trigger WHERE evtname = 'sift_derived_ddl_start') THEN
		CREATE EVENT TRIGGER sift_derived_ddl_start ON ddl_command_start WHEN TAG IN ('ALTER INDEX', 'DROP INDEX')
		EXECUTE FUNCTION sift_internal.derived_ddl();
	END IF;
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_event_trigger WHERE evtname = 'sift_derived_ddl_end') THEN
		CREATE EVENT TRIGGER sift_derived_ddl_end ON ddl_command_end WHEN TAG IN ('ALTER INDEX')
		EXECUTE FUNCTION sift_internal.derived_ddl();
	END IF;
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_event_trigger WHERE evtname = 'sift_derived_partition_ddl') THEN
		CREATE EVENT TRIGGER sift_derived_partition_ddl ON ddl_command_end WHEN TAG IN ('CREATE INDEX', 'CREATE TABLE', 'ALTER TABLE')
		EXECUTE FUNCTION sift_internal.derived_ddl();
	END IF;
END $$;

CREATE OR REPLACE FUNCTION sift.check(index regclass DEFAULT NULL, heapallindexed bool DEFAULT false, max_problems int DEFAULT 100)
RETURNS TABLE (index regclass, segment bigint, problem text, detail text) LANGUAGE sql VOLATILE SET search_path = pg_catalog, sift, pg_temp AS $$
	-- $1 index, $2 heapallindexed, $3 max_problems (CHECK is a keyword: no qualifying with the function name)
	SELECT r.index, r.segment, r.problem, r.detail
	FROM (SELECT o.oid
		  FROM pg_catalog.pg_class o
		  JOIN pg_catalog.pg_am a ON a.oid = o.relam
		  LEFT JOIN pg_catalog.pg_index i ON i.indexrelid = o.oid
		  WHERE CASE WHEN o.oid = $1 THEN true -- with $2 a table brings its Sift indexes
				ELSE ($1 IS NULL OR ($2 AND i.indrelid = $1))
					 AND a.amname IN ('sift', 'sift_col', 'sift_table', 'sift_proj', 'sift_preagg', 'sift_scope') AND o.relkind IN ('i', 'r', 'm')
					 AND (i.indexrelid IS NULL OR (i.indisvalid AND i.indisready))
					 AND (o.relpersistence <> 't' OR o.relnamespace = pg_catalog.pg_my_temp_schema())
					 AND (o.relpersistence <> 'u' OR NOT pg_catalog.pg_is_in_recovery())
					 AND pg_catalog.has_table_privilege(coalesce(i.indrelid, o.oid), 'MAINTAIN')
				END
		  ORDER BY o.oid) c,
		 LATERAL sift._check(c.oid, $2, $3) r
	LIMIT $3
$$;

CREATE OR REPLACE FUNCTION sift.suggest_indexes()
RETURNS TABLE (relation regclass, reason text, scans bigint, units bigint, ddl text)
AS 'MODULE_PATHNAME', 'sift_suggest_indexes' LANGUAGE C VOLATILE;

COMMENT ON FUNCTION sift.suggest_indexes() IS 'Index definitions for aggregate, ordered scan and scope join workloads observed by the current session.';
