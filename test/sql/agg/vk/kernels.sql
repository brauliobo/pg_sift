-- The kernel of the device for a filter: comparisons of columns with constants, up to eight, get one made for their shape, which is many times faster than the general one. No device is needed.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
CREATE TEMP TABLE comparisons AS
SELECT row_number() OVER () AS n, format(CASE WHEN flipped THEN '(%1$s %3$s %2$s)' ELSE '(%1$s %2$s %3$s)' END, op, col, const) AS prog
FROM (VALUES ('i', '5i8'), ('i', '4611686018427387904i8'), ('k', '-7i4'), ('k', '7i8'), ('t', '3150000000000000i8'), ('dt', '-36524i4'), ('n', '1050n2'), ('x', '1.5f8'), ('x', '3i4')) c(col, const),
	unnest('{eq,ne,lt,le,gt,ge}'::text[]) op, unnest('{f,t}'::bool[]) flipped;
SELECT sift._test_gpu_kernel(prog) AS kernel, count(*) FROM comparisons GROUP BY 1 ORDER BY 1;
-- each comparison with others, as a chain and as a tree
SELECT shape, sift._test_gpu_kernel(format(shape, a.prog, b.prog, c.prog, d.prog)) AS kernel, count(*)
FROM unnest(ARRAY['(and %s %s)', '(and (and %s %s) %s)', '(and %s (and %s %s))', '(and (and %s %s) (and %s %s))', '(and (and (and %s %s) %s) %s)', '(and (and (and %1$s %2$s) (and %3$s %4$s)) (and (and %1$s %2$s) (and %3$s %4$s)))', '(and (gt j 1i8) (and (and (and %1$s %2$s) (and %3$s %4$s)) (and (and %1$s %2$s) (and %3$s %4$s))))']) shape,
	comparisons a JOIN comparisons b ON b.n = a.n * 7 % 108 + 1 JOIN comparisons c ON c.n = a.n * 31 % 108 + 1 JOIN comparisons d ON d.n = a.n * 53 % 108 + 1
GROUP BY 1, 2 ORDER BY 1, 2;
SELECT prog, sift._test_gpu_kernel(prog) AS kernel
FROM unnest(ARRAY['(or (gt i 5i8) (lt j 7i8))', '(not (gt i 5i8))', '(gt (add i j) 100i8)', '(lt i j)', '(gt n 10n0)', '(isnull i)', '(gt w 1N3)']) prog;
DROP TABLE comparisons;
DROP EXTENSION pg_sift_test, pg_sift;
