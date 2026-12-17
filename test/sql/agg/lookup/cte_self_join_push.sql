-- A materialized scope CTE joined to the fact table and referenced again in IN (SELECT id FROM s)
-- forms a self-join whose cardinality PostgreSQL underestimates; cached-probe equivalence pricing
-- must not underprice the native Nested Loop over that self-join and block Sift Aggregate pushdown.
CREATE SCHEMA csj;
GRANT USAGE ON SCHEMA csj TO PUBLIC;
SET search_path = csj, public;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 100;

CREATE TABLE links (grp int, dim_a_id int);
INSERT INTO links
SELECT g - 1, (i * 7) % 600
FROM unnest(ARRAY[0, 1, 5, 60, 200, 600]) WITH ORDINALITY s(n, g), generate_series(0, 599) i
WHERE i < n;

CREATE TABLE ev (
	id int PRIMARY KEY,
	dim_a_id int,
	day date,
	price float8
) WITH (autovacuum_enabled = false);
INSERT INTO ev
SELECT i,
       CASE WHEN i % 41 = 0 THEN NULL WHEN i % 3 = 0 THEN i % 20 ELSE (i * 13) % 590 END,
       date '2024-01-01' + (i * 7) % 500,
       CASE WHEN i % 23 = 0 THEN NULL ELSE 50 + (i * 31) % 300 END
FROM generate_series(1, 30000) i;
CREATE INDEX ev_entity_day ON ev (dim_a_id, day);
SET client_min_messages = warning;
CREATE INDEX ev_col ON ev USING sift_col (id, dim_a_id, day, price);
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) ev;
ANALYZE links;

\ir test/common/sql/agg/base.sql

CREATE FUNCTION periods_q(g int) RETURNS text LANGUAGE sql AS $f$
SELECT format($q$
WITH s AS MATERIALIZED (SELECT dim_a_id AS id FROM links WHERE grp = %s),
periods AS (SELECT * FROM (VALUES
  ('current', daterange('2025-01-01', '2025-04-30', '[]')),
  ('previous', daterange('2024-01-01', '2024-04-30', '[]')),
  ('empty', daterange('2031-01-01', '2031-02-01', '[]'))) p(period, range)),
parsed AS (SELECT e.id, e.dim_a_id, p.period, e.price
           FROM ev e JOIN periods p ON e.day <@ p.range JOIN s ON s.id = e.dim_a_id
           WHERE e.dim_a_id IN (SELECT id FROM s))
SELECT d.period, count(x.id) AS n, count(DISTINCT x.dim_a_id) AS dim_a,
       count(x.price) AS priced, round(avg(x.price)::numeric, 6) AS price,
       round(sum(x.price)::numeric, 6) AS total
FROM periods d LEFT JOIN parsed x ON x.period = d.period GROUP BY d.period $q$, g)
$f$;

SELECT g, pushed(periods_q(g)) AS pushed, runq(periods_q(g), false) = runq(periods_q(g), true) AS same
FROM unnest(ARRAY[3, 4]) g
ORDER BY g;

DROP FUNCTION periods_q(int), outcome(text, bool), runs_in_scan(text), pushed(text), runq(text, bool);
DROP TABLE ev, links;
RESET ALL;
SET client_min_messages = warning;
DROP SCHEMA csj CASCADE;
RESET client_min_messages;
