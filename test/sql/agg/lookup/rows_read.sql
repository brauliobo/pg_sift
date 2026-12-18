-- A lookup joined through a btree index (the events of the entities of a list) is priced by the rows the index gives the loader, before the table's other filters, and
-- by a heap page visit for each: a list of entities that PostgreSQL's statistics cannot tell from a typical one (no longer in the most common values) owns many times
-- the events of a typical one, and the scan driven by the entities was priced at a twentieth of the normal plan though it ran as long. Each list below, from the
-- hottest to the coldest, takes the plan its run times favour; the rows are those of the normal plan.
-- Format 2 (with the test library the index is Format 2 on every run); agg/lookup/rows_read_f1 runs the same statements on Format 1. The parts of a Format 2 index are
-- not ordered by key_cut and no directory keys an entity of a thousand (sift.col_sections: directories 0), so a scan of the index for a list reads all its granules: the
-- hottest list is driven by the events, the next by the entities through the btree, and the colder ones take the normal plan.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\set mid_skip 240
\ir test/common/sql/agg/lookup/rows_read.sql
