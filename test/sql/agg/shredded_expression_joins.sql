SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;

CREATE TABLE shred_fact (id int, v int);
INSERT INTO shred_fact VALUES (1, 2), (2, 7), (1, NULL);
CREATE INDEX shred_fact_col ON shred_fact USING sift_col
	(id, v, ((('{"k":"' || coalesce(v::text, '99') || '"}')::jsonb))) WITH (paths = 'jsonb.k text');
CREATE TABLE shred_dim (id int PRIMARY KEY);
INSERT INTO shred_dim VALUES (1), (3);
VACUUM (FREEZE, ANALYZE) shred_fact, shred_dim;

CREATE FUNCTION shred_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; result text := '';
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		result := result || l || E'\n';
	END LOOP;
	RETURN result;
END $$;

\ir test/common/sql/agg/base.sql

\pset format unaligned
WITH docs(e) AS (VALUES ($e$(('{"k":"' || coalesce(f.v::text, '99') || '"}')::jsonb ->> 'k')$e$)),
joins(name, j, lookup) AS (VALUES
	('full', 'shred_fact f FULL JOIN shred_dim d USING (id)', 'd (full)'),
	('left', 'shred_dim d LEFT JOIN shred_fact f USING (id)', 'd (preserved)')),
measures(shape, q) AS (VALUES
	('group', 'SELECT %1$s, count(*) FROM %2$s GROUP BY 1'),
	('filter', $q$SELECT count(%1$s), count(*) FILTER (WHERE %1$s = '99') FROM %2$s$q$)),
queries AS (SELECT name, shape, lookup, format(q, e, j) AS sql FROM docs, joins, measures)
SELECT name, shape, strpos(shred_plan(sql), 'Lookup Joins: ' || lookup) > 0 AS lookup,
	runq(sql, true) = runq(sql, false) AS same
FROM queries ORDER BY name, shape;

CREATE FUNCTION imm_doc(int) RETURNS jsonb LANGUAGE sql IMMUTABLE PARALLEL SAFE
	RETURN CASE $1 WHEN 1 THEN '{"k":99}'::jsonb ELSE '{"k":"99"}'::jsonb END;
CREATE TABLE shred_number (v int);
INSERT INTO shred_number VALUES (1), (2);
CREATE INDEX shred_number_col ON shred_number USING sift_col (v, imm_doc(v)) WITH (paths = 'imm_doc.k text');
VACUUM (FREEZE, ANALYZE) shred_number;

SELECT pushed(q) AS scan, runq(q, true) AS result, runq(q, true) = runq(q, false) AS same
FROM (VALUES ($q$SELECT imm_doc(v) ->> 'k' AS k, count(*) FROM shred_number GROUP BY 1$q$)) v(q);

DROP TABLE shred_number, shred_fact, shred_dim;
DROP FUNCTION imm_doc(int), shred_plan(text), outcome, runq, runs_in_scan, pushed;
