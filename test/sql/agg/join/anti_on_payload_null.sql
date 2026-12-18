-- RIGHT JOIN ... WHERE inner.col IS NULL (rewritten to ANTI JOIN) with a non-equi
-- ON clause while projecting inner-side columns: expand_on() must null-fill the anti
-- dimension's payload vectors before advancing to the next stage.
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE anti_outer (
	id int PRIMARY KEY,
	grp int,
	prop int
) WITH (autovacuum_enabled = false);

INSERT INTO anti_outer
SELECT i, i % 12, CASE WHEN i % 3 = 0 THEN NULL ELSE i % 40 END
FROM generate_series(1, 60) i;

CREATE INDEX anti_outer_col ON anti_outer USING sift_col (id, grp, prop);

CREATE TABLE anti_inner (
	id int,
	dim_id int,
	amount numeric(10,2),
	qty int
) WITH (autovacuum_enabled = false);

INSERT INTO anti_inner
SELECT i,
	CASE WHEN i % 11 = 0 THEN NULL ELSE 1 + i % 60 END,
	round((i % 97)::numeric * 1.5, 2),
	i % 13
FROM generate_series(1, 300) i;

CREATE INDEX anti_inner_col ON anti_inner USING sift_col (id, dim_id, amount, qty);
CREATE INDEX anti_inner_dim_idx ON anti_inner (dim_id);

VACUUM ANALYZE anti_outer, anti_inner;

CREATE FUNCTION anti_parity(label text, q text) RETURNS TABLE(tag text, diff_count bigint)
LANGUAGE plpgsql AS $$
DECLARE
	d bigint;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('enable_hashjoin', 'off', true);
	PERFORM set_config('enable_mergejoin', 'off', true);
	PERFORM set_config('enable_material', 'off', true);
	EXECUTE format('CREATE TEMP TABLE _sift_res ON COMMIT DROP AS %s', q);

	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.agg_force', 'off', true);
	EXECUTE format('CREATE TEMP TABLE _pg_res ON COMMIT DROP AS %s', q);

	SELECT count(*) INTO d FROM (
		(SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _pg_res)
		UNION ALL
		(SELECT * FROM _pg_res EXCEPT ALL SELECT * FROM _sift_res)
	) x;
	DROP TABLE _sift_res;
	DROP TABLE _pg_res;
	RETURN QUERY SELECT label, d;
END $$;

CREATE FUNCTION anti_uses_sift(q text) RETURNS bool
LANGUAGE plpgsql AS $$
DECLARE
	line text;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF line LIKE '%Sift Ordered Scan%' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

-- Confirm Sift Ordered Scan is chosen for 0-key non-equi RIGHT JOIN -> ANTI JOIN
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;
SET sift.agg_force = on;

SELECT anti_uses_sift($q$
	WITH s AS (SELECT id AS k, prop AS k2, grp AS g FROM anti_outer WHERE id < 30),
	     fc AS (SELECT id, dim_id, amount, qty FROM anti_inner WHERE id > 0)
	SELECT f.id, f.amount
	FROM fc f RIGHT JOIN s ON f.dim_id < s.k
	WHERE f.dim_id IS NULL
	ORDER BY f.id DESC LIMIT 12
$q$) AS uses_sift;

RESET enable_hashjoin;
RESET enable_mergejoin;
RESET enable_material;
RESET sift.agg_force;

-- 1. 0-key non-equi RIGHT JOIN ... WHERE inner IS NULL, projecting inner columns (Ordered Scan)
SELECT * FROM anti_parity('nonequi_ordered_scan', $q$
	WITH s AS (SELECT id AS k, prop AS k2, grp AS g FROM anti_outer WHERE id < 30),
	     fc AS (SELECT id, dim_id, amount, qty FROM anti_inner WHERE id > 0)
	SELECT f.id, f.amount
	FROM fc f RIGHT JOIN s ON f.dim_id < s.k
	WHERE f.dim_id IS NULL
	ORDER BY f.id DESC LIMIT 12
$q$);

-- 2. Equi + cross-table non-equi RIGHT JOIN ... WHERE inner IS NULL, projecting inner columns
SELECT * FROM anti_parity('equi_plus_nonequi_ordered_scan', $q$
	WITH s AS (SELECT id AS k, prop AS k2, grp AS g FROM anti_outer WHERE id < 30),
	     fc AS (SELECT id, dim_id, amount, qty FROM anti_inner WHERE id > 0)
	SELECT f.id, f.amount
	FROM fc f RIGHT JOIN s ON f.dim_id = s.k AND f.qty < s.k2
	WHERE f.dim_id IS NULL
	ORDER BY f.id DESC LIMIT 12
$q$);

-- 3. Aggregate over 0-key non-equi RIGHT JOIN ... WHERE inner IS NULL, referencing inner columns
SELECT * FROM anti_parity('nonequi_agg_payload', $q$
	WITH s AS (SELECT id AS k, prop AS k2, grp AS g FROM anti_outer WHERE id < 30),
	     fc AS (SELECT id, dim_id, amount, qty FROM anti_inner WHERE id > 0)
	SELECT s.g, count(*) AS cnt, count(f.id) AS f_cnt, sum(f.amount) AS f_sum
	FROM fc f RIGHT JOIN s ON f.dim_id < s.k
	WHERE f.dim_id IS NULL
	GROUP BY s.g
	ORDER BY s.g
$q$);

-- 4. Empty inner side (all outer rows survive, inner payload must be NULL)
SELECT * FROM anti_parity('nonequi_empty_inner', $q$
	WITH s AS (SELECT id AS k, prop AS k2, grp AS g FROM anti_outer WHERE id < 15),
	     fc AS (SELECT id, dim_id, amount, qty FROM anti_inner WHERE id < 0)
	SELECT f.id, f.amount
	FROM fc f RIGHT JOIN s ON f.dim_id < s.k
	WHERE f.dim_id IS NULL
	ORDER BY f.id DESC LIMIT 12
$q$);

-- 5. All outer rows matched (0 rows survive)
SELECT * FROM anti_parity('nonequi_all_matched', $q$
	WITH s AS (SELECT id AS k, prop AS k2, grp AS g FROM anti_outer WHERE id BETWEEN 5 AND 20),
	     fc AS (SELECT id, dim_id, amount, qty FROM anti_inner WHERE id > 0)
	SELECT f.id, f.amount
	FROM fc f RIGHT JOIN s ON f.dim_id < s.k
	WHERE f.dim_id IS NULL
	ORDER BY f.id DESC LIMIT 12
$q$);

DROP FUNCTION anti_uses_sift(text);
DROP FUNCTION anti_parity(text, text);
DROP TABLE anti_inner, anti_outer;
