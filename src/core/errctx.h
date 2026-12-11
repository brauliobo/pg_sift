/*
 * core/errctx.h - the context line of the errors raised while the index (or sift_table) is read or maintained: `sift index "schema.name"`, and
 * `, segment N` where the caller knows it. A decoder below a scan cannot name the index (it gets bytes); the scope that called it does, so every
 * entry into the engine pushes one for the length of the call (scripts/check/errctx.tsv lists the files whose corruption messages rely on it,
 * scripts/check/errors.sh enforces it).
 */
#ifndef SIFT_ERRCTX_H
#define SIFT_ERRCTX_H

#include "postgres.h"
#include "utils/memutils.h"
#include "utils/relcache.h"

typedef struct SiftErrCtx
{
	ErrorContextCallback cb;
	Oid			relid;
	uint64		segment;
	bool		segmented;
	const void *owner;			/* who froze the line below (sift_errctx_freeze); NULL: nobody */
	const char *what;			/* the frozen line: "index" or "table", and the name ("schema.name", empty: not frozen), kept in the scope so that no context it outlives holds it */
	char		name[2 * NAMEDATALEN + 2];
} SiftErrCtx;

/* Four stores: nothing is looked up until an error is reported. Pop before the relation can go away, in the order of the pushes */
extern void sift_errctx_push(SiftErrCtx *ctx, Oid relid);
extern void sift_errctx_pop(SiftErrCtx *ctx);

/* The scope of a function that reports what is wrong with an index (sift.check, col_verify, ...): the damage it finds is its answer, and does not take the index out of service */
extern void sift_errctx_push_diagnostic(SiftErrCtx *ctx, Oid relid);

/* The relation of the innermost scope on the error stack (false: none); *diagnostic: a diagnostic scope is on the stack */
extern bool sift_errctx_scope(Oid *relid, bool *diagnostic);

/* The segment (generation) the errors from now on belong to */
static inline void
sift_errctx_segment(SiftErrCtx *ctx, uint64 gen)
{
	ctx->segment = gen;
	ctx->segmented = true;
}

static inline void
sift_errctx_whole(SiftErrCtx *ctx)
{
	ctx->segmented = false;
}

/*
 * Resolves the line of every scope on the stack that is not frozen yet and keeps it there until sift_errctx_thaw(owner), so that a report raised where no lock may be taken
 * (core/extlock.h) reads no catalog and no cache. A scope pushed after the freeze is not frozen
 */
extern void sift_errctx_freeze(const void *owner);
extern void sift_errctx_thaw(const void *owner);

/* "schema.name" of the relation of a frozen scope, NULL when no frozen scope is of it */
extern const char *sift_errctx_frozen_name(Oid relid);

/* "schema.name" of the relation, "OID n" when it is gone */
extern char *sift_errctx_name(Oid relid);

/* The one refusal of an ALTER INDEX that would leave the segments of an index that holds some under other options (0A000): the replacement is built beside it */
extern void sift_lane_alter_refuse(Relation index, const char *what);

static inline const char *
sift_error_keep(const char *s)
{
	return s == NULL ? NULL : MemoryContextStrdup(ErrorContext, s);
}

/*
 * e with its file, function, domains and message id in ErrorContext: ReThrowError and ThrowErrorData copy its message there but keep those, and a frame the error unwinds can delete the
 * context of a CopyErrorData copy (its PG_FINALLY) before the report reads them. They live until the error is flushed
 */
static inline ErrorData
sift_error_kept(const ErrorData *e)
{
	ErrorData	r = *e;

	r.filename = sift_error_keep(e->filename);
	r.funcname = sift_error_keep(e->funcname);
	r.domain = sift_error_keep(e->domain);
	r.context_domain = sift_error_keep(e->context_domain);
	r.message_id = sift_error_keep(e->message_id);
	return r;
}

/* ReThrowError of a CopyErrorData copy */
static inline void __attribute__((noreturn))
sift_error_rethrow(const ErrorData *e)
{
	ErrorData	r = sift_error_kept(e);

	ReThrowError(&r);
}

/* ThrowErrorData of an ERROR, a CopyErrorData copy or the error of an ErrorSaveContext: raised as a new error, with the error context of the frame that throws it */
static inline void __attribute__((noreturn))
sift_error_throw(const ErrorData *e)
{
	ErrorData	r = sift_error_kept(e);

	Assert(e->elevel == ERROR);
	ThrowErrorData(&r);
	pg_unreachable();
}

#endif							/* SIFT_ERRCTX_H */
