-- sift_seek_eq must not poison or_seek / or_seek_heap when a kid's next group lies past seek_limit.
CREATE EXTENSION pg_sift;

CREATE TABLE docs (id int PRIMARY KEY, body text, pad text) WITH (autovacuum_enabled = off, fillfactor = 70);
ALTER TABLE docs ALTER COLUMN pad SET STORAGE PLAIN;

INSERT INTO docs
SELECT i,
	CASE
		WHEN i <= 2 THEN 'quick fox'
		WHEN i = 3 THEN 'a'
		WHEN i <= 768 THEN 'zzz'
		WHEN i <= 3840 THEN 'a b'
		WHEN i <= 3842 THEN 'omega'
		WHEN i <= 3852 THEN 'b'
		WHEN i <= 3859 THEN 'k' || (i - 3852)
		ELSE 'zzz'
	END,
	repeat('x', 1600)
FROM generate_series(1, 4608) i;

CREATE INDEX docs_idx ON docs USING sift (body) WITH (positions = off);
VACUUM ANALYZE docs;

SELECT count(DISTINCT (ctid::text::point)[0]::int / 256) >= 6 AS has_6_sbs,
	count(*) FILTER (WHERE body @@> 'a AND b') >= 3000 AS has_3000_ab
FROM docs;

CREATE FUNCTION rechecked(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM docs WHERE body @@> ' || quote_literal(q) LOOP
		IF l ~ '(\d+) candidate rows' THEN
			RETURN substring(l from '(\d+) candidate rows')::bigint;
		END IF;
	END LOOP;
	RETURN 0;
END $$;

CREATE FUNCTION via_count(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE 'SELECT count(*) FROM docs WHERE body @@> $1' INTO n USING q;
	RETURN n;
END $$;

CREATE FUNCTION via_seq(q text) RETURNS bigint LANGUAGE sql
	SET sift.enable_scan = off SET enable_bitmapscan = off SET enable_indexscan = off
	RETURN (SELECT count(*) FROM docs WHERE body @@> q);

SELECT q,
	via_count(q) = via_seq(q) AS same,
	rechecked(q) <= 10 AS few_rechecked
FROM unnest(ARRAY[
	'"quick fox" OR (a AND b) OR omega',
	'"quick fox" OR (a AND b) OR omega OR k1 OR k2 OR k3 OR k4 OR k5 OR k6 OR k7'
]) q
ORDER BY q;

DROP FUNCTION rechecked(text), via_count(text), via_seq(text);
DROP TABLE docs;
DROP EXTENSION pg_sift;
