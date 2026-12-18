-- Shared 40-column, 20k-row wide table and 22-column sift_col index factory for col/ios_full_price and col/join_is_probe.
DO $$
DECLARE cols text := ''; defs text := ''; i int;
BEGIN
	FOR i IN 1..40 LOOP
		cols := cols || format(', (g * %s %% 1000)::int AS c%s', i + 1, i);
		IF i <= 20 THEN defs := defs || format(', c%s', i); END IF;
	END LOOP;
	EXECUTE 'CREATE TABLE wide AS SELECT (g::bigint * 7919 % 20011)::int AS k, g AS n' || cols || ' FROM generate_series(1, 20000) g';
	EXECUTE 'CREATE INDEX wide_c ON wide USING sift_col (k, n' || defs || ')';
END $$;
