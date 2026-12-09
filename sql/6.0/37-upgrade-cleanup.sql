-- What the update from 5.x leaves behind in the catalog, and what the sweep after a disabled event trigger leaves.

-- The two helpers of the shared value store of a column are not implemented by the 6.0 library (src/core/retired.c only keeps their symbols for the frozen script of 5.1): the SQL functions that name
-- them would fail with "was removed" and nothing calls them, since sift.col_value_store_compact is an alias that does nothing
DO $$ BEGIN
	IF to_regprocedure('sift._col_value_store_begin(regclass, name)') IS NOT NULL THEN
		DROP FUNCTION sift._col_value_store_begin(regclass, name);
	END IF;
	IF to_regprocedure('sift._col_value_store_end(regclass)') IS NOT NULL THEN
		DROP FUNCTION sift._col_value_store_end(regclass);
	END IF;
END $$;

DO $$ BEGIN
	IF EXISTS (SELECT FROM pg_catalog.pg_event_trigger WHERE evtname = 'sift_projection_defs_drop') THEN
		DROP EVENT TRIGGER sift_projection_defs_drop;
	END IF;
	IF EXISTS (SELECT FROM pg_catalog.pg_event_trigger WHERE evtname = 'sift_projection_defs_bind') THEN
		DROP EVENT TRIGGER sift_projection_defs_bind;
	END IF;
	IF to_regclass('sift.secondary_projections') IS NOT NULL THEN
		DROP VIEW sift.secondary_projections;
	END IF;
	IF to_regclass('sift.projection_defs') IS NOT NULL THEN
		ALTER EXTENSION pg_sift DROP TABLE sift.projection_defs;
		DROP TABLE sift.projection_defs;
	END IF;
	IF to_regprocedure('sift.create_projection(regclass, text, text)') IS NOT NULL THEN
		DROP FUNCTION sift.create_projection(regclass, text, text);
	END IF;
	IF to_regprocedure('sift.drop_projection(regclass, text)') IS NOT NULL THEN
		DROP FUNCTION sift.drop_projection(regclass, text);
	END IF;
	IF to_regprocedure('sift.projection_list()') IS NOT NULL THEN
		DROP FUNCTION sift.projection_list();
	END IF;
	IF to_regprocedure('sift_internal.projection_defs_skip()') IS NOT NULL THEN
		DROP FUNCTION sift_internal.projection_defs_skip();
	END IF;
	IF to_regprocedure('sift_internal.projection_defs_bind()') IS NOT NULL THEN
		DROP FUNCTION sift_internal.projection_defs_bind();
	END IF;
	IF to_regprocedure('sift_internal.projection_defs_drop()') IS NOT NULL THEN
		DROP FUNCTION sift_internal.projection_defs_drop();
	END IF;
END $$;

-- Enabling the DDL hooks also removes orphaned table paths, options, tier and TTL policies, and unused value stores.
CREATE OR REPLACE FUNCTION sift.ddl_hooks_enable(enable boolean) RETURNS int LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
	n int := 0;
	h text;
	dropped record;
BEGIN
	FOR h IN SELECT name FROM sift.ddl_hooks LOOP
		EXECUTE format('ALTER EVENT TRIGGER %I %s', h, CASE WHEN enable THEN 'ENABLE' ELSE 'DISABLE' END);
		n := n + 1;
	END LOOP;
	IF enable THEN
		DELETE FROM sift.table_paths p WHERE NOT EXISTS (SELECT 1 FROM pg_class c WHERE c.oid = p.relid::oid);
		DELETE FROM sift.table_option_values v WHERE NOT EXISTS (SELECT 1 FROM pg_class c WHERE c.oid = v.rel::oid);
		DELETE FROM sift.ttl_policies t WHERE NOT EXISTS (SELECT 1 FROM pg_class c WHERE c.oid = t.relid::oid);
		FOR dropped IN DELETE FROM sift.tier_policies t WHERE NOT EXISTS (SELECT 1 FROM pg_class c WHERE c.oid = t.relid::oid) RETURNING t.uri, t.scope_id
		LOOP
			RAISE NOTICE 'the objects of a dropped sift relation stay in %: directory r%', dropped.uri, lpad(to_hex(dropped.scope_id), 16, '0');
		END LOOP;
		PERFORM sift._col_value_store_drop_unused();
	END IF;
	RETURN n;
END $$;
COMMENT ON FUNCTION sift.ddl_hooks_enable(boolean) IS 'Superuser: disables (false) or enables (true) every event trigger of pg_sift in one call and returns how many it changed; enabling also removes what the drops left meanwhile (declared paths, options, tier and TTL policies, unused value stores). For a library that does not match the SQL, which fails every DDL statement a hook fires on.';
