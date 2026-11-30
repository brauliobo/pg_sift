CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET enable_seqscan = off;

CREATE TABLE rx (k int, t text);
INSERT INTO rx VALUES (1, 'alpha'), (2, 'alpine'), (3, 'beta'), (4, 'beta alpha'), (5, 'gamma');
CREATE INDEX rx_idx ON rx USING sift (t);
DO $$
DECLARE i int;
BEGIN
  FOR i IN 1..100 LOOP
    IF (SELECT array_agg(k ORDER BY k) FROM rx WHERE t @@> '/alp.*/') IS DISTINCT FROM ARRAY[1, 2, 4]
       OR (SELECT array_agg(k ORDER BY k) FROM rx WHERE t @@> '/[ab].*/') IS DISTINCT FROM ARRAY[1, 2, 3, 4] THEN
      RAISE EXCEPTION 'regex matches changed';
    END IF;
    BEGIN
      PERFORM k FROM rx WHERE t @@> '/alpha/ OR /(a)\1/';
      RAISE EXCEPTION 'back-reference accepted';
    EXCEPTION WHEN syntax_error THEN
      NULL;
    END;
  END LOOP;
END $$;
DROP TABLE rx;
DROP EXTENSION pg_sift;
