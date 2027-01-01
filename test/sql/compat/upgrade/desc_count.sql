-- A result descriptor with more columns than the library writes is refused before any column type is read.
-- The scratch array of the check holds 55 types; 60 columns used to write past it.
CREATE EXTENSION pg_sift;
CREATE FUNCTION pg_temp.cache_stats_wide(scope text DEFAULT 'all',
	OUT c01 int8, OUT c02 int8, OUT c03 int8, OUT c04 int8, OUT c05 int8, OUT c06 int8, OUT c07 int8, OUT c08 int8,
	OUT c09 int8, OUT c10 int8, OUT c11 int8, OUT c12 int8, OUT c13 int8, OUT c14 int8, OUT c15 int8, OUT c16 int8,
	OUT c17 int8, OUT c18 int8, OUT c19 int8, OUT c20 int8, OUT c21 int8, OUT c22 int8, OUT c23 int8, OUT c24 int8,
	OUT c25 int8, OUT c26 int8, OUT c27 int8, OUT c28 int8, OUT c29 int8, OUT c30 int8, OUT c31 int8, OUT c32 int8,
	OUT c33 int8, OUT c34 int8, OUT c35 int8, OUT c36 int8, OUT c37 int8, OUT c38 int8, OUT c39 int8, OUT c40 int8,
	OUT c41 int8, OUT c42 int8, OUT c43 int8, OUT c44 int8, OUT c45 int8, OUT c46 int8, OUT c47 int8, OUT c48 int8,
	OUT c49 int8, OUT c50 int8, OUT c51 int8, OUT c52 int8, OUT c53 int8, OUT c54 int8, OUT c55 int8, OUT c56 int8,
	OUT c57 int8, OUT c58 int8, OUT c59 int8, OUT c60 int8)
	RETURNS SETOF record AS 'pg_sift', 'sift_cache_stats' LANGUAGE C STRICT VOLATILE;
SELECT * FROM pg_temp.cache_stats_wide();
DROP EXTENSION pg_sift CASCADE;
