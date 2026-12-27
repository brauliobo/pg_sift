/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
#include "postgres.h"
#include <sys/mman.h>
#include "access/detoast.h"
#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_statistic.h"
#include "executor/nodeSubplan.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "storage/latch.h"
#include "tcop/pquery.h"
#include "tcop/tcopprot.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "utils/ruleutils.h"
#include "utils/timestamp.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/exec/int.h"
#include "agg/filter/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/gpu/scan.h"
#include "agg/order/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/cells_two.h"
#include "core/bounds.h"
#include "core/ffi.h"
#include "core/shm/budget.h"
#include "host_pg/ffi_pg.h"

#define ROW_TRY(context)                                                                                     \
	SiftStatus status = SIFT_STATUS_OK;                                                                      \
	MemoryContext old = CurrentMemoryContext;                                                                \
	MemoryContext target = (context) ? (context) : old;                                                      \
	const uint32 interrupts = InterruptHoldoffCount, cancels = QueryCancelHoldoffCount;                      \
	*failure = NULL;                                                                                         \
	SIFT_PG_TRY_QUIET();                                                                                     \
	{                                                                                                        \
		MemoryContextSwitchTo(target);
#define ROW_END()                                                                                            \
	MemoryContextSwitchTo(old);                                                                              \
	}                                                                                                        \
	SIFT_PG_CATCH_QUIET();                                                                                   \
	{                                                                                                        \
		if (ERRCODE_TO_CATEGORY(geterrcode()) == ERRCODE_DATA_EXCEPTION)                                     \
		{                                                                                                    \
			InterruptHoldoffCount = interrupts;                                                              \
			QueryCancelHoldoffCount = cancels;                                                               \
			MemoryContextSwitchTo(target);                                                                   \
			*failure = CopyErrorData();                                                                      \
			MemoryContextSwitchTo(old);                                                                      \
			FlushErrorState();                                                                               \
		}                                                                                                    \
		else                                                                                                 \
		{                                                                                                    \
			MemoryContextSwitchTo(old);                                                                      \
			status = sift_pg_capture_error(err);                                                             \
		}                                                                                                    \
	}                                                                                                        \
	SIFT_PG_END_TRY_QUIET();                                                                                 \
	return status

extern SiftStatus sift_row_arithmetic(MemoryContext ctx, uint32 code, Datum x, Datum y, Datum *result,
									  ErrorData **failure, SiftErrBuf *err);
SiftStatus
sift_row_arithmetic(MemoryContext ctx, uint32 code, Datum x, Datum y, Datum *result, ErrorData **failure,
					SiftErrBuf *err)
{
	ROW_TRY(ctx)
	{
		switch (code)
		{
		case VOP_ADD:
			*result = DirectFunctionCall2(numeric_add, x, y);
			break;
		case VOP_SUB:
			*result = DirectFunctionCall2(numeric_sub, x, y);
			break;
		case VOP_MUL:
			*result = DirectFunctionCall2(numeric_mul, x, y);
			break;
		case VOP_NEG:
			*result = DirectFunctionCall1(numeric_uminus, x);
			break;
		default:
			*result = DirectFunctionCall1(numeric_abs, x);
			break;
		}
	}
	ROW_END();
}

extern SiftStatus sift_row_int4(MemoryContext ctx, int32 value, Datum *result, ErrorData **failure,
								SiftErrBuf *err);
SiftStatus
sift_row_int4(MemoryContext ctx, int32 value, Datum *result, ErrorData **failure, SiftErrBuf *err)
{
	ROW_TRY(ctx)
	{
		*result = DirectFunctionCall1(int4_numeric, Int32GetDatum(value));
	}
	ROW_END();
}

extern SiftStatus sift_row_int8(MemoryContext ctx, int64 value, Datum *result, ErrorData **failure,
								SiftErrBuf *err);
SiftStatus
sift_row_int8(MemoryContext ctx, int64 value, Datum *result, ErrorData **failure, SiftErrBuf *err)
{
	ROW_TRY(ctx)
	{
		*result = DirectFunctionCall1(int8_numeric, Int64GetDatum(value));
	}
	ROW_END();
}

extern SiftStatus sift_row_parse(MemoryContext ctx, const char *str, Datum *result, ErrorData **failure,
								 SiftErrBuf *err);
SiftStatus
sift_row_parse(MemoryContext ctx, const char *str, Datum *result, ErrorData **failure, SiftErrBuf *err)
{
	ROW_TRY(ctx)
	{
		*result = DirectFunctionCall3(numeric_in, CStringGetDatum(str), ObjectIdGetDatum(InvalidOid),
									  Int32GetDatum(-1));
	}
	ROW_END();
}

extern SiftStatus sift_row_numeric(const char *str, Datum *result, SiftErrBuf *err);
SiftStatus
sift_row_numeric(const char *str, Datum *result, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*result = DirectFunctionCall3(numeric_in, CStringGetDatum(str), ObjectIdGetDatum(InvalidOid),
									  Int32GetDatum(-1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_row_numeric_cmp(Datum x, Datum y, int *result, ErrorData **failure, SiftErrBuf *err);
SiftStatus
sift_row_numeric_cmp(Datum x, Datum y, int *result, ErrorData **failure, SiftErrBuf *err)
{
	ROW_TRY(NULL)
	{
		*result = DatumGetInt32(DirectFunctionCall2(numeric_cmp, x, y));
	}
	ROW_END();
}

extern SiftStatus sift_row_string_cmp(const char *x, int nx, const char *y, int ny, Oid coll, int *result,
									  ErrorData **failure, SiftErrBuf *err);
SiftStatus
sift_row_string_cmp(const char *x, int nx, const char *y, int ny, Oid coll, int *result, ErrorData **failure,
					SiftErrBuf *err)
{
	ROW_TRY(NULL)
	{
		*result = varstr_cmp(x, nx, y, ny, coll);
	}
	ROW_END();
}

extern SiftStatus sift_row_like(MemoryContext ctx, const char *data, uint32 length, text *pattern, Oid coll,
								bool icase, bool *hit, ErrorData **failure, SiftErrBuf *err);
SiftStatus
sift_row_like(MemoryContext ctx, const char *data, uint32 length, text *pattern, Oid coll, bool icase,
			  bool *hit, ErrorData **failure, SiftErrBuf *err)
{
	ROW_TRY(ctx)
	{
		char sb[128];
		const uint32 sl = (uint32)length;
		text *t = sl <= 126 ? (SET_VARSIZE_SHORT(sb, sl + VARHDRSZ_SHORT),
							   memcpy(sb + VARHDRSZ_SHORT, data, sl), (text *)sb)
							: cstring_to_text_with_len((const char *)data, (int)sl);
		*hit = DatumGetBool(DirectFunctionCall2Coll(icase ? texticlike : textlike, (Oid)coll,
													PointerGetDatum(t), PointerGetDatum(pattern)));
		if (t != (text *)sb)
			pfree(t);
	}
	ROW_END();
}

extern SiftStatus sift_row_regex(MemoryContext ctx, const char *data, uint32 length, text *pattern, Oid coll,
								 int flags, regex_t **cached, bool *hit, ErrorData **failure,
								 SiftErrBuf *err);
SiftStatus
sift_row_regex(MemoryContext ctx, const char *data, uint32 length, text *pattern, Oid coll, int flags,
			   regex_t **cached, bool *hit, ErrorData **failure, SiftErrBuf *err)
{
	ROW_TRY(ctx)
	{
		const uint32 sl = (uint32)length;
		pg_wchar ws[512], *wb = sl < 512 ? ws : palloc((size_t)(sl + 1) * sizeof(pg_wchar));
		int wl = pg_mb2wchar_with_len((const char *)data, wb, (int)sl), rc;
		regex_t *re =
			*cached ? (regex_t *)*cached : RE_compile_and_cache((text *)pattern, (int)flags, (Oid)coll);
		*cached = re;
		rc = pg_regexec(re, wb, (size_t)wl, 0, NULL, 0, NULL, 0);
		if (wb != ws)
			pfree(wb);
		if (rc != REG_OKAY && rc != REG_NOMATCH)
		{
			char eb[100];
			pg_regerror(rc, re, eb, sizeof(eb));
			ereport(ERROR, (errcode(ERRCODE_INVALID_REGULAR_EXPRESSION),
							errmsg("regular expression failed: %s", eb)));
		}
		*hit = rc == REG_OKAY;
	}
	ROW_END();
}

extern SiftStatus sift_row_json(MemoryContext ctx, Datum doc, const char *key, uint32 length,
								const char **data, uint32 *size, bool *isnull, ErrorData **failure,
								SiftErrBuf *err);
SiftStatus
sift_row_json(MemoryContext ctx, Datum doc, const char *key, uint32 length, const char **data, uint32 *size,
			  bool *isnull, ErrorData **failure, SiftErrBuf *err)
{
	ROW_TRY(ctx)
	{
		const uint32 kl = (uint32)length;
		char kb[128];
		Datum kd = kl <= 126 ? (SET_VARSIZE_SHORT(kb, kl + VARHDRSZ_SHORT),
								memcpy(kb + VARHDRSZ_SHORT, key, kl), PointerGetDatum(kb))
							 : PointerGetDatum(cstring_to_text_with_len((const char *)key, (int)kl));
		FmgrInfo fl;
		Datum res;
		LOCAL_FCINFO(fc, 2);
		fmgr_info(F_JSONB_OBJECT_FIELD_TEXT, &fl);
		InitFunctionCallInfoData(*fc, &fl, 2, InvalidOid, NULL, NULL);
		fc->args[0] = (NullableDatum){.value = (Datum)doc, .isnull = false};
		fc->args[1] = (NullableDatum){.value = kd, .isnull = false};
		res = jsonb_object_field_text(fc);
		if (kl > 126)
			pfree(DatumGetPointer(kd));
		*isnull = fc->isnull;
		if (!fc->isnull)
		{
			text *t = DatumGetTextPP(res);
			*data = VARDATA_ANY(t);
			*size = VARSIZE_ANY_EXHDR(t);
		}
	}
	ROW_END();
}

extern SiftStatus sift_row_case(MemoryContext ctx, const char *data, uint32 length, Oid coll, bool upper,
								const char **result, uint32 *size, ErrorData **failure, SiftErrBuf *err);
SiftStatus
sift_row_case(MemoryContext ctx, const char *data, uint32 length, Oid coll, bool upper, const char **result,
			  uint32 *size, ErrorData **failure, SiftErrBuf *err)
{
	ROW_TRY(ctx)
	{
		char *cv = upper ? str_toupper((const char *)data, (size_t)length, (Oid)coll)
						 : str_tolower((const char *)data, (size_t)length, (Oid)coll);
		*result = cv;
		*size = (uint32)strlen(cv);
	}
	ROW_END();
}
