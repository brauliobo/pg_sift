#!/usr/bin/env bash
# Intra-Format 2.4 Compatibility Feature Cap (sift.format_24_compat):
#   1. Under sift.format_24_compat = 'base' (with format_write_ceiling = '2.4'),
#      scalar, conditional, and map sift_preagg indexes use Format 2.4 base bits
#      (37..47, 49, 50) while suppressing post-base bits (48, 51, >= 52).
#   2. Dirty conditional SUM(...) FILTER (...) queries before sift.maintain()
#      scan dirty granules while keeping unaffected stored granules and exact
#      heap parity (zero EXCEPT ALL diff).
#   3. DML + VACUUM + sift.maintain() + FSM partial drain under 'base' preserve
#      full stored coverage (not degraded to 0 stored / N scanned), preserve
#      filenodes (no hidden REINDEX), and keep bits 48 & 51 unset.
#   4. Reloading sift.format_24_compat = 'latest' populates bits 48 & 51 on
#      subsequent maintenance/drains while reading mixed parts seamlessly.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 18
p=f24pin_p

node_init "$p" 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.backend_cache_kb = 0
sift.format_write_ceiling = '2.4'
sift.format_24_compat = 'base'
sift.test_create_format1 = off"
node_start "$p" || bail "start primary"

check "cluster starts with format_write_ceiling=2.4 and format_24_compat=base" \
	test "$(sql "$p" "SELECT current_setting('sift.format_write_ceiling') || '|' || current_setting('sift.format_24_compat')")" = "2.4|base"

sql "$p" <<'SQL' >/dev/null || bail "setup"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pageinspect;

CREATE FUNCTION public.meta_caps(regclass, OUT major int, OUT minor int, OUT compat int8, OUT ro_compat int8)
RETURNS record AS '$libdir/pg_sift', 'sift_test_f2_meta_caps' LANGUAGE C STRICT;

CREATE FUNCTION public.u32le(pg bytea, off int) RETURNS int8 LANGUAGE sql IMMUTABLE STRICT AS $$
	SELECT get_byte(pg, off)::int8
	     + (get_byte(pg, off + 1)::int8 << 8)
	     + (get_byte(pg, off + 2)::int8 << 16)
	     + (get_byte(pg, off + 3)::int8 << 24);
$$;

CREATE FUNCTION public.pgd3_has_diag(rel regclass) RETURNS bool LANGUAGE sql AS $$
	WITH r AS (
		SELECT b FROM generate_series(0, pg_relation_size(rel) / 8192 - 1) b,
			LATERAL sift._test_page(rel, b) p
		WHERE p.type = 50 ORDER BY p.gen DESC, b DESC LIMIT 1
	)
	SELECT (public.u32le(get_raw_page(rel::text, r.b::int), 24 + 64 + 64) & 32) <> 0 FROM r;
$$;

CREATE FUNCTION public.fsm_struct_head_pad(rel regclass, OUT nentries int8, OUT pad int8)
RETURNS record LANGUAGE sql AS $$
	WITH root AS (
		SELECT public.u32le(get_raw_page(rel::text, 1), 24 + 8088 + 8) AS blk
	), pg AS (
		SELECT get_raw_page(rel::text, blk::int) AS raw FROM root WHERE blk < 4294967295
	)
	SELECT public.u32le(raw, 24 + 12), public.u32le(raw, 24 + 20) FROM pg;
$$;

CREATE FUNCTION public.probe_preagg(q text, expect_idx text,
	OUT stored int, OUT scanned int, OUT diff int)
RETURNS record LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	a jsonb;
BEGIN
	SET LOCAL jit = off;
	SET LOCAL max_parallel_workers_per_gather = 0;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE 'CREATE TEMP TABLE _want AS ' || q;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_scan = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE _got AS ' || q INTO j;
	a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider"=="Sift Aggregate" && @."Actual Loops"==1)');
	IF a->>'Derived Index' IS DISTINCT FROM expect_idx THEN
		RAISE EXCEPTION 'expected Derived Index %, got %', expect_idx, a->>'Derived Index';
	END IF;
	stored := coalesce((a#>>'{Sift,Granules,Answered From Stored Aggregates}')::int, 0);
	scanned := coalesce((a#>>'{Sift,Granules,Scanned}')::int, 0);
	SELECT count(*) INTO diff FROM (
		(TABLE _got EXCEPT ALL TABLE _want)
		UNION ALL
		(TABLE _want EXCEPT ALL TABLE _got)
	) d;
	DROP TABLE _got, _want;
END $$;

CREATE TABLE readings (
	seq int PRIMARY KEY,
	rack int,
	tick int NOT NULL,
	volts int NOT NULL,
	metrics jsonb NOT NULL
) WITH (fillfactor = 50);

INSERT INTO readings
SELECT i,
       CASE WHEN i % 19 <> 0 THEN i % 9 END,
       i / 1024,
       i % 71,
       jsonb_build_object('a', ((i * 7) % 100)::float8, 'b', ((i * 11) % 50)::float8)
FROM generate_series(1, 32768) i;

VACUUM (FREEZE, ANALYZE) readings;

CREATE INDEX readings_col ON readings USING sift_col (seq, rack, tick, volts, metrics)
WITH (key_order = 'tick, seq', paths = 'metrics.* float8', preagg = 'off', track_changes = 'ctid', sketches = 'kll(volts)');

CREATE INDEX readings_pa_scalar ON readings USING sift_preagg (rack) INCLUDE (volts)
WITH (base = 'readings_col', measures = 'count(*), sum(volts), avg(volts)', granularity = 'granule', refresh = 'manual');

CREATE INDEX readings_pa_cond ON readings USING sift_preagg (rack, tick) INCLUDE (volts)
WITH (base = 'readings_col', measures = 'count(*), sum(volts) FILTER (WHERE volts > 5)', granularity = 'granule', refresh = 'manual');

CREATE INDEX readings_pa_map ON readings USING sift_preagg (rack)
WITH (base = 'readings_col', unnest = 'metrics.*', measures = 'avg(value), count(distinct seq)', granularity = 'granule', refresh = 'manual');
SQL

# Record initial filenodes to prove no hidden REINDEX occurs.
fn_before=$(sql "$p" "SELECT string_agg(relname || '=' || relfilenode::text, ',' ORDER BY relname)
	FROM pg_class WHERE relname IN ('readings_col','readings_pa_scalar','readings_pa_cond','readings_pa_map')")

# 1. All 4 indexes created under 'base' are Format 2.4 with ZERO bits 48/51/>=52 and active base 2.4 bits.
out=$(sql "$p" "
	WITH caps AS (
		SELECT r, c.minor, c.compat
		FROM unnest(ARRAY['readings_col','readings_pa_scalar','readings_pa_cond','readings_pa_map']::regclass[]) r,
		     LATERAL public.meta_caps(r) c
	)
	SELECT bool_and(minor = 4),
	       bool_and((compat & ((1::int8 << 48) | (1::int8 << 51))) = 0),
	       bool_and((compat >> 52) = 0),
	       (SELECT (compat & (1::int8 << 43)) <> 0 AND (compat & (1::int8 << 46)) <> 0
	        FROM caps WHERE r = 'readings_pa_cond'::regclass),
	       NOT public.pgd3_has_diag('readings_pa_scalar'),
	       NOT public.pgd3_has_diag('readings_pa_cond'),
	       NOT public.pgd3_has_diag('readings_pa_map')
	FROM caps")
check "initial build under base stamps 2.4 base bits only (bits 48/51/>=52 unset)" test "$out" = "t|t|t|t|t|t|t"

# 2. Clean scalar, conditional, and map queries achieve full stored coverage (0 scanned) and exact parity.
q_scalar="SELECT rack, count(*), sum(volts), round(avg(volts)::numeric, 6) FROM readings GROUP BY 1"
q_cond="SELECT rack, sum(volts) FILTER (WHERE volts > 5) FROM readings GROUP BY 1"
q_map="SELECT m.key, round(avg(m.value::float8)::numeric, 6), count(distinct seq) FROM readings, jsonb_each_text(metrics) m GROUP BY 1"

out=$(sql "$p" "
	SELECT s.stored >= 4 AND s.scanned = 0 AND s.diff = 0,
	       c.stored >= 4 AND c.scanned = 0 AND c.diff = 0,
	       m.stored >= 4 AND m.scanned = 0 AND m.diff = 0
	FROM public.probe_preagg(\$\$${q_scalar}\$\$, 'readings_pa_scalar') s,
	     public.probe_preagg(\$\$${q_cond}\$\$, 'readings_pa_cond') c,
	     public.probe_preagg(\$\$${q_map}\$\$, 'readings_pa_map') m")
check "clean scalar, conditional, and map queries use stored summaries with 0 diff" test "$out" = "t|t|t"

# 3. Dirty conditional preagg parity BEFORE sift.maintain() (two consecutive DML rounds).
sql "$p" "UPDATE readings SET volts = 7777 WHERE seq = 7" \
	"DELETE FROM readings WHERE seq = 8" >/dev/null || bail "dirty dml 1"
out=$(sql "$p" "SELECT stored >= 2 AND scanned BETWEEN 1 AND 2 AND diff = 0
	FROM public.probe_preagg(\$\$${q_cond}\$\$, 'readings_pa_cond')")
check "dirty conditional round 1 preserves unaffected stored granules with 0 diff" test "$out" = "t"

sql "$p" "INSERT INTO readings VALUES (99991, 12, 90, 991, '{\"a\":12,\"b\":34}')" \
	"UPDATE readings SET volts = 0 WHERE seq = 11" >/dev/null || bail "dirty dml 2"
out=$(sql "$p" "SELECT stored >= 2 AND scanned BETWEEN 1 AND 2 AND diff = 0
	FROM public.probe_preagg(\$\$${q_cond}\$\$, 'readings_pa_cond')")
check "dirty conditional round 2 preserves unaffected stored granules with 0 diff" test "$out" = "t"

# 4. VACUUM + merge + sift.maintain() under 'base' restores full stored coverage and keeps bit 48 unset.
sql "$p" "VACUUM readings" \
	"SELECT sift.merge('readings_col', true)" \
	"SELECT * FROM sift.maintain('readings_pa_scalar')" \
	"SELECT * FROM sift.maintain('readings_pa_cond')" \
	"SELECT * FROM sift.maintain('readings_pa_map')" >/dev/null || bail "maintain under base"

out=$(sql "$p" "
	SELECT s.stored >= 4 AND s.scanned = 0 AND s.diff = 0,
	       c.stored >= 4 AND c.scanned = 0 AND c.diff = 0,
	       m.stored >= 4 AND m.scanned = 0 AND m.diff = 0
	FROM public.probe_preagg(\$\$${q_scalar}\$\$, 'readings_pa_scalar') s,
	     public.probe_preagg(\$\$${q_cond}\$\$, 'readings_pa_cond') c,
	     public.probe_preagg(\$\$${q_map}\$\$, 'readings_pa_map') m")
check "post-maintain under base keeps full stored coverage on scalar, conditional, and map" test "$out" = "t|t|t"

# 5. FSM partial drain under 'base' keeps bit 51 unset and head pad == 0.
retire_and_partial_drain() {
	local rounds=$1
	local gate=7940
	local lock=$((gate + $(phase SIFT_F2_GATE_KLL_VIEW)))
	tap_tx_hold "$p" gate "SELECT pg_advisory_lock($lock)"
	sql "$p" "SET sift.test_phase_gate = $gate" "SELECT sift.approx_percentile('readings', 'volts', 1)" >/dev/null 2>&1 &
	local reader=$!
	tap_tx_wait_blocked "$p" || bail "quantile reader did not reach gate"
	sql "$p" <<SQL >/dev/null || bail "retire compactions"
DO \$\$
BEGIN
	FOR i IN 1..$rounds LOOP
		PERFORM sift._test_f2_compact('readings_col', 1, NULL,
			ARRAY(SELECT part_gen FROM sift.parts('readings_col') WHERE part_gen > 0));
	END LOOP;
END \$\$;
SQL
	tap_tx_release gate
	wait "$reader" || bail "reader failed"
	sql "$p" "SELECT sift._test_f2_compact('readings_col', 1, NULL, ARRAY(SELECT part_gen FROM sift.parts('readings_col')))" >/dev/null || bail "partial drain"
}

retire_and_partial_drain 200
sql "$p" "SELECT * FROM sift.maintain('readings_pa_scalar')" \
	"SELECT * FROM sift.maintain('readings_pa_cond')" \
	"SELECT * FROM sift.maintain('readings_pa_map')" >/dev/null || bail "sync preaggs under base"
out=$(sql "$p" "
	WITH caps AS (
		SELECT r, c.minor, c.compat
		FROM unnest(ARRAY['readings_col','readings_pa_scalar','readings_pa_cond','readings_pa_map']::regclass[]) r,
		     LATERAL public.meta_caps(r) c
	)
	SELECT bool_and(minor = 4),
	       bool_and((compat & ((1::int8 << 48) | (1::int8 << 51))) = 0),
	       bool_and((compat >> 52) = 0),
	       q.nentries > 50, q.pad = 0,
	       NOT public.pgd3_has_diag('readings_pa_cond')
	FROM caps, public.fsm_struct_head_pad('readings_col') q
	GROUP BY q.nentries, q.pad")
check "FSM partial drain + maintain under base keeps bits 48/51 unset and pad=0" test "$out" = "t|t|t|t|t|t"

fn_after_base=$(sql "$p" "SELECT string_agg(relname || '=' || relfilenode::text, ',' ORDER BY relname)
	FROM pg_class WHERE relname IN ('readings_col','readings_pa_scalar','readings_pa_cond','readings_pa_map')")
check "filenodes unchanged under base (no hidden REINDEX)" test "$fn_after_base" = "$fn_before"

out=$(sql "$p" "SELECT sum(c) FROM (
	SELECT count(*) c FROM sift.check('readings_col', true)
	UNION ALL SELECT count(*) FROM sift.check('readings_pa_scalar', true)
	UNION ALL SELECT count(*) FROM sift.check('readings_pa_cond', true)
	UNION ALL SELECT count(*) FROM sift.check('readings_pa_map', true)) t")
check "sift.check() clean across all 4 indexes under base" test "$out" = "0"

# 6. Default zero-config upgrade path: reload sift.format_24_compat = 'latest' on existing base-2.4 indexes
#    (bits 48/51 still unset) and verify immediate reads, dirty conditional parity, and progressive bit 48/51 adoption.
sql "$p" "ALTER SYSTEM SET sift.format_24_compat = 'latest'" "SELECT pg_reload_conf()" >/dev/null || bail "reload latest"
wait_for "[[ \$(sql $p \"SHOW sift.format_24_compat\") == latest ]]" 10
check "cluster reloaded sift.format_24_compat = latest" test "$(sql "$p" "SHOW sift.format_24_compat")" = "latest"

out=$(sql "$p" "
	SELECT s.stored >= 4 AND s.scanned = 0 AND s.diff = 0,
	       c.stored >= 4 AND c.scanned = 0 AND c.diff = 0,
	       m.stored >= 4 AND m.scanned = 0 AND m.diff = 0
	FROM public.probe_preagg(\$\$${q_scalar}\$\$, 'readings_pa_scalar') s,
	     public.probe_preagg(\$\$${q_cond}\$\$, 'readings_pa_cond') c,
	     public.probe_preagg(\$\$${q_map}\$\$, 'readings_pa_map') m")
check "default latest reads existing base-2.4 indexes immediately with full stored coverage" test "$out" = "t|t|t"

sql "$p" "UPDATE readings SET volts = 4444 WHERE seq = 15" \
	"INSERT INTO readings VALUES (99992, 4, 91, 88, '{\"a\":20,\"b\":40}')" >/dev/null || bail "dml under latest"
out=$(sql "$p" "SELECT stored >= 2 AND scanned BETWEEN 1 AND 2 AND diff = 0
	FROM public.probe_preagg(\$\$${q_cond}\$\$, 'readings_pa_cond')")
check "default latest dirty conditional query preserves unaffected stored granules with 0 diff" test "$out" = "t"

sql "$p" "VACUUM readings" \
	"SELECT sift.merge('readings_col', true)" >/dev/null || bail "vacuum/merge under latest"

retire_and_partial_drain 200

sql "$p" "SELECT * FROM sift.maintain('readings_pa_scalar')" \
	"SELECT * FROM sift.maintain('readings_pa_cond')" \
	"SELECT * FROM sift.maintain('readings_pa_map')" >/dev/null || bail "maintain under latest"

out=$(sql "$p" "
	SELECT (s.compat & (1::int8 << 48)) <> 0,
	       (c.compat & (1::int8 << 48)) <> 0,
	       (m.compat & (1::int8 << 48)) <> 0,
	       public.pgd3_has_diag('readings_pa_cond')
	FROM public.meta_caps('readings_pa_scalar') s,
	     public.meta_caps('readings_pa_cond') c,
	     public.meta_caps('readings_pa_map') m")
check "maintain under latest stamps bit 48 and PGD3 HAS_DIAG on derived preaggs" test "$out" = "t|t|t|t"

out=$(sql "$p" "
	SELECT (c.compat & (1::int8 << 51)) <> 0, q.nentries > 50, q.pad > 0
	FROM public.meta_caps('readings_col') c, public.fsm_struct_head_pad('readings_col') q")
check "partial drain under latest stamps bit 51 and persists nonzero FSM head" test "$out" = "t|t|t"

out=$(sql "$p" "
	SELECT s.stored >= 4 AND s.scanned = 0 AND s.diff = 0,
	       c.stored >= 4 AND c.scanned = 0 AND c.diff = 0,
	       m.stored >= 4 AND m.scanned = 0 AND m.diff = 0
	FROM public.probe_preagg(\$\$${q_scalar}\$\$, 'readings_pa_scalar') s,
	     public.probe_preagg(\$\$${q_cond}\$\$, 'readings_pa_cond') c,
	     public.probe_preagg(\$\$${q_map}\$\$, 'readings_pa_map') m")
check "queries under latest keep full stored coverage and exact heap parity" test "$out" = "t|t|t"

fn_after_latest=$(sql "$p" "SELECT string_agg(relname || '=' || relfilenode::text, ',' ORDER BY relname)
	FROM pg_class WHERE relname IN ('readings_col','readings_pa_scalar','readings_pa_cond','readings_pa_map')")
check "filenodes unchanged after latest transition (no hidden REINDEX)" test "$fn_after_latest" = "$fn_before"

sql "$p" "SELECT sift._test_f2_reclaim('readings_col')" >/dev/null || bail "final reclaim"
out=$(sql "$p" "SELECT sum(c) FROM (
	SELECT count(*) c FROM sift.check('readings_col', true)
	UNION ALL SELECT count(*) FROM sift.check('readings_pa_scalar', true)
	UNION ALL SELECT count(*) FROM sift.check('readings_pa_cond', true)
	UNION ALL SELECT count(*) FROM sift.check('readings_pa_map', true)) t")
check "sift.check() clean across all 4 indexes under latest" test "$out" = "0"

check "zero quarantine rows throughout" test "$(sql "$p" "SELECT count(*) FROM sift.quarantine")" = "0"

finish
