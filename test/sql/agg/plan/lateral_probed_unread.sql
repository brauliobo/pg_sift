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

-- a hashjoinable but non-sortable key type (xid) falls back to the native plan, no ERROR (sift_col, sift_table, unread arm, gate, repeated probe, non-default btree opclass)
CREATE FUNCTION lpu_xid_lt(xid, xid) RETURNS bool LANGUAGE sql IMMUTABLE STRICT AS 'SELECT $1::text::bigint < $2::text::bigint';
CREATE FUNCTION lpu_xid_le(xid, xid) RETURNS bool LANGUAGE sql IMMUTABLE STRICT AS 'SELECT $1::text::bigint <= $2::text::bigint';
CREATE FUNCTION lpu_xid_ge(xid, xid) RETURNS bool LANGUAGE sql IMMUTABLE STRICT AS 'SELECT $1::text::bigint >= $2::text::bigint';
CREATE FUNCTION lpu_xid_gt(xid, xid) RETURNS bool LANGUAGE sql IMMUTABLE STRICT AS 'SELECT $1::text::bigint > $2::text::bigint';
CREATE FUNCTION lpu_xid_cmp(xid, xid) RETURNS int LANGUAGE sql IMMUTABLE STRICT AS 'SELECT btint8cmp($1::text::bigint, $2::text::bigint)';
CREATE OPERATOR <<< (LEFTARG = xid, RIGHTARG = xid, FUNCTION = lpu_xid_lt);
CREATE OPERATOR <<= (LEFTARG = xid, RIGHTARG = xid, FUNCTION = lpu_xid_le);
CREATE OPERATOR >>= (LEFTARG = xid, RIGHTARG = xid, FUNCTION = lpu_xid_ge);
CREATE OPERATOR >>> (LEFTARG = xid, RIGHTARG = xid, FUNCTION = lpu_xid_gt);
CREATE OPERATOR CLASS lpu_xid_nondef_ops FOR TYPE xid USING btree AS
	OPERATOR 1 <<<(xid, xid), OPERATOR 2 <<=(xid, xid), OPERATOR 3 =(xid, xid), OPERATOR 4 >>=(xid, xid), OPERATOR 5 >>>(xid, xid),
	FUNCTION 1 lpu_xid_cmp(xid, xid);

CREATE TABLE lpu_xid_fact (id serial PRIMARY KEY, grp int, k int, kx xid, v int);
INSERT INTO lpu_xid_fact SELECT g, 1, g % 50, (100 + g % 50)::text::xid, g % 10 FROM generate_series(1, 1000) g;
CREATE TABLE lpu_xid_tbl (LIKE lpu_xid_fact) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO lpu_xid_tbl SELECT * FROM lpu_xid_fact;
CREATE TABLE lpu_xid_lookup (kx xid, val text);
INSERT INTO lpu_xid_lookup SELECT (100 + g)::text::xid, 'v' || g FROM generate_series(0, 50) g;
CREATE TABLE lpu_xid_int_lookup (k int PRIMARY KEY, val text);
INSERT INTO lpu_xid_int_lookup SELECT g, 'v' || g FROM generate_series(0, 50) g;
-- padding rows so probing the unique index beats reading the whole lookup table
INSERT INTO lpu_xid_int_lookup SELECT g + 100, 'pad' FROM generate_series(1, 200000) g;
CREATE TABLE lpu_xid_dup (k1 int, k2 int, val text);
INSERT INTO lpu_xid_dup SELECT g, g, 'v' || g FROM generate_series(0, 50) g;
-- padding rows so probing the index beats reading the whole lookup table
INSERT INTO lpu_xid_dup SELECT g + 100, g + 100, 'pad' FROM generate_series(1, 200000) g;
CREATE INDEX lpu_xid_dup_ix ON lpu_xid_dup (k1, k2);
CREATE TABLE lpu_xid_nd (k int, kx xid, val text);
INSERT INTO lpu_xid_nd SELECT g % 50, (100 + g % 200)::text::xid, 'v' || g FROM generate_series(0, 2000) g;
CREATE INDEX lpu_xid_nd_ix ON lpu_xid_nd (k, kx lpu_xid_nondef_ops);
CREATE INDEX lpu_xid_fact_col ON lpu_xid_fact USING sift_col (grp, k, kx, v);
ANALYZE lpu_xid_fact; ANALYZE lpu_xid_tbl; ANALYZE lpu_xid_lookup; ANALYZE lpu_xid_int_lookup; ANALYZE lpu_xid_dup; ANALYZE lpu_xid_nd;
SELECT lpu_same($q$SELECT l.one, count(*) FROM lpu_xid_fact f LEFT JOIN LATERAL (SELECT 1 AS one FROM lpu_xid_lookup WHERE kx = f.kx LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS xid_col_same,
	lpu_same($q$SELECT l.one, count(*) FROM lpu_xid_tbl f LEFT JOIN LATERAL (SELECT 1 AS one FROM lpu_xid_lookup WHERE kx = f.kx LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS xid_tbl_same,
	lpu_same($q$SELECT l.one, count(*) FROM lpu_xid_fact f LEFT JOIN LATERAL (SELECT 1 AS one FROM lpu_xid_lookup WHERE kx = f.kx LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1 UNION ALL SELECT NULL::int, count(*) FROM lpu_xid_fact f LEFT JOIN LATERAL (SELECT 1 AS one FROM lpu_xid_lookup WHERE kx = f.kx LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS xid_unread_same,
	lpu_same($q$SELECT l.val, count(*) FROM lpu_xid_fact f LEFT JOIN LATERAL (SELECT val FROM lpu_xid_int_lookup WHERE k = f.k AND f.kx = '101'::xid LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS xid_gate_same,
	lpu_same($q$SELECT l.val, count(*) FROM lpu_xid_fact f LEFT JOIN LATERAL (SELECT val, f.kx AS unread_x FROM lpu_xid_dup WHERE k1 = f.k AND k2 = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS xid_col_rep_same,
	lpu_same($q$SELECT l.val, count(*) FROM lpu_xid_tbl f LEFT JOIN LATERAL (SELECT val, f.kx AS unread_x FROM lpu_xid_dup WHERE k1 = f.k AND k2 = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS xid_tbl_rep_same,
	lpu_same($q$SELECT l.val, count(l.read_x), count(*) FROM lpu_xid_fact f LEFT JOIN LATERAL (SELECT val, f.kx AS read_x FROM lpu_xid_dup WHERE k1 = f.k AND k2 = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS xid_col_read_same,
	lpu_same($q$SELECT l.val, count(*) FROM lpu_xid_fact f LEFT JOIN LATERAL (SELECT val FROM lpu_xid_dup WHERE k1 = f.k AND k2 = f.k ORDER BY f.kx USING <<< LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS xid_col_ord_same,
	lpu_same($q$SELECT l.val, count(*) FROM lpu_xid_fact f LEFT JOIN LATERAL (SELECT val FROM lpu_xid_nd WHERE k = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS xid_col_nondef_same,
	lpu_same($q$SELECT l.val, count(*) FROM lpu_xid_tbl f LEFT JOIN LATERAL (SELECT val FROM lpu_xid_nd WHERE k = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS xid_tbl_nondef_same;
DROP TABLE lpu_xid_fact, lpu_xid_tbl, lpu_xid_lookup, lpu_xid_int_lookup, lpu_xid_dup, lpu_xid_nd;
DROP OPERATOR CLASS lpu_xid_nondef_ops USING btree;
DROP OPERATOR FAMILY lpu_xid_nondef_ops USING btree;
DROP OPERATOR <<<(xid, xid), <<=(xid, xid), >>=(xid, xid), >>>(xid, xid);
DROP FUNCTION lpu_xid_lt(xid, xid), lpu_xid_le(xid, xid), lpu_xid_ge(xid, xid), lpu_xid_gt(xid, xid), lpu_xid_cmp(xid, xid);

-- a cross-type probe (int8 key = int4 fact column, and int4 key = int8 fact column with >int4 values) uses probed Sift Aggregate cleanly
CREATE TABLE lpu_ct_fact (id serial PRIMARY KEY, grp int, k4 int4, k8 int8);
INSERT INTO lpu_ct_fact SELECT g, 1, g % 50, CASE WHEN g % 10 = 0 THEN 5000000000 ELSE g % 50 END FROM generate_series(1, 1000) g;
CREATE TABLE lpu_ct_lookup (k8 int8 PRIMARY KEY, val text);
INSERT INTO lpu_ct_lookup SELECT g, 'v' || g FROM generate_series(0, 60) g;
-- padding rows so probing the unique index beats reading the whole lookup table
INSERT INTO lpu_ct_lookup SELECT g + 100, 'pad' FROM generate_series(1, 200000) g;
CREATE TABLE lpu_ct_lookup4 (k4 int4 PRIMARY KEY, val text);
INSERT INTO lpu_ct_lookup4 SELECT g, 'v' || g FROM generate_series(0, 60) g;
-- padding rows so probing the unique index beats reading the whole lookup table
INSERT INTO lpu_ct_lookup4 SELECT g + 100, 'pad' FROM generate_series(1, 200000) g;
CREATE INDEX lpu_ct_fact_col ON lpu_ct_fact USING sift_col (grp, k4, k8);
ANALYZE lpu_ct_fact; ANALYZE lpu_ct_lookup; ANALYZE lpu_ct_lookup4;
SELECT lpu_same($q$SELECT l.val, count(*) FROM lpu_ct_fact f LEFT JOIN LATERAL (SELECT val FROM lpu_ct_lookup WHERE k8 = f.k4 LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS ct_84_same,
	(lpu_plan($q$SELECT l.val, count(*) FROM lpu_ct_fact f LEFT JOIN LATERAL (SELECT val FROM lpu_ct_lookup WHERE k8 = f.k4 LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$, true) ->> 'Custom Plan Provider') = 'Sift Aggregate' AS ct_84_scan,
	NOT EXISTS (SELECT FROM lpu_nodes(lpu_plan($q$SELECT l.val, count(*) FROM lpu_ct_fact f LEFT JOIN LATERAL (SELECT val FROM lpu_ct_lookup WHERE k8 = f.k4 LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$, true)) n WHERE n ->> 'Node Type' = 'Seq Scan' AND n ->> 'Relation Name' = 'lpu_ct_lookup') AS ct_84_probed,
	lpu_same($q$SELECT l.val, count(*) FROM lpu_ct_fact f LEFT JOIN LATERAL (SELECT val FROM lpu_ct_lookup4 WHERE k4 = f.k8 LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$) AS ct_48_same,
	(lpu_plan($q$SELECT l.val, count(*) FROM lpu_ct_fact f LEFT JOIN LATERAL (SELECT val FROM lpu_ct_lookup4 WHERE k4 = f.k8 LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$, true) ->> 'Custom Plan Provider') = 'Sift Aggregate' AS ct_48_scan;
DROP TABLE lpu_ct_fact, lpu_ct_lookup, lpu_ct_lookup4;

-- a whole-row lateral reference (count(l)) is not treated as unread (sift_col and sift_table)
CREATE TABLE lpu_tbl (LIKE lpu_fact) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO lpu_tbl SELECT * FROM lpu_fact WHERE member_id = 3;
ANALYZE lpu_tbl;
SELECT lpu_same($q$SELECT d.kind, count(l) AS cnt_l, count(*) AS total
	FROM lpu_fact f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true
	WHERE f.member_id = 3 GROUP BY 1$q$) AS whole_row_same,
	lpu_same($q$SELECT d.kind, count(*) AS total
	FROM lpu_fact f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true
	WHERE f.member_id = 3 GROUP BY 1 HAVING count(l) > 0$q$) AS whole_row_having_same,
	lpu_same($q$SELECT d.kind, count(l) FILTER (WHERE e.score > 3) AS cnt_l
	FROM lpu_fact f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true
	WHERE f.member_id = 3 GROUP BY 1$q$) AS whole_row_filter_same,
	lpu_same($q$SELECT d.kind, count(l) AS cnt_l, count(*) AS total
	FROM lpu_fact f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true
	WHERE f.member_id = 3 GROUP BY 1$q$) AS whole_row_zero_same,
	lpu_same($q$SELECT d.kind, count(l) AS cnt_l, count(*) AS total
	FROM lpu_tbl f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true
	GROUP BY 1$q$) AS tbl_whole_row_same,
	lpu_same($q$SELECT d.kind, count(*) AS total
	FROM lpu_tbl f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true
	GROUP BY 1 HAVING count(l) > 0$q$) AS tbl_whole_row_having_same,
	lpu_same($q$SELECT d.kind, count(l) FILTER (WHERE e.score > 3) AS cnt_l
	FROM lpu_tbl f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true
	GROUP BY 1$q$) AS tbl_whole_row_filter_same,
	lpu_same($q$SELECT d.kind, count(*) AS total
	FROM lpu_fact f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true
	WHERE f.member_id = 3 AND l IS NULL GROUP BY 1$q$) AS whole_row_is_null_same,
	lpu_same($q$SELECT d.kind, count(*) AS total
	FROM lpu_tbl f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true
	WHERE l IS NULL GROUP BY 1$q$) AS tbl_whole_row_is_null_same,
	lpu_same($q$SELECT min(row_to_json(l)::text) AS j, min(l::text) AS t
	FROM lpu_fact f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true
	WHERE f.member_id = 3$q$) AS whole_row_json_text_same,
	lpu_same($q$SELECT min(row_to_json(l)::text) AS j, min(l::text) AS t
	FROM lpu_tbl f JOIN lpu_kind d ON d.id = f.kind_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(k1 text, k2 text, score float8)
	LEFT JOIN LATERAL (SELECT mapped FROM lpu_lookup WHERE kind = d.kind AND k1 = e.k1 AND k2 = e.k2 LIMIT 1) l ON true$q$) AS tbl_whole_row_json_text_same;
DROP TABLE lpu_tbl;

-- whole-row lateral refs with NULLable and 0-column outputs (exact counts, row_to_json, ::text) across sift_col and sift_table
CREATE TABLE w_fact (id serial PRIMARY KEY, grp int, k int);
INSERT INTO w_fact SELECT g, g % 2, g % 30 FROM generate_series(1, 2000) g;
CREATE INDEX w_fact_col ON w_fact USING sift_col (grp, k);
CREATE TABLE w_tbl (LIKE w_fact) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO w_tbl SELECT * FROM w_fact;
CREATE TABLE w_lookup (k int, mapped text);
INSERT INTO w_lookup SELECT g, CASE WHEN g % 3 = 0 THEN NULL ELSE 'm' || g END FROM generate_series(0, 19) g;
ANALYZE w_fact; ANALYZE w_tbl; ANALYZE w_lookup;
SELECT lpu_same($q$SELECT f.grp, count(*) FROM w_fact f LEFT JOIN LATERAL (SELECT mapped FROM w_lookup WHERE k = f.k LIMIT 1) l ON true WHERE l IS NULL GROUP BY 1$q$) AS w_col_is_null_same,
	lpu_same($q$SELECT f.grp, count(*) FROM w_tbl f LEFT JOIN LATERAL (SELECT mapped FROM w_lookup WHERE k = f.k LIMIT 1) l ON true WHERE l IS NULL GROUP BY 1$q$) AS w_tbl_is_null_same,
	lpu_same($q$SELECT f.grp, count(*) FROM w_fact f LEFT JOIN LATERAL (SELECT FROM w_lookup WHERE k = f.k LIMIT 1) l ON true WHERE l IS NULL GROUP BY 1$q$) AS w_col_zero_null_same,
	lpu_same($q$SELECT f.grp, count(*) FROM w_tbl f LEFT JOIN LATERAL (SELECT FROM w_lookup WHERE k = f.k LIMIT 1) l ON true WHERE l IS NULL GROUP BY 1$q$) AS w_tbl_zero_null_same,
	lpu_same($q$SELECT min(row_to_json(l)::text), min(l::text) FROM w_fact f LEFT JOIN LATERAL (SELECT mapped FROM w_lookup WHERE k = f.k LIMIT 1) l ON true$q$) AS w_col_json_same,
	lpu_same($q$SELECT min(row_to_json(l)::text), min(l::text) FROM w_tbl f LEFT JOIN LATERAL (SELECT mapped FROM w_lookup WHERE k = f.k LIMIT 1) l ON true$q$) AS w_tbl_json_same;
DROP TABLE w_fact, w_tbl, w_lookup;

-- keyed_dim: unread outer col with repeated probe k1 = f.k AND k2 = f.k does not multiply rows (5000, not 25000)
CREATE TABLE lpu_dup_fact (id serial PRIMARY KEY, grp int, k int, other int);
INSERT INTO lpu_dup_fact SELECT g, 1, g % 100, g % 500 FROM generate_series(1, 5000) g;
CREATE INDEX lpu_dup_fact_col ON lpu_dup_fact USING sift_col (grp, k, other);
CREATE TABLE lpu_dup_tbl (LIKE lpu_dup_fact) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO lpu_dup_tbl SELECT * FROM lpu_dup_fact;
CREATE TABLE lpu_dup_lookup (k1 int, k2 int, val text);
INSERT INTO lpu_dup_lookup SELECT g, g, 'v' || g FROM generate_series(0, 99) g;
-- padding rows so probing the index beats reading the whole lookup table
INSERT INTO lpu_dup_lookup SELECT g + 1000, g + 1000, 'pad' FROM generate_series(1, 200000) g;
CREATE INDEX lpu_dup_lookup_ix ON lpu_dup_lookup (k1, k2);
ANALYZE lpu_dup_fact; ANALYZE lpu_dup_tbl; ANALYZE lpu_dup_lookup;
SELECT lpu_same($q$SELECT sum(c) FROM (SELECT l.val, count(*) AS c FROM lpu_dup_fact f LEFT JOIN LATERAL (SELECT val, f.other AS unread_o FROM lpu_dup_lookup WHERE k1 = f.k AND k2 = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1) t$q$) AS dup_col_unread_same,
	(SELECT sum(c) FROM (SELECT l.val, count(*) AS c FROM lpu_dup_fact f LEFT JOIN LATERAL (SELECT val, f.other AS unread_o FROM lpu_dup_lookup WHERE k1 = f.k AND k2 = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1) t) = 5000 AS dup_col_5000,
	(lpu_plan($q$SELECT l.val, count(*) AS c FROM lpu_dup_fact f LEFT JOIN LATERAL (SELECT val, f.other AS unread_o FROM lpu_dup_lookup WHERE k1 = f.k AND k2 = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1$q$, true) ->> 'Custom Plan Provider') = 'Sift Aggregate' AS dup_col_scan,
	lpu_same($q$SELECT sum(c) FROM (SELECT l.val, count(*) AS c FROM lpu_dup_tbl f LEFT JOIN LATERAL (SELECT val, f.other AS unread_o FROM lpu_dup_lookup WHERE k1 = f.k AND k2 = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1) t$q$) AS dup_tbl_unread_same,
	(SELECT sum(c) FROM (SELECT l.val, count(*) AS c FROM lpu_dup_tbl f LEFT JOIN LATERAL (SELECT val, f.other AS unread_o FROM lpu_dup_lookup WHERE k1 = f.k AND k2 = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1) t) = 5000 AS dup_tbl_5000,
	lpu_same($q$SELECT sum(c) FROM (SELECT l.val, l.read_o, count(*) AS c FROM lpu_dup_fact f LEFT JOIN LATERAL (SELECT val, f.other AS read_o FROM lpu_dup_lookup WHERE k1 = f.k AND k2 = f.k LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1, 2) t$q$) AS dup_col_read_same,
	lpu_same($q$SELECT sum(c) FROM (SELECT l.val, count(*) AS c FROM lpu_dup_fact f LEFT JOIN LATERAL (SELECT val FROM lpu_dup_lookup WHERE k1 = f.k AND k2 = f.k ORDER BY f.other LIMIT 1) l ON true WHERE f.grp = 1 GROUP BY 1) t$q$) AS dup_col_order_same;
DROP TABLE lpu_dup_fact, lpu_dup_tbl, lpu_dup_lookup;

DROP FUNCTION lpu_unread(text), lpu_rollup(text, text), lpu_same(text), lpu_nodes(jsonb), lpu_plan(text, bool, bool);
DROP TABLE lpu_q, lpu_fact, lpu_kind, lpu_lookup;
