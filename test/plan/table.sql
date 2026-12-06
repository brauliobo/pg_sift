-- The tables of gen.sql as sift_table (scripts/run/plangate.sh --table): the sift_col indexes dropped, every table and partition rewritten into the table
-- access method, the typed jsonb paths of the heap index declared on the table (the segments written before hold none: the table is rewritten), statistics and freeze as after gen.sql.
\set ON_ERROR_STOP on
-- the pages of the rewritten tables follow work_mem: the stock value, so that every lane (the first one's settings are the database's) plans on the same pages
SET work_mem = '4MB';
DROP INDEX events_col, facts_col, pings_col, parents_col, events_dirty_col, facts_b_col, sf_events_col;
SELECT format('DROP INDEX %s', i.indexrelid::regclass) FROM pg_index i JOIN pg_class x ON x.oid = i.indexrelid JOIN pg_am a ON a.oid = x.relam
	WHERE a.amname = 'sift_col' AND i.indrelid::regclass::text LIKE 'events_part%' \gexec
SELECT format('ALTER TABLE %s SET ACCESS METHOD sift_table', c.oid::regclass) FROM pg_class c
	WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p') ORDER BY c.relname \gexec
SELECT sift.table_set_paths('events', 'doc', 'doc.metrics.* float8, doc.parts[]{kind astext, sub astext, dir_a astext, score float8}');
SELECT sift.table_set_paths('sf_events', 'doc', 'doc.channel text, doc.score float8, doc.flag text, doc.items[]{kind astext, score float8}');
VACUUM FULL events;
VACUUM FULL sf_events;
VACUUM (FREEZE, ANALYZE) dims, parents, events, events_dirty, facts, pings, buckets, events_part, facts_b, dim_b, dim_c, links_b, sf_category, sf_product, sf_region, sf_events, tbl_store;
RESET work_mem;
