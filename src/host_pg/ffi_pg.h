/*
 * host_pg/ffi_pg.h - PostgreSQL FFI frame, PG_TRY trampolines, and handle ownership.
 *
 * Uses SIFT_PG_TRY_QUIET / SIFT_PG_CATCH_QUIET (core/sift.h) so InterruptHoldoffCount
 * and CurrentMemoryContext are always restored before FlushErrorState(), passing
 * scripts/check/pg-catch.sh. Rethrows saved ErrorData via sift_error_rethrow()
 * (core/pg.h), never raw ReThrowError().
 */
#ifndef SIFT_HOST_PG_FFI_H
#define SIFT_HOST_PG_FFI_H

#include "postgres.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "storage/bufmgr.h"
#include "utils/memutils.h"
#include "utils/resowner.h"

#include "core/sift.h"
#include "core/damage.h"
#include "core/pg.h"
#include "core/sift_rs_ffi.h"

/* Stack-allocated frame pushed at every C -> Rust boundary (handles re-entrancy). */
typedef struct SiftFfiFrame
{
	struct SiftFfiFrame *prev;
	MemoryContext caller_cx;
	ErrorData  *saved_err;		/* CopyErrorData() from caught host callback */
	Relation	rel;			/* active Relation for SIFT_DAMAGE_*, or NULL */
} SiftFfiFrame;

extern _Thread_local SiftFfiFrame *sift_ffi_top;
extern void sift_ffi_bind_backend(void);
extern SiftFfiFrame **sift_ffi_frame_slot(void);

extern void sift_ffi_frame_push(SiftFfiFrame *f, Relation rel);
extern void sift_ffi_frame_pop(SiftFfiFrame *f);

/* Converts a caught PG ErrorData into SiftStatus + SiftErrBuf and stashes edata on frame. */
extern SiftStatus sift_pg_capture_error(SiftErrBuf *err);

/* Raises a non-OK SiftStatus back into PostgreSQL (noreturn). */
extern void __attribute__((noreturn)) sift_pg_raise_status(SiftFfiFrame *frame, SiftStatus st, const SiftErrBuf *err);

/* Class A: pure-memory Rust handle owned by a PG MemoryContextCallback. */
typedef struct SiftRsOwned
{
	MemoryContextCallback cb;
	void	   *ptr;
	void		(*drop_fn) (void *ptr);
} SiftRsOwned;

extern SiftRsOwned *sift_rs_own(MemoryContext cx, void *ptr, void (*drop_fn) (void *));
extern void sift_rs_owned_drop(SiftRsOwned *slot);
extern SiftStatus sift_host_mcxt_register_cb(MemoryContext cx, MemoryContextCallbackFunction func, void *arg, SiftErrBuf *err);
extern SysScanDesc sift_host_oid_scan_begin(Oid relid, Oid idxid, AttrNumber attnum, Oid key_oid, Relation *cat_out);

/* Canonical format-independent PostgreSQL host primitives (host_pg/primitives.c). */
extern SiftStatus sift_host_pg_mcxt_reset(MemoryContext cx, SiftErrBuf *err);
extern SiftStatus sift_host_pg_mcxt_delete(MemoryContext cx, SiftErrBuf *err);
extern SiftStatus sift_host_pg_mcxt_create_small(MemoryContext parent, const char *name,
												 MemoryContext *out, SiftErrBuf *err);
extern SiftStatus sift_host_pg_buffile_write(BufFile *f, const void *data, Size len, SiftErrBuf *err);
extern SiftStatus sift_host_pg_buffile_read(BufFile *f, void *dst, Size len, SiftErrBuf *err);
extern SiftStatus sift_host_pg_blk_read_copy(Relation rel, BlockNumber blk, BufferAccessStrategy bas,
											 void *dst, SiftErrBuf *err);
extern bool sift_pg_xid_precedes(TransactionId a, TransactionId b);
extern bool sift_pg_xid_follows(TransactionId a, TransactionId b);
extern bool sift_pg_xid_precedes_or_equals(TransactionId a, TransactionId b);
extern bool sift_pg_mxid_precedes(MultiXactId a, MultiXactId b);
extern void sift_pg_lock_buffer(Buffer buffer, int mode);
extern int sift_pg_tranche_new(const char *name);
extern void sift_pg_tranche_register(int tranche, const char *name);
extern void sift_r3_pg_explain_init(void (*per_plan)(void *),
									void (*per_node)(void *, void *));
extern void sift_r3_pg_rel_info_hook_sync(bool end);

/* Class B: PG-resource-bearing Rust handle owned by a PG 17+ ResourceOwnerDesc (prio 150). */
typedef struct SiftRsResSlot
{
	ResourceOwner owner;
	void	   *ptr;
	void		(*release_fn) (void *ptr, bool is_commit);
} SiftRsResSlot;

extern SiftRsResSlot *sift_rs_res_own(ResourceOwner owner, MemoryContext cx,
									  void *ptr, void (*release_fn) (void *, bool));
extern void sift_rs_res_drop(SiftRsResSlot *slot, bool is_commit);

/*
 * SIFT_HOST_TRY / SIFT_HOST_CATCH:
 * Wraps any PostgreSQL call invoked from Rust inside a sift_host_* callback.
 * PostgreSQL may catch a nested ERROR itself (e.g. PL/pgSQL EXCEPTION),
 * so restore the caller frame on normal return as well as in PG_CATCH.
 */
#define SIFT_HOST_TRY(err_out, st_var)									\
	do {																\
		SiftStatus *const _sift_st_p = &(st_var);						\
		SiftErrBuf *const _sift_eb_p = (err_out);						\
		SiftFfiFrame **const _sift_slot = sift_ffi_frame_slot();			\
		SiftFfiFrame *const _sift_saved_top = *_sift_slot;				\
		*_sift_st_p = SIFT_STATUS_OK;									\
		SIFT_PG_TRY_QUIET();											\
		{

#define SIFT_HOST_CATCH()												\
			*_sift_slot = _sift_saved_top;								\
		}																\
		SIFT_PG_CATCH_QUIET();											\
		{																\
			*_sift_slot = _sift_saved_top;								\
			*_sift_st_p = sift_pg_capture_error(_sift_eb_p);			\
		}																\
		SIFT_PG_END_TRY_QUIET();										\
	} while (0)

#define SIFT_PG_ACCESSOR(name, args) extern void name args; void name args
#define SIFT_PG_LEAF(name, args) \
	extern SiftStatus name args; \
	SiftStatus name args { SiftStatus status; SIFT_HOST_TRY(err, status)
#define SIFT_PG_END SIFT_HOST_CATCH(); return status; }

/*
 * SIFT_RS_CALL(rel, expr_returning_status):
 * Standard C-side invocation wrapper for calling any sift_rs_* entrypoint.
 */
#define SIFT_RS_CALL(rel, call_expr)									\
	do {																\
		SiftFfiFrame _sift_frame;										\
		SiftErrBuf	_sift_eb;											\
		SiftStatus	_sift_st;											\
		_sift_eb.status = SIFT_STATUS_OK;								\
		_sift_eb.arg0 = 0;												\
		_sift_eb.arg1 = 0;												\
		_sift_eb.msg_len = 0;											\
		_sift_eb.detail_len = 0;										\
		_sift_eb.hint_len = 0;											\
		_sift_eb.msg[0] = '\0';											\
		_sift_eb.detail[0] = '\0';										\
		_sift_eb.hint[0] = '\0';										\
		sift_ffi_frame_push(&_sift_frame, (rel));						\
		_sift_st = (call_expr);											\
		sift_ffi_frame_pop(&_sift_frame);								\
		if (unlikely(_sift_st != SIFT_STATUS_OK))						\
			sift_pg_raise_status(&_sift_frame, _sift_st, &_sift_eb);	\
	} while (0)

#endif							/* SIFT_HOST_PG_FFI_H */
