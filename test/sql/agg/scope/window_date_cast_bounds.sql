-- Scope aggregate time windows across DATE/TIMESTAMP/TIMESTAMPTZ: runtime-stable expressions, $1/$2 params, cross-type bounds,
-- multiple bounds / BETWEEN / commuted ops, empty intersections, NULL, -infinity/infinity, DST boundaries, and date_trunc('month', ...)::date.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
DO $$ BEGIN IF current_setting('sift.async_maintenance', true) IS NOT NULL THEN PERFORM set_config('sift.async_maintenance', 'off', false); END IF; END $$;

CREATE TABLE wd_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (member_id, key_id)) WITH (autovacuum_enabled = false);
INSERT INTO wd_pairs SELECT m, 1 + m % 4 FROM generate_series(1, 40) m;
INSERT INTO wd_pairs SELECT m, 1 + (m + 1) % 4 FROM generate_series(1, 40, 5) m;

-- Facts across 2018-10..2019-03 and 2025-01..2025-12 (covering both Sao_Paulo 2018/2019 and New_York 2025 DST transitions) plus NULLs
CREATE TABLE wd_d (id int PRIMARY KEY, member_id int NOT NULL, event_date date, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wd_d
SELECT g, 1 + g % 40,
	CASE
		WHEN g % 53 = 0 THEN NULL
		WHEN g <= 200 THEN DATE '2018-11-01' + (g % 15)
		WHEN g <= 400 THEN DATE '2019-02-12' + (g % 12)
		ELSE DATE '2025-01-01' + (g % 360)
	END,
	(g * 17) % 100 - 20
FROM generate_series(1, 4000) g;
CREATE INDEX wd_d_ix ON wd_d USING sift_col (id, member_id, event_date, amount)
	WITH (scope = 'key_id: member_id -> wd_pairs(member_id, key_id)');

CREATE TABLE wd_ts (id int PRIMARY KEY, member_id int NOT NULL, event_ts timestamp, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wd_ts
SELECT g, 1 + g % 40,
	CASE
		WHEN g % 53 = 0 THEN NULL
		WHEN g <= 400 THEN TIMESTAMP '2025-03-08 22:00:00' + (g % 48) * interval '15 minutes'
		WHEN g <= 800 THEN TIMESTAMP '2025-11-01 22:00:00' + (g % 48) * interval '15 minutes'
		ELSE TIMESTAMP '2025-01-01 00:00:00' + (g % 8640) * interval '1 hour'
	END,
	(g * 19) % 100 - 15
FROM generate_series(1, 4000) g;
CREATE INDEX wd_ts_ix ON wd_ts USING sift_col (id, member_id, event_ts, amount)
	WITH (scope = 'key_id: member_id -> wd_pairs(member_id, key_id)');

CREATE TABLE wd_tz (id int PRIMARY KEY, member_id int NOT NULL, event_tz timestamptz, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wd_tz
SELECT g, 1 + g % 40,
	CASE
		WHEN g % 53 = 0 THEN NULL
		WHEN g = 1 THEN TIMESTAMPTZ '-infinity'
		WHEN g = 2 THEN TIMESTAMPTZ 'infinity'
		WHEN g <= 400 THEN TIMESTAMPTZ '2025-03-09 04:00:00+00' + (g % 48) * interval '15 minutes'
		WHEN g <= 800 THEN TIMESTAMPTZ '2025-11-02 04:00:00+00' + (g % 48) * interval '15 minutes'
		ELSE TIMESTAMPTZ '2025-01-01 00:00:00+00' + (g % 8640) * interval '1 hour'
	END,
	(g * 23) % 100 - 10
FROM generate_series(1, 4000) g;
CREATE INDEX wd_tz_ix ON wd_tz USING sift_col (id, member_id, event_tz, amount)
	WITH (scope = 'key_id: member_id -> wd_pairs(member_id, key_id)');

VACUUM (ANALYZE) wd_pairs, wd_d, wd_ts, wd_tz;

CREATE FUNCTION wd_stable_date(d text) RETURNS date LANGUAGE sql STABLE AS $$ SELECT d::date $$;
CREATE FUNCTION wd_null_date() RETURNS date LANGUAGE plpgsql STABLE AS $$ BEGIN RETURN NULL; END $$;

CREATE FUNCTION wd_check(q text, OUT planned bool, OUT summary bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE l text; a text; b text;
BEGIN
	planned := false;
	summary := false;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		planned := planned OR l ~ 'Custom Scan \(Sift Scope Summary\)';
		summary := summary OR l ~ 'Scope Source: Stored summary';
	END LOOP;
	EXECUTE 'SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (' || q || ') x' INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (' || q || ') x' INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	same := a IS NOT DISTINCT FROM b;
END $$;

-- 1. Runtime-stable relative expressions (CURRENT_DATE, now(), STABLE SQL functions)
SELECT label, (wd_check(q)).* FROM (VALUES
	('date CURRENT_DATE anchor',
	 'SELECT count(*), sum(f.amount), min(f.amount), max(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= (CURRENT_DATE - (CURRENT_DATE - DATE ''2025-02-05'')) AND f.event_date < (CURRENT_DATE - (CURRENT_DATE - DATE ''2025-04-20''))'),
	('tz now() anchor',
	 'SELECT count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_tz >= (now() - (now() - TIMESTAMPTZ ''2025-02-05 06:00:00+00'')) AND f.event_tz < (now() - (now() - TIMESTAMPTZ ''2025-04-20 18:00:00+00''))'),
	('stable sql func',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 3 AND f.event_date >= wd_stable_date(''2025-03-01'') AND f.event_date <= wd_stable_date(''2025-05-15'')')
) v(label, q) ORDER BY label;

-- 2. Cross-type datetime bounds, BETWEEN, commuted ops, multiple bounds, and empty intersections
SELECT label, (wd_check(q)).* FROM (VALUES
	('date vs ts non-midnight',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date > TIMESTAMP ''2025-02-10 00:00:00'' AND f.event_date <= TIMESTAMP ''2025-04-10 12:30:00'''),
	('date vs ts commuted BETWEEN-like',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND TIMESTAMP ''2025-02-10 00:00:00'' <= f.event_date AND TIMESTAMP ''2025-04-10 00:00:00'' > f.event_date'),
	('date vs tz',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_date >= TIMESTAMPTZ ''2025-02-10 00:00:00+00'' AND f.event_date < TIMESTAMPTZ ''2025-04-10 00:00:01+00'''),
	('ts vs date BETWEEN',
	 'SELECT count(*), sum(f.amount) FROM wd_ts f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_ts BETWEEN DATE ''2025-02-10'' AND DATE ''2025-04-10'''),
	('ts vs tz',
	 'SELECT count(*), sum(f.amount) FROM wd_ts f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_ts > TIMESTAMPTZ ''2025-02-10 03:00:00+00'' AND f.event_ts <= TIMESTAMPTZ ''2025-04-10 21:00:00+00'''),
	('tz vs date and ts',
	 'SELECT count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 3 AND f.event_tz >= DATE ''2025-02-10'' AND f.event_tz < TIMESTAMP ''2025-04-10 15:00:00'''),
	('multiple bounds tightened',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= DATE ''2025-01-15'' AND f.event_date > DATE ''2025-02-10'' AND f.event_date <= DATE ''2025-05-01'' AND f.event_date < DATE ''2025-04-05'''),
	('empty intersection ungrouped',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= DATE ''2025-04-10'' AND f.event_date < DATE ''2025-03-10'''),
	('empty intersection grouped',
	 'SELECT p.key_id, count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date > DATE ''2025-03-10'' AND f.event_date <= DATE ''2025-03-10'' GROUP BY p.key_id')
) v(label, q) ORDER BY label;

-- 3. NULL bounds and -infinity / infinity bounds
SELECT label, (wd_check(q)).* FROM (VALUES
	('null bound runtime ungrouped',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= wd_null_date() AND f.event_date < DATE ''2025-04-01'''),
	('null bound runtime grouped',
	 'SELECT p.key_id, count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= DATE ''2025-02-01'' AND f.event_date < wd_null_date() GROUP BY p.key_id'),
	('date -inf..+inf',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= DATE ''-infinity'' AND f.event_date <= DATE ''infinity'''),
	('tz -inf..+inf incl',
	 'SELECT count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_tz >= TIMESTAMPTZ ''-infinity'' AND f.event_tz <= TIMESTAMPTZ ''infinity'''),
	('tz -inf..+inf excl by month',
	 'SELECT date_trunc(''month'', f.event_tz), count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_tz > TIMESTAMPTZ ''-infinity'' AND f.event_tz < TIMESTAMPTZ ''infinity'' GROUP BY 1'),
	('tz <= -inf by month',
	 'SELECT date_trunc(''month'', f.event_tz), count(*) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_tz <= TIMESTAMPTZ ''-infinity'' GROUP BY 1'),
	('tz >= +inf fallback',
	 'SELECT count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_tz >= TIMESTAMPTZ ''infinity'''),
	('tz > +inf empty',
	 'SELECT count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_tz > TIMESTAMPTZ ''infinity'''),
	('tz < -inf by month empty',
	 'SELECT date_trunc(''month'', f.event_tz), count(*) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_tz < TIMESTAMPTZ ''-infinity'' GROUP BY 1'),
	('wide -inf..2025 fallback',
	 'SELECT count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_tz > TIMESTAMPTZ ''-infinity'' AND f.event_tz < TIMESTAMPTZ ''2025-03-01 00:00:00+00''')
) v(label, q) ORDER BY label;

-- 4. Prepared statements ($1/$2) under both custom and generic plans
CREATE FUNCTION wd_param_check(stmt_name text, lo text, hi text, OUT planned bool, OUT summary bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE l text; a text; b text; q_exec text; q_lit text;
BEGIN
	planned := false;
	summary := false;
	q_exec := format('EXECUTE %I (%L, %L)', stmt_name, lo, hi);
	q_lit := format('SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= %L::timestamptz AND f.event_date < %L::timestamptz', lo, hi);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q_exec LOOP
		planned := planned OR l ~ 'Custom Scan \(Sift Scope Summary\)';
		summary := summary OR l ~ 'Scope Source: Stored summary';
	END LOOP;
	EXECUTE format('CREATE TEMP TABLE wd_on ON COMMIT DROP AS %s', q_exec);
	SELECT coalesce(string_agg(x::text, '|' ORDER BY x::text), '<empty>') INTO a FROM wd_on x;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('CREATE TEMP TABLE wd_off ON COMMIT DROP AS %s', q_lit);
	SELECT coalesce(string_agg(x::text, '|' ORDER BY x::text), '<empty>') INTO b FROM wd_off x;
	PERFORM set_config('sift.enable_agg', 'on', true);
	DROP TABLE wd_on, wd_off;
	same := a IS NOT DISTINCT FROM b;
END $$;

PREPARE p_win (timestamptz, timestamptz) AS
SELECT count(*), sum(f.amount)
FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id
WHERE p.key_id = 1 AND f.event_date >= $1 AND f.event_date < $2;

SET plan_cache_mode = force_generic_plan;
SELECT tag, (wd_param_check('p_win', lo, hi)).* FROM (VALUES
	('normal', '2025-02-05 00:00:00+00', '2025-04-20 00:00:00+00'),
	('reversed', '2025-04-20 00:00:00+00', '2025-02-05 00:00:00+00'),
	('null_lo', NULL, '2025-04-20 00:00:00+00'),
	('null_hi', '2025-02-05 00:00:00+00', NULL),
	('inf_bounds', '-infinity', 'infinity')
) v(tag, lo, hi) ORDER BY tag;
SET plan_cache_mode = auto;
DEALLOCATE p_win;

-- 5. DST boundary dates across America/New_York and America/Sao_Paulo
SET TimeZone = 'America/New_York';
SELECT label, (wd_check(q)).* FROM (VALUES
	('ny date vs tz spring',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= TIMESTAMPTZ ''2025-03-09 00:00:00 America/New_York'' AND f.event_date < TIMESTAMPTZ ''2025-03-10 04:00:00 America/New_York'''),
	('ny ts vs tz spring across gap',
	 'SELECT count(*), sum(f.amount) FROM wd_ts f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_ts >= TIMESTAMPTZ ''2025-03-09 01:30:00 America/New_York'' AND f.event_ts < TIMESTAMPTZ ''2025-03-09 04:30:00 America/New_York'''),
	('ny ts vs tz spring inside gap fallback',
	 'SELECT count(*), sum(f.amount) FROM wd_ts f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_ts >= TIMESTAMPTZ ''2025-03-09 03:30:00 America/New_York'' AND f.event_ts < TIMESTAMPTZ ''2025-03-09 05:00:00 America/New_York'''),
	('ny ts vs tz fall back inside skipped utc',
	 'SELECT count(*), sum(f.amount) FROM wd_ts f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_ts >= TIMESTAMPTZ ''2025-11-02 05:30:00+00'' AND f.event_ts < TIMESTAMPTZ ''2025-11-02 08:00:00+00'''),
	('ny ts vs tz fall back after',
	 'SELECT count(*), sum(f.amount) FROM wd_ts f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_ts >= TIMESTAMPTZ ''2025-11-02 01:30:00-05'' AND f.event_ts < TIMESTAMPTZ ''2025-11-02 06:00:00-05'''),
	('ny tz vs date and ts',
	 'SELECT count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_tz >= DATE ''2025-03-09'' AND f.event_tz < TIMESTAMP ''2025-11-02 01:30:00''')
) v(label, q) ORDER BY label;

SET TimeZone = 'America/Sao_Paulo';
SELECT label, (wd_check(q)).* FROM (VALUES
	('sp date vs tz midnight spring',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= TIMESTAMPTZ ''2018-11-04 03:00:00+00'' AND f.event_date <= TIMESTAMPTZ ''2018-11-05 02:00:00+00'''),
	('sp date vs tz midnight fall',
	 'SELECT count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= TIMESTAMPTZ ''2019-02-17 02:30:00+00'' AND f.event_date < TIMESTAMPTZ ''2019-02-18 03:00:00+00''')
) v(label, q) ORDER BY label;

-- 6. date_trunc('month', ...)::date (type = date, Sift Scope Summary, Stored summary when timezone-safe, parity)
SET TimeZone = 'UTC';
SELECT pg_typeof(date_trunc('month', f.event_date)::date) AS date_trunc_type
FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id
WHERE p.key_id = 1 GROUP BY date_trunc('month', f.event_date)::date LIMIT 1;

SELECT label, (wd_check(q)).* FROM (VALUES
	('utc date::date',
	 'SELECT date_trunc(''month'', f.event_date)::date, count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= DATE ''2025-02-01'' AND f.event_date < DATE ''2025-05-01'' GROUP BY 1'),
	('utc ts::date',
	 'SELECT date_trunc(''month'', f.event_ts)::date, count(*), sum(f.amount) FROM wd_ts f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_ts >= TIMESTAMP ''2025-02-01'' AND f.event_ts < TIMESTAMP ''2025-05-01'' GROUP BY 1'),
	('utc tz::date',
	 'SELECT date_trunc(''month'', f.event_tz)::date, count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 3 AND f.event_tz >= TIMESTAMPTZ ''2025-02-01+00'' AND f.event_tz < TIMESTAMPTZ ''2025-05-01+00'' GROUP BY 1'),
	('utc tz at utc::date',
	 'SELECT date_trunc(''month'', f.event_tz, ''UTC'')::date, count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 3 AND f.event_tz >= TIMESTAMPTZ ''2025-02-01+00'' AND f.event_tz < TIMESTAMPTZ ''2025-05-01+00'' GROUP BY 1')
) v(label, q) ORDER BY label;

SET TimeZone = 'America/New_York';
SELECT label, (wd_check(q)).* FROM (VALUES
	('ny date::date',
	 'SELECT date_trunc(''month'', f.event_date)::date, count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= DATE ''2025-02-01'' AND f.event_date < DATE ''2025-05-01'' GROUP BY 1'),
	('ny date::ts::date',
	 'SELECT date_trunc(''month'', f.event_date::timestamp)::date, count(*), sum(f.amount) FROM wd_d f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.event_date >= DATE ''2025-02-01'' AND f.event_date < DATE ''2025-05-01'' GROUP BY 1'),
	('ny ts::date',
	 'SELECT date_trunc(''month'', f.event_ts)::date, count(*), sum(f.amount) FROM wd_ts f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.event_ts >= TIMESTAMP ''2025-02-01'' AND f.event_ts < TIMESTAMP ''2025-05-01'' GROUP BY 1'),
	('ny tz::date fallback',
	 'SELECT date_trunc(''month'', f.event_tz)::date, count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 3 AND f.event_tz >= TIMESTAMPTZ ''2025-02-01+00'' AND f.event_tz < TIMESTAMPTZ ''2025-05-01+00'' GROUP BY 1'),
	('ny tz at utc::date',
	 'SELECT date_trunc(''month'', f.event_tz, ''UTC'')::date, count(*), sum(f.amount) FROM wd_tz f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 3 AND f.event_tz >= TIMESTAMPTZ ''2025-02-01+00'' AND f.event_tz < TIMESTAMPTZ ''2025-05-01+00'' GROUP BY 1')
) v(label, q) ORDER BY label;

SET TimeZone = 'UTC';
DROP FUNCTION wd_check(text), wd_param_check(text, text, text), wd_stable_date(text), wd_null_date();
DROP TABLE wd_d, wd_ts, wd_tz, wd_pairs;
DROP EXTENSION pg_sift;
