#include "host_pg/ffi_pg.h"
#include <pthread.h>

#include "access/table.h"
#include "common/hashfn.h"
#include "storage/bufmgr.h"
#include "storage/buffile.h"
#include "utils/fmgroids.h"
#include "utils/rel.h"

#include "bm25/analyze/analyze.h"
#include "col/codec/codec.h"
#include "col/ffi.h"
#include "core/f1/store/store.h"
#include "core/f2/meta.h"
#include "core/limits.h"
#include "core/cachebudget.h"
#include "core/page.h"
#include "core/shm/budget.h"
#include "core/xlog.h"

_Thread_local SiftFfiFrame *sift_ffi_top = NULL;
static pthread_t backend_thread;
static SiftFfiFrame **backend_slot;

void
sift_ffi_bind_backend(void)
{
	backend_thread = pthread_self();
	backend_slot = &sift_ffi_top;
}

static pg_noinline SiftFfiFrame **
worker_frame_slot(void)
{
	return &sift_ffi_top;
}

SiftFfiFrame **
sift_ffi_frame_slot(void)
{
	if (likely(backend_slot && pthread_equal(pthread_self(), backend_thread)))
		return backend_slot;
	return worker_frame_slot();
}

struct HostXlog
{
	SiftXlog	x;
};

void
sift_ffi_frame_push(SiftFfiFrame *f, Relation rel)
{
	SiftFfiFrame **slot = sift_ffi_frame_slot();

	f->prev = *slot;
	f->caller_cx = CurrentMemoryContext;
	f->saved_err = NULL;
	f->rel = rel;
	*slot = f;
}

void
sift_ffi_frame_pop(SiftFfiFrame *f)
{
	SiftFfiFrame **slot = sift_ffi_frame_slot();

	Assert(*slot == f);
	*slot = f->prev;
}

static void
errbuf_copy_field(char *dst, size_t cap, uint32_t *len_out, const char *src)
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

static void
errbuf_set(SiftErrBuf *err, SiftStatus st, const char *msg, const char *detail, const char *hint)
{
	if (err == NULL)
		return;
	err->status = (uint32_t) st;
	err->arg0 = 0;
	err->arg1 = 0;
	errbuf_copy_field(err->msg, SIFT_RS_ERR_MSG_CAP, &err->msg_len, msg);
	errbuf_copy_field(err->detail, SIFT_RS_ERR_DETAIL_CAP, &err->detail_len, detail);
	errbuf_copy_field(err->hint, SIFT_RS_ERR_HINT_CAP, &err->hint_len, hint);
}

static SiftStatus
sqlstate_to_status(int sqlerrcode)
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
		default:
			return SIFT_STATUS_ERR_HOST_PROPAGATE;
	}
}

SiftStatus
sift_pg_capture_error(SiftErrBuf *err)
{
	MemoryContext target_cx = sift_ffi_top != NULL ? sift_ffi_top->caller_cx : CurrentMemoryContext;
	MemoryContext old_cx = MemoryContextSwitchTo(target_cx);
	ErrorData  *ed = CopyErrorData();
	SiftStatus	st;

	MemoryContextSwitchTo(old_cx);
	FlushErrorState();

	st = sqlstate_to_status(ed->sqlerrcode);
	errbuf_set(err, st, ed->message, ed->detail, ed->hint);
	if (err != NULL && st == SIFT_STATUS_ERR_HOST_PROPAGATE)
		err->arg0 = (uint32_t) ed->sqlerrcode;

	if (sift_ffi_top != NULL && sift_ffi_top->saved_err == NULL)
		sift_ffi_top->saved_err = ed;
	else
		FreeErrorData(ed);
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
		sift_error_rethrow(ed);
	}

	msg = (err != NULL && err->msg[0] != '\0') ? err->msg : "sift rust engine error";
	detail = (err != NULL && err->detail[0] != '\0') ? err->detail : NULL;
	hint = (err != NULL && err->hint[0] != '\0') ? err->hint : NULL;

	switch (st)
	{
		case SIFT_STATUS_ERR_CORRUPT_INDEX:
			/* check-errors: allow */
			if (rel != NULL)
			{
				if (detail != NULL && strncmp(msg, "sift index \"", 12) == 0)
					SIFT_DAMAGE_INDEX(rel,
									  errmsg("%s", msg),
									  errdetail("%s", detail),
									  errhint("REINDEX INDEX %s rebuilds it from the table.",
											  sift_index_ident(rel)));
				else if (detail != NULL)
					SIFT_CORRUPT(rel, "%s (%s)", msg, detail);
				else
					SIFT_CORRUPT(rel, "%s", msg);
			}
			else
				SIFT_DAMAGE_DATA(NULL, errmsg("%s", msg), detail ? errdetail("%s", detail) : 0);
			pg_unreachable();
		case SIFT_STATUS_ERR_CORRUPT_DATA:
			/* check-errors: allow */
			SIFT_DAMAGE_DATA(rel, errmsg("%s", msg), detail ? errdetail("%s", detail) : 0);
			pg_unreachable();
		case SIFT_STATUS_ERR_CORRUPT_OTHER_DATA:
			/* check-errors: allow */
			SIFT_DAMAGE_OTHER_DATA(errmsg("%s", msg), detail ? errdetail("%s", detail) : 0);
			pg_unreachable();
		case SIFT_STATUS_ERR_CORRUPT_OTHER_INDEX:
			/* check-errors: allow */
			SIFT_DAMAGE_OTHER_INDEX(errmsg("%s", msg), detail ? errdetail("%s", detail) : 0);
			pg_unreachable();
		case SIFT_STATUS_ERR_LIMIT:
			sqlstate = ERRCODE_PROGRAM_LIMIT_EXCEEDED;
			eff_detail = detail;
			eff_hint = hint ? hint : "Raise work_mem or reduce request size.";
			break;
		case SIFT_STATUS_ERR_UNSUPPORTED:
			sqlstate = ERRCODE_FEATURE_NOT_SUPPORTED;
			eff_detail = detail;
			eff_hint = hint;
			break;
		case SIFT_STATUS_ERR_PREREQ:
			sqlstate = ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE;
			eff_detail = detail;
			eff_hint = hint ? hint : "Ensure the object is initialized before this operation.";
			break;
		case SIFT_STATUS_ERR_INVALID_PARAM:
			sqlstate = ERRCODE_INVALID_PARAMETER_VALUE;
			break;
		case SIFT_STATUS_ERR_RANGE:
			sqlstate = ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE;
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
			if (err != NULL && err->arg0 != 0)
			{
				sqlstate = (int) err->arg0;
				eff_detail = detail;
				eff_hint = hint;
				break;
			}
			SIFT_INVARIANT(false, "%s", msg);
			pg_unreachable();
		case SIFT_STATUS_ERR_PANIC:
			sqlstate = ERRCODE_INTERNAL_ERROR;
			break;
		case SIFT_STATUS_ERR_INVARIANT:
		case SIFT_STATUS_ERR_SERIAL_FALLBACK:
		case SIFT_STATUS_OK:
		default:
			SIFT_INVARIANT(false, "%s", msg);
			pg_unreachable();
	}

	ereport(ERROR,
			(errcode(sqlstate),
			 errmsg("%s", msg),
			 eff_detail ? errdetail("%s", eff_detail) : 0,
			 eff_hint ? errhint("%s", eff_hint) : 0));
	pg_unreachable();
}

/* Class A (MemoryContextCallback) & Class B (ResourceOwnerDesc) Ownership */

static void
sift_rs_owned_cb(void *arg)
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
	slot->cb.func = sift_rs_owned_cb;
	slot->cb.arg = slot;
	MemoryContextRegisterResetCallback(cx, &slot->cb);
	return slot;
}

void
sift_rs_owned_drop(SiftRsOwned *slot)
{
	if (slot != NULL)
		sift_rs_owned_cb(slot);
}

SiftStatus
sift_host_mcxt_register_cb(MemoryContext cx, MemoryContextCallbackFunction func, void *arg, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		MemoryContextCallback *cb = MemoryContextAllocZero(cx, sizeof(*cb));

		cb->func = func;
		cb->arg = arg;
		MemoryContextRegisterResetCallback(cx, cb);
	}
	SIFT_HOST_CATCH();
	return st;
}

SysScanDesc
sift_host_oid_scan_begin(Oid relid, Oid idxid, AttrNumber attnum, Oid key_oid, Relation *cat_out)
{
	ScanKeyData key;
	Relation	cat = table_open(relid, AccessShareLock);

	ScanKeyInit(&key, attnum, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(key_oid));
	*cat_out = cat;
	return systable_beginscan(cat, idxid, true, NULL, 1, &key);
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

	SIFT_HOST_TRY(err, st)
	{
		CHECK_FOR_INTERRUPTS();
	}
	SIFT_HOST_CATCH();
	return st;
}

/* Memory allocation & budget accounting */

static bool
host_alloc_check_limits(const SiftMemTracker *t, size_t bytes, bool is_realloc, SiftErrBuf *err)
{
	if (bytes > MaxAllocSize)
	{
		errbuf_set(err, SIFT_STATUS_ERR_LIMIT,
				   is_realloc ? "requested reallocation exceeds PostgreSQL MaxAllocSize"
				   : "requested allocation exceeds PostgreSQL MaxAllocSize",
				   NULL, "Reduce batch size or raise work_mem.");
		return false;
	}
	if (t != NULL && bytes > t->budget)
	{
		errbuf_set(err, SIFT_STATUS_ERR_LIMIT,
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

	if (!host_alloc_check_limits(t, bytes, false, err))
		return NULL;
	if (t != NULL && sift_max_server_memory_usage > 0 && sift_shm_mem_pressure(bytes) == SIFT_ADMIT_DENY)
	{
		errbuf_set(err, SIFT_STATUS_ERR_OOM,
				   "allocation exceeds sift.max_server_memory_usage",
				   NULL, "Raise sift.max_server_memory_usage or reduce concurrent query memory.");
		return NULL;
	}

	SIFT_HOST_TRY(err, st)
	{
		if (align > MAXIMUM_ALIGNOF)
			ptr = MemoryContextAllocAligned(mcx, bytes, align, flags);
		else
			ptr = MemoryContextAllocExtended(mcx, bytes, flags);
	}
	SIFT_HOST_CATCH();

	if (st != SIFT_STATUS_OK)
		return NULL;
	if (ptr == NULL)
		errbuf_set(err, SIFT_STATUS_ERR_OOM, "out of memory", NULL,
				   "Raise work_mem or reduce concurrent query memory.");
	return ptr;
}

void *
sift_host_realloc(void *ptr, HostMemTracker *tracker, size_t new_bytes, SiftErrBuf *err)
{
	SiftMemTracker *t = (SiftMemTracker *) tracker;
	void	   *out = NULL;
	SiftStatus	st;

	if (!host_alloc_check_limits(t, new_bytes, true, err))
		return NULL;

	SIFT_HOST_TRY(err, st)
	{
		out = repalloc(ptr, new_bytes);
	}
	SIFT_HOST_CATCH();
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
	{
		if (sift_max_server_memory_usage > 0)
		{
			SiftMemAdmitState st = sift_shm_mem_pressure(0);

			if (st == SIFT_ADMIT_DENY)
				return (uint8_t) SIFT_MEM_HARD;
			if (st == SIFT_ADMIT_SPILL)
				return (uint8_t) SIFT_MEM_SOFT;
		}
		return (uint8_t) SIFT_MEM_OK;
	}
	return (uint8_t) sift_mem_pressure((SiftMemTracker *) tracker, exact);
}

size_t
sift_host_mem_budget_bytes(uint8_t budget_class, int32_t npart, int32_t nops)
{
	SiftBudgetClass cls = budget_class <= (uint8_t) SIFT_BUDGET_MAINT_MEM
		? (SiftBudgetClass) budget_class
		: SIFT_BUDGET_WORK_MEM;

	return (size_t) sift_mem_budget_bytes(cls, npart, nops);
}

void
sift_host_mem_note_rust_delta(int64_t delta_bytes)
{
	if (delta_bytes < 0)
	{
		Size		freed = (Size) (-(delta_bytes + 1)) + 1;

		sift_mem_note_freed(freed);
	}
}

/* Page / Buffer I/O */

SiftStatus
sift_host_buf_read(HostRel *rel, uint32_t blkno, uint8_t lock_mode, HostBuf *out, SiftErrBuf *err)
{
	SiftStatus	st;
	Buffer volatile buf = InvalidBuffer;

	out->id = 0;
	out->page = NULL;
	out->blkno = 0;
	out->lock_mode = SIFT_BUF_LOCK_NONE;
	out->flags = 0;
	out->_pad = 0;

	SIFT_HOST_TRY(err, st)
	{
		Buffer		b = ReadBuffer((Relation) rel, (BlockNumber) blkno);

		buf = b;
		if (lock_mode != SIFT_BUF_LOCK_NONE)
			sift_pg_lock_buffer(b, lock_mode);
		out->id = (uint64_t) (int64_t) b;
		out->page = (uint8_t *) BufferGetPage(b);
		out->blkno = blkno;
		out->lock_mode = lock_mode;
	}
	SIFT_HOST_CATCH();

	if (st != SIFT_STATUS_OK && BufferIsValid(buf) && out->page == NULL)
		ReleaseBuffer(buf);
	return st;
}

SiftStatus
sift_host_buf_read_batch(HostRel *rel, const SiftHostBlockRead *reqs,
						 uint32_t nreqs, HostBuf *outs, SiftErrBuf *err)
{
	SiftStatus	st;
	uint32_t volatile done = 0;

	for (uint32_t i = 0; i < nreqs; i++)
	{
		outs[i].id = 0;
		outs[i].page = NULL;
		outs[i].blkno = 0;
		outs[i].lock_mode = SIFT_BUF_LOCK_NONE;
		outs[i].flags = 0;
		outs[i]._pad = 0;
	}

	SIFT_HOST_TRY(err, st)
	{
		for (uint32_t i = 0; i < nreqs; i++)
		{
			Buffer		b = ReadBuffer((Relation) rel, (BlockNumber) reqs[i].blkno);

			if (reqs[i].lock_mode != SIFT_BUF_LOCK_NONE)
				sift_pg_lock_buffer(b, reqs[i].lock_mode);
			outs[i].id = (uint64_t) (int64_t) b;
			outs[i].page = (uint8_t *) BufferGetPage(b);
			outs[i].blkno = reqs[i].blkno;
			outs[i].lock_mode = reqs[i].lock_mode;
			done = i + 1;
		}
	}
	SIFT_HOST_CATCH();

	if (st != SIFT_STATUS_OK)
		sift_host_buf_release_batch(outs, done);
	return st;
}

void
sift_host_buf_release(HostBuf *buf)
{
	Buffer		b;
	uint8_t		mode;

	if (buf == NULL || buf->page == NULL)
		return;
	b = (Buffer) (int64_t) buf->id;
	mode = buf->lock_mode;
	buf->id = 0;
	buf->page = NULL;
	buf->lock_mode = SIFT_BUF_LOCK_NONE;
	buf->flags = 0;
	if (mode != SIFT_BUF_LOCK_NONE)
		UnlockReleaseBuffer(b);
	else
		ReleaseBuffer(b);
}

void
sift_host_buf_release_batch(HostBuf *bufs, uint32_t nbufs)
{
	for (uint32_t i = nbufs; i > 0; i--)
		sift_host_buf_release(&bufs[i - 1]);
}

SiftStatus
sift_host_buf_read_slices(HostRel *rel, const SiftHostSliceCopy *copies,
						  uint32_t ncopies, uint8_t *dst_base, size_t dst_cap,
						  uint8_t expect_type, uint64_t expect_gen,
						  uint32_t expect_part_id, uint8_t io_mode, SiftErrBuf *err)
{
	SiftStatus	st;

	if (ncopies == 0)
		return SIFT_STATUS_OK;

	for (uint32_t i = 0; i < ncopies; i++)
	{
		if ((size_t) copies[i].dst_off > dst_cap ||
			(size_t) copies[i].len > dst_cap - (size_t) copies[i].dst_off)
		{
			errbuf_set(err, SIFT_STATUS_ERR_RANGE,
					   "sift_host_buf_read_slices: slice destination exceeds dst_cap",
					   NULL, NULL);
			return SIFT_STATUS_ERR_RANGE;
		}
	}

	SIFT_HOST_TRY(err, st)
	{
		SiftBlockReq *reqs = (SiftBlockReq *) palloc(sizeof(SiftBlockReq) * ncopies);
		SiftCopySlice *slices = (SiftCopySlice *) palloc(sizeof(SiftCopySlice) * ncopies);
		uint32_t	nreqs = 0;
		SiftIoMode	mode = io_mode <= (uint8_t) SIFT_IOS_SELECTIVE
			? (SiftIoMode) io_mode
			: SIFT_IOS_SELECTIVE;

		for (uint32_t i = 0; i < ncopies; i++)
		{
			slices[i].page_off = copies[i].page_off;
			slices[i].len = copies[i].len;
			slices[i].dst_off = copies[i].dst_off;
			if (nreqs > 0 && reqs[nreqs - 1].blkno == copies[i].blkno &&
				reqs[nreqs - 1].slice_count < UINT16_MAX)
			{
				reqs[nreqs - 1].slice_count++;
			}
			else
			{
				reqs[nreqs].blkno = (BlockNumber) copies[i].blkno;
				reqs[nreqs].logical_page = nreqs;
				reqs[nreqs].slice_first = i;
				reqs[nreqs].slice_count = 1;
				reqs[nreqs].tag = 0;
				nreqs++;
			}
		}

		sift_ios_exec_slices((Relation) rel, reqs, nreqs, slices, (char *) dst_base,
							 (SiftPageType) expect_type, expect_gen, expect_part_id, mode);
		pfree(slices);
		pfree(reqs);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_page_check(HostRel *rel, const HostBuf *buf,
					 uint8_t expect_type, uint64_t expect_gen, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		sift_store_check_page((Relation) rel, (Buffer) (int64_t) buf->id,
							  (SiftPageType) expect_type, expect_gen);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* Generic XLog */

SiftStatus
sift_host_xlog_start(HostRel *rel, HostXlog **out, SiftErrBuf *err)
{
	SiftStatus	st;

	*out = NULL;
	SIFT_HOST_TRY(err, st)
	{
		HostXlog   *hx = (HostXlog *) palloc0(sizeof(HostXlog));

		hx->x = sift_xlog_start((Relation) rel);
		*out = hx;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_xlog_register(HostXlog *xlog, HostBuf *buf, uint32_t flags,
						uint8_t **page_out, SiftErrBuf *err)
{
	SiftStatus	st;

	*page_out = NULL;
	SIFT_HOST_TRY(err, st)
	{
		Page		p = sift_xlog_register(&xlog->x, (Buffer) (int64_t) buf->id, (int) flags);

		buf->flags |= 1U;
		*page_out = (uint8_t *) p;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_xlog_finish(HostXlog *xlog, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		sift_xlog_finish(&xlog->x);
	}
	SIFT_HOST_CATCH();
	pfree(xlog);
	return st;
}

void
sift_host_xlog_abort(HostXlog *xlog)
{
	if (xlog == NULL)
		return;
	sift_xlog_abort(&xlog->x);
	pfree(xlog);
}

/* Temporary Spill Files (BufFile) */

SiftStatus
sift_host_buffile_create_temp(bool inter_xact, HostBufFile **out, SiftErrBuf *err)
{
	SiftStatus	st;

	*out = NULL;
	SIFT_HOST_TRY(err, st)
	{
		*out = (HostBufFile *) BufFileCreateTemp(inter_xact);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_buffile_write(HostBufFile *f, const uint8_t *data, size_t len, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		BufFileWrite((BufFile *) f, data, len);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_buffile_read_exact(HostBufFile *f, uint8_t *dst, size_t len, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		BufFileReadExact((BufFile *) f, dst, len);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_buffile_seek(HostBufFile *f, int32_t fileno, int64_t offset, int32_t whence,
					   SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		if (BufFileSeek((BufFile *) f, fileno, (off_t) offset, whence) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek temporary spill file")));
	}
	SIFT_HOST_CATCH();
	return st;
}

void
sift_host_buffile_close(HostBufFile *f)
{
	if (f != NULL)
		BufFileClose((BufFile *) f);
}

/* Hashing & Compression */

uint32_t
sift_host_hash_bytes(const uint8_t *data, size_t len)
{
	return (uint32_t) DatumGetUInt32(hash_bytes((const unsigned char *) data, (int) len));
}

uint64_t
sift_host_hash_bytes_ext(const uint8_t *data, size_t len, uint64_t seed)
{
	return (uint64_t) DatumGetUInt64(hash_bytes_extended((const unsigned char *) data, (int) len, seed));
}

uint64_t
sift_host_hash_u32_ext(uint32_t k, uint64_t seed)
{
	return (uint64_t) DatumGetUInt64(hash_bytes_uint32_extended(k, seed));
}

bool
sift_host_colz_available(uint8_t alg)
{
	return sift_colz_available((int) alg);
}

size_t
sift_host_colz_bound(uint8_t alg, size_t len)
{
	return (size_t) sift_colz_bound((int) alg, (Size) len);
}

static SiftStatus
host_compress(int alg, int level, const uint8_t *src, size_t src_len,
			  uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err)
{
	Size		n;

	*out_len = 0;
	if (!sift_colz_available(alg))
	{
		errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED,
				   "compression algorithm is not available in this build",
				   NULL, "Rebuild pg_sift with liblz4/libzstd support.");
		return SIFT_STATUS_ERR_UNSUPPORTED;
	}
	n = sift_colz_compress(alg, level, src, src_len, dst, dst_cap);
	if (n == 0)
	{
		errbuf_set(err, SIFT_STATUS_ERR_LIMIT,
				   "compressed output did not fit destination buffer",
				   NULL, "Provide a buffer sized with sift_colz_bound().");
		return SIFT_STATUS_ERR_LIMIT;
	}
	*out_len = (size_t) n;
	return SIFT_STATUS_OK;
}

static SiftStatus
host_decompress(int alg, const uint8_t *src, size_t src_len,
				uint8_t *dst, size_t dst_len, SiftErrBuf *err)
{
	if (!sift_colz_available(alg))
	{
		errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED,
				   "compression algorithm is not available in this build",
				   NULL, "Rebuild pg_sift with liblz4/libzstd support.");
		return SIFT_STATUS_ERR_UNSUPPORTED;
	}
	if (!sift_colz_decompress(alg, src, src_len, dst, dst_len))
	{
		errbuf_set(err, SIFT_STATUS_ERR_CORRUPT_DATA,
				   "compressed stream failed decompression",
				   NULL, NULL);
		return SIFT_STATUS_ERR_CORRUPT_DATA;
	}
	return SIFT_STATUS_OK;
}

SiftStatus
sift_host_lz4_compress(const uint8_t *src, size_t src_len,
					   uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err)
{
	return host_compress(SIFT_CC_ALG_LZ4, 0, src, src_len, dst, dst_cap, out_len, err);
}

SiftStatus
sift_host_lz4_decompress(const uint8_t *src, size_t src_len,
						 uint8_t *dst, size_t dst_len, SiftErrBuf *err)
{
	return host_decompress(SIFT_CC_ALG_LZ4, src, src_len, dst, dst_len, err);
}

SiftStatus
sift_host_zstd_compress(const uint8_t *src, size_t src_len, int32_t level,
						uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err)
{
	return host_compress(SIFT_CC_ALG_ZSTD, (int) level, src, src_len, dst, dst_cap, out_len, err);
}

SiftStatus
sift_host_zstd_decompress(const uint8_t *src, size_t src_len,
						  uint8_t *dst, size_t dst_len, SiftErrBuf *err)
{
	return host_decompress(SIFT_CC_ALG_ZSTD, src, src_len, dst, dst_len, err);
}

/* StringInfo & Limits */

SiftStatus
sift_host_stringinfo_append(void *si, const uint8_t *data, size_t len, SiftErrBuf *err)
{
	SiftStatus	st;

	if (si == NULL || len == 0)
		return SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		appendBinaryStringInfo((StringInfo) si, (const char *) data, (int) len);
	}
	SIFT_HOST_CATCH();
	return st;
}

void
sift_host_stringinfo_reset(void *si)
{
	if (si != NULL)
		resetStringInfo((StringInfo) si);
}

int32_t
sift_host_stringinfo_len(const void *si)
{
	return si != NULL ? ((const StringInfoData *) si)->len : 0;
}

int64_t
sift_host_limit_get(const char *name, int64_t def)
{
#ifdef SIFT_TESTING
	if (name != NULL)
	{
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) \
		if (strcmp(name, #id) == 0) \
			return sift_limit_eff[SIFT_LIM_##id] != sift_limit_default[SIFT_LIM_##id] \
				? sift_limit_eff[SIFT_LIM_##id] : def;
		SIFT_LIMITS(X)
#undef X
	}
#else
	(void) name;
#endif
	return def;
}

/* Diagnostics / Logging */

SiftStatus
sift_host_ts_stem(void *ts, char *w, int len, int *out_len, SiftErrBuf *err)
{
	SiftStatus	st;
	volatile int res = len;

	if (ts == NULL)
	{
		*out_len = len;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		res = sift_ts_stem((SiftTsStem *) ts, w, len);
	}
	SIFT_HOST_CATCH();
	*out_len = res;
	return st;
}

void
sift_host_log(uint8_t level, const uint8_t *msg, size_t len)
{
	int			pg_level = level == 0 ? DEBUG1 : level == 1 ? NOTICE : WARNING;
	int			n = len > (size_t) INT_MAX ? INT_MAX : (int) len;

	ereport(pg_level, (errmsg("%.*s", n, (const char *) msg)));
}

/* SIMD GUC registration hook (formerly src/core/cpu.c) */
#include "core/cpu.h"

#define SIFT_SIMD_AUTO (SIFT_SIMD_TOP + 1)

#if !defined(SIFT_HAVE_NEON)
static const SiftEnumEntry sift_simd_options[] = {
	{"scalar", SIFT_SIMD_SCALAR, false}, {"avx2", SIFT_SIMD_AVX2, false},
	{"avx512", SIFT_SIMD_TOP, false}, {"neon", SIFT_SIMD_TOP, true},
	{"auto", SIFT_SIMD_AUTO, false}, {NULL, 0, false}
};
#else
static const SiftEnumEntry sift_simd_options[] = {
	{"scalar", SIFT_SIMD_SCALAR, false}, {"neon", SIFT_SIMD_NEON, false},
	{"avx2", SIFT_SIMD_TOP, true}, {"avx512", SIFT_SIMD_TOP, true},
	{"auto", SIFT_SIMD_AUTO, false}, {NULL, 0, false}
};
#endif

extern void sift_host_register_simd_guc(int *var, int boot, void (*assign)(int, void *));

void
sift_host_register_simd_guc(int *var, int boot, void (*assign)(int, void *))
{
	(void) boot;
	sift_host_enum_option("sift.simd", "Caps the SIMD level used by sift kernels.",
						  "auto uses the best level the CPU supports; avx2 and avx512 are the levels of x86-64, neon the level of AArch64, and a level of the other architecture caps nothing.",
						  var, SIFT_SIMD_AUTO, sift_simd_options, assign);
}
