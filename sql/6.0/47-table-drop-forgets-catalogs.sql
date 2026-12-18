-- The options, declared paths and TTL of a sift_table go when the table is dropped, from the object access hook of the library: no sql_drop event trigger fires for the temporary
-- tables that DISCARD TEMP, ON COMMIT DROP and the end of a session drop, which left their rows behind.
DO $$
BEGIN
	DROP EVENT TRIGGER IF EXISTS sift_table_option_values_drop;
	DROP FUNCTION IF EXISTS sift.table_option_values_drop();
	DROP EVENT TRIGGER IF EXISTS sift_table_paths_drop;
	DROP FUNCTION IF EXISTS sift.table_paths_drop();
END $$;
