-- The aggregate scan of a LATERAL jsonb_to_recordset or jsonb_each over a Format 2.0 index reads the granules ahead in async batches (col/f2/sink/ext_ahead.c), as the scan of the
-- scalar columns does: over more than a hundred granules (small granules by sift.test_limits) it asks the storage for them, and the rows are the normal plan's.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE docs (id int PRIMARY KEY, tenant_id int NOT NULL, metrics jsonb, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO docs SELECT g, 1 + g % 20,
  CASE WHEN g % 31 = 0 THEN NULL ELSE jsonb_build_object('overall', (g % 50) / 10.0, 'speed', g % 7) END,
  (SELECT jsonb_agg(jsonb_build_object('type', 'type_' || chr(97 + (g + j) % 4), 'score', (g * j) % 10, 'note', md5((g * j)::text))) FROM generate_series(1, 1 + g % 3) j)
FROM generate_series(1, 40000) g;
CREATE INDEX docs_col ON docs USING sift_col (id, tenant_id, metrics, items) WITH (paths = 'items[]{type text, score float8, note text}, metrics.* float8');
VACUUM (FREEZE, ANALYZE) docs;
SELECT granules > 100 AS over_100_granules FROM sift.status('docs_col');

CREATE FUNCTION read_ahead(q text, OUT expansion text, OUT async_batches bool, OUT differences bigint) LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	n jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	SELECT x INTO n FROM jsonb_path_query(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') x LIMIT 1;
	expansion := n ->> 'Expansion';
	async_batches := (n -> 'Sift' -> 'I/O and Memory' ->> 'Async Read Batches')::bigint > 0;
	differences := sift_helpers.agg_differences_min_10_rows(q);
END $$;

SELECT 'recordset' AS shape, * FROM read_ahead($q$SELECT e.type, e.score, count(*), max(e.note) FROM docs d CROSS JOIN LATERAL jsonb_to_recordset(d.items) e(type text, score float8, note text) GROUP BY 1, 2$q$);
SELECT 'each' AS shape, * FROM read_ahead($q$SELECT d.tenant_id, m.key, count(*), round(sum(m.value::float8)::numeric, 6) FROM docs d CROSS JOIN LATERAL jsonb_each(d.metrics) m GROUP BY 1, 2$q$);
RESET sift.test_limits;
DROP TABLE docs;
DROP FUNCTION read_ahead(text);
DROP EXTENSION pg_sift_helpers;
