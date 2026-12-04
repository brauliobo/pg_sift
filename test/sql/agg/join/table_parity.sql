-- The same for a fact that is a sift_table (format major 2, no index): a join of a fact table with a small relation on an integer column is answered by the scan of the fact table's index with the values of the small side as a key (Sift Join Key Aggregate). Every shape is
-- run with the aggregate on and off and the rows must be the same: an inner join on a key the small side holds once, an inner join that the small side may repeat (no key: PostgreSQL's join stays),
-- the semi-join of an IN (sub-select), grouped and not, with a filter on the fact and a HAVING, and a small side with no row. The statements the node answered are counted.
\set ON_ERROR_STOP on
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
DROP TABLE IF EXISTS jt_ev, jt_pr CASCADE;
CREATE TABLE jt_ev (id bigint NOT NULL, entity_id int NOT NULL, event_ts timestamp NOT NULL, kind text NOT NULL, amount numeric(12,2) NOT NULL, qty int NOT NULL) USING sift_table;
INSERT INTO jt_ev SELECT g, 1 + (g % 300), TIMESTAMP '2025-01-01' + (g / 100) * interval '1 hour', 'k' || (g % 6), (g % 977) / 10.0, g % 7 FROM generate_series(1, 60000) g;
INSERT INTO jt_ev SELECT g, NULL, TIMESTAMP '2025-02-01', 'k0', 1, 1 FROM generate_series(60001, 60050) g WHERE false;
CREATE TABLE jt_pr (entity_id int NOT NULL, parent_id int NOT NULL, PRIMARY KEY (entity_id, parent_id));
INSERT INTO jt_pr SELECT e, 1 + (e % 7) FROM generate_series(1, 300) e;
INSERT INTO jt_pr SELECT e, 1 + ((e + 3) % 7) FROM generate_series(1, 300) e WHERE e % 5 = 0;
VACUUM (ANALYZE) jt_ev; ANALYZE jt_pr;

CREATE TEMP TABLE jt_shapes (name text, q text);
INSERT INTO jt_shapes VALUES
 ('count',        'SELECT count(*), sum(e.amount) FROM jt_ev e JOIN jt_pr p ON p.entity_id = e.entity_id WHERE p.parent_id = %K%'),
 ('bykind',       'SELECT e.kind, count(*), sum(e.amount), sum(e.qty) FROM jt_ev e JOIN jt_pr p ON p.entity_id = e.entity_id WHERE p.parent_id = %K% GROUP BY e.kind'),
 ('window',       'SELECT count(*), sum(e.amount) FROM jt_ev e JOIN jt_pr p ON p.entity_id = e.entity_id WHERE p.parent_id = %K% AND e.event_ts >= ''2025-01-10'' AND e.event_ts < ''2025-01-20'''),
 ('having',       'SELECT e.kind, count(*) FROM jt_ev e JOIN jt_pr p ON p.entity_id = e.entity_id WHERE p.parent_id = %K% GROUP BY e.kind HAVING count(*) > 1000'),
 ('repeating',    'SELECT count(*), sum(e.qty) FROM jt_ev e JOIN jt_pr p ON p.entity_id = e.entity_id WHERE p.parent_id IN (%K%, %K2%)'),
 ('semi',         'SELECT count(*), sum(e.amount) FROM jt_ev e WHERE e.entity_id IN (SELECT entity_id FROM jt_pr WHERE parent_id IN (%K%, %K2%, 5))'),
 ('semi grouped', 'SELECT e.kind, count(*) FROM jt_ev e WHERE e.entity_id IN (SELECT entity_id FROM jt_pr WHERE parent_id IN (%K%, %K2%)) GROUP BY e.kind'),
 ('anti',         'SELECT count(*) FROM jt_ev e WHERE e.entity_id NOT IN (SELECT entity_id FROM jt_pr WHERE parent_id = %K%)');

CREATE TEMP TABLE jt_result (shape text, tried int, pushed int, bad int);

CREATE FUNCTION pg_temp.check_shapes() RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	s record; k int; q text; a text; b text; plan text; tried int; pushed int; bad int;
BEGIN
	FOR s IN SELECT * FROM jt_shapes LOOP
		tried := 0; pushed := 0; bad := 0;
		FOREACH k IN ARRAY ARRAY[1, 2, 3, 4, 5, 6, 7, 99] LOOP
			q := replace(replace(s.q, '%K2%', ((k % 7) + 1)::text), '%K%', k::text);
			PERFORM set_config('sift.enable_agg', 'on', true);
			EXECUTE 'SELECT coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''') FROM (' || q || ') x' INTO a;
			FOR plan IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
				IF plan LIKE '%Sift Join Key Aggregate%' THEN pushed := pushed + 1; END IF;
			END LOOP;
			PERFORM set_config('sift.enable_agg', 'off', true);
			EXECUTE 'SELECT coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''') FROM (' || q || ') x' INTO b;
			tried := tried + 1;
			IF a IS DISTINCT FROM b THEN bad := bad + 1; END IF;
		END LOOP;
		INSERT INTO jt_result VALUES (s.name, tried, pushed, bad);
	END LOOP;
END $$;

SELECT pg_temp.check_shapes();
DELETE FROM jt_ev WHERE id % 5 = 0;
INSERT INTO jt_ev SELECT g, 1 + (g % 300), TIMESTAMP '2025-02-01' + (g % 50) * interval '1 hour', 'k' || (g % 6), 1, 1 FROM generate_series(70001, 70500) g;
DELETE FROM jt_pr WHERE entity_id % 11 = 0;
INSERT INTO jt_pr VALUES (5, 6) ON CONFLICT DO NOTHING;
SELECT pg_temp.check_shapes();
VACUUM jt_ev;
SELECT pg_temp.check_shapes();
SELECT shape, sum(tried) AS tried, sum(pushed) AS pushed, sum(bad) AS mismatches FROM jt_result GROUP BY shape ORDER BY shape;

-- the best rows of the fact joined to two dimensions, one by a text key the star join leaves to the join: the rows of the node and of PostgreSQL
CREATE TABLE jt_kd (kind text PRIMARY KEY, label text NOT NULL);
INSERT INTO jt_kd SELECT 'k' || i, 'kind ' || i FROM generate_series(0, 5) i;
CREATE TABLE jt_qd (qty int PRIMARY KEY, label text NOT NULL);
INSERT INTO jt_qd SELECT i, 'qty ' || i FROM generate_series(0, 6) i;
ANALYZE jt_kd, jt_qd;
\set q_rows 'SELECT e.id, e.amount, k.label AS kind_label, q.label AS qty_label FROM jt_ev e JOIN jt_kd k ON k.kind = e.kind JOIN jt_qd q ON q.qty = e.qty ORDER BY e.amount DESC, e.id LIMIT 7'
SET sift.agg_force = on;
EXPLAIN (COSTS OFF) :q_rows;
CREATE TEMP TABLE jt_rows AS :q_rows;
RESET sift.agg_force;
SET sift.enable_agg = off;
SELECT count(*) AS mismatches FROM (((TABLE jt_rows) EXCEPT ALL (:q_rows)) UNION ALL ((:q_rows) EXCEPT ALL (TABLE jt_rows))) d;
RESET sift.enable_agg;
DROP TABLE jt_rows, jt_kd, jt_qd;
DROP TABLE jt_ev, jt_pr CASCADE;
