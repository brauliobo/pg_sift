-- Boundary tests for sift.suggest_paths / sift_col_suggest_spec:
--   1. Deeply nested JSONB at depth limit (16 steps: doc.k1..k15) produces a valid spec accepted by CREATE INDEX.
--   2. Deeply nested JSONB over depth limit (17+ steps and 500+ levels deep) never crashes (no SIGSEGV) and omits over-deep paths so CREATE INDEX succeeds.
--   3. Empty keys ("") are skipped and spec length is bounded <= 65536 bytes (SIFT_SHRED_MAX_SPEC_BYTES) so CREATE INDEX always accepts the suggestion.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION nest_obj(depth int, val jsonb) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb := val; i int;
BEGIN
	FOR i IN REVERSE depth..1 LOOP
		j := jsonb_build_object('k' || i, j);
	END LOOP;
	RETURN j;
END $$;

-- 1. at_limit: doc (1) + 15 keys (k1..k15) = 16 steps (SIFT_SHRED_MAX_STEPS) -> valid spec accepted by CREATE INDEX
CREATE TABLE sg_at (id int, doc jsonb);
INSERT INTO sg_at SELECT i, nest_obj(15, to_jsonb(i % 10)) FROM generate_series(1, 20) i;
SELECT sift.suggest_paths('sg_at', 'doc') AS at_limit_spec \gset
SELECT :'at_limit_spec' IS NOT NULL AS has_at_limit, length(:'at_limit_spec') <= 65536 AS within_bytes;
SELECT format('CREATE INDEX sg_at_col ON sg_at USING sift_col (id, doc) WITH (paths = %L)', :'at_limit_spec') AS ddl \gset
:ddl;
SELECT sift.col_verify('sg_at_col', true);

-- 2a. over_limit (16 nested keys = 17 steps + shallow key): over-deep path omitted, shallow key kept and accepted
CREATE TABLE sg_over (id int, doc jsonb);
INSERT INTO sg_over SELECT i, nest_obj(16, to_jsonb(i)) || jsonb_build_object('ok', i % 5) FROM generate_series(1, 20) i;
SELECT sift.suggest_paths('sg_over', 'doc') AS over_spec;
SELECT format('CREATE INDEX sg_over_col ON sg_over USING sift_col (id, doc) WITH (paths = %L)', sift.suggest_paths('sg_over', 'doc')) AS ddl \gset
:ddl;
SELECT sift.col_verify('sg_over_col', true);

-- 2b. Extreme nesting (500 levels deep + shallow key): no stack overflow / SIGSEGV, returns valid spec accepted by CREATE INDEX
CREATE TABLE sg_deep (id int, doc jsonb);
INSERT INTO sg_deep SELECT i, nest_obj(500, to_jsonb(i)) || jsonb_build_object('ok', i) FROM generate_series(1, 5) i;
SELECT sift.suggest_paths('sg_deep', 'doc') AS deep_spec;
SELECT format('CREATE INDEX sg_deep_col ON sg_deep USING sift_col (id, doc) WITH (paths = %L)', sift.suggest_paths('sg_deep', 'doc')) AS ddl \gset
:ddl;
SELECT sift.col_verify('sg_deep_col', true);

-- 2c. Only >16-step paths (and arrays at step 15/16): returns NULL or <=16-step spec, never crashes
CREATE TABLE sg_only_deep (id int, doc jsonb);
INSERT INTO sg_only_deep VALUES (1, nest_obj(200, '42'::jsonb)), (2, nest_obj(15, '[1, 2]'::jsonb));
SELECT sift.suggest_paths('sg_only_deep', 'doc') IS NULL AS deep_only_null;

-- 3a. Empty keys ("") are skipped cleanly
CREATE TABLE sg_empty_key (id int, doc jsonb);
INSERT INTO sg_empty_key VALUES (1, '{"": 1, "ok": 2}'), (2, '{"": 3, "ok": 4}');
SELECT sift.suggest_paths('sg_empty_key', 'doc') AS no_empty_key;
SELECT format('CREATE INDEX sg_ek_col ON sg_empty_key USING sift_col (id, doc) WITH (paths = %L)', sift.suggest_paths('sg_empty_key', 'doc')) AS ddl \gset
:ddl;
SELECT sift.col_verify('sg_ek_col', true);

-- 3b. Oversized spec byte cap (30 deep 12-level paths with 240-byte keys -> ~86 KB uncapped, only 30 cols):
--     suggested spec <= 65536 bytes and accepted by CREATE INDEX on both Format 1 and Format 2
CREATE TABLE sg_wide (id int, doc jsonb);
INSERT INTO sg_wide
SELECT i, (
	SELECT jsonb_object_agg(
		repeat('k', 230) || '_' || g,
		(
			SELECT jsonb_build_object(repeat('a', 230),
				   jsonb_build_object(repeat('b', 230),
				   jsonb_build_object(repeat('c', 230),
				   jsonb_build_object(repeat('d', 230),
				   jsonb_build_object(repeat('e', 230),
				   jsonb_build_object(repeat('f', 230),
				   jsonb_build_object(repeat('h', 230),
				   jsonb_build_object(repeat('j', 230),
				   jsonb_build_object(repeat('m', 230),
				   jsonb_build_object(repeat('n', 230),
				   jsonb_build_object(repeat('p', 230), i + g)))))))))))
		)
	)
	FROM generate_series(1, 30) g
)
FROM generate_series(1, 3) i;
SELECT length(sift.suggest_paths('sg_wide', 'doc')) AS sg_wide_len \gset
SELECT :sg_wide_len > 60000 AS spec_near_cap, :sg_wide_len <= 65536 AS spec_bytes_capped;
SELECT format('CREATE INDEX sg_wide_col ON sg_wide USING sift_col (id, doc) WITH (paths = %L)', sift.suggest_paths('sg_wide', 'doc')) AS ddl \gset
:ddl;
SELECT sift.col_verify('sg_wide_col', true);

DROP TABLE sg_at, sg_over, sg_deep, sg_only_deep, sg_empty_key, sg_wide;
DROP FUNCTION nest_obj(int, jsonb);
DROP EXTENSION pg_sift;
