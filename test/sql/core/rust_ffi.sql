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
