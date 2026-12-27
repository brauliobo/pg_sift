/*
 * test/common/rs_shim_bm25.c - weak stand-ins for host_pg/bm25_pg_runtime.c in standalone harnesses:
 * memory contexts, encoding checks, float formatting, regular expressions and limits.
 */
#include "postgres.h"

#include "catalog/pg_collation.h"
#include "mb/pg_wchar.h"
#include "regex/regex.h"
#include "utils/float.h"
#include "utils/memutils.h"

#include "bm25/eval/int.h"
#include "core/sift_rs_ffi.h"
#include "test/common/pgshim.h"
#include "test/common/rs_shim.h"

#pragma weak pg_regcomp
#pragma weak pg_regexec
#pragma weak pg_regfree

__attribute__((weak)) SiftStatus
sift_bm25_mcxt_create(MemoryContext cx, const char *name, bool small, void **out, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		*out = small ? AllocSetContextCreateInternal(cx, name, ALLOCSET_SMALL_SIZES)
			: AllocSetContextCreateInternal(cx, name, ALLOCSET_DEFAULT_SIZES);
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) SiftStatus
sift_bm25_alloc(MemoryContext cx, Size bytes, bool zero, bool huge, void **out, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		MemoryContext mcxt = cx != NULL ? cx : CurrentMemoryContext;

		*out = huge ? MemoryContextAllocExtended(mcxt, bytes, MCXT_ALLOC_HUGE | (zero ? MCXT_ALLOC_ZERO : 0))
			: (zero ? MemoryContextAllocZero(mcxt, bytes) : MemoryContextAlloc(mcxt, bytes));
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) SiftStatus
sift_bm25_alloc_aligned(MemoryContext cx, Size bytes, Size align, bool zero, void **out, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		MemoryContext mcxt = cx != NULL ? cx : CurrentMemoryContext;

		*out = MemoryContextAllocAligned(mcxt, bytes, align, zero ? MCXT_ALLOC_ZERO : 0);
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) SiftStatus
sift_bm25_repalloc(void *ptr, Size bytes, bool huge, void **out, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		*out = huge ? repalloc_huge(ptr, bytes) : repalloc(ptr, bytes);
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) SiftStatus
sift_bm25_pg_context(int64 arg_i0, void **arg_p0, uint64 *arg_u0, SiftErrBuf *err)
{
	SiftStatus	st;
	int			sub = (int) arg_i0;

	RS_SHIM_TRY(err, st)
	{
		if (sub == 3)
			MemoryContextReset((MemoryContext) (*arg_p0));
		else if (sub == 4)
			MemoryContextDelete((MemoryContext) (*arg_p0));
		else if (sub == 5)
			*arg_p0 = GetMemoryChunkContext(*arg_p0);
		else if (sub == 6 || sub == 7)
			*arg_u0 = 0;
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) SiftStatus
sift_bm25_pg_free(void *arg_p0, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		if (arg_p0 != NULL)
			pfree(arg_p0);
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) SiftStatus
sift_bm25_pg_float(double arg_f0, void *arg_p0, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		float_to_shortest_decimal_buf((float4) arg_f0, (char *) arg_p0);
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) SiftStatus
sift_bm25_pg_regex(int64 arg_i0, int64 *arg_i1, void *arg_p0, void **arg_p1, int64 *arg_i2, bool *arg_b1,
				   void *arg_p2, uint64 arg_u0, bool *arg_b0, int64 *arg_i3, SiftErrBuf *err)
{
	SiftStatus	st;
	int			sub = (int) arg_i0;

	(void) arg_b1;
	(void) arg_p2;
	(void) arg_u0;
	(void) arg_i3;
	RS_SHIM_TRY(err, st)
	{
		if (pg_regcomp != NULL && (sub == 0 || sub == 2))
		{
			regex_t    *re = sub == 0 ? palloc0(sizeof(regex_t)) : (regex_t *) arg_p0;
			pg_wchar   *w = palloc((*arg_i1 + 1) * sizeof(pg_wchar));
			int			wl = pg_wchar_table[GetDatabaseEncoding()].mb2wchar_with_len(
				sub == 0 ? arg_p0 : *arg_p1, w, (int) (*arg_i1));

			if (sub == 0)
			{
				*arg_i2 = pg_regcomp(re, w, wl, REG_ADVANCED | REG_NOSUB, C_COLLATION_OID) == REG_OKAY ? 0 : 2;
				*arg_p1 = re;
			}
			else
				*arg_i2 = pg_regexec(re, w, wl, 0, NULL, 0, NULL, 0) == REG_OKAY ? 0 : 1;
			pfree(w);
		}
		else if (pg_regcomp != NULL && (sub == 1 || sub == 4))
			*arg_b0 = false;
		else if (pg_regcomp != NULL && sub == 3)
		{
			pg_regfree((regex_t *) arg_p0);
			pfree(arg_p0);
		}
		else if (sub == 5)
			*arg_i1 = pg_encoding_mblen(GetDatabaseEncoding(), (const char *) arg_p0);
		else
			elog(ERROR, "sift_bm25_pg_regex: no stand-in for sub %d", sub);
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) SiftStatus
sift_bm25_pg_encoding(int64 arg_i0, bool *arg_b0, void *arg_p0, void **arg_p2, void **arg_p1,
					  int64 *arg_i1, int64 *arg_i2, bool *arg_b1, bool *arg_b2, SiftErrBuf *err)
{
	SiftStatus	st;
	int			sub = (int) arg_i0;

	(void) arg_p2;
	(void) arg_p1;
	(void) arg_i2;
	(void) arg_b1;
	(void) arg_b2;
	RS_SHIM_TRY(err, st)
	{
		if (sub == 0 || sub == 4)
			*arg_b0 = GetDatabaseEncoding() == PG_UTF8;
		else if (sub == 6)
		{
			if (pg_encoding_verifymbstr(GetDatabaseEncoding(), (const char *) arg_p0, (int) (*arg_i1)) != (int) (*arg_i1))
				ereport(ERROR, (errcode(ERRCODE_CHARACTER_NOT_IN_REPERTOIRE), errmsg("invalid byte sequence")));
		}
		else
			elog(ERROR, "sift_bm25_pg_encoding: no stand-in for sub %d", sub);
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) SiftStatus
sift_bm25_pg_limits(int64 arg_i0, int64 *arg_i1, int64 *arg_i2, int64 *arg_i3, int64 *arg_i4,
					int64 *arg_i5, int64 *arg_i6, uint64 *arg_u0, bool *arg_b0, uint64 *arg_u1,
					uint64 *arg_u2, uint64 *arg_u3, uint64 *arg_u4, uint64 *arg_u5, SiftErrBuf *err)
{
	SiftStatus	st;
	int			sub = (int) arg_i0;

	RS_SHIM_TRY(err, st)
	{
		if (sub == 0)
		{
			bool		large = *arg_b0;

			*arg_i1 = 512;
			*arg_i2 = SIFT_MAX_LEAVES;
			*arg_i3 = SIFT_PLAN_MAX_EXPANSIONS;
			*arg_i4 = 4096;
			*arg_i5 = 4;
			*arg_i6 = 65536;
			*arg_u0 = large ? UINT64CONST(256) << 30 : PG_UINT32_MAX;
			*arg_u1 = large ? UINT64CONST(256) << 30 : PG_UINT32_MAX;
			*arg_u2 = PG_INT32_MAX / 2;
			*arg_u3 = UINT64CONST(2) << 20;
			*arg_u4 = 65536;
			*arg_u5 = UINT64CONST(64) << 20;
		}
		else
			elog(ERROR, "sift_bm25_pg_limits: no stand-in for sub %d", sub);
	}
	RS_SHIM_CATCH();
	return st;
}
