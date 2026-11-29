\set ECHO none
-- Shared by the agg_preagg* tests that read the plain counters (\ir test/common/sql/agg/preagg_units.sql): pa_units(q) is the granules of the Sift Aggregate node that it
-- scanned or answered (a granule a zone or set summary prunes is neither: it reads no row), those it answered from the pre-aggregates and the workers planned (NULL: the plan has no Sift Aggregate, or the query fails).
CREATE FUNCTION pa_units(q text, OUT units int, OUT pre int, OUT workers int) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' AND units IS NULL THEN
			units := 0;
			pre := 0;
		ELSIF l ~ '^\s*Granules: ' THEN
			units := units + (SELECT sum(m[1]::int) FROM regexp_matches(l, '(\d+) (?:scanned|answered from stored aggregates)\M', 'g') m);
			pre := pre + coalesce(substring(l from ' (\d+) answered from stored aggregates')::int, 0);
		END IF;
		workers := coalesce(substring(l from 'Workers Planned: (\d+)')::int, workers);
	END LOOP;
EXCEPTION WHEN OTHERS THEN
	units := NULL; pre := NULL; workers := NULL;
END $$;
\set ECHO all
