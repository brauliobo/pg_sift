-- Permanent neutral regression test: two-hop pending-grant fan-out cost pricing and selective ordered page pricing.
-- Verifies that high-fanout pending indirect edits price reverse two-hop lookup work fairly against raw Sift
-- while clean two-hop reads and selective ordered pages keep stored summaries / Top-N with exact parity.
\set ECHO none
\set ON_ERROR_STOP on
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE TABLE spc_ports (bank int NOT NULL, port int NOT NULL, tomb date);
CREATE UNIQUE INDEX spc_by_bank ON spc_ports (bank, port) WHERE tomb IS NULL;
CREATE INDEX spc_by_port ON spc_ports (port, bank) WHERE tomb IS NULL;

CREATE TABLE spc_grants (panel int NOT NULL, port int, bank int, tomb date);
CREATE INDEX spc_d ON spc_grants (port, panel) WHERE tomb IS NULL;
CREATE INDEX spc_g ON spc_grants (bank, panel) WHERE tomb IS NULL;

INSERT INTO spc_ports SELECT i / 32, i, NULL FROM generate_series(0, 1023) i;
INSERT INTO spc_grants SELECT k + i * 16, NULL, i, NULL
FROM generate_series(0, 31) i CROSS JOIN generate_series(1, 16) k;
INSERT INTO spc_grants VALUES (1, 0, NULL, NULL);

CREATE INDEX spc_ports_log ON spc_ports USING sift_col (bank, port) WITH (track_changes = 'ctid');
CREATE INDEX spc_grants_log ON spc_grants USING sift_col (panel, port, bank) WITH (track_changes = 'ctid');

CREATE TABLE spc_samples (
	id int PRIMARY KEY,
	port int NOT NULL,
	stamp date NOT NULL,
	source int NOT NULL,
	amp int NOT NULL,
	tomb date
);
INSERT INTO spc_samples
SELECT i, (i / 32) % 1024, DATE '2010-01-01' + (i % 32) * 7, i % 5, i % 11,
       CASE WHEN i % 17 = 0 THEN DATE '2010-02-02' END
FROM generate_series(0, 32767) i;

VACUUM (FREEZE, ANALYZE) spc_samples, spc_ports, spc_grants;

CREATE INDEX spc_samples_col ON spc_samples USING sift_col (id, port, stamp, source, amp, tomb)
	WITH (key_order = 'port, stamp', preagg = 'basic');
CREATE INDEX spc_by_panel ON spc_samples USING sift_scope (port, stamp)
	WITH (
		base = 'spc_samples_col',
		pairs = 'spc_grants(port, panel) using spc_d | spc_grants(bank, panel) using spc_g via spc_ports(bank, port) using spc_by_bank',
		dims = 'source',
		measures = 'source, amp',
		refresh = 'manual'
	) WHERE tomb IS NULL;

CREATE VIEW spc_panel_ports AS
	SELECT port, panel FROM spc_grants WHERE tomb IS NULL AND port IS NOT NULL
	UNION
	SELECT p.port, a.panel FROM spc_grants a JOIN spc_ports p USING (bank)
	WHERE a.tomb IS NULL AND p.tomb IS NULL;

CREATE FUNCTION pg_temp.check_case(
	label text,
	q text,
	ctrl_q text,
	check_order boolean DEFAULT false,
	check_budget boolean DEFAULT false
) RETURNS TABLE (
	case_name text,
	same boolean,
	provider text,
	scope_source text,
	within_budget boolean
) LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	p jsonb;
	n jsonb;
	ctrl_touches int;
	got_touches int;
	delta int;
BEGIN
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE 'CREATE TEMP TABLE _oracle AS ' || q;

	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_scan = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF, SIFT) CREATE TEMP TABLE _ctrl AS ' || ctrl_q INTO j;
	p := j#>'{0,Plan}';
	ctrl_touches := (p->>'Shared Hit Blocks')::int + (p->>'Shared Read Blocks')::int
	              + (p->>'Local Hit Blocks')::int + (p->>'Local Read Blocks')::int;

	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF, SIFT) CREATE TEMP TABLE _got AS ' || q INTO j;
	p := j#>'{0,Plan}';
	n := jsonb_path_query_first(p, 'strict $.** ? (exists(@."Custom Plan Provider") && @."Actual Loops" > 0)');
	got_touches := (p->>'Shared Hit Blocks')::int + (p->>'Shared Read Blocks')::int
	             + (p->>'Local Hit Blocks')::int + (p->>'Local Read Blocks')::int;

	SELECT count(*) INTO delta
	FROM ((TABLE _got EXCEPT ALL TABLE _oracle) UNION ALL (TABLE _oracle EXCEPT ALL TABLE _got)) d;
	IF check_order AND delta = 0 THEN
		IF (SELECT array_agg(id ORDER BY ctid) FROM _oracle) IS DISTINCT FROM (SELECT array_agg(id ORDER BY ctid) FROM _got) THEN
			delta := 1;
		END IF;
	END IF;

	DROP TABLE _oracle, _ctrl, _got;
	RETURN QUERY SELECT
		label,
		delta = 0,
		coalesce(n->>'Custom Plan Provider', 'native'),
		coalesce(n->>'Scope Source', ''),
		CASE WHEN check_budget THEN got_touches <= 2 * ctrl_touches + 40 ELSE true END;
END $$;

SELECT $$SELECT source, count(*) n, sum(amp) s FROM spc_samples WHERE tomb IS NULL AND port IN (SELECT port FROM spc_panel_ports WHERE panel = 1) GROUP BY source$$ AS agg_q \gset
SELECT $$SELECT source, count(*) n, sum(amp) s FROM spc_samples WHERE tomb IS NULL AND port IN (SELECT port FROM spc_panel_ports WHERE panel = 1 OFFSET 0) GROUP BY source$$ AS agg_ctrl \gset
SELECT $$SELECT id, stamp FROM spc_samples WHERE tomb IS NULL AND port IN (SELECT port FROM spc_panel_ports WHERE panel = 1) ORDER BY stamp DESC, id DESC LIMIT 20$$ AS page_q \gset
SELECT $$SELECT id, stamp FROM spc_samples WHERE tomb IS NULL AND port IN (SELECT port FROM spc_panel_ports WHERE panel = 1 OFFSET 0) ORDER BY stamp DESC, id DESC LIMIT 20$$ AS page_ctrl \gset

-- Clean initial: stored summary and stored Top-N
SELECT * FROM pg_temp.check_case('initial_agg', :'agg_q', :'agg_ctrl');
SELECT * FROM pg_temp.check_case('initial_page', :'page_q', :'page_ctrl', true);

-- Pending indirect add: falls back to cheaper Sift Aggregate / Ordered Scan within budget
INSERT INTO spc_ports VALUES (0, 200, NULL);
SELECT * FROM pg_temp.check_case('add_dirty_agg', :'agg_q', :'agg_ctrl', false, true);
SELECT * FROM pg_temp.check_case('add_dirty_page', :'page_q', :'page_ctrl', true, true);
SELECT busy FROM sift.maintain('spc_by_panel') \gset
SELECT * FROM pg_temp.check_case('add_clean_agg', :'agg_q', :'agg_ctrl');

-- Pending indirect revoke: falls back to cheaper Sift Aggregate within budget
UPDATE spc_ports SET tomb = DATE '2010-08-01' WHERE port = 0 AND bank = 0;
SELECT * FROM pg_temp.check_case('revoke_dirty_agg', :'agg_q', :'agg_ctrl', false, true);
SELECT busy FROM sift.maintain('spc_by_panel') \gset
SELECT * FROM pg_temp.check_case('revoke_clean_agg', :'agg_q', :'agg_ctrl');

-- Pending grant move: falls back to cheaper Sift Aggregate within budget
UPDATE spc_grants SET bank = 1 WHERE panel = 1 AND bank = 0;
SELECT * FROM pg_temp.check_case('move_dirty_agg', :'agg_q', :'agg_ctrl', false, true);
SELECT busy FROM sift.maintain('spc_by_panel') \gset
SELECT * FROM pg_temp.check_case('move_clean_agg', :'agg_q', :'agg_ctrl');
SELECT * FROM pg_temp.check_case('move_clean_page', :'page_q', :'page_ctrl', true);

DROP VIEW spc_panel_ports;
DROP TABLE spc_samples, spc_grants, spc_ports;
