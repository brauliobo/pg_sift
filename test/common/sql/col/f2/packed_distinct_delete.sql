CREATE TABLE items(id int PRIMARY KEY, entity int, pair int, doc jsonb);
INSERT INTO items
SELECT i, CASE i WHEN 8190 THEN NULL WHEN 8192 THEN -1 ELSE (i - 1) / :n END, i / 2,
       jsonb_build_object('a', CASE WHEN i = 8191 THEN NULL ELSE 5 END, 'b', 8)
FROM generate_series(1, 8192) i;
VACUUM (FREEZE, ANALYZE) items;
CREATE INDEX items_col ON items USING sift_col(id, entity, pair, doc)
    WITH (key_order = 'id', paths = 'doc.* float8', preagg = 'off');
CREATE INDEX items_pa ON items USING sift_preagg(entity)
    WITH (unnest = 'doc.*', measures = 'avg(value), count(distinct id), count(distinct pair), buckets(value, 6, 8)',
          granularity = 'part', refresh = 'manual');
SELECT :n, 'source', count(*) = 1, sum(granules) = 64 FROM sift.parts('items_col');
SELECT $$SELECT entity, m.key, count(DISTINCT id), count(DISTINCT id) FILTER (WHERE m.value::float8 < 6),
    count(DISTINCT pair), count(DISTINCT pair) FILTER (WHERE m.value::float8 < 6), count(DISTINCT pair) FILTER (WHERE m.value::float8 = 8)
    FROM items CROSS JOIN LATERAL jsonb_each_text(doc) m GROUP BY 1, 2$$ q \gset
SELECT $$SELECT m.key, count(DISTINCT id), count(DISTINCT pair), count(DISTINCT pair) FILTER (WHERE m.value::float8 >= 6)
    FROM items CROSS JOIN LATERAL jsonb_each_text(doc) m GROUP BY 1$$ q_key \gset
SELECT :n, 'stored', pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'items_pa');
DELETE FROM items WHERE id IN (1, 4, 5, 6);
\ir packed_distinct_refresh.sql
UPDATE items SET doc = jsonb_set(doc, '{a}', '6') WHERE id = 2;
\ir packed_distinct_refresh.sql
DELETE FROM items WHERE id IN (8191, 8192);
\ir packed_distinct_refresh.sql
DROP TABLE items;
