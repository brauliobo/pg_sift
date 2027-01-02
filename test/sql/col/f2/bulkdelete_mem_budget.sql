-- f2_bulkdelete stays within maintenance_work_mem and flat between N and 10N rows
-- when deleting rows from a Format 2 sift_col index whose column-delta chain holds
-- move records for all updated rows.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '1MB';
SET work_mem = '1MB';

CREATE TEMP TABLE results (
	nrows int,
	peak bigint,
	budget bigint,
	matches bool,
	checks bigint
);

CREATE PROCEDURE record_scale(nrows int) LANGUAGE plpgsql AS $$
DECLARE
	p bigint;
	b bigint;
	s_on numeric;
	s_off numeric;
	c_on bigint;
	c_off bigint;
	chk bigint;
BEGIN
	EXECUTE 'DROP TABLE IF EXISTS bd_t CASCADE';
	EXECUTE 'CREATE TABLE bd_t (id int, tenant_id int, amount numeric, body text) WITH (autovacuum_enabled = false)';
	EXECUTE format(
		'INSERT INTO bd_t SELECT i, i %% 100, i %% 997, ''row '' || i FROM generate_series(1, %s) i',
		nrows
	);
	EXECUTE 'CREATE INDEX bd_t_col ON bd_t USING sift_col (tenant_id, amount, body)';
	COMMIT;
	EXECUTE 'UPDATE bd_t SET amount = amount + 1';
	COMMIT;
	EXECUTE 'UPDATE bd_t SET amount = amount + 1 WHERE id <= 400';
	COMMIT;
	PERFORM count(*) FROM sift._test_mem_highwater(true);
	EXECUTE 'DELETE FROM bd_t WHERE id % 4 <> 0';
	COMMIT;
	SELECT coalesce(max(peak), 0), coalesce(max(budget), 0)
	  INTO p, b
	  FROM sift._test_mem_highwater(false)
	 WHERE scope = 'f2_bulkdelete';
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT count(*), sum(amount) FROM bd_t' INTO c_on, s_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT count(*), sum(amount) FROM bd_t' INTO c_off, s_off;
	SELECT count(*) INTO chk FROM sift.check('bd_t_col', true);
	INSERT INTO results VALUES (nrows, p, b, c_on = c_off AND s_on = s_off, chk);
	EXECUTE 'DROP TABLE bd_t CASCADE';
	COMMIT;
END $$;

CALL record_scale(6000);
CALL record_scale(60000);

SELECT
	r1.peak > 0 AND r10.peak > 0 AS measured,
	r1.peak <= r1.budget AS n_within_budget,
	r10.peak <= r10.budget AS n10_within_budget,
	r10.peak <= (r1.peak * 5) / 4 + 65536 AS flat_n_to_10n,
	r1.matches AND r10.matches AS answers_match,
	r1.checks = 0 AND r10.checks = 0 AS index_clean
FROM results r1
JOIN results r10 ON r1.nrows = 6000 AND r10.nrows = 60000;

DROP PROCEDURE record_scale(int);
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
