/*
 * host_pg/core_util_pg.c - Irreducible host C leaves for core arena/scope,
 * spool BufFile/FileSet/SpinLock, and error raising.
 * Shared with SQLite/MariaDB via sqlite/host/core_util_host.c and with
 * standalone harnesses via test/common/rules.mk (SIFT_RS_SHIM_HOST_PG).
 */
#include "core/host.h"

#include <stdarg.h>
#include <stdio.h>

#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
#include "core/sift_rs_ffi.h"
#elif defined(SIFT_RS_SHIM_HOST_PG)
#include "storage/buffile.h"
#include "test/common/rs_shim.h"
#else
#include "host_pg/ffi_pg.h"
#endif

#include "core/damage.h"
#include "core/f1/page.h"
#include "core/par/portable.h"
#include "core/spool.h"

StaticAssertDecl(offsetof(SiftSpoolArena, free) == offsetof(SiftSpoolArena, next) + sizeof(Size),
				 "SiftSpoolArena.free follows next");
StaticAssertDecl(offsetof(SiftSpoolArena, live) == offsetof(SiftSpoolArena, free) + sizeof(Size),
				 "SiftSpoolArena.live follows free");
StaticAssertDecl(offsetof(SiftSpoolArena, nblocks) == offsetof(SiftSpoolArena, live) + sizeof(pg_atomic_uint64),
				 "SiftSpoolArena.nblocks follows live");
StaticAssertDecl(offsetof(SiftSegHeaderData, extents) == 132,
				 "SiftSegHeaderData.extents offset matches Rust layout");

#ifndef UTIL_TRY
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
#define UTIL_TRY(err_out, st_var)	do { (void) (err_out); (st_var) = SIFT_STATUS_OK; {
#define UTIL_CATCH()				} } while (0)
#elif defined(SIFT_RS_SHIM_HOST_PG)
#define UTIL_TRY(err_out, st_var)	RS_SHIM_TRY(err_out, st_var)
#define UTIL_CATCH()				RS_SHIM_CATCH()
#else
#define UTIL_TRY(err_out, st_var)	SIFT_HOST_TRY(err_out, st_var)
#define UTIL_CATCH()				SIFT_HOST_CATCH()
#endif
#endif

extern SiftScope *sift_util_scope_get(void);
extern void __attribute__((noreturn)) sift_util_scope_longjmp(SiftScope *sc);
extern void *sift_util_current_mcxt(void);
extern void *sift_util_alloc_huge_aligned(void *cx, size_t bytes, size_t align, SiftErrBuf *err);
extern SiftStatus sift_util_mcxt_register_cb(void *cx, MemoryContextCallbackFunction func, void *arg, SiftErrBuf *err);
extern size_t sift_util_spool_arena_data_off(void);
extern size_t sift_util_spool_arena_next_off(void);
extern void __attribute__((noreturn)) sift_util_raise(Relation rel, SiftStatus st, const SiftErrBuf *err);

_Thread_local SiftScope *sift_scope;

SiftScope *
sift_util_scope_get(void)
{
	return sift_scope;
}

void
sift_util_scope_longjmp(SiftScope *sc)
{
	_longjmp(*sc->jmp, 1);
}

void
sift_throw(SiftErrCode code, const char *hint, const char *fmt, ...)
{
	SiftScope  *sc = sift_scope;
	va_list		ap;

	Assert(sc != NULL);
	sc->err->code = code;
	sc->err->hint = hint;
	va_start(ap, fmt);
	vsnprintf(sc->err->msg, sizeof(sc->err->msg), fmt, ap);
	va_end(ap);
	_longjmp(*sc->jmp, 1);
}

void *
sift_util_current_mcxt(void)
{
	return (void *) CurrentMemoryContext;
}

void *
sift_util_alloc_huge_aligned(void *cx, size_t bytes, size_t align, SiftErrBuf *err)
{
	MemoryContext const mcx = cx != NULL ? (MemoryContext) cx : CurrentMemoryContext;
	void *volatile ptr = NULL;
	SiftStatus	st;

	UTIL_TRY(err, st)
	{
		ptr = MemoryContextAllocAligned(mcx, bytes, align, MCXT_ALLOC_HUGE);
	}
	UTIL_CATCH();
	return st == SIFT_STATUS_OK ? ptr : NULL;
}

SiftStatus
sift_util_mcxt_register_cb(void *cx, MemoryContextCallbackFunction func, void *arg, SiftErrBuf *err)
{
	MemoryContext const mcx = cx != NULL ? (MemoryContext) cx : CurrentMemoryContext;
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB) || defined(SIFT_RS_SHIM_HOST_PG)
	SiftStatus	st;

	UTIL_TRY(err, st)
	{
		MemoryContextCallback *cb = MemoryContextAlloc(mcx, sizeof(*cb));

		*cb = (MemoryContextCallback) {.func = func, .arg = arg};
		MemoryContextRegisterResetCallback(mcx, cb);
	}
	UTIL_CATCH();
	return st;
#else
	return sift_host_mcxt_register_cb(mcx, func, arg, err);
#endif
}

size_t
sift_util_spool_arena_data_off(void)
{
	return offsetof(SiftSpoolArena, data);
}

size_t
sift_util_spool_arena_next_off(void)
{
	return offsetof(SiftSpoolArena, next);
}

void sift_util_spool_spin_init(SiftSpoolArena *arena);
void sift_util_spool_spin_acquire(SiftSpoolArena *arena);
void sift_util_spool_spin_release(SiftSpoolArena *arena);
SiftStatus sift_util_buffile_create(MemoryContext context, FileSet *fs, const char *name, HostBufFile **out, SiftErrBuf *err);
SiftStatus sift_util_buffile_open(FileSet *fs, const char *name, HostBufFile **out, SiftErrBuf *err);
SiftStatus sift_util_buffile_export(BufFile *file, SiftErrBuf *err);
SiftStatus sift_util_buffile_delete(FileSet *fs, const char *name, SiftErrBuf *err);

void sift_util_spool_spin_init(SiftSpoolArena *arena)
{
	SpinLockInit(&arena->lock);
}

void sift_util_spool_spin_acquire(SiftSpoolArena *arena)
{
	SpinLockAcquire(&arena->lock);
}

void sift_util_spool_spin_release(SiftSpoolArena *arena)
{
	SpinLockRelease(&arena->lock);
}

SiftStatus sift_util_buffile_create(MemoryContext context, FileSet *fs, const char *name, HostBufFile **out, SiftErrBuf *err)
{
	MemoryContext old = CurrentMemoryContext;
	SiftStatus st;

	*out = NULL;
	UTIL_TRY(err, st)
	{
		MemoryContextSwitchTo(context);
		*out = (HostBufFile *) (fs ? BufFileCreateFileSet(fs, name) : BufFileCreateTemp(false));
	}
	UTIL_CATCH();
	MemoryContextSwitchTo(old);
	return st;
}

SiftStatus sift_util_buffile_open(FileSet *fs, const char *name, HostBufFile **out, SiftErrBuf *err)
{
	SiftStatus st;

	*out = NULL;
	UTIL_TRY(err, st)
	{
		*out = (HostBufFile *) BufFileOpenFileSet(fs, name, O_RDONLY, false);
	}
	UTIL_CATCH();
	return st;
}

SiftStatus sift_util_buffile_export(BufFile *file, SiftErrBuf *err)
{
	SiftStatus st;

	UTIL_TRY(err, st)
	{
		BufFileExportFileSet(file);
	}
	UTIL_CATCH();
	return st;
}

SiftStatus sift_util_buffile_delete(FileSet *fs, const char *name, SiftErrBuf *err)
{
	SiftStatus st;

	UTIL_TRY(err, st)
	{
		BufFileDeleteFileSet(fs, name, false);
	}
	UTIL_CATCH();
	return st;
}

static void __attribute__((noreturn))
util_ereport_code(int sqlstate, const char *msg, const char *detail, const char *hint)
{
	if (detail != NULL && hint != NULL)
		ereport(ERROR, (errcode(sqlstate), errmsg("%s", msg), errdetail("%s", detail), errhint("%s", hint)));
	else if (detail != NULL)
		ereport(ERROR, (errcode(sqlstate), errmsg("%s", msg), errdetail("%s", detail)));
	else if (hint != NULL)
		ereport(ERROR, (errcode(sqlstate), errmsg("%s", msg), errhint("%s", hint)));
	else
		ereport(ERROR, (errcode(sqlstate), errmsg("%s", msg)));
	pg_unreachable();
}

void
sift_util_raise(Relation rel, SiftStatus st, const SiftErrBuf *err)
{
	static const SiftStatus sts[] = {
		SIFT_STATUS_ERR_UNSUPPORTED, SIFT_STATUS_ERR_LIMIT, SIFT_STATUS_ERR_SYNTAX,
		SIFT_STATUS_ERR_INVALID_PARAM, SIFT_STATUS_ERR_RANGE, SIFT_STATUS_ERR_OOM,
		SIFT_STATUS_ERR_CANCELED
	};
	static const int codes[] = {
		ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_PROGRAM_LIMIT_EXCEEDED, ERRCODE_SYNTAX_ERROR,
		ERRCODE_INVALID_PARAMETER_VALUE, ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE, ERRCODE_OUT_OF_MEMORY,
		ERRCODE_QUERY_CANCELED
	};
	const char *msg = (err != NULL && err->msg[0] != '\0') ? err->msg : "sift runtime error";
	const char *detail = (err != NULL && err->detail[0] != '\0') ? err->detail : NULL;
	const char *hint = (err != NULL && err->hint[0] != '\0') ? err->hint : NULL;

	if (st == SIFT_STATUS_ERR_CORRUPT_DATA)
	{
		if (detail != NULL)
			SIFT_DAMAGE_DATA(rel, errmsg("%s", msg), errdetail("%s", detail));	/* check-errors: allow */
		else
			SIFT_DAMAGE_DATA(rel, errmsg("%s", msg));	/* check-errors: allow */
	}
	if (st == SIFT_STATUS_ERR_CORRUPT_INDEX)
	{
		if (detail != NULL)
			SIFT_DAMAGE_INDEX(rel, errmsg("%s", msg), errdetail("%s", detail));	/* check-errors: allow */
		else
			SIFT_DAMAGE_INDEX(rel, errmsg("%s", msg));	/* check-errors: allow */
	}
	for (size_t i = 0; i < lengthof(sts); i++)
	{
		if (sts[i] == st)
			util_ereport_code(codes[i], msg, detail, hint);
	}
	if (st == SIFT_STATUS_ERR_HOST_PROPAGATE && err != NULL && err->arg0 != 0)
		util_ereport_code((int) err->arg0, msg, detail, hint);
	SIFT_INVARIANT(false, "%s", msg);
	pg_unreachable();
}
