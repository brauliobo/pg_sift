-- Manual sift.maintain() on an F1 BM25 (USING sift) index must record
-- last_maint_at and worker_history().last_ok via sift_worker_ok().

SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    body text NOT NULL
);

INSERT INTO facts
SELECT g, 'alpha beta gamma delta term' || (g % 50)
FROM generate_series(1, 2000) g;

CREATE INDEX facts_bm25_idx ON facts USING sift (body);

DO $$
BEGIN
    FOR b IN 1..10 LOOP
        INSERT INTO facts
        SELECT 100000 * b + g, 'alpha beta gamma delta batch' || b || ' term' || (g % 50)
        FROM generate_series(1, 500) g;
        PERFORM sift.promote('facts_bm25_idx');
    END LOOP;
END $$;

INSERT INTO facts
SELECT 9000000 + g, 'alpha beta gamma delta final term' || (g % 50)
FROM generate_series(1, 500) g;

DO $$
DECLARE
    before_st record;
    m record;
    after_st record;
    wh record;
BEGIN
    SELECT l1_parts, last_maint_at INTO before_st
    FROM sift.status('facts_bm25_idx');

    SELECT * INTO m FROM sift.maintain('facts_bm25_idx');

    SELECT l1_parts, last_maint_at INTO after_st
    FROM sift.status('facts_bm25_idx');

    SELECT * INTO wh FROM sift.worker_history('facts_bm25_idx');

    IF m.status <> 'done' OR m.promoted <= 0 OR m.merged <= 0 THEN
        RAISE EXCEPTION 'expected status=done, promoted>0, merged>0; got status=% promoted=% merged=%',
            m.status, m.promoted, m.merged;
    END IF;
    IF after_st.l1_parts >= before_st.l1_parts THEN
        RAISE EXCEPTION 'expected l1_parts to decrease (before=% after=%)',
            before_st.l1_parts, after_st.l1_parts;
    END IF;
    IF after_st.last_maint_at IS NULL THEN
        RAISE EXCEPTION 'expected last_maint_at to be set after manual sift.maintain()';
    END IF;
    IF wh.last_ok IS NULL THEN
        RAISE EXCEPTION 'expected worker_history.last_ok to be set after manual sift.maintain()';
    END IF;
END $$;

DROP TABLE facts;
DROP EXTENSION pg_sift;
