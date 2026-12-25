-- Regression: SEC_DYN_JSONB must track per-granule row boundaries when concat merge
-- preserves variable source-part granule lengths (gdir[0].nrows < later granules).
CREATE TABLE facts (
	id bigint NOT NULL,
	k1 int NOT NULL,
	attrs jsonb
) USING sift_table;

DO $$
BEGIN
	FOR b IN 0..5 LOOP
		INSERT INTO facts
		SELECT b * 1024 + g, (b * 1024 + g) % 16, jsonb_build_object('a', g % 10, 'b', g)
		FROM generate_series(1, 1024) g;
	END LOOP;
END $$;

INSERT INTO facts
SELECT 6 * 1024 + g, g % 16, jsonb_build_object('a', g % 10, 'b', g)
FROM generate_series(1, 10240) g;

SELECT sift.maintain('facts') IS NOT NULL AS maintained;
SELECT count(*) AS problems FROM sift.check('facts', true);
SELECT count(*) AS matched FROM facts WHERE attrs->>'a' = '3';

DROP TABLE facts;
