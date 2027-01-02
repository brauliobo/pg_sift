#include "core/host.h"
#include <stdarg.h>
#include <stdio.h>
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
#include "core/span.h"
#elif defined(SIFT_RS_SHIM_HOST_PG)
#include "test/common/rs_shim.h"
#else
#include "postgres/ffi.h"
#endif
#include "core/f1/page.h"
#include "core/sift.h"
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
#define UTIL_RETHROW(report)		sift_error_rethrow(report)
#endif
#endif
extern void __attribute__((noreturn)) sift_util_scope_longjmp(SiftScope *sc);
extern void __attribute__((noreturn)) sift_util_raise(Relation rel, SiftStatus st, const SiftErrBuf *err);
_Thread_local SiftScope *sift_scope;
SiftScope * sift_util_scope_get(void) { return sift_scope; }
void sift_util_scope_set(SiftScope *sc) { sift_scope = sc; }
void sift_util_scope_longjmp(SiftScope *sc) { _longjmp(*sc->jmp, 1); }
static SiftStatus util_gran_capture_err(const SiftErr *gerr, SiftErrBuf *eb) {
	static const SiftStatus map[] = {
		[SIFT_ERR_CORRUPT] = SIFT_STATUS_ERR_CORRUPT_DATA, [SIFT_ERR_UNSUPPORTED] = SIFT_STATUS_ERR_UNSUPPORTED,
		[SIFT_ERR_RANGE] = SIFT_STATUS_ERR_RANGE, [SIFT_ERR_INVALID_PARAM] = SIFT_STATUS_ERR_INVALID_PARAM,
		[SIFT_ERR_LIMIT] = SIFT_STATUS_ERR_LIMIT, [SIFT_ERR_ARENA_FULL] = SIFT_STATUS_ERR_ARENA_FULL,
		[SIFT_ERR_SERIAL] = SIFT_STATUS_ERR_SERIAL_FALLBACK, [SIFT_ERR_WORK_MEM] = SIFT_STATUS_ERR_WORK_MEM,
	};
	SiftStatus st = (size_t) gerr->code < lengthof(map) && map[gerr->code] ? map[gerr->code] : SIFT_STATUS_ERR_CORRUPT_DATA;
	size_t mlen = Min(strnlen(gerr->msg, sizeof(gerr->msg)), sizeof(eb->msg) - 1);
	eb->report = NULL;
	eb->status = st;
	eb->arg0 = gerr->arg0;
	eb->arg1 = gerr->arg1;
	if (gerr->code == SIFT_ERR_ARENA_FULL && sift_arena_scoped() && (gerr->arg0 || gerr->arg1)) {
		sift_scope->err->arg0 = gerr->arg0;
		sift_scope->err->arg1 = gerr->arg1;
	}
	memcpy(eb->msg, gerr->msg, mlen);
	eb->msg[mlen] = '\0';
	eb->msg_len = (uint32_t) mlen;
	return st;
}
SiftStatus sift_gran_try_call(void (*fn)(void *), void *arg, SiftErrBuf *err) {
	SiftStatus st = SIFT_STATUS_OK;
	if (sift_arena_scoped()) {
		SiftErr gerr = {0};
		SiftScope gsc;
		jmp_buf gjmp;
		sift_scope_enter(&gsc, sift_scope->arena, &gerr, &gjmp);
		if (_setjmp(gjmp) == 0) {
			fn(arg);
			sift_scope_leave(&gsc);
		} else {
			sift_scope_leave(&gsc);
			st = util_gran_capture_err(&gerr, err);
		}
		return st;
	}
	UTIL_TRY(err, st) {
		fn(arg);
	}
	UTIL_CATCH();
	return st;
}
void sift_throw(SiftErrCode code, const char *hint, const char *fmt, ...) {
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
void * sift_util_current_mcxt(void) { return (void *) CurrentMemoryContext; }
void * sift_util_alloc_huge_aligned(void *cx, size_t bytes, size_t align, SiftErrBuf *err)
{
	MemoryContext const mcx = cx != NULL ? (MemoryContext) cx : CurrentMemoryContext;
	void *volatile ptr = NULL;
	SiftStatus	st;
	UTIL_TRY(err, st) {
		ptr = MemoryContextAllocAligned(mcx, bytes, align, MCXT_ALLOC_HUGE);
	}
	UTIL_CATCH();
	return st == SIFT_STATUS_OK ? ptr : NULL;
}
SiftStatus sift_util_mcxt_register_cb(void *cx, MemoryContextCallbackFunction func, void *arg, SiftErrBuf *err)
{
	MemoryContext const mcx = cx != NULL ? (MemoryContext) cx : CurrentMemoryContext;
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB) || defined(SIFT_RS_SHIM_HOST_PG)
	SiftStatus	st;
	UTIL_TRY(err, st) {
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
size_t sift_util_spool_arena_data_off(void) { return offsetof(SiftSpoolArena, data); }
size_t sift_util_spool_arena_next_off(void) { return offsetof(SiftSpoolArena, next); }
void sift_util_spool_spin_init(SiftSpoolArena *arena);
void sift_util_spool_spin_acquire(SiftSpoolArena *arena);
void sift_util_spool_spin_release(SiftSpoolArena *arena);
void sift_util_spool_spin_init(SiftSpoolArena *arena) { SpinLockInit(&arena->lock); }
void sift_util_spool_spin_acquire(SiftSpoolArena *arena) { SpinLockAcquire(&arena->lock); }
void sift_util_spool_spin_release(SiftSpoolArena *arena) { SpinLockRelease(&arena->lock); }
static void __attribute__((noreturn)) util_ereport_code(int sqlstate, const char *msg, const char *detail, const char *hint) {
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
void sift_util_raise(Relation rel, SiftStatus st, const SiftErrBuf *err)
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
#ifdef UTIL_RETHROW
	if (err != NULL && err->report != NULL)
		UTIL_RETHROW(err->report);
#endif
	if (st == SIFT_STATUS_ERR_CORRUPT_DATA) {
		if (detail != NULL)
			SIFT_DAMAGE_DATA(rel, errmsg("%s", msg), errdetail("%s", detail));	/* check-errors: allow */
		else
			SIFT_DAMAGE_DATA(rel, errmsg("%s", msg));	/* check-errors: allow */
	}
	if (st == SIFT_STATUS_ERR_CORRUPT_INDEX) {
		if (detail != NULL)
			SIFT_DAMAGE_INDEX(rel, errmsg("%s", msg), errdetail("%s", detail));	/* check-errors: allow */
		else
			SIFT_DAMAGE_INDEX(rel, errmsg("%s", msg));	/* check-errors: allow */
	}
	for (size_t i = 0; i < lengthof(sts); i++) {
		if (sts[i] == st)
			util_ereport_code(codes[i], msg, detail, hint);
	}
	if (st == SIFT_STATUS_ERR_HOST_PROPAGATE && err != NULL && err->arg0 != 0)
		util_ereport_code((int) err->arg0, msg, detail, hint);
	SIFT_INVARIANT(false, "%s", msg);
	pg_unreachable();
}
