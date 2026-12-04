-- The recheck walk of a row (col/shred/recheck.c): a jsonb number cast to an integer leaf rounds half away from zero (3.5 is 4, -2.5 is -3, 1e2 is 100), a value past the type is the
-- error of the cast, and a value of another type is the error a cast of it raises; read as text through the input function, a fraction is the error of int4in
CREATE EXTENSION pg_sift_test CASCADE;

SELECT d, r.* FROM unnest(ARRAY['{"v": 7}', '{"v": 3.5}', '{"v": 2.5}', '{"v": -2.5}', '{"v": 1e2}', '{"v": 3.0}', '{"v": 2147483648}', '{"v": 99999999999999999999}',
	'{"v": "7"}', '{"v": true}', '{"v": [1]}']::jsonb[]) d, sift._test_shred_recheck(d, 'v int4', 'cast') r;
SELECT d, r.* FROM unnest(ARRAY['{"v": 9223372036854775807}', '{"v": 9223372036854775808}', '{"v": -0.5}']::jsonb[]) d, sift._test_shred_recheck(d, 'v int8', 'cast') r;
SELECT d, r.* FROM unnest(ARRAY['{"v": 7}', '{"v": 3.5}', '{"v": "12"}', '{"v": "x"}', '{"v": 2147483648}']::jsonb[]) d, sift._test_shred_recheck(d, 'v int4', 'text') r;
-- a value of another type answers as the server's own cast does: a JSON null casts to NULL from PostgreSQL 18 and raises before
CREATE FUNCTION cast_err(d jsonb) RETURNS text LANGUAGE plpgsql AS $$ BEGIN PERFORM (d->'v')::int4; RETURN NULL; EXCEPTION WHEN OTHERS THEN RETURN SQLERRM; END $$;
SELECT d, r.err IS NOT DISTINCT FROM cast_err(d) AS same_err, (r.state = 'null') = (cast_err(d) IS NULL) AS null_as_cast
FROM unnest(ARRAY['{"v": "7"}', '{"v": true}', '{"v": [1]}', '{"v": null}']::jsonb[]) d, sift._test_shred_recheck(d, 'v int4', 'cast') r;
DROP FUNCTION cast_err;
-- the same casts by SQL
SELECT d, (d->'v')::int4 FROM unnest(ARRAY['{"v": 7}', '{"v": 3.5}', '{"v": 2.5}', '{"v": -2.5}', '{"v": 1e2}', '{"v": 3.0}']::jsonb[]) d;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
