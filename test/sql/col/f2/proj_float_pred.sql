-- Float4 and float8 predicates on sift_proj (=, <, <=, >, >=, BETWEEN, IN, IS [NOT] NULL, cross-type float4/float8, NaN, +/-Infinity, -0.0/+0.0, NULL)
-- choose Sift Projection Scan and match sequential scan results; an unsupported qual_key() type (bpchar) routes to residual rather than refusing the projection.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE pf (
	id int NOT NULL,
	f8 float8,
	f4 float4,
	tag char(4) NOT NULL
);

INSERT INTO pf (id, f8, f4, tag)
SELECT g,
       CASE
         WHEN g % 1000 = 1 THEN NULL
         WHEN g % 1000 = 2 THEN 'NaN'::float8
         WHEN g % 1000 = 3 THEN 'Infinity'::float8
         WHEN g % 1000 = 4 THEN '-Infinity'::float8
         WHEN g % 1000 = 5 THEN '-0.0'::float8
         WHEN g % 1000 = 6 THEN '0.0'::float8
         ELSE ((g % 1000) - 500)::float8 / 50.0
       END,
       CASE
         WHEN g % 1000 = 1 THEN NULL
         WHEN g % 1000 = 2 THEN 'NaN'::float4
         WHEN g % 1000 = 3 THEN 'Infinity'::float4
         WHEN g % 1000 = 4 THEN '-Infinity'::float4
         WHEN g % 1000 = 5 THEN '-0.0'::float4
         WHEN g % 1000 = 6 THEN '0.0'::float4
         ELSE (((g % 1000) - 500)::float4) / 50.0::float4
       END,
       chr(97 + (g % 26)) || '   '
FROM generate_series(1, 20000) g;

CREATE INDEX pf_col ON pf USING sift_col (id, f8, f4, tag) WITH (key_order = 'id');
CREATE INDEX pf_f8_desc ON pf USING sift_proj (f8 DESC, id DESC) INCLUDE (f4, tag) WITH (base = 'pf_col', refresh = 'manual');
CREATE INDEX pf_f8_asc ON pf USING sift_proj (f8 ASC, id ASC) INCLUDE (f4, tag) WITH (base = 'pf_col', refresh = 'manual');
CREATE INDEX pf_f4_desc ON pf USING sift_proj (f4 DESC, id DESC) INCLUDE (f8, tag) WITH (base = 'pf_col', refresh = 'manual');
VACUUM (ANALYZE) pf;

CREATE FUNCTION pf_check(label text, q text) RETURNS TABLE(name text, uses_proj bool, parity bool) LANGUAGE plpgsql AS $$
DECLARE
	l text;
	seen bool := false;
	diff_cnt int;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		seen := seen OR l ~ 'Sift Projection Scan';
	END LOOP;

	EXECUTE 'CREATE TEMP TABLE pf_a ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_scan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE pf_b ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_scan', 'on', true);

	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM pf_a EXCEPT ALL SELECT * FROM pf_b)
		UNION ALL
		(SELECT * FROM pf_b EXCEPT ALL SELECT * FROM pf_a)
	) d;
	DROP TABLE pf_a, pf_b;
	RETURN QUERY SELECT label, seen, diff_cnt = 0;
END $$;

-- float8 DESC predicates
SELECT * FROM pf_check('f8_desc_ge', 'SELECT id, f8, f4 FROM pf WHERE f8 >= 8.0 ORDER BY f8 DESC, id DESC LIMIT 20');
SELECT * FROM pf_check('f8_desc_gt', 'SELECT id, f8, f4 FROM pf WHERE f8 > 8.0 ORDER BY f8 DESC, id DESC LIMIT 20');
SELECT * FROM pf_check('f8_desc_le', 'SELECT id, f8, f4 FROM pf WHERE f8 <= -8.0 ORDER BY f8 DESC, id DESC LIMIT 20');
SELECT * FROM pf_check('f8_desc_lt', 'SELECT id, f8, f4 FROM pf WHERE f8 < -8.0 ORDER BY f8 DESC, id DESC LIMIT 20');
SELECT * FROM pf_check('f8_desc_eq_zero', 'SELECT id, f8, f4 FROM pf WHERE f8 = 0.0 ORDER BY f8 DESC, id DESC LIMIT 40');
SELECT * FROM pf_check('f8_desc_eq_neg_zero', 'SELECT id, f8, f4 FROM pf WHERE f8 = -0.0::float8 ORDER BY f8 DESC, id DESC LIMIT 40');
SELECT * FROM pf_check('f8_desc_between', 'SELECT id, f8, f4 FROM pf WHERE f8 BETWEEN -1.5 AND 1.5 ORDER BY f8 DESC, id DESC LIMIT 25');
SELECT * FROM pf_check('f8_desc_in_zero_inf', 'SELECT id, f8, f4 FROM pf WHERE f8 IN (-0.0::float8, 0.0::float8, ''Infinity''::float8, 8.0::float8) ORDER BY f8 DESC, id DESC LIMIT 50');
SELECT * FROM pf_check('f8_desc_in_special', 'SELECT id, f8, f4 FROM pf WHERE f8 IN (-0.0::float8, 0.0::float8, ''Infinity''::float8, ''NaN''::float8) ORDER BY f8 DESC, id DESC LIMIT 50');
SELECT * FROM pf_check('f8_desc_eq_nan', 'SELECT id, f8, f4 FROM pf WHERE f8 = ''NaN''::float8 ORDER BY f8 DESC, id DESC LIMIT 25');
SELECT * FROM pf_check('f8_desc_gt_inf', 'SELECT id, f8, f4 FROM pf WHERE f8 > ''Infinity''::float8 ORDER BY f8 DESC, id DESC LIMIT 25');
SELECT * FROM pf_check('f8_desc_ge_inf', 'SELECT id, f8, f4 FROM pf WHERE f8 >= ''Infinity''::float8 ORDER BY f8 DESC, id DESC LIMIT 25');
SELECT * FROM pf_check('f8_desc_le_neginf', 'SELECT id, f8, f4 FROM pf WHERE f8 <= ''-Infinity''::float8 ORDER BY f8 DESC, id DESC LIMIT 25');
SELECT * FROM pf_check('f8_desc_is_null', 'SELECT id, f8, f4 FROM pf WHERE f8 IS NULL ORDER BY f8 DESC, id DESC LIMIT 25');
SELECT * FROM pf_check('f8_desc_is_not_null', 'SELECT id, f8, f4 FROM pf WHERE f8 IS NOT NULL ORDER BY f8 DESC, id DESC LIMIT 25');

-- float8 ASC predicates (exercises past-end early stop)
SELECT * FROM pf_check('f8_asc_lt', 'SELECT id, f8, f4 FROM pf WHERE f8 < -9.0 ORDER BY f8 ASC, id ASC LIMIT 30');
SELECT * FROM pf_check('f8_asc_le_zero', 'SELECT id, f8, f4 FROM pf WHERE f8 <= -0.0::float8 ORDER BY f8 ASC, id ASC LIMIT 30');
SELECT * FROM pf_check('f8_asc_eq_nan', 'SELECT id, f8, f4 FROM pf WHERE f8 = ''NaN''::float8 ORDER BY f8 ASC, id ASC LIMIT 30');
SELECT * FROM pf_check('f8_asc_lt_nan', 'SELECT id, f8, f4 FROM pf WHERE f8 < ''NaN''::float8 ORDER BY f8 ASC, id ASC LIMIT 30');

-- float4 DESC predicates (same-type and cross-type float4/float8)
SELECT * FROM pf_check('f4_desc_ge', 'SELECT id, f4, f8 FROM pf WHERE f4 >= 8.0::float4 ORDER BY f4 DESC, id DESC LIMIT 20');
SELECT * FROM pf_check('f4_desc_ge_f8', 'SELECT id, f4, f8 FROM pf WHERE f4 >= 8.0::float8 ORDER BY f4 DESC, id DESC LIMIT 20');
SELECT * FROM pf_check('f8_desc_ge_f4', 'SELECT id, f8, f4 FROM pf WHERE f8 >= 8.0::float4 ORDER BY f8 DESC, id DESC LIMIT 20');
SELECT * FROM pf_check('f4_desc_eq_neg_zero', 'SELECT id, f4, f8 FROM pf WHERE f4 = -0.0::float4 ORDER BY f4 DESC, id DESC LIMIT 40');
SELECT * FROM pf_check('f4_desc_eq_nan', 'SELECT id, f4, f8 FROM pf WHERE f4 = ''NaN''::float4 ORDER BY f4 DESC, id DESC LIMIT 25');
SELECT * FROM pf_check('f4_desc_between', 'SELECT id, f4, f8 FROM pf WHERE f4 BETWEEN -1.5::float4 AND 1.5::float4 ORDER BY f4 DESC, id DESC LIMIT 25');

-- unsupported qual_key() type (bpchar) routes to residual rather than refusing the projection
SELECT * FROM pf_check('bpchar_residual', 'SELECT id, f8, tag FROM pf WHERE f8 >= 8.0 AND tag >= ''m''::char(4) ORDER BY f8 DESC, id DESC LIMIT 10');

DROP FUNCTION pf_check(text, text);
DROP TABLE pf;
