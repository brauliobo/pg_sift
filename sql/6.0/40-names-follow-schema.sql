-- ALTER SCHEMA .. RENAME TO: the connect and scope options that qualify a table with the schema, and the definitions of sift.projections of its tables, follow the new name
-- (src/col/names.c), as they follow a table renamed or moved by ALTER TABLE.
DO $$ BEGIN
	IF NOT EXISTS (SELECT 1 FROM pg_event_trigger WHERE evtname = 'sift_col_names_follow_schema') THEN
		CREATE EVENT TRIGGER sift_col_names_follow_schema ON ddl_command_end WHEN TAG IN ('ALTER SCHEMA') EXECUTE FUNCTION sift.col_names_follow();
	END IF;
END $$;
COMMENT ON EVENT TRIGGER sift_col_names_follow_schema IS 'After ALTER SCHEMA RENAME TO: the connect and scope options of the sift_col indexes and sift_tables that qualify a table with the schema, and the definitions of sift.projections, follow the new name';
