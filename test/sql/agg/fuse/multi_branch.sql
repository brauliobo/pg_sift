-- Wave G3 multi-branch SiftAggFuse scan sharing: unordered sift_col UNION ALL / FULL OUTER JOIN,
-- path_avgs FULL OUTER JOIN (safe + huge-float8 fallback), sift_table (with common quals, empty result,
-- DML MVCC, and rescan), and partitioned table scan sharing.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION same(q text) RETURNS bool LANGUAGE plpgsql AS $f$
DECLARE a text; b text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), ''<empty>'') FROM (%s) r', q) INTO a;
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), ''<empty>'') FROM (%s) r', q) INTO b;
	RETURN a IS NOT DISTINCT FROM b;
END $f$;

CREATE FUNCTION arms_shared(q text) RETURNS int LANGUAGE sql AS $$
	SELECT sift_helpers.agg_arms_in_one_pass(q)
$$;

CREATE FUNCTION pg_fallback(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF l ~ 'Aggregate Source: PostgreSQL' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

-- 1. Unordered sift_col (lead_att == 0) with common qual + per-arm quals
CREATE TABLE uev (id int, day date, kind text, qty int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO uev
SELECT i, date '2026-03-01' + (i % 30), (ARRAY['a','b','c'])[1 + i % 3], i % 11,
       jsonb_build_object('v', ((i % 19) + 1)::float8)
FROM generate_series(1, 3000) i;
CREATE INDEX uev_col ON uev USING sift_col (id, day, kind, qty, doc) WITH (paths = 'doc.v float8');
VACUUM (FREEZE, ANALYZE) uev;

\set u_union 'SELECT kind AS k, count(*) AS n, sum(qty) AS s FROM uev WHERE day >= ''2026-03-05'' AND kind = ''a'' GROUP BY kind UNION ALL SELECT kind, count(*), sum(qty) FROM uev WHERE day >= ''2026-03-05'' AND qty > 4 GROUP BY kind'
SELECT arms_shared(:'u_union') AS unordered_union_shared, same(:'u_union') AS unordered_union_same;

-- Disjoint quals with no common qual and unordered index must not fuse blindly
\set u_disj 'SELECT kind, count(*) FROM uev WHERE kind = ''a'' GROUP BY kind UNION ALL SELECT kind, count(*) FROM uev WHERE qty > 4 GROUP BY kind'
SELECT arms_shared(:'u_disj') AS unordered_disjoint_shared, same(:'u_disj') AS unordered_disjoint_same;

-- 2. FULL OUTER JOIN with path_avgs (avg / stddev_samp): fuses when bounded, falls back cleanly when huge float8 exceeds 2^400
\set fo_avg 'WITH a AS (SELECT kind, count(*) AS n, avg((doc ->> ''v'')::float8) AS m, stddev_samp((doc ->> ''v'')::float8) AS sd FROM uev WHERE day >= ''2026-03-05'' GROUP BY kind), b AS (SELECT kind, sum(qty) AS q, avg((doc ->> ''v'')::float8) AS m FROM uev WHERE day >= ''2026-03-05'' AND qty > 2 GROUP BY kind) SELECT coalesce(a.kind, b.kind) AS k, a.n, round(a.m::numeric, 6), round(a.sd::numeric, 6), b.q, round(b.m::numeric, 6) FROM a FULL OUTER JOIN b USING (kind) ORDER BY 1'
SELECT (arms_shared(:'fo_avg') = CASE WHEN coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on' THEN 0 ELSE 2 END) AS path_avg_foj_ok,
       same(:'fo_avg') AS path_avg_foj_same;

-- Arm with huge float8 (> 2^400) in FULL OUTER JOIN triggers fallback safely and matches PG
INSERT INTO uev VALUES (9999, date '2026-03-10', 'huge', 7, '{"v": 1e130}');
SELECT (coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on' OR pg_fallback(:'fo_avg')) AS huge_fallback_ok,
       same(:'fo_avg') AS huge_foj_same;
DELETE FROM uev WHERE id = 9999;

-- 3. sift_table scan sharing (same keys, common + gate quals, empty/unsatisfiable plain agg, DML visibility, rescan)
CREATE TABLE tev (id int, day date, kind text, qty int, price float8) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO tev
SELECT i, date '2026-03-01' + (i % 30), (ARRAY['a','b','c'])[1 + i % 3], i % 11, (i % 7) + 0.5
FROM generate_series(1, 3000) i;
VACUUM (FREEZE, ANALYZE) tev;

\set tbl_union 'SELECT kind AS k, count(*) AS n, sum(qty) AS s FROM tev WHERE day >= ''2026-03-05'' AND kind = ''a'' GROUP BY kind UNION ALL SELECT kind, count(*), sum(qty) FROM tev WHERE day >= ''2026-03-05'' AND qty > 4 GROUP BY kind'
SELECT arms_shared(:'tbl_union') AS tbl_union_shared, same(:'tbl_union') AS tbl_union_same;

\set tbl_foj 'WITH a AS (SELECT kind, count(*) AS n FROM tev WHERE qty > 1 GROUP BY kind), b AS (SELECT kind, sum(price) AS sp FROM tev WHERE qty > 1 AND kind <> ''c'' GROUP BY kind) SELECT coalesce(a.kind, b.kind) AS k, a.n, b.sp FROM a FULL OUTER JOIN b USING (kind) ORDER BY 1'
SELECT arms_shared(:'tbl_foj') AS tbl_foj_shared, same(:'tbl_foj') AS tbl_foj_same;

-- Unsatisfiable sift_table quals: plain count(*) still returns 0
\set tbl_empty 'SELECT count(*) AS n FROM tev WHERE kind = ''none'' AND qty > 0 UNION ALL SELECT count(*) FROM tev WHERE kind = ''none'' AND qty < 0'
SELECT same(:'tbl_empty') AS tbl_empty_same;

-- DML MVCC visibility on shared sift_table scan
INSERT INTO tev VALUES (5001, date '2026-03-15', 'a', 9, 10.5);
UPDATE tev SET qty = qty + 1 WHERE id % 29 = 0;
DELETE FROM tev WHERE id % 31 = 0;
SELECT arms_shared(:'tbl_union') AS tbl_dml_shared, same(:'tbl_union') AS tbl_dml_same;

-- Rescan over fused sift_table arms inside LATERAL
\set tbl_rescan 'SELECT v.k_lim, r.k, r.n, r.s FROM (VALUES (2), (5)) v(k_lim), LATERAL (SELECT kind AS k, count(*) AS n, sum(qty) AS s FROM tev WHERE day >= ''2026-03-05'' AND qty > v.k_lim GROUP BY kind UNION ALL SELECT kind, count(*), sum(qty) FROM tev WHERE day >= ''2026-03-05'' AND kind = ''b'' GROUP BY kind) r'
SELECT same(:'tbl_rescan') AS tbl_rescan_same;

-- 4. Partitioned table scan sharing
CREATE TABLE pev (id int, part_k int, kind text, qty int) PARTITION BY LIST (part_k);
CREATE TABLE pev_p1 PARTITION OF pev FOR VALUES IN (1) WITH (autovacuum_enabled = false);
CREATE TABLE pev_p2 PARTITION OF pev FOR VALUES IN (2) WITH (autovacuum_enabled = false);
INSERT INTO pev SELECT i, 1 + (i % 2), (ARRAY['a','b','c'])[1 + i % 3], i % 9 FROM generate_series(1, 3000) i;
CREATE INDEX pev_p1_col ON pev_p1 USING sift_col (id, part_k, kind, qty);
CREATE INDEX pev_p2_col ON pev_p2 USING sift_col (id, part_k, kind, qty);
VACUUM (FREEZE, ANALYZE) pev_p1, pev_p2;

\set part_foj 'WITH a AS (SELECT kind, count(*) AS n FROM pev WHERE id > 100 GROUP BY kind), b AS (SELECT kind, sum(qty) AS s FROM pev WHERE id > 100 AND kind IN (''a'',''b'') GROUP BY kind) SELECT coalesce(a.kind, b.kind) AS k, a.n, b.s FROM a FULL OUTER JOIN b USING (kind) ORDER BY 1'
SELECT arms_shared(:'part_foj') AS part_foj_shared, same(:'part_foj') AS part_foj_same;

-- Arms touching different pruned partitions keep their own scans cleanly
\set part_diff 'SELECT kind, count(*) AS n FROM pev WHERE part_k = 1 GROUP BY kind UNION ALL SELECT kind, count(*) FROM pev WHERE part_k = 2 GROUP BY kind'
SELECT arms_shared(:'part_diff') AS part_diff_shared, same(:'part_diff') AS part_diff_same;

-- 5. Raising sibling arms under LIMIT 0, outer LIMIT, or empty-outer LEFT JOIN must not fuse
INSERT INTO uev VALUES (9998, date '2026-03-10', 'a', 0, '{"v": "bad"}');
CREATE TABLE un_ev (id int, kind text, doc jsonb, arr jsonb, arr_bad jsonb) WITH (autovacuum_enabled = false);
INSERT INTO un_ev VALUES (1, 'a', '{"k": 1}', '[1, 2]', '[{"k": "x", "v": "bad"}]');
INSERT INTO un_ev SELECT i, (ARRAY['a','b'])[1 + i % 2], jsonb_build_object('k', i), '[{"k": "x", "v": 1}]'::jsonb, '[{"k": "x", "v": 1}]'::jsonb FROM generate_series(2, 3000) i;
CREATE INDEX un_ev_col ON un_ev USING sift_col (id, kind, doc, arr, arr_bad) WITH (paths = 'doc.* int4, arr[]{k text, v int4}, arr_bad[]{k text, v float8}');
VACUUM (FREEZE, ANALYZE) un_ev;

CREATE TABLE fuse_safe_cases (ord int, label text, q text);
INSERT INTO fuse_safe_cases VALUES
	(1, 'uev limit0 json cast',
	 $q$SELECT kind, count(*)::bigint AS x FROM uev WHERE id > 0 AND kind = 'a' GROUP BY kind
	    UNION ALL (SELECT kind, sum((doc ->> 'v')::int)::bigint FROM uev WHERE id > 0 AND day >= '2026-03-05' GROUP BY kind LIMIT 0)$q$),
	(2, 'uev limit0 div0',
	 $q$SELECT kind, count(*)::bigint AS x FROM uev WHERE id > 0 AND kind = 'a' GROUP BY kind
	    UNION ALL (SELECT kind, sum((1 / (qty - qty))::bigint) FROM uev WHERE id > 0 AND day >= '2026-03-05' GROUP BY kind LIMIT 0)$q$),
	(3, 'uev limit0 genref',
	 $q$SELECT kind, count(*)::text AS x FROM uev WHERE id > 0 AND kind = 'a' GROUP BY kind
	    UNION ALL (SELECT kind, jsonb_object_agg(NULL::text, id)::text FROM uev WHERE id > 0 AND day >= '2026-03-05' GROUP BY kind LIMIT 0)$q$),
	(4, 'uev empty left join',
	 $q$WITH a AS (SELECT kind, count(*) AS n FROM uev WHERE id > 0 AND kind = 'none' GROUP BY kind),
	         b AS (SELECT kind, sum((doc ->> 'v')::int) AS sv FROM uev WHERE id > 0 AND kind = 'a' GROUP BY kind)
	    SELECT a.kind, a.n, b.sv FROM a LEFT JOIN b USING (kind)$q$),
	(5, 'uev outer limit',
	 $q$(SELECT kind, count(*)::bigint AS x FROM uev WHERE id > 0 AND kind = 'a' GROUP BY kind
	     UNION ALL SELECT kind, sum((doc ->> 'v')::int)::bigint FROM uev WHERE id > 0 AND day >= '2026-03-05' GROUP BY kind) LIMIT 1$q$),
	(6, 'tev limit0 div0',
	 $q$SELECT kind, count(*)::bigint AS x FROM tev WHERE day >= '2026-03-05' AND kind = 'a' GROUP BY kind
	    UNION ALL (SELECT kind, sum((1 / (qty - qty))::bigint) FROM tev WHERE day >= '2026-03-05' GROUP BY kind LIMIT 0)$q$),
	(7, 'tev empty left join',
	 $q$WITH a AS (SELECT kind, count(*) AS n FROM tev WHERE kind = 'none' GROUP BY kind),
	         b AS (SELECT kind, sum((1 / (qty - qty))::bigint) AS sv FROM tev WHERE kind = 'a' GROUP BY kind)
	    SELECT a.kind, a.n, b.sv FROM a LEFT JOIN b USING (kind)$q$),
	(8, 'pev limit0 div0',
	 $q$SELECT kind, count(*)::bigint AS x FROM pev WHERE id > 100 AND kind = 'a' GROUP BY kind
	    UNION ALL (SELECT kind, sum((1 / (qty - qty))::bigint) FROM pev WHERE id > 100 GROUP BY kind LIMIT 0)$q$),
	(9, 'pev empty left join',
	 $q$WITH a AS (SELECT kind, count(*) AS n FROM pev WHERE kind = 'none' GROUP BY kind),
	         b AS (SELECT kind, sum((1 / (qty - qty))::bigint) AS sv FROM pev WHERE kind = 'a' GROUP BY kind)
	    SELECT a.kind, a.n, b.sv FROM a LEFT JOIN b USING (kind)$q$),
	(10, 'unnest limit0 non-object keys',
	 $q$SELECT kind, count(*) AS n FROM un_ev CROSS JOIN LATERAL jsonb_object_keys(doc) AS k WHERE kind = 'b' GROUP BY kind
	    UNION ALL (SELECT kind, count(*) FROM un_ev CROSS JOIN LATERAL jsonb_object_keys(arr) AS k WHERE kind = 'a' GROUP BY kind LIMIT 0)$q$),
	(11, 'uev left join path avg bad',
	 $q$WITH a AS (SELECT kind, count(*) AS n FROM uev WHERE id > 0 AND kind = 'none' GROUP BY kind),
	         b AS (SELECT kind, avg((doc -> 'v')::float8) AS m FROM uev WHERE id > 0 AND kind = 'a' GROUP BY kind)
	    SELECT a.kind, a.n, b.m FROM a LEFT JOIN b USING (kind)$q$),
	(12, 'unnest limit0 recset bad',
	 $q$SELECT l.k, count(*)::bigint AS n FROM un_ev CROSS JOIN LATERAL jsonb_to_recordset(arr_bad) AS l(k text, v float8) WHERE kind = 'b' GROUP BY l.k
	    UNION ALL (SELECT l.k, avg(l.v)::bigint FROM un_ev CROSS JOIN LATERAL jsonb_to_recordset(arr_bad) AS l(k text, v float8) WHERE kind = 'a' GROUP BY l.k LIMIT 0)$q$);

CREATE TABLE fuse_dim (id int, kind text);
INSERT INTO fuse_dim VALUES (1, 'a');
ANALYZE fuse_dim;

CREATE TABLE bin_ev (id int, kind text, ts timestamp) WITH (autovacuum_enabled = false);
INSERT INTO bin_ev VALUES (1, 'b', timestamp '4713-01-01 BC');
INSERT INTO bin_ev SELECT i, (ARRAY['a','b'])[1 + i % 2], timestamp '2026-01-01' + (i || ' seconds')::interval FROM generate_series(2, 2000) i;
CREATE INDEX bin_ev_col ON bin_ev USING sift_col (id, kind, ts);
VACUUM (FREEZE, ANALYZE) bin_ev;

INSERT INTO fuse_safe_cases VALUES
	(13, 'dim subplan limit0',
	 $q$SELECT e.kind, count(*)::bigint AS n FROM uev e JOIN fuse_dim d ON d.id = e.qty WHERE e.id > 0 AND e.kind = 'a' GROUP BY e.kind
	    UNION ALL (SELECT e.kind, count(*) FROM uev e RIGHT JOIN (SELECT id FROM fuse_dim WHERE 1 / (id - 1) > 0 OFFSET 0) d ON d.id = e.qty WHERE e.id > 0 AND e.kind = 'b' GROUP BY e.kind LIMIT 0)$q$),
	(14, 'dim subplan empty left join',
	 $q$WITH a AS (SELECT kind, count(*) AS n FROM uev WHERE id > 0 AND kind = 'none' GROUP BY kind),
	         b AS (SELECT e.kind, count(*) AS n FROM uev e FULL JOIN (SELECT id FROM fuse_dim WHERE 1 / (id - 1) > 0 OFFSET 0) d ON d.id = e.qty WHERE e.id > 0 AND e.kind = 'a' GROUP BY e.kind)
	    SELECT a.kind, a.n, b.n FROM a LEFT JOIN b USING (kind)$q$),
	(15, 'dim subplan outer limit',
	 $q$(SELECT kind, count(*)::bigint AS n FROM uev WHERE id > 0 AND kind = 'a' GROUP BY kind
	     UNION ALL SELECT e.kind, count(*) FROM uev e FULL JOIN (SELECT id FROM fuse_dim WHERE 1 / (id - 1) > 0 OFFSET 0) d ON d.id = e.qty WHERE e.id > 0 AND e.kind = 'b' GROUP BY e.kind) LIMIT 1$q$),
	(16, 'date_bin 22008 limit0',
	 $q$SELECT kind, count(*)::bigint FROM bin_ev WHERE id > 0 AND kind = 'a' GROUP BY kind
	    UNION ALL (SELECT date_bin('1 day', ts, timestamp '294276-01-01')::text, count(*) FROM bin_ev WHERE id > 0 AND kind = 'b' GROUP BY 1 LIMIT 0)$q$);

SELECT ord, label, arms_shared(q) AS shared, same(q) AS parity FROM fuse_safe_cases ORDER BY ord;

-- Earlier raising sibling arm in T_Append blocks fusing later overflowing arm
CREATE FUNCTION outcome(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	PERFORM set_config(s, (NOT enabled)::text, true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_indexonlyscan', 'enable_bitmapscan']) s;
	EXECUTE format('SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (%s) x', q) INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN SQLSTATE;
END $$;

INSERT INTO tev VALUES (5002, date '2026-03-10', 'c', 5, 1e308);
INSERT INTO tev VALUES (5003, date '2026-03-10', 'c', 5, 1e308);
\set append_sibling 'SELECT kind, count(*)::bigint AS x FROM tev WHERE day >= ''2026-03-05'' AND kind = ''a'' GROUP BY kind UNION ALL SELECT kind, sum((1 / (qty - qty))::bigint) FROM tev WHERE day >= ''2026-03-05'' AND kind = ''b'' GROUP BY kind UNION ALL SELECT kind, sum(price)::bigint FROM tev WHERE day >= ''2026-03-05'' AND kind = ''c'' GROUP BY kind'
SELECT outcome(:'append_sibling', false) AS pg_err, outcome(:'append_sibling', true) AS sift_err, outcome(:'append_sibling', false) = outcome(:'append_sibling', true) AS append_sibling_parity;

-- Ancestor targetlist/DISTINCT above T_Append, FULL JOIN with raising sibling, and JSONB SRF raising parity
CREATE FUNCTION not_shared(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Aggregates Sharing Scan' THEN RETURN false; END IF;
	END LOOP;
	RETURN true;
END $$;

SELECT label, not_shared(q) AS unshared, outcome(q, false) AS pg_err, outcome(q, true) AS sift_err,
       outcome(q, false) = outcome(q, true) AS parity
FROM (VALUES
	('ancestor div0 over Append',
	 $q$SELECT kind, (1 / (x - x))::bigint FROM (
	      SELECT kind, count(*)::bigint AS x FROM tev WHERE day >= '2026-03-05' AND kind = 'a' GROUP BY kind
	      UNION ALL SELECT kind, sum(price)::bigint FROM tev WHERE day >= '2026-03-05' AND kind = 'c' GROUP BY kind) s$q$),
	('DISTINCT ancestor div0 over Append',
	 $q$SELECT DISTINCT kind, (1 / (x - x))::bigint FROM (
	      SELECT kind, count(*)::bigint AS x FROM tev WHERE day >= '2026-03-05' AND kind = 'a' GROUP BY kind
	      UNION ALL SELECT kind, sum(price)::bigint FROM tev WHERE day >= '2026-03-05' AND kind = 'c' GROUP BY kind) s$q$),
	('FULL JOIN raising sibling',
	 $q$WITH b AS (SELECT kind, sum((1 / (qty - qty))::bigint) AS y FROM tev WHERE day >= '2026-03-05' AND kind = 'b' GROUP BY kind),
	         c AS (SELECT kind, sum(price)::bigint AS x FROM tev WHERE day >= '2026-03-05' AND kind = 'c' GROUP BY kind)
	    SELECT coalesce(c.kind, b.kind), c.x, b.y FROM c FULL JOIN b USING (kind)$q$),
	('ancestor div0 over JSONB SRF UNION ALL',
	 $q$SELECT kind, (1 / (n - n))::bigint FROM (
	      SELECT kind, count(*) AS n FROM un_ev WHERE kind = 'b' GROUP BY kind
	      UNION ALL SELECT kind, count(*) FROM un_ev CROSS JOIN LATERAL jsonb_object_keys(arr) AS k WHERE kind = 'a' GROUP BY kind) s$q$)
) v(label, q) ORDER BY label;

-- Unnest sum(float8) overflow (22003) + non-array jsonb_to_recordset (22023) must not fuse or swap SQLSTATE
CREATE TABLE un_ovf (id int, kind text, arr jsonb, big float8) WITH (autovacuum_enabled = false);
INSERT INTO un_ovf VALUES
	(1, 'b', '123', 1.0),
	(2, 'a', '[{"k":"x"}]', 1e308),
	(3, 'a', '[{"k":"x"}]', 1e308);
INSERT INTO un_ovf SELECT i, CASE WHEN i % 2 = 0 THEN 'c' ELSE 'd' END, '[{"k":"y"}]', 1.0 FROM generate_series(4, 3000) i;
CREATE INDEX un_ovf_col ON un_ovf USING sift_col (id, kind, arr, big) WITH (paths = 'arr[]{k text}');
VACUUM (FREEZE, ANALYZE) un_ovf;

SELECT label, not_shared(q) AS unshared, outcome(q, false) AS pg_err, outcome(q, true) AS sift_err,
       outcome(q, false) = outcome(q, true) AS parity
FROM (VALUES
	('unnest ovf first vs non-array UNION ALL',
	 $q$SELECT kind, sum(big) AS x FROM un_ovf CROSS JOIN LATERAL jsonb_to_recordset(arr) AS l(k text) WHERE kind = 'a' GROUP BY kind
	    UNION ALL SELECT kind, count(*)::float8 FROM un_ovf CROSS JOIN LATERAL jsonb_to_recordset(arr) AS l(k text) WHERE kind = 'b' GROUP BY kind$q$),
	('unnest non-array first vs ovf UNION ALL',
	 $q$SELECT kind, count(*)::float8 AS x FROM un_ovf CROSS JOIN LATERAL jsonb_to_recordset(arr) AS l(k text) WHERE kind = 'b' GROUP BY kind
	    UNION ALL SELECT kind, sum(big) FROM un_ovf CROSS JOIN LATERAL jsonb_to_recordset(arr) AS l(k text) WHERE kind = 'a' GROUP BY kind$q$),
	('unnest ovf vs non-array FULL JOIN',
	 $q$WITH a AS (SELECT kind, sum(big) AS s FROM un_ovf CROSS JOIN LATERAL jsonb_to_recordset(arr) AS l(k text) WHERE kind = 'a' GROUP BY kind),
	         b AS (SELECT kind, id, count(*) AS n FROM un_ovf CROSS JOIN LATERAL jsonb_to_recordset(arr) AS l(k text) WHERE kind IN ('b', 'c') GROUP BY kind, id)
	    SELECT coalesce(a.kind, b.kind), a.s, b.n FROM a FULL JOIN b USING (kind)$q$)
) v(label, q) ORDER BY label;
DROP TABLE un_ovf;

DROP FUNCTION not_shared(text);
DELETE FROM tev WHERE id IN (5002, 5003);
DROP FUNCTION outcome(text, bool);
DROP TABLE bin_ev, fuse_dim, fuse_safe_cases, un_ev;
DELETE FROM uev WHERE id = 9998;

DROP TABLE pev, tev, uev;
DROP FUNCTION pg_fallback(text), arms_shared(text), same(text);
DROP EXTENSION pg_sift_helpers;
