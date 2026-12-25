/*
 * host_pg/test_ffi.c - Phase 0 SQL smoke tests exercising the C <-> Rust FFI boundary.
 *
 * Compiled only under SIFT_TESTING=1. Verifies:
 *   1. C -> Rust -> C roundtrip + baseline SWAR popcount
 *   2. Rust panic caught by catch_unwind -> SIFT_INVARIANT (no postmaster crash)
 *   3. PG ReadBuffer error caught by SIFT_HOST_TRY -> Rust RAII Drop -> exact PG rethrow
 *   4. MemoryContextCallback (SiftRsOwned) cleanup on transaction/subtransaction abort
 */
#include "postgres.h"

#include "agg/test_gucs.h"

int			sift_agg_par_min_rows = 80000;

#ifdef SIFT_TESTING

#include "access/htup_details.h"
#include "access/relation.h"
#include "catalog/pg_type_d.h"
#include "fmgr.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "storage/lock.h"
#include "storage/lockdefs.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/memutils.h"

#include "core/catname.h"
#include "core/test_guc.h"
#include "core/visibility/visibility.h"
#include "host_pg/ffi_pg.h"

PG_FUNCTION_INFO_V1(sift_test_rs_roundtrip);
PG_FUNCTION_INFO_V1(sift_test_rs_panic);
PG_FUNCTION_INFO_V1(sift_test_rs_host_err);
PG_FUNCTION_INFO_V1(sift_test_rs_handle_abort);
PG_FUNCTION_INFO_V1(sift_test_card_est);

typedef struct SiftRsCardTestOut
{
	double		est_rows;
	double		selectivity;
	double		g_eff;
	double		g_total;
	double		confidence;
	bool		exact_zero;
	bool		used_scope_l2;
	double		ndv_c1;
} SiftRsCardTestOut;

extern SiftStatus sift_rs_test_card_est(uint32 nrows,
										const int64 *c0, const bool *n0,
										const int64 *c1, const bool *n1,
										const int64 *c2, const bool *n2,
										const bool *doc_null, const bool *present,
										const char *pred_text,
										int32 granule_rows, int32 granules_per_part, int32 sample_want,
										SiftRsCardTestOut *out, SiftErrBuf *err);

Datum
sift_test_rs_roundtrip(PG_FUNCTION_ARGS)
{
	int64		x = PG_GETARG_INT64(0);
	uint64_t	out = 0;

	SIFT_RS_CALL(NULL, sift_rs_selftest_roundtrip((uint64_t) x, &out, &_sift_eb));
	PG_RETURN_INT64((int64) out);
}

Datum
sift_test_rs_panic(PG_FUNCTION_ARGS)
{
	SIFT_RS_CALL(NULL, sift_rs_selftest_panic(&_sift_eb));
	PG_RETURN_VOID();
}

Datum
sift_test_rs_host_err(PG_FUNCTION_ARGS)
{
	Oid			relid = PG_GETARG_OID(0);
	Relation	rel = relation_open(sift_rel_must_exist(relid), AccessShareLock);
	uint64_t	before_drops = 0;
	uint64_t	after_drops = 0;

	sift_rs_selftest_counts(NULL, NULL, &before_drops);
	PG_TRY();
	{
		SIFT_RS_CALL(rel, sift_rs_selftest_host_err((HostRel *) rel, (uint32_t) 0x7FFFFFFEU, &_sift_eb));
	}
	PG_FINALLY();
	{
		relation_close(rel, AccessShareLock);
	}
	PG_END_TRY();
	sift_rs_selftest_counts(NULL, NULL, &after_drops);
	(void) before_drops;
	(void) after_drops;
	PG_RETURN_VOID();
}

/*
 * Allocates a heap-backed Rust handle owned by a child memory context (which we
 * either delete immediately or leave to abort via an explicit PG ERROR when
 * fail=true), and returns the live-handle count observed after cleanup.
 * When fail=true, the caller wraps this in a SAVEPOINT / EXCEPTION block and
 * calls again with fail=false to confirm live == 0 and dropped incremented.
 */
Datum
sift_test_rs_handle_abort(PG_FUNCTION_ARGS)
{
	MemoryContext tmp_cx;
	SiftFfiFrame frame;
	SiftErrBuf	eb;
	void	   *handle;
	uint64_t	live = 0;
	uint64_t	dropped = 0;
	uint64_t	unwind_drops = 0;

	tmp_cx = AllocSetContextCreate(CurTransactionContext,
								   "sift rs handle abort test",
								   ALLOCSET_SMALL_SIZES);
	eb.status = SIFT_STATUS_OK;
	eb.msg[0] = '\0';
	eb.detail[0] = '\0';
	eb.hint[0] = '\0';
	eb.msg_len = 0;
	eb.detail_len = 0;
	eb.hint_len = 0;
	sift_ffi_frame_push(&frame, NULL);
	handle = sift_rs_selftest_handle_new(42, &eb);
	sift_ffi_frame_pop(&frame);
	if (handle == NULL)
		sift_pg_raise_status(&frame, (SiftStatus) eb.status, &eb);

	(void) sift_rs_own(tmp_cx, handle, sift_rs_selftest_handle_drop);

	/* Delete the context (simulating normal reset/abort callback firing) and check counts. */
	MemoryContextDelete(tmp_cx);
	sift_rs_selftest_counts(&live, &dropped, &unwind_drops);

	/* Also verify that an outer abort cleans up a CurTransactionContext-owned handle. */
	if (PG_NARGS() > 0 && !PG_ARGISNULL(0) && PG_GETARG_BOOL(0))
	{
		sift_ffi_frame_push(&frame, NULL);
		handle = sift_rs_selftest_handle_new(99, &eb);
		sift_ffi_frame_pop(&frame);
		if (handle == NULL)
			sift_pg_raise_status(&frame, (SiftStatus) eb.status, &eb);
		(void) sift_rs_own(CurTransactionContext, handle, sift_rs_selftest_handle_drop);
		ereport(ERROR,
				(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
				 errmsg("intentional abort after registering Rust handle")));
	}

	PG_RETURN_INT64((int64) (live == 0 && dropped > 0 ? (int64) dropped : -1));
}

/* ---- Aggregate testing GUCs & advisory gates (agg/test_gucs.h) ---- */

static bool test_agg_wait;
static int	test_item_gate;

void
sift_agg_test_wait(void)
{
	LOCKTAG		tag;

	if (!test_agg_wait)
		return;
	SET_LOCKTAG_ADVISORY(tag, MyDatabaseId, 0x51F7, 1, 2);
	(void) LockAcquire(&tag, ShareLock, false, false);
	LockRelease(&tag, ShareLock, false);
}

void
sift_agg_test_item_gate(void)
{
	sift_test_hold(test_item_gate);
}

static const SiftTestBoolGuc agg_bool_gucs[] = {
	{"sift.test_agg_wait", "Testing: a top-N scan waits, once its source is open and before it reads a unit, and an aggregate scan before it offers a part, for the advisory lock (20983, 1) to be free.", &test_agg_wait},
};

static const SiftTestIntGuc agg_int_gucs[] = {
	{"sift.test_item_gate", "Testing: the participants of a parallel aggregate wait for the advisory lock of this number before each item (0 = none).", &test_item_gate},
	{"sift.test_agg_par_min_rows", "Testing: rows below which an aggregate scan takes no workers (0 = the workers the settings allow, whatever they save).", &sift_agg_par_min_rows, 80000},
};

void
sift_agg_define_test_gucs(void)
{
	SIFT_TEST_REG_BOOLS(agg_bool_gucs);
	SIFT_TEST_REG_INTS(agg_int_gucs);
}

static void
load_i64_col(ArrayType *a, int expected_n, int64 **vals_out, bool **nulls_out)
{
	Datum	   *d;
	bool	   *nl;
	int			n;
	int64	   *vals;

	deconstruct_array(a, INT8OID, 8, true, 'd', &d, &nl, &n);
	if (n != expected_n)
		ereport(ERROR, (errmsg("the column arrays differ in length")));
	vals = palloc(sizeof(int64) * Max(n, 1));
	for (int i = 0; i < n; i++)
		vals[i] = nl[i] ? 0 : DatumGetInt64(d[i]);
	*vals_out = vals;
	*nulls_out = nl;
}

Datum
sift_test_card_est(PG_FUNCTION_ARGS)
{
	ArrayType  *a0 = PG_GETARG_ARRAYTYPE_P(0);
	int			n = ArrayGetNItems(ARR_NDIM(a0), ARR_DIMS(a0));
	int64	   *cols[3];
	bool	   *nulls[3];
	Datum	   *dd;
	Datum	   *pd;
	bool	   *dn;
	bool	   *pn;
	bool	   *present;
	int			n2;
	char	   *pred_text = text_to_cstring(PG_GETARG_TEXT_PP(5));
	TupleDesc	tupdesc;
	SiftRsCardTestOut est;
	Datum		v[8];
	bool		vnull[8] = {false};

	load_i64_col(a0, n, &cols[0], &nulls[0]);
	load_i64_col(PG_GETARG_ARRAYTYPE_P(1), n, &cols[1], &nulls[1]);
	load_i64_col(PG_GETARG_ARRAYTYPE_P(2), n, &cols[2], &nulls[2]);
	deconstruct_array(PG_GETARG_ARRAYTYPE_P(3), BOOLOID, 1, true, 'c', &dd, &dn, &n2);
	deconstruct_array(PG_GETARG_ARRAYTYPE_P(4), BOOLOID, 1, true, 'c', &pd, &pn, &n2);
	present = palloc(sizeof(bool) * Max(n, 1));
	for (int i = 0; i < n; i++)
		present[i] = !pn[i] && DatumGetBool(pd[i]);
	if (get_call_result_type(fcinfo, NULL, &tupdesc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");
	SIFT_RS_CALL(NULL, sift_rs_test_card_est((uint32) n,
											 cols[0], nulls[0],
											 cols[1], nulls[1],
											 cols[2], nulls[2],
											 dn, present, pred_text,
											 PG_GETARG_INT32(6),
											 PG_GETARG_INT32(7),
											 PG_GETARG_INT32(8),
											 &est, &_sift_eb));
	v[0] = Float8GetDatum(est.est_rows);
	v[1] = Float8GetDatum(est.selectivity);
	v[2] = Float8GetDatum(est.g_eff);
	v[3] = Float8GetDatum(est.g_total);
	v[4] = Float8GetDatum(est.confidence);
	v[5] = BoolGetDatum(est.exact_zero);
	v[6] = BoolGetDatum(est.used_scope_l2);
	v[7] = Float8GetDatum(est.ndv_c1);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, v, vnull)));
}

#endif							/* SIFT_TESTING */
