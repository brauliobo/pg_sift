-- PostgreSQL errors caught by a guard and errors raised by an entry.
CREATE EXTENSION pg_sift_test;

CREATE FUNCTION fields_of(statement text) RETURNS TABLE (field text, value text) LANGUAGE plpgsql AS $$
DECLARE s text; m text; d text; h text; c text; sn text; tn text; cn text; ty text; co text;
BEGIN
    EXECUTE statement;
EXCEPTION WHEN OTHERS THEN
    GET STACKED DIAGNOSTICS s = RETURNED_SQLSTATE, m = MESSAGE_TEXT, d = PG_EXCEPTION_DETAIL, h = PG_EXCEPTION_HINT,
        c = PG_EXCEPTION_CONTEXT, sn = SCHEMA_NAME, tn = TABLE_NAME, cn = COLUMN_NAME, ty = PG_DATATYPE_NAME,
        co = CONSTRAINT_NAME;
    RETURN QUERY VALUES ('sqlstate', s), ('message', m), ('detail', d), ('hint', h), ('context', split_part(c, E'\n', 1)),
        ('schema', sn), ('table', tn), ('column', cn), ('type', ty), ('constraint', co);
END $$;
CREATE FUNCTION fields(test_case int4) RETURNS TABLE (field text, value text) LANGUAGE sql AS
$$ SELECT * FROM fields_of(format('SELECT sift._test_guard(%s)', test_case)) $$;
-- A caught error is raised again with every field: directly, and through code that returns SiftError.
SELECT * FROM fields(1);
-- PL/pgSQL sees what the raiser raises without a guard, also when another error was caught in between.
SELECT test_case, (SELECT array_agg(f) FROM fields(test_case) f)
    = (SELECT array_agg(f) FROM fields_of('SELECT sift._test_raise_full(0)') f) AS same_fields
FROM unnest(ARRAY[1, 3, 23, 32]) test_case;
SELECT sift._test_guard(1);
SELECT sift._test_guard(3);

-- Errors made in Rust, NULL, and an unknown case.
SELECT * FROM fields(11) WHERE value <> '';
SELECT * FROM fields(13) WHERE value <> '';
SELECT * FROM fields(20) WHERE value <> '';
SELECT sift._test_guard(21);
-- Every kind of error keeps its detail and its hint.
SELECT status, max(value) FILTER (WHERE field = 'sqlstate') AS sqlstate, max(value) FILTER (WHERE field = 'detail') AS detail,
       max(value) FILTER (WHERE field = 'hint') AS hint
FROM unnest(ARRAY[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 16, 18, 21]) status,
     fields_of(format('SELECT sift._test_guard(38, arg => %s)', status))
GROUP BY status ORDER BY status;
SELECT sift._test_guard(38, arg => 15);
-- A detail and a line of context added to a caught error, which keeps its other fields: directly, and through SiftError.
SELECT * FROM fields(18) WHERE field IN ('detail', 'hint', 'context', 'table');
SELECT sift._test_guard(18);
SELECT sift._test_guard(19);
-- No field of a report is lost on any way through Rust, not even those that only the log of the server shows.
SELECT sift._test_guard(45, 'sift._test_guard(int4,regprocedure,int4,regprocedure)', 3) AS fields_kept;
-- Damage found below an entry without a relation: the innermost relation that is known is named. Other errors stay.
CREATE TABLE damaged (id int);
CREATE INDEX damaged_idx ON damaged USING sift (id);
SELECT test_case, field, value
FROM (VALUES (33, 'damaged_idx'::regclass), (34, 'damaged'), (35, 'damaged_idx'), (37, 'damaged'),
             (42, 'damaged_idx'), (43, 'damaged_idx'), (44, 'damaged_idx')) c(test_case, rel),
     fields_of(format('SELECT sift._test_guard(%s, arg => %s)', test_case, rel::oid::int4))
WHERE value <> '' AND field <> 'context' ORDER BY test_case, field;
SELECT (SELECT array_agg(f) FROM fields_of(format('SELECT sift._test_guard(36, arg => %s)', 'damaged_idx'::regclass::oid::int4)) f)
    = (SELECT array_agg(f) FROM fields_of('SELECT sift._test_raise_full(0)') f) AS same_fields;
DROP TABLE damaged;
-- An error that was handled does not replace a later one.
SELECT sift._test_guard(28);
SELECT sift._test_guard(30);
SELECT sift._test_guard(31);
SELECT sift._test_guard(12) IS NULL AS is_null;
SELECT sift._test_guard(99);

-- Nested guards, a switched context, owned state, holdoff counts and the resource owner.
SELECT sift._test_guard(2) AS nested, sift._test_guard(5) AS switched, sift._test_guard(6) AS owned,
       sift._test_guard(14) AS state;
-- Errors, panics, and errors after a panic, in turn.
SELECT sift._test_guard(22, arg => 20000) AS rounds;
-- Raising calls that take the token of a guard; array, handle and mutable arguments of an entry.
SELECT sift._test_guard(16) AS token, sift._test_guard(17) AS arguments;
-- Bytes that 5000 caught errors leave behind.
SELECT sift._test_guard(10, arg => 5000) AS leaked;

-- A panic inside a guard, in an entry, and in an entry below an active guard.
SELECT value LIKE '%index out of bounds%' AS panic FROM fields(4) WHERE field = 'message';
SELECT value LIKE '%index out of bounds%' AS panic_in_entry FROM fields(15) WHERE field = 'message';
SELECT array_agg(value) AS panic_states FROM (SELECT value FROM fields(4) WHERE field = 'sqlstate'
    UNION ALL SELECT value FROM fields(15) WHERE field = 'sqlstate') x;
DO $$
BEGIN
    PERFORM sift._test_guard(7, 'sift._test_guard(int4,regprocedure,int4,regprocedure)', 15);
EXCEPTION WHEN internal_error THEN
    RAISE NOTICE 'panic below a guard: %', SQLERRM LIKE '%index out of bounds%';
END $$;

-- A panic kept by a callback that cannot fail: the guard above and the entry fail with it, once. A PostgreSQL error stays.
SELECT sift._test_guard(25);
SELECT sift._test_guard(2) AS usable;
SELECT sift._test_guard(41) AS relations;
SELECT sift._test_guard(46) AS built_values;
-- The kinds that accept a relation. A partitioned index of ours has no storage: it is an index and nothing more.
CREATE TABLE kind_heap (id int);
CREATE INDEX kind_btree ON kind_heap (id);
CREATE INDEX kind_text ON kind_heap USING sift (id);
CREATE INDEX kind_column ON kind_heap USING sift_col (id);
CREATE TABLE kind_ours (id int) USING sift_table;
CREATE VIEW kind_view AS SELECT id FROM kind_heap;
CREATE TABLE kind_parts (id int) PARTITION BY RANGE (id);
CREATE INDEX kind_parts_column ON kind_parts USING sift_col (id);
SELECT rel, sift._test_guard(48, arg => rel::regclass::oid::int4) AS kinds
FROM unnest(ARRAY['kind_btree', 'kind_column', 'kind_heap', 'kind_ours', 'kind_parts', 'kind_parts_column', 'kind_text', 'kind_view']) rel
ORDER BY rel COLLATE "C";
DROP TABLE kind_heap, kind_ours, kind_parts CASCADE;
SELECT sift._test_guard(26);
SELECT sift._test_guard(2) AS usable;

-- An entry called by PostgreSQL inside a guard: its error is raised, or caught as check_violation (23514).
\set self '''sift._test_guard(int4,regprocedure,int4,regprocedure)'''
SELECT sift._test_guard(7, :self, 2) AS nested_entry;
SELECT sift._test_guard(7, :self, 1);
SELECT sift._test_guard(8, :self, 1) = 2 + (3 << 6) + (5 << 12) + (1 << 18) + (4 << 24) AS caught_state;

-- Values that own memory are dropped when an error leaves the entry; state in a context drops with it.
SELECT sift._test_guard(0) AS before \gset
SELECT sift._test_guard(1);
SELECT sift._test_guard(0) - :before AS dropped;
SELECT sift._test_guard(0) AS before \gset
SELECT sift._test_guard(9);
SELECT sift._test_guard(0) - :before AS dropped_with_context;

-- A destructor that raises in a reset is a warning, and its error fails the transaction that goes on, not the next one.
SELECT sift._test_guard(29) AS guard_failed;
SELECT sift._test_guard(2) AS usable;

-- A cleanup that fails while an error is on its way does not take its place, also after a notice.
SELECT sift._test_guard(47);
DO $$ BEGIN RAISE NOTICE 'a notice'; END $$;
SELECT sift._test_guard(47);
SELECT sift._test_guard(2) AS usable;

-- Savepoints.
CREATE TABLE guarded (id int);
BEGIN;
INSERT INTO guarded VALUES (1);
SAVEPOINT s;
INSERT INTO guarded VALUES (2);
SELECT sift._test_guard(1);
ROLLBACK TO s;
INSERT INTO guarded VALUES (3);
SAVEPOINT s2;
SELECT sift._test_guard(7, :self, 3);
ROLLBACK TO s2;
COMMIT;
SELECT array_agg(id ORDER BY id) FROM guarded;
DO $$
DECLARE caught int := 0;
BEGIN
    FOR i IN 1..500 LOOP
        BEGIN
            INSERT INTO guarded VALUES (i);
            PERFORM sift._test_guard(CASE i % 4 WHEN 0 THEN 1 WHEN 1 THEN 3 WHEN 2 THEN 4 ELSE 15 END);
        EXCEPTION WHEN check_violation OR internal_error THEN caught := caught + 1;
        END;
    END LOOP;
    RAISE NOTICE 'caught %', caught;
END $$;
SELECT count(*) FROM guarded;

-- A canceled query.
CREATE FUNCTION cancel_self(int4) RETURNS int8 LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_cancel_backend(pg_backend_pid());
    PERFORM pg_sleep(60);
    RETURN 0;
END $$;
SELECT sift._test_guard(7, 'cancel_self(int4)', 0);
SELECT sift._test_guard(2) AS usable;

-- A parallel worker.
SET debug_parallel_query = on;
SELECT sift._test_guard(2) AS nested, sift._test_guard(5) AS switched, sift._test_guard(6) AS owned,
       sift._test_guard(14) AS state;
SELECT sift._test_guard(1);
SELECT sift._test_guard(7, :self, 1);
RESET debug_parallel_query;

-- Budgets count in the limit of the server, and give back what a charge holds that an error jumped over.
SET sift.max_server_memory_usage = '100MB';
SELECT sift._test_guard(39, arg => 60) AS charged_mb;
SELECT sift._test_guard(40, arg => 60);
SELECT sift._test_guard(39, arg => 60) AS charged_again_mb;
\set VERBOSITY sqlstate
SELECT sift._test_guard(39, arg => 120);
\set VERBOSITY default
RESET sift.max_server_memory_usage;
SELECT sift._test_guard(39, arg => 120) AS without_server_limit_mb;

SELECT count(*) AS costs FROM generate_series(0, 8) kind WHERE sift._test_guard_cost(kind, 1000) >= 0;

-- Instructions that each guard adds when nothing fails. A row is a guard that got slower: find what it does more.
SELECT guard, instructions, most
FROM (VALUES (1, 'entry', 160), (2, 'pg_result_out', 145), (3, 'guard', 315), (4, 'pg_try_call', 250),
             (6, 'pg_try_eb_or', 170), (7, 'call_host', 125), (8, 'run_ffi', 30)) limits(kind, guard, most),
     sift._test_guard_instructions(kind) instructions
WHERE instructions > most;

DROP TABLE guarded;
DROP FUNCTION cancel_self(int4), fields(int4), fields_of(text);
DROP EXTENSION pg_sift_test;
