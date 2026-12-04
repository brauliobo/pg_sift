-- sift.cache_stats: the shared memory pools and the caches of the calling backend, one row each, with the reads that found an entry and that did not, the evictions, the bytes held and
-- the budget (src/col/cache_stats.c). A role outside pg_read_all_stats sees its backend's caches alone under 'all', and is refused 'shared'.
CREATE OR REPLACE FUNCTION sift.cache_stats(scope text DEFAULT 'all', OUT scope text, OUT name text, OUT hits int8, OUT misses int8, OUT evictions int8, OUT bytes_used int8,
		OUT bytes_budget int8, OUT standby_bypassed int8) RETURNS SETOF record
	AS 'MODULE_PATHNAME', 'sift_cache_stats' LANGUAGE C STRICT VOLATILE PARALLEL RESTRICTED SET search_path = pg_catalog, pg_temp;
COMMENT ON FUNCTION sift.cache_stats(text) IS 'The shared memory pools (for members of pg_read_all_stats) and the caches of this backend, one row each: reads that found an entry and that did not (NULL where not counted), evictions, bytes held (NULL where not told) and budget, and reads that went past a pool during recovery. scope: all, shared or backend.';
