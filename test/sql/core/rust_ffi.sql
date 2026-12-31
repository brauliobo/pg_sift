-- Phase 0 C <-> Rust FFI boundary verification:
--   1. C -> Rust -> C roundtrip + baseline SWAR popcount + dynamic sift.simd rebind
--   2. Rust panic caught by catch_unwind -> SIFT_INVARIANT (XX000, no crash)
--   3. PG ReadBuffer error caught by SIFT_HOST_TRY -> Rust Drop -> exact PG rethrow
--   4. MemoryContextCallback (SiftRsOwned) cleanup on context delete and transaction abort
CREATE EXTENSION pg_sift_test;

-- 1. Roundtrip + SWAR popcount: x * 3 + popcount(x)
SELECT x, sift._test_rs_roundtrip(x) AS got,
       x * 3 + length(replace(x::bit(64)::text, '0', '')) AS expected,
       sift._test_rs_roundtrip(x) = x * 3 + length(replace(x::bit(64)::text, '0', '')) AS ok
FROM unnest(ARRAY[0::bigint, 1, 7, 42, 255, 65535, 123456789]) AS x;

-- Dynamic sift.simd rebind exercises sift_rs_cpu_rebind()
SET sift.simd = scalar;
SELECT sift._test_rs_roundtrip(42) = 129 AS rebind_scalar_ok;
RESET sift.simd;
SELECT sift._test_rs_roundtrip(42) = 129 AS rebind_auto_ok;

-- 2. Rust panic caught cleanly by catch_unwind -> XX000 (backend stays alive)
DO $$
BEGIN
    PERFORM sift._test_rs_panic();
    RAISE EXCEPTION 'expected panic error';
EXCEPTION WHEN internal_error THEN
    IF SQLERRM NOT LIKE '%intentional phase 0 selftest panic%' THEN
        RAISE EXCEPTION 'unexpected panic message: %', SQLERRM;
    END IF;
    RAISE NOTICE 'panic_caught: %', SQLSTATE;
END $$;

-- A panic inside each helper that runs a Rust closure in a C try frame is an ordinary error: the values of the closure are dropped, the transaction can go on after a savepoint, and
-- the session answers its next query. A PostgreSQL error through the same helper keeps its own message.
CREATE FUNCTION pg_temp.try_error(kind int) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
    PERFORM sift._test_rs_panic(kind);
    RETURN 'no error';
EXCEPTION WHEN OTHERS THEN
    RETURN SQLSTATE || ' ' || substring(SQLERRM FROM 'intentional .*|invalid memory alloc request size|the leader waits.*');
END $$;
SELECT kind, pg_temp.try_error(kind) FROM unnest('{0,1,2,3,4,5,6,9}'::int[]) kind ORDER BY kind;
-- A worker of a pool job fails at the first, a middle and the last of 64 items: the leader stops, gets the text, and the pool runs the next job.
SELECT item, pg_temp.try_error(100 + item) FROM unnest('{0,31,63,64,0,64}'::int[]) WITH ORDINALITY t(item, run) ORDER BY run;
SELECT pg_backend_pid() AS pid \gset
\set VERBOSITY sqlstate
BEGIN;
CREATE TABLE rust_ffi_kept (id int);
SAVEPOINT before_panic;
SELECT sift._test_rs_panic(1);
ROLLBACK TO before_panic;
INSERT INTO rust_ffi_kept VALUES (1);
COMMIT;
SELECT sift._test_rs_panic(3);
\set VERBOSITY default
SELECT count(*) AS kept_rows, pg_backend_pid() = :pid AS same_backend FROM rust_ffi_kept;
-- A callback that panicked below no guard: its transaction must not commit.
\set VERBOSITY sqlstate
BEGIN;
INSERT INTO rust_ffi_kept VALUES (2);
SELECT sift._test_rs_panic(8);
COMMIT;
\set VERBOSITY default
SELECT count(*) AS kept_rows, pg_backend_pid() = :pid AS same_backend FROM rust_ffi_kept;
DROP TABLE rust_ffi_kept;

-- 3. PG error inside sift_host_buf_read caught by SIFT_HOST_TRY, unwound through Rust,
--    and rethrown with exact original PG ErrorData
CREATE TABLE rust_ffi_tbl (id int);
INSERT INTO rust_ffi_tbl VALUES (1);
DO $$
BEGIN
    PERFORM sift._test_rs_host_err('rust_ffi_tbl'::regclass);
    RAISE EXCEPTION 'expected host read error';
EXCEPTION WHEN OTHERS THEN
    RAISE NOTICE 'host_err_caught: %', SQLSTATE;
END $$;
DROP TABLE rust_ffi_tbl;

-- 4. Rust handle owned by MemoryContextCallback is dropped on context delete AND on subxact abort
SELECT sift._test_rs_handle_abort(false) >= 1 AS ctx_delete_dropped;

DO $$
DECLARE
    before_drops bigint;
    after_drops bigint;
BEGIN
    before_drops := sift._test_rs_handle_abort(false);
    BEGIN
        PERFORM sift._test_rs_handle_abort(true);
        RAISE EXCEPTION 'expected abort';
    EXCEPTION WHEN invalid_parameter_value THEN
        NULL;
    END;
    after_drops := sift._test_rs_handle_abort(false);
    -- One drop from the subtransaction's tmp_cx, one from CurTransactionContext abort, one from after_drops call
    IF after_drops - before_drops < 3 THEN
        RAISE EXCEPTION 'expected handle drop on abort: before=%, after=%', before_drops, after_drops;
    END IF;
    RAISE NOTICE 'abort_handle_cleanup_ok: %', (after_drops - before_drops = 3);
END $$;

DROP EXTENSION pg_sift_test;
