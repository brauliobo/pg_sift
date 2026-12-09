-- The release candidate of 6.0 had no exact argument: its overload goes, so that a call with one argument is not ambiguous
DO $$ BEGIN DROP FUNCTION IF EXISTS sift.index_size_breakdown(regclass); END $$;
CREATE OR REPLACE FUNCTION sift.index_size_breakdown(idx regclass, exact bool DEFAULT false)
RETURNS TABLE (category text, bytes bigint, pct_of_total numeric, bytes_per_row numeric)
	AS 'MODULE_PATHNAME', 'sift_index_size_breakdown' LANGUAGE C STRICT STABLE;
COMMENT ON FUNCTION sift.index_size_breakdown(regclass, bool) IS 'Where the bytes of a Format 2 relation are, including sift_proj, sift_preagg and sift_scope, one row per category (column chunks, dictionaries, zones, strides, skips, pre-aggregates, scope levels, TIDs, deletes, slab, deltas, manifest, free blocks and slack), adding up to pg_relation_size. Reads the metadata alone; exact => true reads every granule and block';

CREATE OR REPLACE FUNCTION sift.col_sections(rel regclass, exact bool, OUT section text, OUT leaf text, OUT bytes int8)
	RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_col_sections' LANGUAGE C STRICT VOLATILE;
COMMENT ON FUNCTION sift.col_sections(regclass, bool) IS 'Section bytes for a Format 2 relation, including derived indexes. With exact => true, reads every granule and block and accounts for non-stream pages by type';
