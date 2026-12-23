#!/usr/bin/env bash
# Format 2.4 RC11 unconfigured defaults + same-binary 'base' -> default pin transition on primary
# and physical streaming standby (not cross-binary replacement):
#   - Unconfigured defaults: neither sift.format_write_ceiling nor sift.format_24_compat is set on
#     primary or standby; verify pg_settings.source = 'default' and setting = '2.4' / 'latest' on BOTH.
#   - Scenario B (optional 'base' pin): pin sift.format_24_compat = 'base' on primary, build base-2.4
#     scalar/conditional/map sift_preagg indexes, then run DML + VACUUM + sift.maintain() and verify
#     full stored coverage + exact EXCEPT ALL parity on BOTH nodes while bits 48, 51, 52, 53 stay unset.
#   - Scenario A (same-binary 'base' -> unconfigured default pin transition): ALTER SYSTEM RESET ALL
#     + pg_reload_conf() (no REINDEX, no SQL migration), re-verify source = 'default' on BOTH nodes,
#     verify dirty conditional parity before maintenance on BOTH primary and standby, then VACUUM +
#     sift.maintain() (base then derived) and verify unchanged filenodes, progressive adoption of
#     bits 48/52/53 (and 51 on partial drain), full stored coverage + exact parity, sift.check() = 0,
#     and 0 quarantine on BOTH nodes.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 17
p=rc11r_p
s=rc11r_s

f2_conf=""
[[ -n ${SIFT_TESTING:-} ]] && f2_conf="sift.test_create_format1 = off"

# Boot primary and standby with NEITHER sift.format_write_ceiling NOR sift.format_24_compat configured.
node_init "$p" 1 "wal_level = replica
max_wal_senders = 4
wal_keep_size = 128MB
autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.backend_cache_kb = 0
$f2_conf"
node_start "$p" || bail "start primary"
node_clone "$p" "$s" 2 "shared_preload_libraries = 'pg_sift'"
node_start "$s" || bail "start standby"

check_unconfigured_defaults() {
	sql "$1" "SELECT string_agg(name || '=' || setting || ':' || source, '|' ORDER BY name)
		FROM pg_settings
		WHERE name IN ('sift.format_24_compat', 'sift.format_write_ceiling')"
}

want_defaults="sift.format_24_compat=latest:default|sift.format_write_ceiling=2.4:default"
check "unconfigured primary and standby load stock defaults (format_24_compat=latest, ceiling=2.4, source=default)" \
	test "$(check_unconfigured_defaults "$p")|$(check_unconfigured_defaults "$s")" = "$want_defaults|$want_defaults"

# Pin primary to 'base' (leaving format_write_ceiling at its unconfigured 2.4 default) to build
# simulated RC10 base-2.4 indexes and exercise the optional 'base' pin.
sql "$p" "ALTER SYSTEM SET sift.format_24_compat = 'base'" "SELECT pg_reload_conf()" >/dev/null || bail "pin base"
wait_for "[[ \$(sql $p \"SHOW sift.format_24_compat\") == base ]]" 10 || bail "pin base timed out"

ext_sql="CREATE EXTENSION pg_sift;"
[[ -n ${SIFT_TESTING:-} ]] && ext_sql="CREATE EXTENSION pg_sift_test CASCADE;"

sql "$p" <<SQL >/dev/null || bail "setup"
$ext_sql
CREATE EXTENSION pageinspect;

CREATE FUNCTION public.u16le(pg bytea, off int) RETURNS int LANGUAGE sql IMMUTABLE STRICT AS \$\$
	SELECT get_byte(pg, off) + (get_byte(pg, off + 1) << 8);
\$\$;

CREATE FUNCTION public.u32le(pg bytea, off int) RETURNS int8 LANGUAGE sql IMMUTABLE STRICT AS \$\$
	SELECT get_byte(pg, off)::int8
	     + (get_byte(pg, off + 1)::int8 << 8)
	     + (get_byte(pg, off + 2)::int8 << 16)
	     + (get_byte(pg, off + 3)::int8 << 24);
\$\$;

CREATE FUNCTION public.u64le(pg bytea, off int) RETURNS int8 LANGUAGE sql IMMUTABLE STRICT AS \$\$
	SELECT public.u32le(pg, off) + (public.u32le(pg, off + 4) << 32);
\$\$;

CREATE FUNCTION public.meta_caps(rel regclass, OUT major int, OUT minor int, OUT compat int8, OUT ro_compat int8)
RETURNS record LANGUAGE sql AS \$\$
	WITH pg AS (SELECT get_raw_page(rel::text, 0) AS raw)
	SELECT public.u16le(raw, 24 + 4),
	       public.u16le(raw, 24 + 6),
	       public.u64le(raw, 24 + 16),
	       public.u64le(raw, 24 + 24)
	FROM pg;
\$\$;

CREATE FUNCTION public.fsm_struct_head_pad(rel regclass, OUT nentries int8, OUT pad int8)
RETURNS record LANGUAGE sql AS \$\$
	WITH root AS (
		SELECT public.u32le(get_raw_page(rel::text, 1), 24 + 8088 + 8) AS blk
	), pg AS (
		SELECT get_raw_page(rel::text, blk::int) AS raw FROM root WHERE blk < 4294967295
	)
	SELECT public.u32le(raw, 24 + 12), public.u32le(raw, 24 + 20) FROM pg;
\$\$;

-- Read-only parity probe: works identically on primary and hot standby (no temp tables).
CREATE FUNCTION public.probe_preagg(q text, expect_idx text,
	OUT stored int, OUT scanned int, OUT diff int)
RETURNS record LANGUAGE plpgsql AS \$\$
DECLARE
	j jsonb;
	a jsonb;
	want_rows text[];
	got_rows text[];
BEGIN
	SET LOCAL jit = off;
	SET LOCAL max_parallel_workers_per_gather = 0;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE 'SELECT coalesce(array_agg(r::text ORDER BY r::text), ARRAY[]::text[]) FROM (' || q || ') r' INTO want_rows;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_scan = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO j;
	a := jsonb_path_query_first(j, 'strict \$.** ? (@."Custom Plan Provider"=="Sift Aggregate" && @."Actual Loops"==1)');
	IF a->>'Derived Index' IS DISTINCT FROM expect_idx THEN
		RAISE EXCEPTION 'expected Derived Index %, got %', expect_idx, a->>'Derived Index';
	END IF;
	stored := coalesce((a#>>'{Sift,Granules,Answered From Stored Aggregates}')::int, 0);
	scanned := coalesce((a#>>'{Sift,Granules,Scanned}')::int, 0);
	EXECUTE 'SELECT coalesce(array_agg(r::text ORDER BY r::text), ARRAY[]::text[]) FROM (' || q || ') r' INTO got_rows;
	SELECT count(*) INTO diff FROM (
		(SELECT unnest(got_rows) EXCEPT ALL SELECT unnest(want_rows))
		UNION ALL
		(SELECT unnest(want_rows) EXCEPT ALL SELECT unnest(got_rows))
	) d;
END \$\$;

CREATE TABLE readings (
	seq int PRIMARY KEY,
	rack int,
	tick int NOT NULL,
	volts int NOT NULL,
	metrics jsonb NOT NULL
) WITH (fillfactor = 50);

INSERT INTO readings
SELECT i,
       -- High enough per-granule group cardinality so rewritten scalar/cond/map
       -- sift_preagg parts exceed the 8 KB header page and emit SEC_PREAGG_CELL_COUNTS (bit 52).
       CASE WHEN i % 19 <> 0 THEN i % 900 END,
       i / 2048,
       CASE WHEN i % 13 = 0 THEN i % 6 ELSE ((i * 7919) % 1000000) + 6 END,
       jsonb_build_object('a', ((i * 7) % 100)::float8, 'b', ((i * 11) % 50)::float8)
FROM generate_series(1, 32768) i;

VACUUM (FREEZE, ANALYZE) readings;

CREATE INDEX readings_col ON readings USING sift_col (seq, rack, tick, volts, metrics)
WITH (key_order = 'tick, seq', paths = 'metrics.* float8', preagg = 'off', track_changes = 'ctid', sketches = 'kll(volts)');

CREATE INDEX readings_pa_scalar ON readings USING sift_preagg (rack) INCLUDE (volts, seq)
WITH (base = 'readings_col', measures = 'count(*), sum(volts), avg(volts), max(seq)', granularity = 'granule', refresh = 'manual');

CREATE INDEX readings_pa_cond ON readings USING sift_preagg (rack, tick) INCLUDE (volts)
WITH (base = 'readings_col', measures = 'count(*), sum(volts) FILTER (WHERE volts > 5)', granularity = 'granule', refresh = 'manual');

CREATE INDEX readings_pa_map ON readings USING sift_preagg (rack)
WITH (base = 'readings_col', unnest = 'metrics.*', measures = 'avg(value), count(distinct seq)', granularity = 'granule', refresh = 'manual');
SQL

catchup "$p" "$s" || bail "initial catchup"

q_scalar="SELECT rack, count(*), sum(volts), round(avg(volts)::numeric, 6), max(seq) FROM readings GROUP BY 1"
q_cond="SELECT rack, sum(volts) FILTER (WHERE volts > 5) FROM readings GROUP BY 1"
q_map="SELECT m.key, round(avg(m.value::float8)::numeric, 6), count(distinct seq) FROM readings, jsonb_each_text(metrics) m GROUP BY 1"

filenodes() {
	sql "$1" "SELECT string_agg(relname || '=' || relfilenode::text, ',' ORDER BY relname)
		FROM pg_class WHERE relname IN ('readings_col','readings_pa_scalar','readings_pa_cond','readings_pa_map')"
}

check_base_bits() {
	sql "$1" "
		WITH caps AS (
			SELECT r, c.minor, c.compat
			FROM unnest(ARRAY['readings_col','readings_pa_scalar','readings_pa_cond','readings_pa_map']::regclass[]) r,
			     LATERAL public.meta_caps(r) c
		)
		SELECT bool_and(minor = 4),
		       bool_and((compat & ((1::int8 << 48) | (1::int8 << 51) | (1::int8 << 52) | (1::int8 << 53))) = 0)
		FROM caps"
}

check_full_stored() {
	sql "$1" "
		SELECT s.stored >= 4 AND s.scanned = 0 AND s.diff = 0,
		       c.stored >= 4 AND c.scanned = 0 AND c.diff = 0,
		       m.stored >= 4 AND m.scanned = 0 AND m.diff = 0
		FROM public.probe_preagg(\$\$${q_scalar}\$\$, 'readings_pa_scalar') s,
		     public.probe_preagg(\$\$${q_cond}\$\$, 'readings_pa_cond') c,
		     public.probe_preagg(\$\$${q_map}\$\$, 'readings_pa_map') m"
}

check_dirty_cond() {
	sql "$1" "
		SELECT stored >= 2 AND scanned BETWEEN 1 AND 2 AND diff = 0
		FROM public.probe_preagg(\$\$${q_cond}\$\$, 'readings_pa_cond')"
}

check_clean_health() {
	sql "$1" "
		SELECT (SELECT count(*) FROM sift.check('readings_col', true)) = 0
		   AND (SELECT count(*) FROM sift.check('readings_pa_scalar', true)) = 0
		   AND (SELECT count(*) FROM sift.check('readings_pa_cond', true)) = 0
		   AND (SELECT count(*) FROM sift.check('readings_pa_map', true)) = 0
		   AND (SELECT count(*) FROM sift.quarantine) = 0"
}

fn_before=$(filenodes "$p")

# Initial RC10-like Format 2.4 base state on primary and streaming standby.
check "initial build under base keeps bits 48/51/52/53 unset on primary and standby" \
	test "$(check_base_bits "$p")|$(check_base_bits "$s")" = "t|t|t|t"

check "initial scalar, conditional, and map stored coverage + parity on primary and standby" \
	test "$(check_full_stored "$p")|$(check_full_stored "$s")" = "t|t|t|t|t|t"

# --- Scenario B: Optional 'base' pin on primary + streaming replica ---
sql "$p" \
	"UPDATE readings SET volts = 3333 WHERE seq = 5" \
	"DELETE FROM readings WHERE seq = 6" \
	"INSERT INTO readings VALUES (99901, 5, 80, 222, '{\"a\":10,\"b\":20}')" \
	"VACUUM readings" \
	"SELECT * FROM sift.maintain('readings_col'::regclass)" \
	"SELECT * FROM sift.maintain('readings_pa_scalar'::regclass)" \
	"SELECT * FROM sift.maintain('readings_pa_cond'::regclass)" \
	"SELECT * FROM sift.maintain('readings_pa_map'::regclass)" >/dev/null || bail "scenario B dml+maintain"
catchup "$p" "$s" || bail "scenario B catchup"

check "Scenario B: base pin keeps bits 48/51/52/53 unset on primary and standby after maintain" \
	test "$(check_base_bits "$p")|$(check_base_bits "$s")" = "t|t|t|t"

check "Scenario B: filenodes unchanged under base pin (no hidden REINDEX)" \
	test "$(filenodes "$p")" = "$fn_before"

check "Scenario B: full stored coverage + exact parity preserved on primary and standby" \
	test "$(check_full_stored "$p")|$(check_full_stored "$s")" = "t|t|t|t|t|t"

check "Scenario B: sift.check() = 0 and 0 quarantine on primary and standby" \
	test "$(check_clean_health "$p")|$(check_clean_health "$s")" = "t|t"

# --- Scenario A: Same-binary 'base' -> unconfigured default pin transition + streaming replica ---
sql "$p" \
	"ALTER SYSTEM RESET ALL" \
	"SELECT pg_reload_conf()" >/dev/null || bail "reset to unconfigured defaults"
wait_for "[[ \$(check_unconfigured_defaults \"$p\") == \"$want_defaults\" ]]" 10 \
	|| bail "reset to unconfigured defaults timed out"
check "Scenario A: same-binary reset restores unconfigured defaults (source=default) on primary and standby" \
	test "$(check_unconfigured_defaults "$p")|$(check_unconfigured_defaults "$s")" = "$want_defaults|$want_defaults"

# Dirty DML before maintenance -> verify dirty conditional parity on BOTH primary and standby.
sql "$p" \
	"UPDATE readings SET volts = 7777 WHERE seq = 7" \
	"DELETE FROM readings WHERE seq = 8" \
	"INSERT INTO readings VALUES (99991, 12, 90, 991, '{\"a\":12,\"b\":34}')" >/dev/null || bail "scenario A dirty dml"
catchup "$p" "$s" || bail "scenario A dirty catchup"

check "Scenario A: dirty conditional parity before maintain on primary" \
	test "$(check_dirty_cond "$p")" = "t"

check "Scenario A: dirty conditional parity before maintain on streaming standby" \
	test "$(check_dirty_cond "$s")" = "t"

# VACUUM + sift.maintain(regclass) base then derived -> progressive adoption of bits 48, 52, 53.
sql "$p" \
	"VACUUM readings" \
	"SELECT * FROM sift.maintain('readings_col'::regclass)" \
	"SELECT * FROM sift.maintain('readings_pa_scalar'::regclass)" \
	"SELECT * FROM sift.maintain('readings_pa_cond'::regclass)" \
	"SELECT * FROM sift.maintain('readings_pa_map'::regclass)" >/dev/null || bail "scenario A maintain"
catchup "$p" "$s" || bail "scenario A maintain catchup"

check_adopted_48_52_53() {
	sql "$1" "
		WITH caps AS (
			SELECT r, c.minor, c.compat
			FROM unnest(ARRAY['readings_pa_scalar','readings_pa_cond','readings_pa_map']::regclass[]) r,
			     LATERAL public.meta_caps(r) c
		)
		SELECT bool_and(minor = 4),
		       bool_and((compat & (1::int8 << 48)) <> 0),
		       bool_and((compat & (1::int8 << 52)) <> 0),
		       bool_and((compat & (1::int8 << 53)) <> 0)
		FROM caps"
}

check "Scenario A: progressive adoption of bits 48, 52, 53 on primary" \
	test "$(check_adopted_48_52_53 "$p")" = "t|t|t|t"

check "Scenario A: physical streaming standby replays bits 48, 52, 53" \
	test "$(check_adopted_48_52_53 "$s")" = "t|t|t|t"

# Partial FSM structural queue drain -> progressive adoption of bit 51 on primary and standby.
if [[ -n ${SIFT_TESTING:-} ]]; then
	gate=7960
	lock=$((gate + $(phase SIFT_F2_GATE_KLL_VIEW)))
	tap_tx_hold "$p" gate "SELECT pg_advisory_lock($lock)"
	sql "$p" "SET sift.test_phase_gate = $gate" "SELECT sift.approx_percentile('readings', 'volts', 1)" >/dev/null 2>&1 &
	reader=$!
	tap_tx_wait_blocked "$p" || bail "quantile reader did not reach gate"
	sql "$p" <<'SQL' >/dev/null || bail "retire compactions"
DO $$
BEGIN
	FOR i IN 1..200 LOOP
		PERFORM sift._test_f2_compact('readings_col', 1, NULL,
			ARRAY(SELECT part_gen FROM sift.parts('readings_col') WHERE part_gen > 0));
	END LOOP;
END $$;
SQL
	tap_tx_release gate
	wait "$reader" || bail "quantile reader failed"
	catchup "$p" "$s" || bail "pre-drain catchup"
	sql "$p" "SELECT sift._test_f2_compact('readings_col', 1, NULL, ARRAY(SELECT part_gen FROM sift.parts('readings_col') WHERE part_gen > 0))" \
		"SELECT * FROM sift.maintain('readings_pa_scalar'::regclass)" \
		"SELECT * FROM sift.maintain('readings_pa_cond'::regclass)" \
		"SELECT * FROM sift.maintain('readings_pa_map'::regclass)" >/dev/null || bail "partial drain + sync"
	catchup "$p" "$s" || bail "partial drain catchup"

	check_bit51() {
		sql "$1" "
			SELECT (c.compat & (1::int8 << 51)) <> 0, q.nentries > 50, q.pad > 0
			FROM public.meta_caps('readings_col') c, public.fsm_struct_head_pad('readings_col') q"
	}
	check "Scenario A: partial drain adopts bit 51 and nonzero FSM head on primary and standby" \
		test "$(check_bit51 "$p")|$(check_bit51 "$s")" = "t|t|t|t|t|t"
else
	skip 1 "bit 51 partial drain requires SIFT_TESTING (pg_sift_test)"
fi

check "Scenario A: filenodes unchanged across 'base' -> default transition (no hidden REINDEX)" \
	test "$(filenodes "$p")|$(filenodes "$s")" = "$fn_before|$fn_before"

check "Scenario A: full stored coverage + exact parity on primary after 'base' -> default transition" \
	test "$(check_full_stored "$p")" = "t|t|t"

check "Scenario A: full stored coverage + exact parity on streaming standby after 'base' -> default transition" \
	test "$(check_full_stored "$s")" = "t|t|t"

check "Scenario A: sift.check() = 0 and 0 quarantine on primary and standby" \
	test "$(check_clean_health "$p")|$(check_clean_health "$s")" = "t|t"

finish
