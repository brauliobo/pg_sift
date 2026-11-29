\set ECHO none
-- Shared by the agg_* tests that compare the rows of a query with the aggregate scan on and off (\ir test/common/sql/agg/check_pushed.sql): check_query(q) says whether the
-- cheapest plan has a Custom Scan (SiftAgg) and how many rows differ between the two results.
CREATE FUNCTION check_query(q text) RETURNS TABLE (pushed bool, differences bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = on;
  EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
  SELECT count(*) INTO differences FROM ((TABLE r_off EXCEPT ALL TABLE r_on) UNION ALL (TABLE r_on EXCEPT ALL TABLE r_off)) d;
  pushed := false;
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP pushed := pushed OR l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)'; END LOOP;
  DROP TABLE r_off, r_on;
  RETURN NEXT;
END $$;
\set ECHO all
