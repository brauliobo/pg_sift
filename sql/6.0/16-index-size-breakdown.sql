-- The release candidate of 6.0 had no exact argument: its overload goes, so that a call with one argument is not ambiguous
DO $$ BEGIN DROP FUNCTION IF EXISTS sift.index_size_breakdown(regclass); END $$;
CREATE OR REPLACE FUNCTION sift.index_size_breakdown(idx regclass, exact bool DEFAULT false)
RETURNS TABLE (category text, bytes bigint, pct_of_total numeric, bytes_per_row numeric)
	AS 'MODULE_PATHNAME', 'sift_index_size_breakdown' LANGUAGE C STRICT STABLE;
COMMENT ON FUNCTION sift.index_size_breakdown(regclass, bool) IS 'Where the bytes of an index of format major 2 are, one row per category (granule chunks by column class, dictionaries, zones, time strides, skip indexes, pre-aggregates, scope sections by level, tid index, deletes, slab, column deltas, manifest, free blocks, page slack), adding up to pg_relation_size. Reads the metadata alone; exact => true reads every granule and block';

CREATE OR REPLACE FUNCTION sift.col_sections(rel regclass, exact bool, OUT section text, OUT leaf text, OUT bytes int8)
	RETURNS SETOF record AS 'MODULE_PATHNAME', 'sift_col_sections' LANGUAGE C STRICT VOLATILE;
COMMENT ON FUNCTION sift.col_sections(regclass, bool) IS 'sift.col_sections of a relation of format major 2 with exact => true: every granule and every block read, the pages that are no stream by their type';
