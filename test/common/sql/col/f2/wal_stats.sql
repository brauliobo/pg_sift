CREATE FUNCTION pg_temp.wal_generic_bytes(lsn0 pg_lsn, lsn1 pg_lsn) RETURNS bigint
LANGUAGE plpgsql AS $$
DECLARE
	hi pg_lsn := least(lsn1, pg_current_wal_lsn());
	bytes bigint;
BEGIN
	IF hi <= lsn0 THEN
		RETURN 0;
	END IF;
	SELECT COALESCE(sum(combined_size), 0) INTO bytes
	FROM pg_get_wal_stats(lsn0, hi)
	WHERE "resource_manager/record_type" = 'Generic';
	RETURN bytes;
END $$;
