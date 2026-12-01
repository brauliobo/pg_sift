\pset format unaligned
BEGIN;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;

CREATE TABLE lat_fact (dim_a_id int, flag bool, pad text);
CREATE TABLE lat_keys (id int PRIMARY KEY, grp int, prop int);
CREATE TABLE lat_dim (grp int, prop int);
INSERT INTO lat_fact
SELECT CASE WHEN i % 11 <> 0 THEN 1 + i % 60 END, i % 4 = 0, repeat('x', 120)
FROM generate_series(1, 300) i;
INSERT INTO lat_keys
SELECT i, i % 12, CASE WHEN i % 3 <> 0 THEN i % 40 END FROM generate_series(1, 60) i;
INSERT INTO lat_dim
SELECT i % 12, CASE WHEN i % 7 <> 0 THEN i * 7 % 40 END FROM generate_series(1, 30) i;
SET LOCAL client_min_messages = warning;
CREATE INDEX ON lat_fact (dim_a_id);
CREATE INDEX ON lat_fact USING sift_col (dim_a_id, flag);
CREATE INDEX ON lat_keys (grp);
CREATE INDEX ON lat_keys USING sift_col (id, grp, prop);
RESET client_min_messages;
ANALYZE lat_fact, lat_keys, lat_dim;

SET LOCAL max_parallel_workers_per_gather = 2;
SET LOCAL parallel_setup_cost = 0;
SET LOCAL parallel_tuple_cost = 0;
SET LOCAL min_parallel_table_scan_size = 2;
SET LOCAL min_parallel_index_scan_size = 0;
SET LOCAL statement_timeout = '1s';

PREPARE func_key AS
SELECT count(DISTINCT l.k), sum(l.k2)
FROM (SELECT * FROM lat_fact UNION ALL SELECT * FROM lat_fact) f
JOIN LATERAL (
	SELECT s.k, s.k2, s.g
	FROM (SELECT coalesce(a.prop, d.prop) AS k, d.prop AS k2, a.grp AS g
		FROM lat_keys a LEFT JOIN lat_dim d ON d.grp = a.grp WHERE a.id < 40) s
	WHERE abs(f.dim_a_id) = s.k ORDER BY 1, 2, 3 LIMIT 2
) l ON true WHERE NOT f.flag;
EXECUTE func_key;

SET LOCAL plan_cache_mode = force_generic_plan;
PREPARE text_key AS
SELECT coalesce(l.k, -1) AS k, count(*), max(l.g)
FROM (SELECT * FROM lat_fact UNION ALL SELECT * FROM lat_fact) f
JOIN LATERAL (
	SELECT s.k, s.k2, s.g
	FROM (SELECT coalesce(a.prop, d.prop) AS k, d.prop AS k2, a.grp AS g
		FROM lat_keys a LEFT JOIN lat_dim d ON d.grp = a.grp WHERE a.id < 40) s
	WHERE f.dim_a_id::text = s.k::text ORDER BY 1, 2, 3 LIMIT 2
) l ON true WHERE NOT f.flag GROUP BY 1 ORDER BY 1;
EXECUTE text_key;

SELECT name, plan LIKE '%Parallel Append%' AS parallel_append, regexp_count(plan, 'Workers Planned:') AS gathers
FROM (VALUES ('func_key'), ('text_key')) AS q(name)
CROSS JOIN LATERAL sift_helpers.plan_text('EXECUTE ' || name) AS plan
ORDER BY name;
DEALLOCATE ALL;
ROLLBACK;
