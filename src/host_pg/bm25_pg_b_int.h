/*
 * host_pg/bm25_pg_b_int.h - Shared internal declarations for BM25 Slice B PG leaf shims.
 */
#ifndef SIFT_BM25_PG_B_INT_H
#define SIFT_BM25_PG_B_INT_H

#include "postgres.h"
#include "host_pg/ffi_pg.h"

typedef struct Bm25PgCall
{
	void	   *p[8];
	int64		i[8];
	uint64		u[8];
	double		f[4];
	bool		b[4];
} Bm25PgCall;

typedef struct Bm25WbufHint
{
	uint64		seg_gen;
	uint16		format;
	BlockNumber hdr;
	BlockNumber tail[8];
	bool		has_bm25_64bit;
	bool		bm25_64bit;
} Bm25WbufHint;

StaticAssertDecl(sizeof(Bm25WbufHint) == 56, "Bm25WbufHint must match Rust WbufHint");

extern SiftStatus sift_rs_bm25_pg_entry(int32 id, Bm25PgCall *c, SiftErrBuf *err);
extern SiftStatus sift_rs_bm25_sql_entry(int32 id, FunctionCallInfo fcinfo, uint64 *out, bool *isnull, SiftErrBuf *err);
extern SiftStatus sift_bm25_pg_op(int32 op, Bm25PgCall *c, SiftErrBuf *err);

extern void bm25_pg_b_call(int32 id, Bm25PgCall *c);
extern void bm25_pg_b_exec_maint(int32 op, Bm25PgCall *c);
extern void bm25_pg_b_exec_plan_a(int32 op, Bm25PgCall *c);
extern void bm25_pg_b_exec_plan_b(int32 op, Bm25PgCall *c);

#endif
