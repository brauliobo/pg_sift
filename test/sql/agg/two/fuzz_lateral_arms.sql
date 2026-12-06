-- Sift Two-Level Aggregate over arms grouped by a unique row id: the subquery scan of an arm that reads every column of the arm in order is removed by the planner, so the
-- node does not pay for it and takes a statement PostgreSQL's own plan of the arms prices within its fuzz factor of 1%. The arms of a rollup over a lateral lookup fuse whether
-- PostgreSQL keeps the lookup as a sub-select (LIMIT 1), pulls it up as a table in the arm that reads it, or removes it from the arms that do not. Every query runs as the
-- two-level scan and as the normal plan; the answers must be the same.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE tfl_fact (id int PRIMARY KEY, member_id int, doc jsonb);
INSERT INTO tfl_fact SELECT i, i % 40, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('k1', 'a' || i % 23, 'k2', 'b' || i % 7, 'score', i % 10),
																					  jsonb_build_object('k1', 'z' || i % 5, 'k2', 'b0', 'score', 5)))
FROM generate_series(1, 6000) i;
CREATE INDEX tfl_fact_col ON tfl_fact USING sift_col (member_id, id, doc) WITH (paths = 'doc.items[]{k1 text, k2 text, score float8}');
CREATE TABLE tfl_lookup (kind text, k1 text, k2 text, mapped text);
INSERT INTO tfl_lookup SELECT 'kind' || i % 2, 'a' || i / 14 % 23, 'b' || i / 2 % 7, CASE WHEN i % 5 = 0 THEN NULL ELSE 'm' || i % 11 END FROM generate_series(0, 321) i;
CREATE UNIQUE INDEX tfl_lookup_key ON tfl_lookup (kind, k1, k2);
VACUUM (FREEZE, ANALYZE) tfl_fact, tfl_lookup;

CREATE FUNCTION tfl_two(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	RETURN EXISTS (SELECT FROM jsonb_path_query(j, 'strict $.**."Custom Plan Provider"') p WHERE p #>> '{}' = 'Sift Two-Level Aggregate');
END $$;
CREATE FUNCTION tfl_same(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text) FROM (%s) t', q) INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text) FROM (%s) t', q) INTO b;
	RESET sift.enable_agg;
	RETURN a = b AND jsonb_array_length(a) > 0;
END $$;

-- per row, category and subcategory, then per category and subcategory: sorted and not, over a few and over many rows, and with outer aggregates of no final function, whose
-- cost PostgreSQL's grouping of the arms prices the same as the fold of the node
SELECT n, tfl_two(q) AS two_level, tfl_same(q) AS same FROM (VALUES
	('1 hashed', 'SELECT cat, sub, round(avg(score)::numeric, 9) AS score, sum(n) AS n FROM (SELECT f.id, e.k1 AS cat, e.k2 AS sub, avg(e.score) AS score, count(*) AS n FROM tfl_fact f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc->$$items$$) e(k1 text, k2 text, score float8) WHERE f.member_id < 4 GROUP BY f.id, e.k1, e.k2) s GROUP BY cat, sub'),
	('2 sorted', 'SELECT cat, sub, round(avg(score)::numeric, 9) AS score, sum(n) AS n FROM (SELECT f.id, e.k1 AS cat, e.k2 AS sub, avg(e.score) AS score, count(*) AS n FROM tfl_fact f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc->$$items$$) e(k1 text, k2 text, score float8) WHERE f.member_id < 4 GROUP BY f.id, e.k1, e.k2) s GROUP BY cat, sub ORDER BY cat, sub'),
	('3 all rows', 'SELECT cat, sub, round(avg(score)::numeric, 9) AS score, sum(n) AS n FROM (SELECT f.id, e.k1 AS cat, e.k2 AS sub, avg(e.score) AS score, count(*) AS n FROM tfl_fact f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc->$$items$$) e(k1 text, k2 text, score float8) GROUP BY f.id, e.k1, e.k2) s GROUP BY cat, sub'),
	('4 no final function', 'SELECT cat, sub, count(*) AS cells, sum(score) AS score FROM (SELECT f.id, e.k1 AS cat, e.k2 AS sub, avg(e.score) AS score FROM tfl_fact f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc->$$items$$) e(k1 text, k2 text, score float8) WHERE f.member_id < 4 GROUP BY f.id, e.k1, e.k2) s GROUP BY cat, sub')
) v(n, q) ORDER BY n;

-- the rollup ((a, b), (a, NULL), ('all', NULL)) of a lookup of the elements: the arms read it as a lateral sub-select, as one PostgreSQL pulls up, and through a LEFT JOIN of the table
CREATE FUNCTION tfl_rollup(lookup text) RETURNS text LANGUAGE sql AS $$
	SELECT format($q$SELECT a, b, round(avg(score)::numeric, 9) AS score, sum(n) AS n FROM (
		SELECT f.id, e.k1 AS a, l.mapped AS b, avg(e.score) AS score, count(*) AS n FROM tfl_fact f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8) %1$s
			WHERE f.member_id < 20 GROUP BY f.id, e.k1, l.mapped
		UNION ALL
		SELECT f.id, e.k1, NULL::text, avg(e.score), count(*) FROM tfl_fact f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8) %1$s
			WHERE f.member_id < 20 GROUP BY f.id, e.k1
		UNION ALL
		SELECT f.id, 'all', NULL::text, avg(e.score), count(*) FROM tfl_fact f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8) %1$s
			WHERE f.member_id < 20 GROUP BY f.id) s GROUP BY a, b$q$, lookup)
$$;
SELECT n, tfl_two(tfl_rollup(lookup)) AS two_level, tfl_same(tfl_rollup(lookup)) AS same FROM (VALUES
	('1 first row', 'LEFT JOIN LATERAL (SELECT mapped FROM tfl_lookup WHERE kind = $$kind1$$ AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true'),
	('2 pulled up', 'LEFT JOIN LATERAL (SELECT mapped FROM tfl_lookup WHERE kind = $$kind1$$ AND k1 = e.k1 AND k2 = e.k2) l ON true'),
	('3 left join', 'LEFT JOIN tfl_lookup l ON l.kind = $$kind1$$ AND l.k1 = e.k1 AND l.k2 = e.k2')
) v(n, lookup) ORDER BY n;

DROP FUNCTION tfl_rollup(text), tfl_same(text), tfl_two(text);
DROP TABLE tfl_fact, tfl_lookup;
