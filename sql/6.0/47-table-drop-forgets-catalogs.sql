-- The options and declared paths of a dropped sift_table go from sql_drop event triggers, which fire in every session, also one that never loaded the library, and after the
-- table is gone: a logical subscriber reads the key of a row as the name of the table, and a row deleted while the table is still there would take the options of the subscriber's
-- own table of that name. PostgreSQL fires no sql_drop trigger for the temporary tables that DISCARD TEMP, ON COMMIT DROP and the end of a session drop: the object access hook of
-- the library forgets the rows of every temporary table, so the triggers skip them.
CREATE OR REPLACE FUNCTION sift.table_paths_drop() RETURNS event_trigger
	LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $fn$
BEGIN
	DELETE FROM sift.table_paths p USING pg_event_trigger_dropped_objects() d
		WHERE d.classid = 'pg_class'::regclass AND d.objsubid = 0 AND NOT d.is_temporary AND p.relid = d.objid;
END
$fn$;

CREATE OR REPLACE FUNCTION sift.table_option_values_drop() RETURNS event_trigger
	LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $fn$
BEGIN
	DELETE FROM sift.table_option_values v USING pg_event_trigger_dropped_objects() d
		WHERE d.classid = 'pg_class'::regclass AND d.objsubid = 0 AND NOT d.is_temporary AND v.rel::oid = d.objid;
END
$fn$;

DO $$
BEGIN
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_event_trigger WHERE evtname = 'sift_table_paths_drop') THEN
		CREATE EVENT TRIGGER sift_table_paths_drop ON sql_drop EXECUTE FUNCTION sift.table_paths_drop();
	END IF;
	IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_event_trigger WHERE evtname = 'sift_table_option_values_drop') THEN
		CREATE EVENT TRIGGER sift_table_option_values_drop ON sql_drop EXECUTE FUNCTION sift.table_option_values_drop();
	END IF;
END $$;
COMMENT ON EVENT TRIGGER sift_table_option_values_drop IS 'After a DROP: removes the rows of sift.table_option_values of the tables that went (the drop of a temporary table removes its own)';
COMMENT ON EVENT TRIGGER sift_table_paths_drop IS 'After a DROP: removes the declared paths of sift.table_paths of the tables that went (the drop of a temporary table removes its own)';
