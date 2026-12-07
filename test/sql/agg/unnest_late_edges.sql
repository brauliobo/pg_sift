-- Members of an element whose cast raises ("x" as an integer) beside an unnest, each statement compared with the normal plan (sift.enable_agg = off), errors included:
-- a join whose key, ON condition or residual condition reads the member raises as PostgreSQL does, before the join can drop the pair; a cast that raises leaves the other
-- casts of its element read; count(*) whose FILTER reads a dimension and a member that casts nothing does not raise; the error a statement raises reaches the client.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT string_agg(r::text, '' | '' ORDER BY r::text) FROM (' || q || ') r' INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN 'error: ' || SQLERRM;
END $$;

CREATE FUNCTION node_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift' THEN RETURN substring(l from 'Custom Scan \((Sift [A-Za-z -]+)\)'); END IF;
	END LOOP;
	RETURN 'none';
END $$;

-- the answer of the node, whether the normal plan gives the same, and the node
CREATE FUNCTION check_q(q text, OUT node text, OUT same bool, OUT got text) LANGUAGE plpgsql AS $$
DECLARE want text;
BEGIN
	node := node_of(q);
	got := answer(q);
	SET LOCAL sift.enable_agg = off;
	want := answer(q);
	SET LOCAL sift.enable_agg = on;
	same := got IS NOT DISTINCT FROM want;
END $$;

-- elements of kind 'a' always cast; one element of kind 'b' in 50 has q = "x", whose r casts. The members of map m are int4 but for one b = "x" in 50
CREATE TABLE eg (entity_id int NOT NULL, group_id int NOT NULL, flag_a bool NOT NULL, deleted_at timestamptz, tier int GENERATED ALWAYS AS (group_id) STORED) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX eg_live ON eg (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO eg SELECT e, 1, e % 3 = 0, NULL FROM generate_series(1, 20) e;
INSERT INTO eg SELECT e, 2, e % 3 = 0, NULL FROM generate_series(11, 32) e;
INSERT INTO eg SELECT e, 4 + (e - 41) / 20, false, NULL FROM generate_series(33, 180) e;
CREATE TABLE dim_a (id int PRIMARY KEY, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_a SELECT i, 'd' || i FROM generate_series(0, 6) i;
CREATE TABLE fx (id int PRIMARY KEY, entity_id int NOT NULL, items jsonb, m jsonb) WITH (autovacuum_enabled = false);
INSERT INTO fx SELECT i, 1 + i % 180, jsonb_build_array(jsonb_build_object('kind', 'a', 'q', i % 7, 'r', i % 3),
	jsonb_build_object('kind', 'b', 'q', CASE WHEN i % 50 = 0 THEN to_jsonb('x'::text) ELSE to_jsonb(i % 5) END, 'r', i % 11)),
	jsonb_build_object('a', i % 7, 'b', CASE WHEN i % 50 = 0 THEN to_jsonb('x'::text) ELSE to_jsonb(i % 5) END) FROM generate_series(1, 12000) i;
CREATE INDEX fx_items ON fx USING sift_col (id, entity_id, items) WITH (paths = 'items[]{kind text, q int4, r int4}');
CREATE TABLE fm (id int PRIMARY KEY, entity_id int NOT NULL, m jsonb) WITH (autovacuum_enabled = false);
INSERT INTO fm SELECT id, entity_id, m FROM fx;
CREATE INDEX fm_col ON fm USING sift_col (id, entity_id, m) WITH (paths = 'm.* int4');
VACUUM ANALYZE fx, fm;
ANALYZE eg, dim_a;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

SELECT q, (check_q(q)).* FROM (VALUES
	-- the key of a join reads the member that raises: PostgreSQL computes it for every pair
	($$SELECT count(*), count(d.label) FROM fm f CROSS JOIN LATERAL jsonb_each(f.m) e LEFT JOIN dim_a d ON d.id = e.value::int4$$),
	-- an ON condition reads it beside a key of the row
	($$SELECT count(*), count(g.tier) FROM fm f CROSS JOIN LATERAL jsonb_each(f.m) e
		LEFT JOIN eg g ON g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.tier < e.value::int4$$),
	-- a residual condition of an inner join reads it
	($$SELECT count(*) FROM fm f JOIN eg g ON g.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_each(f.m) e
		WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL AND g.tier < e.value::int4$$),
	-- ... compared to a key of eg_live: PostgreSQL may test it in the Index Cond of a parameterized scan of eg, for every pair, and plans the statement
	($$SELECT count(*), count(g.group_id) FROM fm f CROSS JOIN LATERAL jsonb_each(f.m) e
		LEFT JOIN eg g ON g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.group_id < e.value::int4$$),
	($$SELECT count(*) FROM fm f JOIN eg g ON g.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_each(f.m) e
		WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL AND g.group_id < e.value::int4$$),
	-- count(*) whose FILTER reads a dimension and the key of the member, which casts nothing, beside an aggregate that reads the value where it casts
	($$SELECT count(*) FILTER (WHERE g.flag_a AND e.key = 'b'), sum(e.value::int4) FILTER (WHERE e.key = 'a') FROM fm f
		JOIN eg g ON g.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_each(f.m) e WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL$$),
	-- ... and of the elements of an array, a member that casts nothing
	($$SELECT count(*) FILTER (WHERE g.flag_a AND e->>'kind' = 'b'), sum((e->>'q')::int4) FILTER (WHERE e->>'kind' = 'a') FROM fx f
		JOIN eg g ON g.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_array_elements(f.items) e WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL$$),
	-- the cast of q, read before r, raises where the FILTER of its sum leaves the element out: r of that element is still read
	($$SELECT sum((e->>'q')::int4) FILTER (WHERE e->>'kind' = 'a'), sum((e->>'r')::int4) FROM fx f CROSS JOIN LATERAL jsonb_array_elements(f.items) e$$)
) v(q);

-- the error of the cast, raised for the pair the residual condition reads, is the statement's
\set VERBOSITY terse
SELECT count(*) FROM fm f JOIN eg g ON g.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_each(f.m) e
	WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL AND g.tier < e.value::int4;
\set VERBOSITY default
RESET seq_page_cost;
RESET random_page_cost;

DROP TABLE fx, fm, eg, dim_a;
DROP FUNCTION answer(text), node_of(text), check_q(text);

\if :testing
RESET sift.test_create_format1;
\endif
RESET sift.agg_force;
\ir test/common/sql/agg/base.sql
\pset format unaligned

CREATE TABLE repro_eg (entity_id int NOT NULL, group_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX ON repro_eg (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO repro_eg SELECT e, 1, NULL FROM generate_series(1, 20) e;
INSERT INTO repro_eg SELECT e, 2, NULL FROM generate_series(11, 32) e;
INSERT INTO repro_eg SELECT e, 4 + (e - 41) / 20, NULL FROM generate_series(33, 180) e;
CREATE TABLE repro_fm (id int PRIMARY KEY, entity_id int NOT NULL, m jsonb) WITH (autovacuum_enabled = false);
INSERT INTO repro_fm
SELECT i, CASE WHEN i = 100 THEN 999 ELSE 1 + i % 180 END,
  jsonb_build_object('a', i % 7, 'b', CASE WHEN i = 100 THEN to_jsonb('x'::text) ELSE to_jsonb(i % 5) END)
FROM generate_series(1, 30000) i;
CREATE INDEX ON repro_fm USING sift_col (id, entity_id, m) WITH (paths = 'm.* int4');
VACUUM ANALYZE repro_fm, repro_eg;

SELECT $$SELECT count(*) AS n, count(g.group_id) AS matched FROM repro_fm f CROSS JOIN LATERAL jsonb_each(f.m) e
  LEFT JOIN repro_eg g ON g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.group_id < e.value::int4$$ AS join_query \gset
SELECT pushed(:'join_query') AS sift_scan, runq(:'join_query', false) AS pg, runq(:'join_query', true) AS sift;

SELECT replace(:'join_query', 'count(*) AS n, count(g.group_id) AS matched', 'sum(e.value::int4)') AS agg_query \gset
SELECT pushed(:'agg_query') AS sift_scan, runq(:'agg_query', false) AS pg, runq(:'agg_query', true) AS sift;

SELECT replace(:'join_query', 'LEFT JOIN', 'JOIN') AS inner_query \gset
SELECT $$SELECT count(*) FROM repro_fm f CROSS JOIN LATERAL jsonb_each(f.m) e
  WHERE EXISTS (SELECT 1 FROM repro_eg g WHERE g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.group_id < e.value::int4)$$ AS semi_query \gset
SELECT label, runq(q, false) AS pg, runq(q, true) AS sift
FROM (VALUES ('inner join', :'inner_query'), ('semi join', :'semi_query')) cases(label, q);

CREATE TABLE repro_empty (group_id int PRIMARY KEY);
ANALYZE repro_empty;

SELECT label, pushed(q) AS sift_scan, runq(q, false) AS pg, runq(q, true) AS sift
FROM (VALUES
  (1, 'left join', $$LEFT JOIN repro_empty g ON g.group_id = e.value::int4$$, 'count(*) AS n, count(g.group_id) AS matched'),
  (2, 'inner join', $$JOIN repro_empty g ON g.group_id = e.value::int4$$, 'count(*) AS n, count(g.group_id) AS matched'),
  (3, 'semi join', $$WHERE EXISTS (SELECT 1 FROM repro_empty g WHERE g.group_id = e.value::int4)$$, 'count(*)'),
  (4, 'anti join', $$WHERE NOT EXISTS (SELECT 1 FROM repro_empty g WHERE g.group_id = e.value::int4)$$, 'count(*)')
) cases(n, label, tail, counts)
CROSS JOIN LATERAL (SELECT format('SELECT %s FROM repro_fm f CROSS JOIN LATERAL jsonb_each(f.m) e %s', counts, tail) AS q) stmt
ORDER BY n;

DROP TABLE repro_empty;

UPDATE repro_fm SET entity_id = 101 WHERE id = 100;
SELECT pushed(:'join_query') AS sift_scan, runq(:'join_query', false) AS pg, runq(:'join_query', true) AS sift;

SELECT label, runq(q, false) AS pg, runq(q, true) AS sift
FROM (VALUES ('inner join', :'inner_query'), ('semi join', :'semi_query')) cases(label, q);

SELECT replace(:'join_query', 'g.group_id <', 'g.group_id > f.id AND g.group_id <') AS prior_qual_query \gset
SELECT pushed(:'prior_qual_query') AS sift_scan, runq(:'prior_qual_query', false) AS pg, runq(:'prior_qual_query', true) AS sift;

DROP TABLE repro_fm, repro_eg;
DROP FUNCTION outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
\pset format aligned
