#!/usr/bin/env bash
# Async maintenance refreshing a derived preaggregate whose prior payload has no
# local dictionary for a local-dict leaf (e.g., all-NULL or filtered-out text
# dimension) or receives a new value via column-delta must rebuild the local
# dictionary cleanly instead of dereferencing a NULL dictionary pointer or
# dropping stored coverage.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then
	echo '1..0 # SKIP requires Format 2'
	exit 0
fi

plan 10
node_init pld 0 "autovacuum = off
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.derived_refresh_delay = '0ms'
sift.max_maint_workers = 2
sift.max_derived_workers = 1
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
jit = off"
node_start pld || bail "start server"

sql pld <<'SQL' >/dev/null || bail "create fixture"
CREATE EXTENSION pg_sift;

CREATE TABLE items (
	id int PRIMARY KEY,
	tag text,
	tag_part text,
	code text,
	active bool NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO items
SELECT
	i,
	NULL::text,
	NULL::text,
	'k' || ((i % 96) * 3 + (i / 96) % 3) % 250,
	false,
	i
FROM generate_series(1, 4096) i;

VACUUM (FREEZE, ANALYZE) items;

CREATE INDEX items_base ON items USING sift_col (id, tag, tag_part, code, active, val)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'id');

CREATE INDEX items_by_tag_gran ON items USING sift_preagg (tag) INCLUDE (val)
	WITH (base = 'items_base', granularity = 'granule', refresh = 'async',
		  measures = 'count(*), sum(val)');

CREATE INDEX items_by_tag_part ON items USING sift_preagg (tag_part) INCLUDE (val)
	WITH (base = 'items_base', granularity = 'part', refresh = 'async',
		  measures = 'count(*), sum(val), min(val)');

CREATE INDEX items_by_code_gran ON items USING sift_preagg (code) INCLUDE (val)
	WITH (base = 'items_base', granularity = 'granule', refresh = 'async',
		  measures = 'count(*), sum(val)');

CREATE INDEX items_active_tag ON items USING sift_preagg (tag) INCLUDE (val)
	WITH (base = 'items_base', granularity = 'granule', refresh = 'async',
		  measures = 'count(*), sum(val)')
	WHERE active;

CREATE FUNCTION public.preagg_parity(q text, expected_idx text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
	plan_json jsonb;
	cov jsonb;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.agg_force = on;
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO plan_json;
	cov := plan_json->0->'Plan'->'Sift'->'Derived Coverage';
	IF cov IS NULL THEN
		cov := plan_json->0->'Plan'->'Plans'->0->'Sift'->'Derived Coverage';
	END IF;
	IF cov IS NULL
	   OR cov->>'Actual Source' IS DISTINCT FROM expected_idx
	   OR coalesce((cov->>'Direct Granules')::int, 0) <= 0
	   OR cov->>'Fallback Reason' IS NOT NULL THEN
		RAISE WARNING 'coverage mismatch for %: %', expected_idx, cov;
		RETURN false;
	END IF;
	EXECUTE 'CREATE TEMP TABLE pg_temp.sift_out ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_bitmapscan = off;
	EXECUTE 'CREATE TEMP TABLE pg_temp.heap_out ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM pg_temp.sift_out EXCEPT ALL SELECT * FROM pg_temp.heap_out)
		UNION ALL
		(SELECT * FROM pg_temp.heap_out EXCEPT ALL SELECT * FROM pg_temp.sift_out)
	) d;
	DROP TABLE pg_temp.sift_out, pg_temp.heap_out;
	RETURN diff_cnt = 0;
END $$;
SQL

# Apply col-delta updates introducing non-NULL values into previously empty
# local dictionaries and brand-new values into a prefix-coded text local
# dictionary, then publish a base DV change via VACUUM so async maintenance
# wakes and refreshes every derived preaggregate in the background worker.
sql pld <<'SQL' >/dev/null || bail "apply updates and vacuum"
UPDATE items SET tag = 'alpha', tag_part = 'p_alpha', active = true WHERE id = 1;
UPDATE items SET tag = 'beta', tag_part = 'p_beta', active = true WHERE id = 200;
UPDATE items SET code = 'k9999' WHERE id = 1;
UPDATE items SET code = 'k8888' WHERE id = 300;
DELETE FROM items WHERE id = 4096;
VACUUM items;
SQL

all_clean() {
	local rc
	rc=$(sql pld "SELECT count(*) FROM sift.status()
		WHERE relation IN (
			'items_by_tag_gran'::regclass,
			'items_by_tag_part'::regclass,
			'items_by_code_gran'::regclass,
			'items_active_tag'::regclass
		) AND dirty_granules = 0" 2>/dev/null) || return 1
	[[ $rc == 4 ]]
}

check "async maintenance refreshes all preagg indexes without crashing" wait_for all_clean 15
check "no backend or worker crashed" bash -c "! grep -qE 'terminated by signal|segmentation fault|TRAP:' '$(dir pld)/postgres.log'"

for idx in items_by_tag_gran items_by_tag_part items_by_code_gran items_active_tag; do
	check "sift.check clean on $idx" test "$(sql pld "SELECT count(*) FROM sift.check('$idx', true)")" = 0
done

check "parity and stored coverage on items_by_tag_gran" \
	test "$(sql pld "SELECT public.preagg_parity('SELECT tag, count(*), sum(val) FROM items GROUP BY tag', 'items_by_tag_gran')")" = t
check "parity and stored coverage on items_by_tag_part" \
	test "$(sql pld "SELECT public.preagg_parity('SELECT tag_part, count(*), sum(val), min(val) FROM items GROUP BY tag_part', 'items_by_tag_part')")" = t
check "parity and stored coverage on items_by_code_gran" \
	test "$(sql pld "SELECT public.preagg_parity('SELECT code, count(*), sum(val) FROM items GROUP BY code', 'items_by_code_gran')")" = t
check "parity and stored coverage on items_active_tag" \
	test "$(sql pld "SELECT public.preagg_parity('SELECT tag, count(*), sum(val) FROM items WHERE active GROUP BY tag', 'items_active_tag')")" = t

finish
