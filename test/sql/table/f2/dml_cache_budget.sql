-- sift_table: UPDATE and DELETE of a wide table (a high-cardinality text, a long text and a jsonb column) when sift.backend_cache_kb is far below what one granule decodes to.
-- The cache keeps the frame it just built for the statement that asked for it, so the statements read the rows as they are, change them all and leave a directory that sift.check
-- accepts, at 4MB and at 512kB. A fresh session for each step: nothing is cached from the build. Run on a build where new tables take Format 2.0.
CREATE EXTENSION IF NOT EXISTS pg_sift CASCADE;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE wide USING sift_table AS
SELECT g::bigint AS id, (g % 8)::int AS k_lo,
	'k' || ((g::bigint * 2654435761) & 1048575) || '_' || repeat('abcdefgh', 7) AS txt,
	repeat('seg=' || lpad((g % 16)::text, 2, '0') || '|grp=' || lpad((g % 128)::text, 3, '0') || '|pad=0123456789abcdef|', 8) AS payload,
	jsonb_build_object('k', g % 64, 'tag', 't' || (g % 32), 'msg', repeat('json_payload_', 8) || (g % 1024)) AS doc
-- 24576 rows (3 full 8192-row granules, ~16 MB decoded): exceeds the 4MB and 512kB cache budgets so every statement evicts frames and granules mid-DML
FROM generate_series(1, 24576) g;

CREATE FUNCTION wide_state() RETURNS TABLE (rows bigint, appended bigint, doc_kept bigint, bad bigint) LANGUAGE sql AS $$
	SELECT count(*), count(*) FILTER (WHERE right(payload, 1) = 'u'), count(*) FILTER (WHERE (doc->>'k')::int = id % 64),
		(SELECT count(*) FROM sift.check('wide'::regclass))
	FROM wide
$$;

\c -
SET sift.backend_cache_kb = '4MB';
UPDATE wide SET payload = payload || 'u';
SELECT * FROM wide_state();

\c -
SET sift.backend_cache_kb = '512kB';
UPDATE wide SET payload = payload || 'u', doc = jsonb_set(doc, '{k}', to_jsonb((id % 64)::int));
SELECT * FROM wide_state();
SELECT count(*) AS twice FROM wide WHERE right(payload, 2) = 'uu';

\c -
SET sift.backend_cache_kb = '512kB';
DELETE FROM wide WHERE k_lo < 4;
SELECT count(*) AS left_rows, count(*) FILTER (WHERE k_lo >= 4) AS kept, (SELECT count(*) FROM sift.check('wide'::regclass)) AS bad FROM wide;

DROP FUNCTION wide_state();
DROP TABLE wide;
DROP EXTENSION pg_sift;
