-- A LEFT JOIN LATERAL (.. LIMIT 1) lookup of a table too large to read whole, keyed by the elements of the fact rows and a column of a joined dimension, with a gate on the fact row:
-- the aggregate scan reads it by probes of its unique index for the keys of the fact rows that pass the gate, not whole, and costs less than PostgreSQL's B-tree loop. In the arms of a
-- UNION ALL rollup, a lateral lookup no output of the arm reads is read as a dimension of no row: its table is not read, unless its sub-select or the join may raise or is volatile.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 100;
CREATE TABLE lpu_kind (id int PRIMARY KEY, kind text);
INSERT INTO lpu_kind SELECT i, 'kind' || i % 3 FROM generate_series(1, 30) i;
CREATE TABLE lpu_fact (id int PRIMARY KEY, member_id int, kind_id int, doc jsonb);
INSERT INTO lpu_fact SELECT i, i % 40, 1 + i % 30,
	CASE WHEN i % 7 = 0 THEN '{"mapped": true}'::jsonb ELSE '{}'::jsonb END ||
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('k1', 'a' || i % 97, 'k2', 'b' || i % 13, 'score', i % 10),
												  jsonb_build_object('k1', 'z' || i % 5, 'k2', 'b0', 'score', 5)))
FROM generate_series(1, 20000) i;
CREATE INDEX lpu_fact_col ON lpu_fact USING sift_col (member_id, id, kind_id, doc) WITH (paths = 'doc.items[]{k1 text, k2 text, score float8}, doc.mapped bool');
CREATE TABLE lpu_lookup (kind text, k1 text, k2 text, mapped text);
INSERT INTO lpu_lookup SELECT 'kind' || i % 3, 'a' || i / 39 % 97, 'b' || i / 3 % 13, CASE WHEN i % 5 = 0 THEN NULL ELSE 'm' || i END FROM generate_series(0, 3782) i;
-- rows no fact row probes, enough that the table read whole is a dimension larger than the share of work_mem the scan gives one
INSERT INTO lpu_lookup SELECT 'kind' || i % 3, 'x' || i, 'y' || i, 'pad' FROM generate_series(1, 200000) i;
CREATE UNIQUE INDEX lpu_lookup_key ON lpu_lookup (kind, k1, k2);
VACUUM (FREEZE, ANALYZE) lpu_kind, lpu_fact, lpu_lookup;

-- the plan of q in JSON, with the aggregate scan on or off; its nodes, every level
CREATE FUNCTION lpu_plan(q text, agg bool, run bool DEFAULT false) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', agg::text, true);
	EXECUTE format('EXPLAIN (FORMAT JSON, ANALYZE %s, TIMING OFF, SUMMARY OFF) %s', run::text, q) INTO j;
	RETURN j -> 0 -> 'Plan';
END $$;
CREATE FUNCTION lpu_nodes(p jsonb) RETURNS SETOF jsonb LANGUAGE sql AS $$ SELECT n FROM jsonb_path_query(p, 'strict $.** ? (exists (@."Node Type"))') n $$;
-- the rows of q with the scan on and off are the same, and there are some
CREATE FUNCTION lpu_same(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text) FROM (%s) t', q) INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text) FROM (%s) t', q) INTO b;
	RETURN a = b AND jsonb_array_length(a) > 0;
END $$;

-- the gated lookup keyed by the kind of a joined dimension and two columns of the elements
CREATE TEMP TABLE lpu_q AS SELECT $q$SELECT d.kind, l.mapped, count(*) AS n, avg(e.score) AS score
	FROM lpu_fact f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 AND NOT (f.doc ? 'mapped') LIMIT 1) l ON true
	WHERE f.member_id = 3 GROUP BY 1, 2$q$ AS q;
-- the scan runs, cheaper than the normal plan; the table of the lookup is read by its index alone, not by a sequential scan
SELECT (lpu_plan(q, true) ->> 'Custom Plan Provider') = 'Sift Aggregate' AS scan,
	(lpu_plan(q, true) ->> 'Total Cost')::float8 < (lpu_plan(q, false) ->> 'Total Cost')::float8 AS cheaper,
	NOT EXISTS (SELECT FROM lpu_nodes(lpu_plan(q, true)) n WHERE n ->> 'Node Type' = 'Seq Scan' AND n ->> 'Relation Name' = 'lpu_lookup') AS no_seq_scan,
	EXISTS (SELECT FROM lpu_nodes(lpu_plan(q, true)) n WHERE n ->> 'Index Name' = 'lpu_lookup_key') AS probes_index
FROM lpu_q;
-- the probes are the keys of the fact rows that pass the gate, each once
SELECT (SELECT sum((n ->> 'Actual Loops')::int) FROM lpu_nodes(lpu_plan(q, true, true)) n WHERE n ->> 'Index Name' = 'lpu_lookup_key') =
	(SELECT count(DISTINCT (d.kind, e.k1, e.k2)) FROM lpu_fact f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	 WHERE f.member_id = 3 AND NOT (f.doc ? 'mapped')) AS one_probe_a_key
FROM lpu_q;
-- the same rows: matched, NULL outputs, keys of no row and rows the gate fails
SELECT lpu_same(q) AS same,
	(SELECT count(*) FROM lpu_fact f WHERE f.member_id = 3 AND f.doc ? 'mapped') > 0 AS gate_fails,
	EXISTS (SELECT FROM lpu_lookup WHERE mapped IS NULL AND kind = 'kind0') AS null_outputs
FROM lpu_q;
-- keyed by the element alone, and by an expression of the gate that reads the element
SELECT n, lpu_same(q) AS same, (lpu_plan(q, true) ->> 'Custom Plan Provider') = 'Sift Aggregate' AS scan FROM (VALUES
	('element keys', $q$SELECT l.mapped, count(*) FROM lpu_fact f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
		LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = 'kind1' AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true WHERE f.member_id = 3 GROUP BY 1$q$),
	('element gate', $q$SELECT l.mapped, count(*) FROM lpu_fact f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
		LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = 'kind1' AND k1 = e.k1 AND k2 = e.k2 AND e.score > 2 LIMIT 1) l ON true WHERE f.member_id = 3 GROUP BY 1$q$)
) v(n, q) ORDER BY n;

-- a rollup whose overall arm reads no output of the lookup: the arm's lookup is a dimension of no row
CREATE FUNCTION lpu_rollup(sub text, cond text DEFAULT 'true') RETURNS text LANGUAGE sql AS $$
	SELECT format($q$SELECT e.k1 AS a, l.mapped AS b, count(*) AS n, avg(e.score) AS score FROM lpu_fact f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
		LEFT JOIN LATERAL (%1$s) l ON %2$s WHERE f.member_id = 3 GROUP BY 1, 2
		UNION ALL
		SELECT 'overall', NULL::text, count(*), avg(e.score) FROM lpu_fact f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
		LEFT JOIN LATERAL (%1$s) l ON %2$s WHERE f.member_id = 3 GROUP BY 1$q$, sub, cond)
$$;
-- the overall arm is a scan whose dimension is an empty Result: the table of the lookup is not read there
CREATE FUNCTION lpu_unread(q text) RETURNS bool LANGUAGE sql AS $$
	SELECT EXISTS (SELECT FROM lpu_nodes(lpu_plan(q, true, true)) n WHERE n ->> 'Custom Plan Provider' = 'Sift Aggregate' AND n -> 'Group Key' IS NULL
		AND EXISTS (SELECT FROM lpu_nodes(n) r WHERE r ->> 'Node Type' = 'Result' AND r ->> 'One-Time Filter' = 'false')
		AND NOT EXISTS (SELECT FROM lpu_nodes(n) r WHERE r ->> 'Relation Name' = 'lpu_lookup' OR r ->> 'Index Name' = 'lpu_lookup_key'))
$$;
SELECT n, lpu_unread(lpu_rollup(sub, cond)) AS unread, lpu_same(lpu_rollup(sub, cond)) AS same FROM (VALUES
	('1 unique key', 'SELECT mapped FROM lpu_lookup WHERE kind = $$kind1$$ AND k1 = e.k1 AND k2 = e.k2 LIMIT 1', 'true'),
	('2 first row of a key', 'SELECT mapped FROM lpu_lookup WHERE k1 = e.k1 LIMIT 1', 'true'),
	('3 raising sub-select', 'SELECT mapped FROM lpu_lookup WHERE kind = $$kind1$$ AND k1 = e.k1 AND k2 = e.k2 AND 10 / (length(k2) + 1) > 0 LIMIT 1', 'true'),
	('4 volatile sub-select', 'SELECT mapped FROM lpu_lookup WHERE kind = $$kind1$$ AND k1 = e.k1 AND k2 = e.k2 AND random() < 2 LIMIT 1', 'true'),
	('5 raising join', 'SELECT mapped FROM lpu_lookup WHERE kind = $$kind1$$ AND k1 = e.k1 AND k2 = e.k2 LIMIT 1', '10 / (f.id % 7 + 1) > 0'),
	('6 two rows', 'SELECT mapped FROM lpu_lookup WHERE kind = $$kind1$$ AND k1 = e.k1 LIMIT 2', 'true')
) v(n, sub, cond) ORDER BY n;

DROP FUNCTION lpu_unread(text), lpu_rollup(text, text), lpu_same(text), lpu_nodes(jsonb), lpu_plan(text, bool, bool);
DROP TABLE lpu_q, lpu_fact, lpu_kind, lpu_lookup;
