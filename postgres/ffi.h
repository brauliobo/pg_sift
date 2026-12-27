#ifndef SIFT_HOST_PG_FFI_H
#define SIFT_HOST_PG_FFI_H
#include "postgres.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "storage/bufmgr.h"
#include "utils/memutils.h"
#include "utils/resowner.h"
#include "varatt.h"
#include "core/sift.h"
#include "core/pg.h"
#include "core/span.h"
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
extern void (*const sift_vtbl_bm25_host[])(void);
extern void (*const sift_vtbl_bm25_host_pg[])(void);
extern void (*const sift_vtbl_bm25_host_pg_testing[])(void);
extern void (*const sift_vtbl_col_host_pg[])(void);
extern void (*const sift_vtbl_core_host_pg[])(void);
extern void (*const sift_vtbl_f1_host[])(void);
extern void (*const sift_vtbl_f1_host_pg[])(void);
extern void (*const sift_vtbl_f1_host_pg_testing[])(void);
extern void (*const sift_vtbl_f2_agg_host[])(void);
extern void (*const sift_vtbl_f2_agg_host_testing[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg_testing[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg_testing[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg_testing[])(void);
extern void (*const sift_vtbl_table_host_pg[])(void);
extern void (*const sift_vtbl_table_host_pg_testing[])(void);
typedef struct SiftFfiFrame
{
	struct SiftFfiFrame *prev;
	MemoryContext caller_cx;
	ErrorData  *saved_err;		/* CopyErrorData() from caught host callback */
	Relation	rel;			/* active Relation for SIFT_DAMAGE_*, or NULL */
} SiftFfiFrame;
/* Only the backend thread enters a frame or SIFT_HOST_TRY: PG_exception_stack is process-global. Test builds abort when a worker thread does. */
#if defined(SIFT_TESTING) || defined(SIFT_RS_SHIM_HOST_PG)
extern _Thread_local SiftFfiFrame *sift_ffi_top;
#else
extern SiftFfiFrame *sift_ffi_top;
#endif
#if defined(SIFT_TESTING) && !defined(SIFT_RS_SHIM_HOST_PG)
extern void sift_ffi_bind_backend(void);
extern void sift_ffi_check_backend(void);
#else
#define sift_ffi_bind_backend() ((void) 0)
#define sift_ffi_check_backend() ((void) 0)
#endif
extern void sift_ffi_frame_push(SiftFfiFrame *f, Relation rel);
extern void sift_ffi_frame_pop(SiftFfiFrame *f);
extern SiftStatus sift_pg_capture_error(SiftErrBuf *err);
extern void __attribute__((noreturn)) sift_pg_raise_status(SiftFfiFrame *frame, SiftStatus st, const SiftErrBuf *err);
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
extern SiftStatus sift_host_pg_mcxt_reset(MemoryContext cx, SiftErrBuf *err);
extern SiftStatus sift_host_pg_mcxt_delete(MemoryContext cx, SiftErrBuf *err);
extern SiftStatus sift_host_pg_mcxt_create_small(MemoryContext parent, const char *name, MemoryContext *out, SiftErrBuf *err);
extern SiftStatus sift_host_pg_blk_read_copy(Relation rel, BlockNumber blk, BufferAccessStrategy bas, void *dst, SiftErrBuf *err);
extern bool sift_pg_xid_precedes(TransactionId a, TransactionId b);
extern bool sift_pg_xid_follows(TransactionId a, TransactionId b);
extern bool sift_pg_xid_precedes_or_equals(TransactionId a, TransactionId b);
extern bool sift_pg_mxid_precedes(MultiXactId a, MultiXactId b);
extern void sift_pg_lock_buffer(Buffer buffer, int mode);
extern int sift_pg_tranche_new(const char *name);
extern void sift_pg_tranche_register(int tranche, const char *name);
extern void sift_r3_pg_explain_init(void (*per_plan)(void *), void (*per_node)(void *, void *));
extern void sift_r3_pg_rel_info_hook_sync(bool end);
typedef struct SiftRsResSlot
{
	ResourceOwner owner;
	void	   *ptr;
	void		(*release_fn) (void *ptr, bool is_commit);
} SiftRsResSlot;
extern SiftRsResSlot *sift_rs_res_own(ResourceOwner owner, MemoryContext cx, void *ptr, void (*release_fn) (void *, bool));
extern void sift_rs_res_drop(SiftRsResSlot *slot, bool is_commit);
#define SIFT_HOST_TRY(err_out, st_var)									\
	do {																\
		SiftStatus *const _sift_st_p = &(st_var);						\
		SiftErrBuf *const _sift_eb_p = (err_out);						\
		SiftFfiFrame *const _sift_saved_top = (sift_ffi_check_backend(), sift_ffi_top); \
		*_sift_st_p = SIFT_STATUS_OK;									\
		SIFT_PG_TRY_QUIET();											\
		{
#define SIFT_HOST_CATCH()												\
		}																\
		SIFT_PG_CATCH_QUIET();											\
		{																\
			sift_ffi_top = _sift_saved_top;								\
			*_sift_st_p = sift_pg_capture_error(_sift_eb_p);			\
		}																\
		SIFT_PG_END_TRY_QUIET();										\
	} while (0)
/* The varlena itself when pg_detoast_datum_packed would return it unchanged, which cannot throw; else NULL. */
static inline struct varlena *sift_varlena_packed(uint64 d) {
	struct varlena *t = (struct varlena *) DatumGetPointer((Datum) d);
	return VARATT_IS_COMPRESSED(t) || VARATT_IS_EXTERNAL(t) ? NULL : t;
}
#define SIFT_PG_ACCESSOR(name, args) extern void name args; void name args
#define SIFT_PG_LEAF(name, args) \
	extern SiftStatus name args; \
	SiftStatus name args { SiftStatus status; SIFT_HOST_TRY(err, status)
#define SIFT_PG_END SIFT_HOST_CATCH(); return status; }
#define SIFT_LEAF_TRY_ERR(eb, ...) do { \
	SiftStatus _sift_leaf_st; \
	SIFT_HOST_TRY(eb, _sift_leaf_st) { __VA_ARGS__; } \
	SIFT_HOST_CATCH(); \
	return _sift_leaf_st; \
} while (0)
#define SIFT_LEAF_TRY(...) SIFT_LEAF_TRY_ERR(err, __VA_ARGS__)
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
