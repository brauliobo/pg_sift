#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then
	echo '1..0 # SKIP requires Format 2'
	exit 0
fi

plan 6
node_init ref 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
statement_timeout = '15s'"
node_start ref || bail "start server"

sql ref <<'SQL' >/dev/null || bail "create fixture"
CREATE EXTENSION pg_sift;
CREATE TABLE facts (id int, grp int, sub int, active bool, amount int);
INSERT INTO facts SELECT i, i % 16, i % 64, (i % 2 = 0), i % 100 FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_col ON facts USING sift_col (id, grp, sub, active, amount)
	WITH (key_order = 'id', preagg = 'off');

CREATE INDEX facts_pa_win ON facts USING sift_preagg (grp) INCLUDE (amount)
	WITH (granularity = 'part');
CREATE INDEX facts_pa_wide ON facts USING sift_preagg (grp, sub) INCLUDE (amount)
	WITH (granularity = 'granule');
CREATE INDEX facts_pa_part ON facts USING sift_preagg (grp) INCLUDE (amount)
	WHERE active = true;
CREATE INDEX facts_pa_shape ON facts USING sift_preagg (sub) INCLUDE (amount)
	WITH (granularity = 'part');
CREATE INDEX facts_pa_unlinked ON facts USING sift_preagg (grp) INCLUDE (amount)
	WITH (populate = 'async');
SQL

# Use a small PL/pgSQL helper to capture EXPLAIN (SIFT, FORMAT JSON) and EXPLAIN (SIFT)
out=$(sql ref <<'SQL'
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION pg_temp.explain_sift_json(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j text;
BEGIN
	EXECUTE 'EXPLAIN (SIFT, FORMAT JSON) ' || q INTO j;
	RETURN j::jsonb -> 0;
END $$;
CREATE FUNCTION pg_temp.explain_sift_text(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; res text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (SIFT, COSTS OFF) ' || q LOOP
		res := res || l || E'\n';
	END LOOP;
	RETURN res;
END $$;

WITH d AS (
	SELECT pg_temp.explain_sift_json('SELECT grp, sum(amount) FROM facts GROUP BY grp') AS doc
),
refs AS (
	SELECT r ->> 'Candidate Index' AS idx,
	       r ->> 'Access Method' AS am,
	       r ->> 'Slug' AS slug,
	       (r ->> 'Candidate OID')::oid AS coid,
	       r ? 'Cube' AS has_cube,
	       r ? 'Coverage' AS has_cov,
	       r ? 'Scan Cost' AS has_cost
	FROM d, jsonb_array_elements(d.doc -> 'Sift Refusals') r
)
SELECT
	(SELECT doc -> 'Plan' ->> 'Derived Index' FROM d) AS winner,
	(SELECT count(*) FROM refs WHERE idx IN ('facts_pa_wide', 'facts_pa_part', 'facts_pa_shape', 'facts_pa_unlinked')) AS distinct_losers,
	(SELECT count(*) FROM refs WHERE idx = 'facts_pa_win') AS winner_refused,
	(SELECT string_agg(idx || ':' || slug || ':' || am, ',' ORDER BY idx) FROM refs WHERE idx LIKE 'facts_pa_%') AS summary,
	(SELECT bool_and(coid <> 0) FROM refs WHERE idx LIKE 'facts_pa_%') AS oids_present,
	(SELECT bool_and(has_cube AND has_cov AND has_cost) FROM refs WHERE idx = 'facts_pa_wide') AS priced_meta;
SQL
) || bail "run explain sift json"

check "winning preagg is selected as Derived Index" bash -c '[[ $1 == facts_pa_win\|* ]]' _ "$out"
check "all 4 competing losing preaggs are reported distinctly (no collapse)" bash -c 'IFS="|" read -r w n wr s o pm <<<"$1"; [[ $n == 4 && $wr == 0 ]]' _ "$out"
check "each competing preagg has its exact refusal slug and access method" bash -c 'IFS="|" read -r w n wr s o pm <<<"$1"; [[ $s == "facts_pa_part:predicate:sift_preagg,facts_pa_shape:derived_shape:sift_preagg,facts_pa_unlinked:unlinked:sift_preagg,facts_pa_wide:cost:sift_preagg" ]]' _ "$out"
check "every competing refusal carries a valid candidate OID" bash -c 'IFS="|" read -r w n wr s o pm <<<"$1"; [[ $o == t ]]' _ "$out"
check "priced competing preagg carries cube, coverage, and scan cost" bash -c 'IFS="|" read -r w n wr s o pm <<<"$1"; [[ $pm == t ]]' _ "$out"

txt=$(sql ref <<'SQL'
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION pg_temp.explain_sift_text(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; res text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (SIFT, COSTS OFF) ' || q LOOP
		res := res || l || E'\n';
	END LOOP;
	RETURN res;
END $$;
SELECT pg_temp.explain_sift_text('SELECT grp, sum(amount) FROM facts GROUP BY grp');
SQL
) || bail "run explain sift text"
check "EXPLAIN (SIFT) text lists distinct competing preagg candidates" bash -c '
	[[ $1 == *"facts_pa_wide"*"[cost]"* ]] &&
	[[ $1 == *"facts_pa_part"*"[predicate]"* ]] &&
	[[ $1 == *"facts_pa_shape"*"[derived_shape]"* ]] &&
	[[ $1 == *"facts_pa_unlinked"*"[unlinked]"* ]]
' _ "$txt"

node_stop ref
