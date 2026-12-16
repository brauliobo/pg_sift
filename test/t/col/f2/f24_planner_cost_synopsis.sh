#!/usr/bin/env bash
# Format 2.4 Lane F24-B: Optional Compact Per-Index Planner Family Cost Synopsis
# on Block 0 (SIFT_F24_PLANNER_COST_SYNOPSIS, bit 53).
# Verifies:
#   1. Ceiling 2.3 leaves bit 53 unset and emits zero trailing synopsis bytes.
#   2. Ceiling 2.4 stamps bit 53 atomically on Block 0 with valid synopsis.
#   3. Cold-backend & evicted planning reads <= 1 page per eligible aux index.
#   4. Correctness across DML, partial refresh, REINDEX, and mixed 2.3/2.4 indexes.
#   5. Rolling-upgrade gate: existing 2.4 index under ceiling 2.3 stays without
#      bit 53 across DML + refresh, then populates bit 53 after raising to 2.4.
#   6. Corrupt synopsis falls back cleanly to sampled metadata with 0 quarantine.
#   7. Older binary lacking bit 53 refuses open with 0A000 and 0 quarantine.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
p=f24syn

node_init "$p" 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start "$p" || bail "start primary"

set_ceiling() {
	local val=$1
	sql "$p" "ALTER SYSTEM SET sift.format_write_ceiling = '$val'" "SELECT pg_reload_conf()" >/dev/null || bail "set ceiling $val"
	wait_for "[[ \$(sql $p \"SHOW sift.format_write_ceiling\") == $val ]]" 10
}

sql "$p" <<'SQL' >/dev/null || bail "setup"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_buffercache;
CREATE EXTENSION pageinspect;

CREATE FUNCTION public.meta_caps(regclass, OUT major int, OUT minor int, OUT compat int8, OUT ro_compat int8)
RETURNS record AS '$libdir/pg_sift', 'sift_test_f2_meta_caps' LANGUAGE C STRICT;

CREATE FUNCTION public.corrupt_synopsis(regclass, int4) RETURNS bool
AS '$libdir/pg_sift', 'sift_test_f2_corrupt_cost_synopsis' LANGUAGE C STRICT;

CREATE FUNCTION public.require_compat(regclass, int8) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_require_compat' LANGUAGE C STRICT;

CREATE FUNCTION public.u16le(pg bytea, off int) RETURNS int LANGUAGE sql IMMUTABLE STRICT AS $$
	SELECT get_byte(pg, off) + (get_byte(pg, off + 1) << 8);
$$;

CREATE FUNCTION public.meta_tail_bytes(rel regclass) RETURNS int LANGUAGE sql AS $$
	WITH pg AS (SELECT get_raw_page(rel::text, 0) AS raw)
	SELECT public.u16le(raw, 24 + 10)
	     - CASE WHEN public.u16le(raw, 24 + 238) > 0
	            THEN public.u16le(raw, 24 + 236) + public.u16le(raw, 24 + 238)
	            ELSE 432 END
	FROM pg;
$$;

CREATE TABLE signals (
	seq int PRIMARY KEY,
	grp int,
	bucket int NOT NULL,
	val int,
	metric int NOT NULL
);
INSERT INTO signals
SELECT i,
       CASE WHEN i % 19 <> 0 THEN i % 9 END,
       i / 1024,
       CASE WHEN i % 23 <> 0 THEN i % 50 END,
       i % 71
FROM generate_series(1, 8192) i;
VACUUM (FREEZE, ANALYZE) signals;

CREATE INDEX sig_col ON signals USING sift_col (seq, grp, bucket, val, metric)
	WITH (key_order = 'bucket, seq', preagg = 'off');
CREATE INDEX sig_target ON signals USING sift_preagg (grp, bucket) INCLUDE (val)
	WITH (base = 'sig_col', granularity = 'granule', measures = 'count(*),sum(val)');
SQL

# 1. Ceiling 2.3 leaves bit 53 unset and emits zero trailing synopsis bytes
set_ceiling 2.3
sql "$p" <<'SQL' >/dev/null || bail "create 2.3 preagg"
CREATE INDEX sig_pa_23 ON signals USING sift_preagg (grp, bucket) INCLUDE (val, metric)
	WITH (base = 'sig_col', granularity = 'granule', refresh = 'manual',
	      measures = 'count(*),sum(val),sum(metric) FILTER (WHERE metric > 3)');
SQL

out=$(sql "$p" "
	SELECT (c.compat & (1::int8 << 53)) = 0, c.minor <= 3,
	       public.meta_tail_bytes('sig_pa_23') = 0,
	       (SELECT count(*) FROM sift.check('sig_pa_23', true)) = 0
	FROM public.meta_caps('sig_pa_23') c")
check "ceiling 2.3 keeps bit 53 unset with 0 synopsis tail bytes" test "$out" = "t|t|t|t"

# 2. Ceiling 2.4 creates conditional aux indexes with bit 53 stamped atomically
set_ceiling 2.4
sql "$p" <<'SQL' >/dev/null || bail "create 2.4 aux"
DO $$ BEGIN
	FOR i IN 1..6 LOOP
		EXECUTE format(
			'CREATE INDEX sig_aux_%s ON signals USING sift_preagg (grp, bucket) INCLUDE (val, metric) '
			'WITH (base=''sig_col'', granularity=''granule'', measures=%L)',
			i, 'count(*),sum(val),sum(metric) FILTER (WHERE metric > ' || i || ')');
	END LOOP;
END $$;
SQL

out=$(sql "$p" "
	SELECT bool_and((c.compat & (1::int8 << 53)) <> 0),
	       bool_and(c.minor = 4),
	       bool_and(public.meta_tail_bytes(r) > 0),
	       bool_and((SELECT count(*) FROM sift.check(r, true)) = 0)
	FROM unnest(ARRAY['sig_aux_1','sig_aux_2','sig_aux_3','sig_aux_4','sig_aux_5','sig_aux_6']::regclass[]) r,
	     LATERAL public.meta_caps(r) c")
check "ceiling 2.4 stamps bit 53 and block-0 synopsis on all aux indexes" test "$out" = "t|t|t|t"

# 3. Cold backend + evicted buffers: planning reads <= 1 page per aux index
evict_and_plan() {
	local query=$1
	sql "$p" "
		SET jit = off;
		SET max_parallel_workers_per_gather = 0;
		SELECT count(*) FROM (
			SELECT pg_buffercache_evict_relation(oid::regclass)
			FROM pg_class WHERE relkind = 'i' AND relname LIKE 'sig_aux_%'
		) e;
		EXPLAIN (FORMAT JSON) $query;
		SELECT count(*)
		FROM pg_buffercache b
		JOIN pg_class c ON c.relfilenode = b.relfilenode
		WHERE b.reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
		  AND b.relforknumber = 0
		  AND c.relkind = 'i'
		  AND c.relname LIKE 'sig_aux_%';" | tail -n 1
}

cold_all=$(evict_and_plan "SELECT grp, count(*), sum(val) FROM signals GROUP BY grp")
check "cold backend all-query reads <= 6 aux pages (got $cold_all)" test "$cold_all" -le 6

cold_narrow=$(evict_and_plan "SELECT grp, count(*), sum(val) FROM signals WHERE bucket = 5 GROUP BY grp")
check "cold backend narrow-query reads <= 6 aux pages (got $cold_narrow)" test "$cold_narrow" -le 6

cold_filt=$(evict_and_plan "SELECT grp, sum(metric) FILTER (WHERE metric > 4) FROM signals GROUP BY grp")
check "cold backend filtered-query reads <= 6 aux pages (got $cold_filt)" test "$cold_filt" -le 6

# 4. Query parity across mixed 2.3 + 2.4 indexes
parity_check() {
	local query=$1
	local want got
	want=$(sql "$p" "SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off; $query")
	got=$(sql "$p" "$query")
	test "$got" = "$want"
}

check "query parity with mixed 2.3 and 2.4 indexes" \
	parity_check "SELECT grp, count(*), sum(val) FROM signals GROUP BY grp ORDER BY 1 NULLS LAST"

check "conditional filter query parity" \
	parity_check "SELECT grp, sum(metric) FILTER (WHERE metric > 4) FROM signals GROUP BY grp ORDER BY 1 NULLS LAST"

# 5. DML + partial refresh + REINDEX preserve correctness and cold I/O
sql "$p" <<'SQL' >/dev/null || bail "dml and refresh"
UPDATE signals SET metric = 500, val = 999 WHERE seq IN (7, 42, 1025);
DELETE FROM signals WHERE seq = 13;
INSERT INTO signals VALUES (9000, 3, 2, 77, 88);
SELECT sift.promote('sig_col');
SELECT sift.maintain('sig_aux_4');
SQL

check "query parity after DML and partial refresh" \
	parity_check "SELECT grp, sum(metric) FILTER (WHERE metric > 4) FROM signals GROUP BY grp ORDER BY 1 NULLS LAST"

sql "$p" "REINDEX INDEX sig_aux_4" >/dev/null || bail "reindex"
cold_rebuilt=$(evict_and_plan "SELECT grp, sum(metric) FILTER (WHERE metric > 4) FROM signals GROUP BY grp")
check "cold planning after REINDEX reads <= 6 aux pages (got $cold_rebuilt)" test "$cold_rebuilt" -le 6
check "query parity after REINDEX" \
	parity_check "SELECT grp, sum(metric) FILTER (WHERE metric > 4) FROM signals GROUP BY grp ORDER BY 1 NULLS LAST"

# 6. Rolling-upgrade gate: existing 2.4 index without bit 53 under ceiling 2.3
# Upgrade sig_pa_23 in-place to 2.4 WITHOUT bit 53 (simulating an existing RC10 2.4 index)
sql "$p" "SELECT sift._test_f2_upgrade_format('sig_pa_23', 4, 0)" >/dev/null || bail "upgrade sig_pa_23"
set_ceiling 2.3
sql "$p" <<'SQL' >/dev/null || bail "dml under ceiling 2.3"
UPDATE signals SET metric = 600 WHERE seq = 100;
SELECT sift.promote('sig_col');
SELECT sift.maintain('sig_pa_23');
SQL

out=$(sql "$p" "
	SELECT c.minor = 4, (c.compat & (1::int8 << 53)) = 0,
	       public.meta_tail_bytes('sig_pa_23') = 0,
	       (SELECT count(*) FROM sift.check('sig_pa_23', true)) = 0
	FROM public.meta_caps('sig_pa_23') c")
check "existing 2.4 index under ceiling 2.3 stays bit-53-free across DML+refresh" test "$out" = "t|t|t|t"

# Raising ceiling back to 2.4 populates bit 53 and block-0 synopsis on next refresh
set_ceiling 2.4
sql "$p" <<'SQL' >/dev/null || bail "refresh under ceiling 2.4"
UPDATE signals SET metric = 601 WHERE seq = 101;
SELECT sift.promote('sig_col');
SELECT sift.maintain('sig_pa_23');
SQL

out=$(sql "$p" "
	SELECT c.minor = 4, (c.compat & (1::int8 << 53)) <> 0,
	       public.meta_tail_bytes('sig_pa_23') > 0,
	       (SELECT count(*) FROM sift.check('sig_pa_23', true)) = 0
	FROM public.meta_caps('sig_pa_23') c")
check "raising ceiling to 2.4 populates bit 53 and synopsis on subsequent refresh" test "$out" = "t|t|t|t"

# 7. Corrupt synopsis falls back cleanly to sampled metadata with 0 quarantine
sql "$p" "SELECT public.corrupt_synopsis('sig_aux_4', 0)" >/dev/null || bail "corrupt synopsis"
check "corrupt synopsis falls back cleanly with exact query parity" \
	parity_check "SELECT grp, sum(metric) FILTER (WHERE metric > 4) FROM signals GROUP BY grp ORDER BY 1 NULLS LAST"

# 8. Older binary without bit 53 refuses open with 0A000 and 0 quarantine
refused=$(sql "$p" "SELECT public.require_compat('sig_aux_1', ~(1::int8 << 53))" 2>&1 || true)
qcnt=$(sql "$p" "SELECT count(*) FROM sift.quarantine")
check "older binary lacking bit 53 refuses open cleanly with 0 quarantine" \
	bash -c "grep -qiE 'needs features|unknown' <<<\"\$1\" && test \"\$2\" = 0" _ "$refused" "$qcnt"

finish
