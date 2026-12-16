#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

done_testing
node_init dwb 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=128'
statement_timeout = '60s'"
node_start dwb || bail "start failed"

sql dwb <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;

CREATE TABLE dim_entities (entity_id int PRIMARY KEY, kind text);
CREATE TABLE dim_mappings (id int PRIMARY KEY, kind text, raw_key text, label text, note text);
CREATE INDEX entities_j ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX mappings_j ON dim_mappings USING sift_col (id, kind, raw_key) WITH (track_changes = 'id');
CREATE INDEX mappings_key ON dim_mappings (kind, raw_key);

INSERT INTO dim_entities VALUES (1, 'a'), (2, 'b');
INSERT INTO dim_mappings VALUES (1, 'a', 'k1', 'alpha', 'n1'), (2, 'b', 'k2', 'beta', 'n2');

CREATE TABLE facts (id int PRIMARY KEY, entity_id int, body jsonb);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, body)
	WITH (key_order = 'id', paths = 'body.items[]{key astext, val float8}', preagg = 'off', track_changes = 'id');
INSERT INTO facts
SELECT i, 1 + (i % 2),
	CASE WHEN i % 2 = 0 THEN '{"items":[{"key":"k1","val":2}]}'::jsonb
	     ELSE '{"items":[{"key":"k2","val":3}]}'::jsonb END
FROM generate_series(1, 512) i;
VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts;

CREATE INDEX facts_lk ON facts USING sift_preagg (entity_id)
	WITH (unnest = 'body.items', dims = 'label', measures = 'count(val), sum(val)',
	      granularity = 'granule', refresh = 'manual',
	      list_lookup = 'entity_id -> dim_entities(entity_id, kind) | dim_mappings(kind, raw_key=key) -> (label)');
SQL

# 1. Covered insert skips SnapshotAny heap fetch; unchanged/non-key updates skip redundant map hashes.
out=$(sql dwb <<'SQL'
CREATE FUNCTION pg_temp.jl_stats(int, bool) RETURNS bigint
	AS '$libdir/pg_sift', 'sift_test_journal_lookup_stats' LANGUAGE C STRICT;

SELECT pg_temp.jl_stats(0, true) >= 0;
INSERT INTO dim_mappings SELECT 100 + g, 'a', 'k' || (100 + g), 'lbl' || g, 'init'
FROM generate_series(1, 20) g;
SELECT pg_temp.jl_stats(0, false) AS ins_fetches, pg_temp.jl_stats(1, true) AS ins_hashes;

UPDATE dim_mappings SET note = note WHERE id BETWEEN 101 AND 120;
SELECT pg_temp.jl_stats(1, true) AS noop_hashes;

UPDATE dim_mappings SET note = 'changed' WHERE id BETWEEN 101 AND 120;
SELECT pg_temp.jl_stats(1, true) AS nonkey_hashes;

UPDATE dim_mappings SET raw_key = 'k2_' || id WHERE id BETWEEN 101 AND 110;
SELECT pg_temp.jl_stats(1, true) AS key_hashes;
SQL
) || bail "lookup stats failed"

ins_line=$(sed -n '2p' <<<"$out")
IFS='|' read -r ins_fetches ins_hashes <<<"$ins_line"
noop_hashes=$(sed -n '3p' <<<"$out")
nonkey_hashes=$(sed -n '4p' <<<"$out")
key_hashes=$(sed -n '5p' <<<"$out")
diag "lookup stats: ins_fetches=$ins_fetches ins_hashes=$ins_hashes noop=$noop_hashes nonkey=$nonkey_hashes key=$key_hashes"

check "covered lookup insert skips SnapshotAny heap fetches" test "$ins_fetches" -eq 0
check "covered lookup insert hashes each inserted row once" test "$ins_hashes" -eq 20
check "no-op lookup update skips all mapping hashes" test "$noop_hashes" -eq 0
check "non-key lookup update hashes once per row instead of twice" test "$nonkey_hashes" -eq 20
check "key lookup update hashes before, after, and new index tuple" test "$key_hashes" -eq 30

# 2. Dependent OID cache hits across writes and invalidates on CREATE/DROP INDEX.
out=$(sql dwb <<'SQL'
SET sift.async_maintenance = on;
CREATE FUNCTION pg_temp.dep_stats(bool) RETURNS text
	AS '$libdir/pg_sift', 'sift_test_derived_deps_stats' LANGUAGE C STRICT;

CREATE TABLE base_t (id int PRIMARY KEY, grp int, val int);
CREATE INDEX base_col ON base_t USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off');
INSERT INTO base_t SELECT i, i % 4, i % 11 FROM generate_series(1, 256) i;
CREATE INDEX base_pa1 ON base_t USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual');

SELECT pg_temp.dep_stats(true) IS NOT NULL;
INSERT INTO base_t VALUES (1001, 1, 5);
INSERT INTO base_t VALUES (1002, 2, 6);
INSERT INTO base_t VALUES (1003, 3, 7);
INSERT INTO base_t VALUES (1004, 0, 8);
SELECT pg_temp.dep_stats(true);

CREATE INDEX base_pa2 ON base_t USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual');
INSERT INTO base_t VALUES (1005, 1, 9);
INSERT INTO base_t VALUES (1006, 2, 10);
SELECT pg_temp.dep_stats(true);

DROP INDEX base_pa2;
INSERT INTO base_t VALUES (1007, 3, 11);
INSERT INTO base_t VALUES (1008, 0, 12);
SELECT pg_temp.dep_stats(true);
SQL
) || bail "dep cache test failed"

IFS='|' read -r scans1 hits1 <<<"$(sed -n '2p' <<<"$out")"
IFS='|' read -r scans2 hits2 <<<"$(sed -n '3p' <<<"$out")"
IFS='|' read -r scans3 hits3 <<<"$(sed -n '4p' <<<"$out")"
diag "dep cache: steady=($scans1/$hits1) after_create=($scans2/$hits2) after_drop=($scans3/$hits3)"

check "dependent OID cache scans once and hits on subsequent writes" test "$scans1" -eq 1 -a "$hits1" -ge 3
check "dependent OID cache invalidates on CREATE INDEX and caches again" test "$scans2" -eq 1 -a "$hits2" -ge 1
check "dependent OID cache invalidates on DROP INDEX and caches again" test "$scans3" -eq 1 -a "$hits3" -ge 1

# 3. Journal free-space hints avoid re-probing known-full slots during multi-slot spills.
out=$(sql dwb <<'SQL'
CREATE FUNCTION pg_temp.jrnl_probes(bool) RETURNS bigint
	AS '$libdir/pg_sift', 'sift_test_journal_slot_probes' LANGUAGE C STRICT;

INSERT INTO dim_mappings SELECT 1000 + g, 'a', 'fill_' || g, 'f' || g, 'x'
FROM generate_series(1, 700) g;
SELECT pg_temp.jrnl_probes(true) >= 0;

UPDATE dim_mappings SET note = 'u1' WHERE id BETWEEN 1001 AND 1350;
SELECT pg_temp.jrnl_probes(true) AS spill_probes;
SQL
) || bail "journal probe test failed"
spill_probes=$(sed -n '2p' <<<"$out")
diag "journal spill probes=$spill_probes"
check "journal free-space hint keeps multi-slot spill probes bounded" test "$spill_probes" -gt 0 -a "$spill_probes" -le 12

# 4. Exact EXCEPT ALL parity and sift.check() after lookup updates and base writes.
out=$(sql dwb <<'SQL'
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

UPDATE dim_mappings SET label = 'alpha_v2' WHERE id = 1;
INSERT INTO facts VALUES (600, 1, '{"items":[{"key":"k1","val":10}]}');
SELECT busy FROM sift.maintain('facts_lk');
SELECT busy FROM sift.maintain('base_pa1');

CREATE TEMP TABLE _lk_sift AS
SELECT m.label, count(*), sum((it->>'val')::float8)
FROM facts f
JOIN dim_entities e USING (entity_id)
CROSS JOIN LATERAL jsonb_array_elements(f.body->'items') it
JOIN dim_mappings m ON m.kind = e.kind AND m.raw_key = it->>'key'
GROUP BY m.label;

SET sift.enable_agg = off;
CREATE TEMP TABLE _lk_native AS
SELECT m.label, count(*), sum((it->>'val')::float8)
FROM facts f
JOIN dim_entities e USING (entity_id)
CROSS JOIN LATERAL jsonb_array_elements(f.body->'items') it
JOIN dim_mappings m ON m.kind = e.kind AND m.raw_key = it->>'key'
GROUP BY m.label;
RESET sift.enable_agg;

CREATE TEMP TABLE _pa_sift AS SELECT grp, count(*), sum(val) FROM base_t GROUP BY grp;
SET sift.enable_agg = off;
CREATE TEMP TABLE _pa_native AS SELECT grp, count(*), sum(val) FROM base_t GROUP BY grp;
RESET sift.enable_agg;

SELECT
	NOT EXISTS ((TABLE _lk_sift EXCEPT ALL TABLE _lk_native) UNION ALL (TABLE _lk_native EXCEPT ALL TABLE _lk_sift))
	AND NOT EXISTS ((TABLE _pa_sift EXCEPT ALL TABLE _pa_native) UNION ALL (TABLE _pa_native EXCEPT ALL TABLE _pa_sift))
	AND NOT EXISTS (SELECT FROM sift.check('facts_lk'))
	AND NOT EXISTS (SELECT FROM sift.check('base_pa1'))
	AND NOT EXISTS (SELECT FROM sift.check('mappings_j'));
SQL
) || bail "parity check failed"
check "lookup and derived preagg maintain exact EXCEPT ALL parity and pass sift.check" test "$(tail -n 1 <<<"$out")" = t
