/*
 * test/common/rs_shim.c - Standalone C harness implementations of the Rust
 * host callbacks (src/core/sift_rs_ffi.h) and PG FFI frame helpers
 * (src/host_pg/ffi_pg.h).
 *
 * Compiled in three modes via rules.mk's sift_rs_harness:
 *   - default:           malloc/free only (tools/kernels, tools/codec, tools/aggkern)
 *   - SIFT_RS_SHIM_PG:   MemoryContextAlloc/pfree (test/scaling, test/fuzz, tools/colcodec)
 *   - SIFT_RS_SHIM_HOST_PG: full PG unit harness (test/unit, paired with rs_shim_pg.c)
 */
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#ifdef SIFT_RS_SHIM_HOST_PG

#include "postgres.h"

#include "miscadmin.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/dict_stats.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/quarantine/ffi.h"
#include "core/sift_rs_ffi.h"
#include "host_pg/ffi_pg.h"
#include "test/common/pgshim.h"
#include "test/common/rs_shim.h"

_Thread_local SiftFfiFrame *sift_ffi_top = NULL;

SiftFfiFrame **
sift_ffi_frame_slot(void)
{
	return &sift_ffi_top;
}

/* Weak defaults for PG error-stack globals so bridges linking SIFT_HOST_TRY
 * resolve without autostub when a test does not include pgtry.h / host.c. */
__attribute__((weak)) sigjmp_buf *PG_exception_stack = NULL;
__attribute__((weak)) ErrorContextCallback *error_context_stack = NULL;
__attribute__((weak)) volatile uint32 InterruptHoldoffCount = 0;
__attribute__((weak)) char *BufferBlocks = NULL;
__attribute__((weak)) QuarEntry sift_quar_local[QUAR_LOCAL];

__attribute__((weak)) QuarShm *
sift_quar_table(void)
{
	return NULL;
}

#ifdef SIFT_TESTING
__attribute__((weak)) SiftExecDictStats sift_exec_dict_stats;
#endif

__attribute__((weak)) void
FlushErrorState(void)
{
}

__attribute__((weak)) ErrorData *
CopyErrorData(void)
{
	ErrorData  *e = palloc0(sizeof(ErrorData));

	e->sqlerrcode = pgshim_sqlstate;
	e->message = pstrdup(pgshim_errmsg);
	return e;
}

static _Thread_local ErrorData rs_saved_edata;
static _Thread_local char rs_saved_msg[SIFT_RS_ERR_MSG_CAP];

__attribute__((weak)) void
FreeErrorData(ErrorData *e)
{
	if (e == NULL || e == &rs_saved_edata)
		return;
	if (e->message != NULL && e->message != rs_saved_msg)
		pfree(e->message);
	pfree(e);
}

__attribute__((weak)) void
pg_re_throw(void)
{
	if (PG_exception_stack != NULL)
	{
		InterruptHoldoffCount = 0;
		siglongjmp(*PG_exception_stack, 1);
	}
	errfinish(__FILE__, __LINE__, __func__);
	pg_unreachable();
}

/* Safe per-thread try guard that never clobbers pgshim_try() or crosses Rust. */
_Thread_local sigjmp_buf *sift_rs_host_jmp = NULL;

void
sift_rs_host_error_hook(void)
{
	if (sift_rs_host_jmp != NULL)
		_longjmp(*sift_rs_host_jmp, 1);
}

static void
rs_errbuf_copy(char *dst, size_t cap, uint32_t *len_out, const char *src)
{
	if (src != NULL)
	{
		strlcpy(dst, src, cap);
		*len_out = (uint32_t) strlen(dst);
	}
	else
	{
		dst[0] = '\0';
		*len_out = 0;
	}
}

void
sift_rs_errbuf_set(SiftErrBuf *err, SiftStatus st, const char *msg, const char *detail, const char *hint)
{
	if (err == NULL)
		return;
	err->status = (uint32_t) st;
	err->arg0 = 0;
	err->arg1 = 0;
	rs_errbuf_copy(err->msg, SIFT_RS_ERR_MSG_CAP, &err->msg_len, msg);
	rs_errbuf_copy(err->detail, SIFT_RS_ERR_DETAIL_CAP, &err->detail_len, detail);
	rs_errbuf_copy(err->hint, SIFT_RS_ERR_HINT_CAP, &err->hint_len, hint);
}

SiftStatus
sift_rs_sqlstate_to_status(int sqlerrcode)
{
	switch (sqlerrcode)
	{
		case ERRCODE_QUERY_CANCELED:
			return SIFT_STATUS_ERR_CANCELED;
		case ERRCODE_OUT_OF_MEMORY:
			return SIFT_STATUS_ERR_OOM;
		case ERRCODE_T_R_SERIALIZATION_FAILURE:
			return SIFT_STATUS_ERR_SERIALIZATION;
		case ERRCODE_INDEX_CORRUPTED:
			return SIFT_STATUS_ERR_CORRUPT_INDEX;
		case ERRCODE_DATA_CORRUPTED:
			return SIFT_STATUS_ERR_CORRUPT_DATA;
		case ERRCODE_PROGRAM_LIMIT_EXCEEDED:
			return SIFT_STATUS_ERR_LIMIT;
		case ERRCODE_FEATURE_NOT_SUPPORTED:
			return SIFT_STATUS_ERR_UNSUPPORTED;
		case ERRCODE_INVALID_PARAMETER_VALUE:
			return SIFT_STATUS_ERR_INVALID_PARAM;
		case ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE:
			return SIFT_STATUS_ERR_RANGE;
		default:
			return SIFT_STATUS_ERR_HOST_PROPAGATE;
	}
}

/* Frame stack & error translation (host_pg/ffi_pg.h) */

void
sift_ffi_frame_push(SiftFfiFrame *f, Relation rel)
{
	f->prev = sift_ffi_top;
	f->caller_cx = CurrentMemoryContext;
	f->saved_err = NULL;
	f->rel = rel;
	sift_ffi_top = f;
}

void
sift_ffi_frame_pop(SiftFfiFrame *f)
{
	sift_ffi_top = f->prev;
}

SiftStatus
sift_pg_capture_error(SiftErrBuf *err)
{
	SiftStatus	st;

	memset(&rs_saved_edata, 0, sizeof(rs_saved_edata));
	rs_saved_edata.sqlerrcode = pgshim_sqlstate;
	strlcpy(rs_saved_msg, pgshim_errmsg, sizeof(rs_saved_msg));
	rs_saved_edata.message = rs_saved_msg;
	FlushErrorState();

	st = sift_rs_sqlstate_to_status(rs_saved_edata.sqlerrcode);
	sift_rs_errbuf_set(err, st, rs_saved_msg, NULL,
					   pgshim_errhint[0] != '\0' ? pgshim_errhint : NULL);
	if (err != NULL && st == SIFT_STATUS_ERR_HOST_PROPAGATE)
		err->arg0 = (uint32_t) rs_saved_edata.sqlerrcode;

	if (sift_ffi_top != NULL && sift_ffi_top->saved_err == NULL)
		sift_ffi_top->saved_err = &rs_saved_edata;
	return st;
}

void
sift_pg_raise_status(SiftFfiFrame *frame, SiftStatus st, const SiftErrBuf *err)
{
	const char *msg;
	const char *detail;
	const char *hint;
	const char *eff_detail = NULL;
	const char *eff_hint = NULL;
	int			sqlstate;
	Relation	rel = frame != NULL ? frame->rel : NULL;

	if (frame != NULL && frame->saved_err != NULL)
	{
		ErrorData  *ed = frame->saved_err;

		frame->saved_err = NULL;
		ReThrowError(ed);
	}

	msg = (err != NULL && err->msg[0] != '\0') ? err->msg : "sift rust engine error";
	detail = (err != NULL && err->detail[0] != '\0') ? err->detail : NULL;
	hint = (err != NULL && err->hint[0] != '\0') ? err->hint : NULL;

	switch (st)
	{
		case SIFT_STATUS_ERR_CORRUPT_INDEX:
		case SIFT_STATUS_ERR_CORRUPT_OTHER_INDEX:
			sqlstate = ERRCODE_INDEX_CORRUPTED;
			eff_detail = detail;
			eff_hint = hint;
			if (st == SIFT_STATUS_ERR_CORRUPT_INDEX && rel != NULL && strncmp(msg, "sift index \"", 12) != 0)
			{
				const char *rname = rel->rd_rel != NULL ? NameStr(rel->rd_rel->relname) : "";

				ereport(ERROR,
						(errcode(sqlstate),
						 errmsg("sift index \"%s\" is corrupted: %s", rname, msg),
						 eff_detail ? errdetail("%s", eff_detail) : 0,
						 eff_hint ? errhint("%s", eff_hint) : 0));
				pg_unreachable();
			}
			break;
		case SIFT_STATUS_ERR_CORRUPT_DATA:
		case SIFT_STATUS_ERR_CORRUPT_OTHER_DATA:
			sqlstate = ERRCODE_DATA_CORRUPTED;
			eff_detail = detail;
			eff_hint = hint;
			break;
		case SIFT_STATUS_ERR_LIMIT:
			sqlstate = ERRCODE_PROGRAM_LIMIT_EXCEEDED;
			eff_detail = detail;
			eff_hint = hint ? hint : "Raise work_mem or reduce request size.";
			break;
		case SIFT_STATUS_ERR_UNSUPPORTED:
			sqlstate = ERRCODE_FEATURE_NOT_SUPPORTED;
			eff_detail = detail;
			eff_hint = hint ? hint : "Use a supported option or format version.";
			break;
		case SIFT_STATUS_ERR_PREREQ:
			sqlstate = ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE;
			eff_detail = detail;
			eff_hint = hint ? hint : "Ensure the object is initialized before this operation.";
			break;
		case SIFT_STATUS_ERR_INVALID_PARAM:
			sqlstate = ERRCODE_INVALID_PARAMETER_VALUE;
			eff_detail = detail;
			eff_hint = hint;
			break;
		case SIFT_STATUS_ERR_RANGE:
			sqlstate = ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE;
			eff_detail = detail;
			eff_hint = hint;
			break;
		case SIFT_STATUS_ERR_SYNTAX:
			sqlstate = ERRCODE_SYNTAX_ERROR;
			break;
		case SIFT_STATUS_ERR_REGEX:
			sqlstate = ERRCODE_INVALID_REGULAR_EXPRESSION;
			break;
		case SIFT_STATUS_ERR_ENCODING:
			sqlstate = ERRCODE_CHARACTER_NOT_IN_REPERTOIRE;
			break;
		case SIFT_STATUS_ERR_SERIALIZATION:
			sqlstate = ERRCODE_T_R_SERIALIZATION_FAILURE;
			break;
		case SIFT_STATUS_ERR_OOM:
			sqlstate = ERRCODE_OUT_OF_MEMORY;
			eff_hint = hint;
			break;
		case SIFT_STATUS_ERR_CANCELED:
			sqlstate = ERRCODE_QUERY_CANCELED;
			break;
		case SIFT_STATUS_ERR_ARENA_FULL:
		case SIFT_STATUS_ERR_WORK_MEM:
			sqlstate = ERRCODE_PROGRAM_LIMIT_EXCEEDED;
			eff_hint = hint ? hint : "Raise work_mem.";
			break;
		case SIFT_STATUS_ERR_HOST_PROPAGATE:
			sqlstate = (err != NULL && err->arg0 != 0) ? (int) err->arg0 : ERRCODE_INTERNAL_ERROR;
			eff_detail = detail;
			eff_hint = hint;
			break;
		default:
			sqlstate = ERRCODE_INTERNAL_ERROR;
			eff_detail = detail;
			eff_hint = hint;
			break;
	}

	ereport(ERROR,
			(errcode(sqlstate),
			 errmsg("%s", msg),
			 eff_detail ? errdetail("%s", eff_detail) : 0,
			 eff_hint ? errhint("%s", eff_hint) : 0));
	pg_unreachable();
}

/* Handle ownership (MemoryContextCallback) */

static void
rs_owned_cb(void *arg)
{
	SiftRsOwned *slot = (SiftRsOwned *) arg;
	void	   *p = slot->ptr;

	if (p != NULL)
	{
		slot->ptr = NULL;
		slot->drop_fn(p);
	}
}

SiftRsOwned *
sift_rs_own(MemoryContext cx, void *ptr, void (*drop_fn) (void *))
{
	SiftRsOwned *slot = (SiftRsOwned *) MemoryContextAlloc(cx, sizeof(SiftRsOwned));

	slot->ptr = ptr;
	slot->drop_fn = drop_fn;
	slot->cb.func = rs_owned_cb;
	slot->cb.arg = slot;
	MemoryContextRegisterResetCallback(cx, &slot->cb);
	return slot;
}

void
sift_rs_owned_drop(SiftRsOwned *slot)
{
	if (slot != NULL)
		rs_owned_cb(slot);
}

SiftRsResSlot *
sift_rs_res_own(ResourceOwner owner, MemoryContext cx, void *ptr, void (*release_fn) (void *, bool))
{
	SiftRsResSlot *slot = (SiftRsResSlot *) MemoryContextAlloc(cx, sizeof(SiftRsResSlot));

	slot->owner = owner;
	slot->ptr = ptr;
	slot->release_fn = release_fn;
	return slot;
}

void
sift_rs_res_drop(SiftRsResSlot *slot, bool is_commit)
{
	void	   *p;

	if (slot == NULL || slot->ptr == NULL)
		return;
	p = slot->ptr;
	slot->ptr = NULL;
	slot->owner = NULL;
	slot->release_fn(p, is_commit);
}

/* Interrupts */

bool
sift_host_interrupt_pending(void)
{
	return InterruptPending != 0;
}

SiftStatus
sift_host_check_interrupts(SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		CHECK_FOR_INTERRUPTS();
	}
	RS_SHIM_CATCH();
	return st;
}

/* Memory allocation & budget accounting */

static bool
rs_check_alloc_limits(const SiftMemTracker *t, size_t bytes, bool is_realloc, SiftErrBuf *err)
{
	if (bytes > MaxAllocSize)
	{
		sift_rs_errbuf_set(err, SIFT_STATUS_ERR_LIMIT,
						   is_realloc ? "requested reallocation exceeds PostgreSQL MaxAllocSize"
						   : "requested allocation exceeds PostgreSQL MaxAllocSize",
						   NULL, "Reduce batch size or raise work_mem.");
		return false;
	}
	if (t != NULL && t->budget > 0 && bytes > t->budget)
	{
		sift_rs_errbuf_set(err, SIFT_STATUS_ERR_LIMIT,
						   is_realloc ? "requested reallocation exceeds memory tracker budget"
						   : "requested allocation exceeds memory tracker budget",
						   NULL, "Raise work_mem or maintenance_work_mem.");
		return false;
	}
	return true;
}

void *
sift_host_alloc(HostMemCtx *cx, HostMemTracker *tracker,
				size_t bytes, size_t align, bool zero, SiftErrBuf *err)
{
	MemoryContext mcx = cx != NULL ? (MemoryContext) cx : CurrentMemoryContext;
	SiftMemTracker *t = (SiftMemTracker *) tracker;
	int			flags = MCXT_ALLOC_NO_OOM | (zero ? MCXT_ALLOC_ZERO : 0);
	void	   *ptr = NULL;
	SiftStatus	st;

	if (!rs_check_alloc_limits(t, bytes, false, err))
		return NULL;
	RS_SHIM_TRY(err, st)
	{
		if (align > MAXIMUM_ALIGNOF)
			ptr = MemoryContextAllocAligned(mcx, bytes, align, flags);
		else
			ptr = MemoryContextAllocExtended(mcx, bytes, flags);
	}
	RS_SHIM_CATCH();
	if (st != SIFT_STATUS_OK)
		return NULL;
	if (ptr == NULL)
		sift_rs_errbuf_set(err, SIFT_STATUS_ERR_OOM, "out of memory", NULL,
						   "Raise work_mem or reduce concurrent query memory.");
	return ptr;
}

void *
sift_host_realloc(void *ptr, HostMemTracker *tracker, size_t new_bytes, SiftErrBuf *err)
{
	SiftMemTracker *t = (SiftMemTracker *) tracker;
	void	   *out = NULL;
	SiftStatus	st;

	if (!rs_check_alloc_limits(t, new_bytes, true, err))
		return NULL;
	if (ptr == NULL)
		return sift_host_alloc(NULL, tracker, new_bytes, 0, false, err);
	RS_SHIM_TRY(err, st)
	{
		out = repalloc(ptr, new_bytes);
	}
	RS_SHIM_CATCH();
	return st == SIFT_STATUS_OK ? out : NULL;
}

void
sift_host_free(void *ptr)
{
	if (ptr != NULL)
		pfree(ptr);
}

uint8_t
sift_host_mem_pressure(HostMemTracker *tracker, bool exact)
{
	if (tracker == NULL)
		return (uint8_t) SIFT_MEM_OK;
	return (uint8_t) sift_mem_pressure((SiftMemTracker *) tracker, exact);
}

size_t
sift_host_mem_budget_bytes(uint8_t budget_class, int32_t npart, int32_t nops)
{
	SiftBudgetClass cls = budget_class <= (uint8_t) SIFT_BUDGET_MAINT_MEM
		? (SiftBudgetClass) budget_class
		: SIFT_BUDGET_WORK_MEM;

	return (size_t) sift_mem_par_budget(cls, npart, nops);
}

void
sift_host_mem_note_rust_delta(int64_t delta_bytes)
{
	(void) delta_bytes;
}

__attribute__((weak)) void
sift_host_pin_heap(void)
{
}

/* Weak helpers matching src/host_pg/agg_exec_shells.c for targets that do not link it. */
__attribute__((weak)) void *
sift_host_current_mcxt(void)
{
	return (void *) CurrentMemoryContext;
}

__attribute__((weak)) void *
sift_host_alloc_huge(void *cx, size_t bytes, size_t align, bool zero, SiftErrBuf *err)
{
	MemoryContext mcx = cx != NULL ? (MemoryContext) cx : CurrentMemoryContext;
	int			flags = MCXT_ALLOC_HUGE | MCXT_ALLOC_NO_OOM | (zero ? MCXT_ALLOC_ZERO : 0);
	void	   *ptr = NULL;
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		if (align > MAXIMUM_ALIGNOF)
			ptr = MemoryContextAllocAligned(mcx, bytes, align, flags);
		else
			ptr = MemoryContextAllocExtended(mcx, bytes, flags);
	}
	RS_SHIM_CATCH();
	if (st != SIFT_STATUS_OK)
		return NULL;
	if (ptr == NULL)
		sift_rs_errbuf_set(err, SIFT_STATUS_ERR_OOM, "out of memory", NULL, NULL);
	return ptr;
}

__attribute__((weak)) void *
sift_host_realloc_huge(void *ptr, size_t new_bytes, SiftErrBuf *err)
{
	void	   *out = NULL;
	SiftStatus	st;

	if (ptr == NULL)
		return sift_host_alloc_huge(NULL, new_bytes, 0, false, err);
	RS_SHIM_TRY(err, st)
	{
		out = repalloc_huge(ptr, new_bytes);
	}
	RS_SHIM_CATCH();
	return st == SIFT_STATUS_OK ? out : NULL;
}

__attribute__((weak)) void
sift_host_mem_release_os(uint64_t bytes)
{
	(void) bytes;
}

__attribute__((weak)) SiftStatus
sift_host_mcxt_register_cb(MemoryContext cx, MemoryContextCallbackFunction func, void *arg, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		MemoryContextCallback *cb = MemoryContextAllocZero(cx, sizeof(*cb));

		cb->func = func;
		cb->arg = arg;
		MemoryContextRegisterResetCallback(cx, cb);
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) SysScanDesc
sift_host_oid_scan_begin(Oid relid, Oid idxid, AttrNumber attnum, Oid key_oid, Relation *cat_out)
{
	(void) relid;
	(void) idxid;
	(void) attnum;
	(void) key_oid;
	if (cat_out != NULL)
		*cat_out = NULL;
	return NULL;
}

__attribute__((weak)) void
sift_host_register_simd_guc(int *var, int boot, void (*assign)(int, void *))
{
	if (var != NULL)
		*var = boot;
	if (assign != NULL)
		assign(boot, NULL);
}

/* No PG shared memory in standalone unit harnesses (overridden when a test links col_misc_gran_pg.c directly). */
__attribute__((weak)) void
sift_cfilt_shm_ensure(void)
{
}

#ifndef SIFT_RS_SHIM_STANDALONE
__attribute__((constructor)) static void
register_engine_host(void)
{
	sift_rs_register_host();
}
#endif

#else /* !SIFT_RS_SHIM_HOST_PG: minimal standalone harness (host-embed) */

#include "core/sift_rs_ffi.h"

#ifdef SIFT_RS_SHIM_PG
typedef void *SiftMcxt;
extern SiftMcxt CurrentMemoryContext;
extern void *MemoryContextAlloc(SiftMcxt cxt, size_t size);
extern void *MemoryContextAllocZero(SiftMcxt cxt, size_t size);
extern void pfree(void *ptr);

void *
sift_host_alloc(HostMemCtx *cx, HostMemTracker *tr, size_t bytes, size_t align, bool zero, SiftErrBuf *err)
{
	SiftMcxt	m = cx ? (SiftMcxt) cx : CurrentMemoryContext;

	(void) tr;
	(void) align;
	(void) err;
	return zero ? MemoryContextAllocZero(m, bytes) : MemoryContextAlloc(m, bytes);
}

void
sift_host_free(void *ptr)
{
	if (ptr)
		pfree(ptr);
}
#else
void *
sift_host_alloc(HostMemCtx *cx, HostMemTracker *tr, size_t bytes, size_t align, bool zero, SiftErrBuf *err)
{
	void	   *p = NULL;

	(void) cx;
	(void) tr;
	(void) err;
	if (align > sizeof(void *))
	{
		if (posix_memalign(&p, align, bytes ? bytes : 1) != 0)
			return NULL;
		if (zero && bytes)
			memset(p, 0, bytes);
		return p;
	}
	return zero ? calloc(1, bytes ? bytes : 1) : malloc(bytes ? bytes : 1);
}

void
sift_host_free(void *ptr)
{
	free(ptr);
}
#endif

void
sift_host_mem_note_rust_delta(int64_t delta_bytes)
{
	(void) delta_bytes;
}

void
sift_host_pin_heap(void)
{
}

#endif /* SIFT_RS_SHIM_HOST_PG */
