-- A lookup joined through a btree index (the events of the entities of a list) is priced by the rows the index gives the loader, before the table's other filters, and
-- by a heap page visit for each: a list of entities that PostgreSQL's statistics cannot tell from a typical one (no longer in the most common values) owns many times
-- the events of a typical one, and the scan driven by the entities was priced at a twentieth of the normal plan though it ran as long. Each list below, from the
-- hottest to the coldest, takes the plan its run times favour; the rows are those of the normal plan.
-- Format 1: the statements of agg/lookup/rows_read on Format 1 indexes, whose units key_cut cuts by the entity: a scan for a list reads the units of its entities, so the
-- scan driven by the events is the faster plan down to the cold lists, where the normal plan reads fewer rows than the units hold.
SET sift.test_create_format1 = on;
\set mid_skip 200
\ir test/common/sql/agg/lookup/rows_read.sql
