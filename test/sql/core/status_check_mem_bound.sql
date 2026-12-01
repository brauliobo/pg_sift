-- sift.status(NULL) and sift.check(NULL) bound per-relation memory growth across 100 sift_table relations and obey statement_timeout cleanly on both Format 1 and Format 2.0.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;

CREATE ROLE sift_status_user LOGIN;
ALTER ROLE sift_status_user SET statement_timeout = 1;
GRANT USAGE ON SCHEMA sift TO sift_status_user;

DO $$
BEGIN
	FOR i IN 1..100 LOOP
		EXECUTE format('CREATE TABLE t_%s (k int, v int) USING sift_table', i);
		EXECUTE format('INSERT INTO t_%s SELECT g, g FROM generate_series(1, 500) g', i);
		PERFORM * FROM sift.maintain(format('t_%s', i)::regclass);
		EXECUTE format('GRANT SELECT, MAINTAIN ON t_%s TO sift_status_user', i);
	END LOOP;
END $$;

-- Warm relcache and bounded relation caches once before measuring per-call growth.
SELECT count(*) = 100 AS warmed_status FROM sift.status();
SELECT count(*) = 0 AS warmed_check FROM sift.check();

SELECT n = 100 AS status_rows_ok,
       (b1 - b0) < 512 * 1024 AS status_mem_bounded
FROM (SELECT sum(used_bytes) AS b0 FROM pg_backend_memory_contexts) q0,
     LATERAL (SELECT count(*) AS n FROM sift.status() WHERE q0.b0 >= 0) q1,
     LATERAL (SELECT sum(used_bytes) AS b1 FROM pg_backend_memory_contexts WHERE q1.n >= 0) q2;

SELECT n = 0 AS check_rows_ok,
       (b1 - b0) < 512 * 1024 AS check_mem_bounded
FROM (SELECT sum(used_bytes) AS b0 FROM pg_backend_memory_contexts) q0,
     LATERAL (SELECT count(*) AS n FROM sift.check() WHERE q0.b0 >= 0) q1,
     LATERAL (SELECT sum(used_bytes) AS b1 FROM pg_backend_memory_contexts WHERE q1.n >= 0) q2;

\set admin :USER
\set VERBOSITY sqlstate
\c - sift_status_user
SELECT count(*) FROM generate_series(1, 200) g, LATERAL sift.status(CASE WHEN g > 0 THEN NULL END);
\c - sift_status_user
SELECT count(*) FROM generate_series(1, 200) g, LATERAL sift.check(CASE WHEN g > 0 THEN NULL END);
\c - :admin
\set VERBOSITY default

DO $$
BEGIN
	FOR i IN 1..100 LOOP
		EXECUTE format('DROP TABLE t_%s', i);
	END LOOP;
END $$;
REVOKE USAGE ON SCHEMA sift FROM sift_status_user;
DROP ROLE sift_status_user;
DROP EXTENSION pg_sift;
