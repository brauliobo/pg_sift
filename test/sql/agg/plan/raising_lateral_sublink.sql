-- A one-row LATERAL lookup whose output may raise is computed by the query from the columns it reads (agg/plan/lateral_inline.c); an output that holds a
-- sub-select stays in the lookup: the rewrite moves expressions, not sub-selects. The statement plans and answers as PostgreSQL does.
-- requires: build col
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE events (id int, grp int, k text) WITH (autovacuum_enabled = off);
INSERT INTO events SELECT i, i % 5, (ARRAY['a', 'b', 'A', 'z'])[1 + i % 4] FROM generate_series(1, 20000) i;
CREATE INDEX events_col ON events USING sift_col (id, grp, k);
CREATE TABLE lookup_map (k text PRIMARY KEY, d int, w int);
INSERT INTO lookup_map SELECT x, 1 + ascii(x) % 3, ascii(x) FROM unnest(ARRAY['a', 'b', 'A']) x;
VACUUM (FREEZE, ANALYZE) events, lookup_map;

-- the raising output divides by a sub-select of the lookup row; the other reads a column
SELECT e.grp, sum(lm.r), count(lm.s) FROM events e
LEFT JOIN LATERAL (SELECT 100 / (SELECT min(d) FROM lookup_map WHERE w >= m.w) AS r, m.w AS s FROM lookup_map m WHERE m.k = e.k LIMIT 1) lm ON true
GROUP BY 1 ORDER BY 1;
SET sift.enable_agg = off;
SELECT e.grp, sum(lm.r), count(lm.s) FROM events e
LEFT JOIN LATERAL (SELECT 100 / (SELECT min(d) FROM lookup_map WHERE w >= m.w) AS r, m.w AS s FROM lookup_map m WHERE m.k = e.k LIMIT 1) lm ON true
GROUP BY 1 ORDER BY 1;
RESET sift.enable_agg;
-- the sub-select of the rows of key 'a' is zero: both plans raise
SELECT e.grp, sum(lm.r) FROM events e
LEFT JOIN LATERAL (SELECT 100 / (SELECT min(d) - 2 FROM lookup_map WHERE w >= m.w) AS r FROM lookup_map m WHERE m.k = e.k LIMIT 1) lm ON true
GROUP BY 1 ORDER BY 1;
SET sift.enable_agg = off;
SELECT e.grp, sum(lm.r) FROM events e
LEFT JOIN LATERAL (SELECT 100 / (SELECT min(d) - 2 FROM lookup_map WHERE w >= m.w) AS r FROM lookup_map m WHERE m.k = e.k LIMIT 1) lm ON true
GROUP BY 1 ORDER BY 1;
RESET sift.enable_agg;

DROP TABLE events, lookup_map;
