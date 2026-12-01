CREATE EXTENSION pg_sift;
SET client_min_messages = warning;

CREATE FUNCTION pg_temp.create_batch(t int, nidx int) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
  j int;
BEGIN
  EXECUTE format('CREATE TABLE items_%s (k int, v int)', t);
  EXECUTE format('INSERT INTO items_%s SELECT g, g FROM generate_series(1, 50) g', t);
  FOR j IN 1..nidx LOOP
    EXECUTE format('CREATE INDEX items_%s_i_%s ON items_%s USING sift_col (k, v)', t, j, t);
  END LOOP;
  RETURN 0;
EXCEPTION
  WHEN out_of_memory THEN
    RETURN 1;
END $$;

CREATE FUNCTION pg_temp.promote_batch(t int, nidx int) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
  j int;
BEGIN
  FOR j IN 1..nidx LOOP
    PERFORM sift.promote(format('items_%s_i_%s', t, j));
  END LOOP;
  RETURN 0;
EXCEPTION
  WHEN out_of_memory THEN
    RETURN 1;
END $$;

-- Force >500 lease evictions with populated page pools (POOL_FILLS > 0) past SIFT_LEASE_SLOTS (4096)
-- across 4725 sift_col indexes (105 tables x 45 indexes each).
CREATE PROCEDURE pg_temp.fill_indexes(ntables int, nidx int) LANGUAGE plpgsql AS $$
DECLARE
  t int;
  oom int := 0;
BEGIN
  FOR t IN 1..ntables LOOP
    oom := oom + pg_temp.create_batch(t, nidx);
    COMMIT;
    EXECUTE format('INSERT INTO items_%s VALUES (51, 51)', t);
    COMMIT;
    oom := oom + pg_temp.promote_batch(t, nidx);
    COMMIT;
  END LOOP;
  IF oom <> 0 THEN
    RAISE EXCEPTION 'OOM errors during lease evictions: %', oom;
  END IF;
END $$;

CALL pg_temp.fill_indexes(105, 45);

-- Re-write to early evicted tables (whose lease slots were evicted) and verify counts + sift.check().
CREATE PROCEDURE pg_temp.rewrite_and_check(ntables int) LANGUAGE plpgsql AS $$
DECLARE
  t int;
  cnt bigint;
  issues bigint;
BEGIN
  FOR t IN 1..ntables LOOP
    EXECUTE format('INSERT INTO items_%s VALUES (1001, 1001)', t);
    COMMIT;
    EXECUTE format('SELECT count(*) FROM items_%s WHERE k > 0', t) INTO cnt;
    IF cnt <> 52 THEN
      RAISE EXCEPTION 'items_% count mismatch: got %, want 52', t, cnt;
    END IF;
    EXECUTE format('SELECT count(*) FROM sift.check(%L)', format('items_%s_i_1', t)) INTO issues;
    IF issues <> 0 THEN
      RAISE EXCEPTION 'sift.check(items_%_i_1) returned % issues', t, issues;
    END IF;
  END LOOP;
END $$;

SET enable_seqscan = off;
CALL pg_temp.rewrite_and_check(10);
RESET enable_seqscan;

CREATE PROCEDURE pg_temp.drop_tables(ntables int) LANGUAGE plpgsql AS $$
DECLARE
  t int;
BEGIN
  FOR t IN 1..ntables LOOP
    EXECUTE format('DROP TABLE items_%s', t);
    IF t % 10 = 0 THEN
      COMMIT;
    END IF;
  END LOOP;
  COMMIT;
END $$;

CALL pg_temp.drop_tables(105);
DROP FUNCTION pg_temp.create_batch(int, int);
DROP FUNCTION pg_temp.promote_batch(int, int);
DROP PROCEDURE pg_temp.fill_indexes(int, int);
DROP PROCEDURE pg_temp.rewrite_and_check(int);
DROP PROCEDURE pg_temp.drop_tables(int);
DROP EXTENSION pg_sift;
