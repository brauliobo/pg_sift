-- During sift_col manual sift.maintain() compact phase,
-- sift.progress.segments_total must match the planned compaction groups
-- (the same unit as segments_done), not every part in the index.

SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS dblink;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    pad text NOT NULL
);

INSERT INTO facts
SELECT g,
       (g % 100) + 1,
       '2024-01-01'::timestamptz + ((g % 365) || ' days')::interval,
       (g % 100),
       md5(g::text) || md5((g * 3)::text)
FROM generate_series(1, 100000) g; -- 100k rows produce multiple compaction groups so segments_total != total part count

CREATE INDEX facts_col_idx ON facts USING sift_col (id, ent_id, ts, val, pad);

DO $$
BEGIN
    FOR b IN 1..5 LOOP
        INSERT INTO facts
        SELECT 200000 * b + g, b, '2024-02-01'::timestamptz + (b || ' days')::interval,
               g % 50, md5((b * 100000 + g)::text)
        FROM generate_series(1, 10000) g;
        PERFORM * FROM sift.maintain('facts_col_idx');
    END LOOP;
END $$;

INSERT INTO facts
SELECT 9000000 + g, 9, '2024-06-01'::timestamptz, g % 50, md5((9000000 + g)::text)
FROM generate_series(1, 10000) g;

DO $$
DECLARE
    connstr text := format('dbname=%s user=%s host=%s port=%s',
        current_database(),
        current_user,
        split_part(current_setting('unix_socket_directories'), ',', 1),
        current_setting('port'));
    before_st record;
    m record;
    prog record;
    samples int := 0;
    max_done int8 := -1;
    seen_total int8 := -1;
    total_parts_before int4;
BEGIN
    SELECT l0_parts, l1_parts, l2_parts INTO before_st FROM sift.status('facts_col_idx');
    total_parts_before := before_st.l0_parts + before_st.l1_parts + before_st.l2_parts;

    PERFORM dblink_connect('bg', connstr);
    PERFORM dblink_send_query('bg', 'SELECT * FROM sift.maintain(''facts_col_idx'')');
    LOOP
        SELECT p.segments_done, p.segments_total
        INTO prog
        FROM sift.progress p
        WHERE p.index = 'facts_col_idx'::regclass
          AND p.phase = 'compact'
        LIMIT 1;
        IF FOUND THEN
            samples := samples + 1;
            IF prog.segments_done > max_done THEN
                max_done := prog.segments_done;
            END IF;
            seen_total := prog.segments_total;
        END IF;
        EXIT WHEN dblink_is_busy('bg') = 0;
    END LOOP;

    SELECT * INTO m FROM dblink_get_result('bg')
        AS t(busy bool, dead_rows int8, promoted int4, merged int4, blocks_before int8, blocks_after int8, status text);
    PERFORM * FROM dblink_get_result('bg') AS t(x text);
    PERFORM dblink_disconnect('bg');

    IF samples = 0 OR m.status <> 'done' OR m.merged <= 0 THEN
        RAISE EXCEPTION 'expected compact samples>0 and merged>0; got samples=% status=% merged=%',
            samples, m.status, m.merged;
    END IF;
    IF seen_total <> m.merged THEN
        RAISE EXCEPTION 'expected segments_total=% to match merged groups=% (total_parts_before=%, max_done=%)',
            seen_total, m.merged, total_parts_before, max_done;
    END IF;
    IF seen_total >= total_parts_before AND before_st.l2_parts >= 3 THEN
        RAISE EXCEPTION 'segments_total=% must not include untouched L2 parts (total_parts_before=%)',
            seen_total, total_parts_before;
    END IF;
END $$;

DROP TABLE facts;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;
