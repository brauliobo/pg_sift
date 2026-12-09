CREATE EXTENSION pg_walinspect;
CREATE EXTENSION pageinspect;
CREATE TABLE preagg_wal_mark (mark bool DEFAULT true);

CREATE FUNCTION pg_temp.preagg_wal_entries(idx regclass, since pg_lsn)
RETURNS TABLE (start_lsn pg_lsn, record_length int, blk bigint)
LANGUAGE sql AS $$
	SELECT start_lsn, record_length, relblocknumber
	FROM pg_get_wal_block_info(since, pg_current_wal_insert_lsn(), false)
	WHERE reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
		AND relfilenode = pg_relation_filenode(idx)
$$;

CREATE FUNCTION pg_temp.preagg_wal_blocks(idx regclass, since pg_lsn) RETURNS SETOF bigint
LANGUAGE sql AS $$
	SELECT DISTINCT blk FROM pg_temp.preagg_wal_entries(idx, since)
$$;

CREATE FUNCTION pg_temp.preagg_wal_stats(idx regclass, since pg_lsn) RETURNS TABLE (wal_bytes bigint, dirty_blocks bigint)
LANGUAGE sql AS $$
	WITH entries AS (SELECT * FROM pg_temp.preagg_wal_entries(idx, since))
	SELECT (SELECT coalesce(sum(record_length), 0) FROM (SELECT DISTINCT start_lsn, record_length FROM entries) records),
		count(DISTINCT blk)
	FROM entries
$$;

CREATE FUNCTION pg_temp.preagg_payload_blocks(idx regclass) RETURNS SETOF bigint
LANGUAGE sql AS $$
	SELECT blk
	FROM generate_series(1, pg_relation_size(idx) / current_setting('block_size')::int - 1) blk
	CROSS JOIN LATERAL (SELECT get_raw_page(idx::text, blk) AS raw) p
	CROSS JOIN LATERAL page_header(raw) h
	WHERE CASE WHEN h.special > 0 THEN get_byte(raw, h.special) + get_byte(raw, h.special + 1) IN (4, 34, 35, 43) ELSE false END
$$;
