/*
 * test/common/rs_shim_bm25.c - weak stand-in for sift_bm25_host_op (host_pg/bm25_pg_runtime.c) in standalone harnesses:
 * memory contexts, encoding checks, regular expressions and limits. An op without a stand-in raises.
 */
#include "postgres.h"

#include "catalog/pg_collation.h"
#include "mb/pg_wchar.h"
#include "regex/regex.h"
#include "utils/memutils.h"

#include "bm25/eval/eval.h"
#include "core/sift_rs_ffi.h"
#include "test/common/pgshim.h"
#include "test/common/rs_shim.h"

/* the regex engine is the harness's: without one, op 12 has no stand-in */
#pragma weak pg_regcomp
#pragma weak pg_regexec
#pragma weak pg_regfree

typedef struct Bm25ShimCall
{
	void	   *p[8];
	int64_t		i[8];
	uint64_t	u[8];
	double		f[4];
	bool		b[4];
} Bm25ShimCall;

__attribute__((weak)) SiftStatus
sift_bm25_host_op(int32_t op, Bm25ShimCall *c, SiftErrBuf *err)
{
	SiftStatus	st;
	int			sub = (int) c->i[0];

	RS_SHIM_TRY(err, st)
	{
		if (op == 0)
		{
			if (sub == 0)
				c->p[0] = CurrentMemoryContext;
			else if (sub == 1)
				c->p[0] = MemoryContextSwitchTo((MemoryContext) c->p[0]);
			else if (sub == 2)
				c->p[0] = c->b[0] ? AllocSetContextCreateInternal((MemoryContext) c->p[0], (const char *) c->p[1], ALLOCSET_SMALL_SIZES) : AllocSetContextCreateInternal((MemoryContext) c->p[0], (const char *) c->p[1], ALLOCSET_DEFAULT_SIZES);
			else if (sub == 3)
				MemoryContextReset((MemoryContext) c->p[0]);
			else if (sub == 4)
				MemoryContextDelete((MemoryContext) c->p[0]);
			else if (sub == 5)
				c->p[0] = GetMemoryChunkContext(c->p[0]);
			else if (sub == 6 || sub == 7)
				c->u[0] = 0;
		}
		else if (op == 1)
		{
			MemoryContext mcxt = c->p[0] != NULL ? (MemoryContext) c->p[0] : CurrentMemoryContext;

			if (sub == 0)
				c->p[0] = c->b[1] ? MemoryContextAllocExtended(mcxt, (Size) c->u[0], MCXT_ALLOC_HUGE | (c->b[0] ? MCXT_ALLOC_ZERO : 0)) : (c->b[0] ? MemoryContextAllocZero(mcxt, (Size) c->u[0]) : MemoryContextAlloc(mcxt, (Size) c->u[0]));
			else if (sub == 1)
				c->p[0] = MemoryContextAllocAligned(mcxt, (Size) c->u[0], (Size) c->u[1], c->b[0] ? MCXT_ALLOC_ZERO : 0);
			else if (sub == 2)
				c->p[0] = c->b[0] ? repalloc_huge(c->p[0], (Size) c->u[0]) : repalloc(c->p[0], (Size) c->u[0]);
			else if (sub == 3 && c->p[0] != NULL)
				pfree(c->p[0]);
		}
		else if (op == 12 && pg_regcomp != NULL && (sub == 0 || sub == 2))
		{
			regex_t    *re = sub == 0 ? palloc0(sizeof(regex_t)) : (regex_t *) c->p[0];
			pg_wchar   *w = palloc((c->i[1] + 1) * sizeof(pg_wchar));
			int			wl = pg_wchar_table[GetDatabaseEncoding()].mb2wchar_with_len(c->p[sub == 0 ? 0 : 1], w, (int) c->i[1]);

			if (sub == 0)
			{
				c->i[2] = pg_regcomp(re, w, wl, REG_ADVANCED | REG_NOSUB, C_COLLATION_OID) == REG_OKAY ? 0 : 2;
				c->p[1] = re;
			}
			else
				c->i[2] = pg_regexec(re, w, wl, 0, NULL, 0, NULL, 0) == REG_OKAY ? 0 : 1;
			pfree(w);
		}
		else if (op == 12 && pg_regcomp != NULL && (sub == 1 || sub == 4))
			c->b[0] = false;	/* no fixed prefix, nothing a context reset has to free */
		else if (op == 12 && pg_regcomp != NULL && sub == 3)
		{
			pg_regfree((regex_t *) c->p[0]);
			pfree(c->p[0]);
		}
		else if (op == 12 && sub == 5)
			c->i[1] = pg_encoding_mblen(GetDatabaseEncoding(), (const char *) c->p[0]);
		else if (op == 13 && sub == 4)
			c->b[0] = GetDatabaseEncoding() == PG_UTF8;
		else if (op == 13 && sub == 6)
		{
			if (pg_encoding_verifymbstr(GetDatabaseEncoding(), (const char *) c->p[0], (int) c->i[1]) != (int) c->i[1])
				ereport(ERROR, (errcode(ERRCODE_CHARACTER_NOT_IN_REPERTOIRE), errmsg("invalid byte sequence")));
		}
		else if (op == 23 && sub == 0)
			*c = (Bm25ShimCall) {
				.i = {0, 512, SIFT_MAX_LEAVES, SIFT_PLAN_MAX_EXPANSIONS, 4096, 4, 65536},
				.u = {c->b[0] ? UINT64CONST(256) << 30 : PG_UINT32_MAX, c->b[0] ? UINT64CONST(256) << 30 : PG_UINT32_MAX,
				PG_INT32_MAX / 2, UINT64CONST(2) << 20, 65536, UINT64CONST(64) << 20},
			};
		else
			elog(ERROR, "sift_bm25_host_op: no stand-in for op %d.%d", op, sub);
	}
	RS_SHIM_CATCH();
	return st;
}
