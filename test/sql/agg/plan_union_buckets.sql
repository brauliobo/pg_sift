-- Wide UNION ALL of scalar aggregates with identical measures over equality
-- constants collapses before recursive leaf planning into one key-restricted
-- grouped aggregate left-joined back to the ordered arm list, while preserving
-- multiplicity, NULL/absent keys, common filters, HAVING, UNION distinct,
-- per-arm filters, volatile counts, raising expressions, and cheaper tiny probes.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET default_statistics_target = 300;

CREATE TEMP TABLE pulses (seq int PRIMARY KEY, bank int, lane int, volts int);
INSERT INTO pulses
SELECT i, CASE WHEN i % 509 <> 0 THEN i % 64 END, i % 100, CASE WHEN i % 31 <> 0 THEN i % 500 END
FROM generate_series(1, 16384) i;
CREATE INDEX pulse_col ON pulses USING sift_col (seq, bank, lane, volts) WITH (key_order = 'bank,seq');
VACUUM (FREEZE, ANALYZE) pulses;

CREATE TEMP TABLE samples (
	label text, shape text, kib int NOT NULL,
	agg int, heap int, col int, records int,
	PRIMARY KEY (label, shape)
);

CREATE FUNCTION pg_temp.measure(tag text, original text, compact text DEFAULT NULL)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	kind text;
	dest text;
	j jsonb;
	cfg text;
	cmd text;
	records int;
BEGIN
	FOREACH kind IN ARRAY ARRAY['native', 'original', 'compact'] LOOP
		IF kind = 'compact' AND compact IS NULL THEN CONTINUE; END IF;
		dest := CASE WHEN kind = 'native' THEN 'expected' ELSE 'actual' END;
		cfg := CASE WHEN kind = 'native' THEN 'off' ELSE 'on' END;
		PERFORM set_config('sift.enable_agg', cfg, true),
				set_config('sift.enable_scan', cfg, true),
				set_config('sift.enable_col_scan', cfg, true);
		cmd := CASE WHEN kind = 'compact' THEN compact ELSE original END;
		EXECUTE 'EXPLAIN (ANALYZE, MEMORY, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE ' || dest || ' AS ' || cmd INTO j;
		EXECUTE 'SELECT count(*) FROM ' || dest INTO records;
		IF kind = 'native' AND jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift" || @."Index Name"=="pulse_col")') THEN
			RAISE EXCEPTION '%: accelerated reference', tag;
		END IF;
		INSERT INTO samples
		SELECT tag, kind, (j #>> '{0,Planning,Memory Used}')::int,
			   coalesce(sum(loops) FILTER (WHERE node ->> 'Custom Plan Provider' LIKE 'Sift %Aggregate'), 0),
			   coalesce(sum(loops) FILTER (WHERE node ->> 'Relation Name' = 'pulses' AND node ->> 'Index Name' IS DISTINCT FROM 'pulse_col'), 0),
			   coalesce(sum(loops) FILTER (WHERE node ->> 'Index Name' = 'pulse_col'), 0),
			   records
		FROM jsonb_path_query(j, 'strict $.** ? (@."Actual Loops" > 0)') node,
			 LATERAL (SELECT (node ->> 'Actual Loops')::int loops) l;
		IF kind <> 'native' THEN
			IF EXISTS ((TABLE actual EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE actual)) THEN
				RAISE EXCEPTION '%/%: rows differ', tag, kind;
			END IF;
			DROP TABLE actual;
		END IF;
	END LOOP;
	DROP TABLE expected;
END $$;

CREATE TEMP SEQUENCE counter;

DO $$
DECLARE
	t record;
	arm text;
	q text;
	keys text;
	compact text;
	allowed text;
	extra text;
	mode text;
	total bigint;
BEGIN
	FOR t IN SELECT * FROM (VALUES
		('tiny', 2, 2), ('medium', 16, 16), ('dense', 32, 32), ('repeat', 32, 4), ('absent', 24, 24),
		('duplicate', 24, 8), ('restricted', 24, 24), ('having', 8, 8), ('distinct', 8, 4), ('different', 8, 8)
	) s(label, n, span) LOOP
		extra := CASE WHEN t.label = 'restricted' THEN ' AND lane >= 50' ELSE '' END;
		arm := 'SELECT %s AS pin, sum(volts) AS total, count(*) AS n FROM pulses WHERE bank = %s' || extra ||
			   CASE WHEN t.label = 'having' THEN ' HAVING count(*) > 250' ELSE '' END;
		WITH branches AS (
			SELECT i,
				   CASE WHEN t.label IN ('distinct', 'duplicate') THEN i % t.span ELSE i END pin,
				   CASE WHEN t.label = 'absent' AND i % 3 = 0 THEN 'NULL::int'
						WHEN t.label IN ('absent', 'having') AND i % 2 = 0 THEN (i + 1024)::text
						ELSE (i % t.span)::text END bank
			FROM generate_series(1, t.n) i
		)
		SELECT string_agg(format(arm, pin, bank) ||
			   CASE WHEN t.label = 'different' THEN ' AND lane < ' || i * 5 ELSE '' END,
			   CASE WHEN t.label = 'distinct' THEN ' UNION ' ELSE ' UNION ALL ' END ORDER BY i),
			   string_agg(format('(%s,%s)', pin, bank), ',' ORDER BY i),
			   string_agg(bank, ',' ORDER BY i)
			   INTO q, keys, allowed FROM branches;
		compact := CASE WHEN t.label NOT IN ('having', 'distinct', 'different') THEN
			format('SELECT k.pin, a.total, coalesce(a.n, 0) n FROM (VALUES %s) k(pin, bank) LEFT JOIN
					(SELECT bank, sum(volts) total, count(*) n FROM pulses WHERE bank IN (%s)%s GROUP BY bank) a USING (bank)',
				   keys, allowed, extra) END;
		PERFORM pg_temp.measure(t.label, q, compact);
	END LOOP;

	SELECT string_agg(format('SELECT %s pin, sum(1/(seq-63)) total FROM pulses WHERE bank = %s', i, i % 4),
					  ' UNION ALL ' ORDER BY i)
	INTO q FROM generate_series(1, 24) i;
	PERFORM pg_temp.measure('excluded', q);

	FOREACH mode IN ARRAY ARRAY['off', 'on'] LOOP
		PERFORM set_config('sift.enable_agg', mode, true),
				set_config('sift.enable_scan', mode, true),
				set_config('sift.enable_col_scan', mode, true);
		ALTER SEQUENCE counter RESTART;
		EXECUTE 'SELECT max(t) FROM (
			SELECT sum(nextval(''counter'')) t FROM pulses WHERE bank = 1 UNION ALL
			SELECT sum(nextval(''counter'')) FROM pulses WHERE bank = 1) u';
		SELECT count(*) * 2 INTO total FROM pulses WHERE bank = 1;
		IF currval('counter') <> total THEN
			RAISE EXCEPTION 'Volatile calls changed for %', mode;
		END IF;
		BEGIN
			EXECUTE 'SELECT sum(1/(seq-65)) FROM pulses WHERE bank = 0 UNION ALL
					 SELECT sum(1/(seq-65)) FROM pulses WHERE bank = 1';
			RAISE EXCEPTION 'Expected division by zero with %', mode;
		EXCEPTION WHEN division_by_zero THEN NULL;
		END;
	END LOOP;
END $$;

SELECT a.label, a.records, a.agg, a.col, a.heap,
	   a.kib <= 2 * greatest(n.kib, b.kib) + 128 AND a.agg = 1 AND a.heap + a.col = 0 AS bounded
FROM samples a
JOIN samples b USING (label)
JOIN samples n USING (label)
WHERE a.shape = 'original' AND b.shape = 'compact' AND n.shape = 'native'
ORDER BY a.label;

SELECT label, records
FROM samples
WHERE shape = 'original' AND label IN ('having', 'distinct', 'different', 'excluded')
ORDER BY label;

-- Selective tiny probes stay on B-tree index probes when cheaper than grouped scan.
CREATE INDEX pulse_bank_volts_bt ON pulses (bank, volts);
ANALYZE pulses;
SELECT pg_temp.measure('tiny_bt',
	'SELECT 1 AS pin, sum(volts) AS total, count(*) AS n FROM pulses WHERE bank = 1001 ' ||
	'UNION ALL SELECT 2 AS pin, sum(volts) AS total, count(*) AS n FROM pulses WHERE bank = 1002');

SELECT label, records, agg = 0 AS kept_tiny_probes
FROM samples
WHERE shape = 'original' AND label = 'tiny_bt';

DROP TABLE samples, pulses;
DROP SEQUENCE counter;
