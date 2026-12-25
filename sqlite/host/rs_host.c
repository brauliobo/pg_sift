/*
 * sqlite/host/rs_host.c - Embedded host implementations of src/core/sift_rs_ffi.h.
 *
 * Used by both SQLite (full file) and MariaDB (compiled with -DSIFT_RS_EXTERNAL_STORE
 * so mariadb/host/rs_store.c supplies the mmap-backed buffer/xlog/page callbacks).
 */
#include "core/host.h"
#include "core/damage.h"
#include "core/f1/store/store.h"
#include "core/filter.h"
#include "core/page_io.h"
#include "core/sift_rs_ffi.h"
#include "core/span.h"

#include <stdio.h>

static void
rs_errbuf_set(SiftErrBuf *err, SiftStatus st, const char *msg, const char *detail, const char *hint)
{
	if (err == NULL)
		return;
	err->status = (uint32_t) st;
	err->arg0 = 0;
	err->arg1 = 0;
	if (msg != NULL)
	{
		strlcpy(err->msg, msg, SIFT_RS_ERR_MSG_CAP);
		err->msg_len = (uint32_t) strlen(err->msg);
	}
	else
	{
		err->msg[0] = '\0';
		err->msg_len = 0;
	}
	if (detail != NULL)
	{
		strlcpy(err->detail, detail, SIFT_RS_ERR_DETAIL_CAP);
		err->detail_len = (uint32_t) strlen(err->detail);
	}
	else
	{
		err->detail[0] = '\0';
		err->detail_len = 0;
	}
	if (hint != NULL)
	{
		strlcpy(err->hint, hint, SIFT_RS_ERR_HINT_CAP);
		err->hint_len = (uint32_t) strlen(err->hint);
	}
	else
	{
		err->hint[0] = '\0';
		err->hint_len = 0;
	}
}

static SiftStatus
rs_capture_sq_error(SiftErrBuf *err)
{
	SiftStatus	st;

	switch (sq_errcode())
	{
		case ERRCODE_INDEX_CORRUPTED:
			st = SIFT_STATUS_ERR_CORRUPT_INDEX;
			break;
		case ERRCODE_DATA_CORRUPTED:
			st = SIFT_STATUS_ERR_CORRUPT_DATA;
			break;
		case ERRCODE_OUT_OF_MEMORY:
			st = SIFT_STATUS_ERR_OOM;
			break;
		case ERRCODE_PROGRAM_LIMIT_EXCEEDED:
			st = SIFT_STATUS_ERR_LIMIT;
			break;
		case ERRCODE_FEATURE_NOT_SUPPORTED:
			st = SIFT_STATUS_ERR_UNSUPPORTED;
			break;
		case ERRCODE_INVALID_PARAMETER_VALUE:
			st = SIFT_STATUS_ERR_INVALID_PARAM;
			break;
		case ERRCODE_T_R_SERIALIZATION_FAILURE:
			st = SIFT_STATUS_ERR_SERIALIZATION;
			break;
		default:
			st = SIFT_STATUS_ERR_HOST_PROPAGATE;
			break;
	}
	rs_errbuf_set(err, st, sq_errmsg(), NULL, NULL);
	return st;
}

/* -------------------------------------------------------------------------
 * Interrupts
 * ------------------------------------------------------------------------- */

bool
sift_host_interrupt_pending(void)
{
	return false;
}

SiftStatus
sift_host_check_interrupts(SiftErrBuf *err)
{
	(void) err;
	return SIFT_STATUS_OK;
}

/* -------------------------------------------------------------------------
 * Memory allocation & budget accounting
 * ------------------------------------------------------------------------- */

void *
sift_host_alloc(HostMemCtx *cx, HostMemTracker *tracker,
				size_t bytes, size_t align, bool zero, SiftErrBuf *err)
{
	MemoryContext mcx = cx != NULL ? (MemoryContext) cx : CurrentMemoryContext;
	int			flags = zero ? MCXT_ALLOC_ZERO : 0;
	void *volatile ptr = NULL;

	(void) tracker;
	SQ_TRY();
	{
		if (align > MAXIMUM_ALIGNOF)
			ptr = MemoryContextAllocAligned(mcx, bytes, align, flags);
		else
			ptr = MemoryContextAllocExtended(mcx, bytes, flags);
	}
	SQ_CATCH();
	{
		(void) rs_capture_sq_error(err);
		ptr = NULL;
	}
	SQ_END();
	return ptr;
}

void *
sift_host_realloc(void *ptr, HostMemTracker *tracker, size_t new_bytes, SiftErrBuf *err)
{
	void *volatile out = NULL;

	(void) tracker;
	SQ_TRY();
	{
		out = repalloc(ptr, new_bytes);
	}
	SQ_CATCH();
	{
		(void) rs_capture_sq_error(err);
		out = NULL;
	}
	SQ_END();
	return out;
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
	(void) tracker;
	(void) exact;
	return 0;
}

size_t
sift_host_mem_budget_bytes(uint8_t budget_class, int32_t npart, int32_t nops)
{
	size_t		kb = budget_class == 2 ? (size_t) Max(maintenance_work_mem, 1024) : (size_t) Max(work_mem, 256);
	size_t		div = (size_t) Max(npart, 1) * (size_t) Max(nops, 1);

	return (kb * 1024U) / div;
}

void
sift_host_mem_note_rust_delta(int64_t delta_bytes)
{
	(void) delta_bytes;
}

/* -------------------------------------------------------------------------
 * Page / Buffer I/O & XLog (overridden by mariadb/host/rs_store.c on MariaDB)
 * ------------------------------------------------------------------------- */
#ifndef SIFT_RS_EXTERNAL_STORE

SiftStatus
sift_host_buf_read(HostRel *rel, uint32_t blkno, uint8_t lock_mode, HostBuf *out, SiftErrBuf *err)
{
	SiftStatus volatile st = SIFT_STATUS_OK;

	out->id = 0;
	out->page = NULL;
	out->blkno = 0;
	out->lock_mode = SIFT_BUF_LOCK_NONE;
	out->flags = 0;
	out->_pad = 0;

	SQ_TRY();
	{
		Buffer		b = ReadBuffer((Relation) rel, (BlockNumber) blkno);

		out->id = (uint64_t) (uintptr_t) b;
		out->page = (uint8_t *) BufferGetPage(b);
		out->blkno = blkno;
		out->lock_mode = lock_mode;
	}
	SQ_CATCH();
	{
		st = rs_capture_sq_error(err);
	}
	SQ_END();
	return st;
}

SiftStatus
sift_host_buf_read_batch(HostRel *rel, const SiftHostBlockRead *reqs,
						 uint32_t nreqs, HostBuf *outs, SiftErrBuf *err)
{
	SiftStatus volatile st = SIFT_STATUS_OK;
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

	SQ_TRY();
	{
		for (uint32_t i = 0; i < nreqs; i++)
		{
			Buffer		b = ReadBuffer((Relation) rel, (BlockNumber) reqs[i].blkno);

			outs[i].id = (uint64_t) (uintptr_t) b;
			outs[i].page = (uint8_t *) BufferGetPage(b);
			outs[i].blkno = reqs[i].blkno;
			outs[i].lock_mode = reqs[i].lock_mode;
			done = i + 1;
		}
	}
	SQ_CATCH();
	{
		st = rs_capture_sq_error(err);
	}
	SQ_END();

	if (st != SIFT_STATUS_OK)
		sift_host_buf_release_batch(outs, done);
	return st;
}

void
sift_host_buf_release(HostBuf *buf)
{
	Buffer		b;

	if (buf == NULL || buf->page == NULL)
		return;
	b = (Buffer) (uintptr_t) buf->id;
	buf->id = 0;
	buf->page = NULL;
	buf->lock_mode = SIFT_BUF_LOCK_NONE;
	buf->flags = 0;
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
	SiftStatus volatile st = SIFT_STATUS_OK;

	(void) expect_part_id;
	(void) io_mode;

	for (uint32_t i = 0; i < ncopies; i++)
	{
		if ((size_t) copies[i].dst_off > dst_cap ||
			(size_t) copies[i].len > dst_cap - (size_t) copies[i].dst_off ||
			(size_t) copies[i].page_off + (size_t) copies[i].len > SIFT_PAGE_PAYLOAD)
		{
			rs_errbuf_set(err, SIFT_STATUS_ERR_RANGE,
						  "sift_host_buf_read_slices: slice out of bounds", NULL, NULL);
			return SIFT_STATUS_ERR_RANGE;
		}
	}

	SQ_TRY();
	{
		for (uint32_t i = 0; i < ncopies; i++)
		{
			Buffer		b = ReadBuffer((Relation) rel, (BlockNumber) copies[i].blkno);

			sift_store_check_page((Relation) rel, b, (SiftPageType) expect_type, expect_gen);
			memcpy(dst_base + copies[i].dst_off,
				   SiftPageGetData(BufferGetPage(b)) + copies[i].page_off,
				   copies[i].len);
			ReleaseBuffer(b);
		}
	}
	SQ_CATCH();
	{
		st = rs_capture_sq_error(err);
	}
	SQ_END();
	return st;
}

SiftStatus
sift_host_page_check(HostRel *rel, const HostBuf *buf,
					 uint8_t expect_type, uint64_t expect_gen, SiftErrBuf *err)
{
	SiftStatus volatile st = SIFT_STATUS_OK;

	SQ_TRY();
	{
		sift_store_check_page((Relation) rel, (Buffer) (uintptr_t) buf->id,
							  (SiftPageType) expect_type, expect_gen);
	}
	SQ_CATCH();
	{
		st = rs_capture_sq_error(err);
	}
	SQ_END();
	return st;
}

SiftStatus
sift_host_xlog_start(HostRel *rel, HostXlog **out, SiftErrBuf *err)
{
	(void) err;
	*out = (HostXlog *) GenericXLogStart((Relation) rel);
	return SIFT_STATUS_OK;
}

SiftStatus
sift_host_xlog_register(HostXlog *xlog, HostBuf *buf, uint32_t flags,
						uint8_t **page_out, SiftErrBuf *err)
{
	(void) err;
	*page_out = (uint8_t *) GenericXLogRegisterBuffer((GenericXLogState *) xlog,
													  (Buffer) (uintptr_t) buf->id,
													  (int) flags);
	buf->flags |= 1U;
	return SIFT_STATUS_OK;
}

SiftStatus
sift_host_xlog_finish(HostXlog *xlog, SiftErrBuf *err)
{
	(void) err;
	GenericXLogFinish((GenericXLogState *) xlog);
	return SIFT_STATUS_OK;
}

void
sift_host_xlog_abort(HostXlog *xlog)
{
	GenericXLogAbort((GenericXLogState *) xlog);
}

#endif							/* !SIFT_RS_EXTERNAL_STORE */

/* -------------------------------------------------------------------------
 * Temporary Spill Files (BufFile)
 * ------------------------------------------------------------------------- */

SiftStatus
sift_host_buffile_create_temp(bool inter_xact, HostBufFile **out, SiftErrBuf *err)
{
	SiftStatus volatile st = SIFT_STATUS_OK;

	*out = NULL;
	SQ_TRY();
	{
		*out = (HostBufFile *) BufFileCreateTemp(inter_xact);
	}
	SQ_CATCH();
	{
		st = rs_capture_sq_error(err);
	}
	SQ_END();
	return st;
}

SiftStatus
sift_host_buffile_write(HostBufFile *f, const uint8_t *data, size_t len, SiftErrBuf *err)
{
	SiftStatus volatile st = SIFT_STATUS_OK;

	SQ_TRY();
	{
		BufFileWrite((BufFile *) f, data, len);
	}
	SQ_CATCH();
	{
		st = rs_capture_sq_error(err);
	}
	SQ_END();
	return st;
}

SiftStatus
sift_host_buffile_read_exact(HostBufFile *f, uint8_t *dst, size_t len, SiftErrBuf *err)
{
	SiftStatus volatile st = SIFT_STATUS_OK;

	SQ_TRY();
	{
		BufFileReadExact((BufFile *) f, dst, len);
	}
	SQ_CATCH();
	{
		st = rs_capture_sq_error(err);
	}
	SQ_END();
	return st;
}

SiftStatus
sift_host_buffile_seek(HostBufFile *f, int32_t fileno, int64_t offset, int32_t whence,
					   SiftErrBuf *err)
{
	SiftStatus volatile st = SIFT_STATUS_OK;

	SQ_TRY();
	{
		if (BufFileSeek((BufFile *) f, fileno, (long) offset, whence) != 0)
			elog(ERROR, "could not seek temporary spill file");
	}
	SQ_CATCH();
	{
		st = rs_capture_sq_error(err);
	}
	SQ_END();
	return st;
}

void
sift_host_buffile_close(HostBufFile *f)
{
	if (f != NULL)
		BufFileClose((BufFile *) f);
}

/* -------------------------------------------------------------------------
 * Hashing & Compression
 * ------------------------------------------------------------------------- */

uint32_t
sift_host_hash_bytes(const uint8_t *data, size_t len)
{
	return (uint32_t) hash_bytes((const unsigned char *) data, (int) len);
}

uint64_t
sift_host_hash_bytes_ext(const uint8_t *data, size_t len, uint64_t seed)
{
	uint64_t	h = seed ^ UINT64CONST(0xcbf29ce484222325);

	for (size_t i = 0; i < len; i++)
	{
		h ^= (uint64_t) data[i];
		h *= UINT64CONST(0x00000100000001b3);
	}
	return hash_combine64(h, (uint64_t) hash_bytes((const unsigned char *) data, (int) len));
}

uint64_t
sift_host_hash_u32_ext(uint32_t k, uint64_t seed)
{
	uint8_t		buf[4];

	buf[0] = (uint8_t) (k & 0xFFU);
	buf[1] = (uint8_t) ((k >> 8) & 0xFFU);
	buf[2] = (uint8_t) ((k >> 16) & 0xFFU);
	buf[3] = (uint8_t) ((k >> 24) & 0xFFU);
	return sift_host_hash_bytes_ext(buf, sizeof(buf), seed);
}

bool
sift_host_colz_available(uint8_t alg)
{
	(void) alg;
	return false;
}

size_t
sift_host_colz_bound(uint8_t alg, size_t len)
{
	(void) alg;
	return len + 64;
}

SiftStatus
sift_host_lz4_compress(const uint8_t *src, size_t src_len,
					   uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err)
{
	(void) src;
	(void) src_len;
	(void) dst;
	(void) dst_cap;
	*out_len = 0;
	rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED,
				  "LZ4 compression is not available in the embedded host",
				  NULL, "Use PostgreSQL host for compressed column chunks.");
	return SIFT_STATUS_ERR_UNSUPPORTED;
}

SiftStatus
sift_host_lz4_decompress(const uint8_t *src, size_t src_len,
						 uint8_t *dst, size_t dst_len, SiftErrBuf *err)
{
	(void) src;
	(void) src_len;
	(void) dst;
	(void) dst_len;
	rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED,
				  "LZ4 decompression is not available in the embedded host",
				  NULL, "Use PostgreSQL host for compressed column chunks.");
	return SIFT_STATUS_ERR_UNSUPPORTED;
}

SiftStatus
sift_host_zstd_compress(const uint8_t *src, size_t src_len, int32_t level,
						uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err)
{
	(void) src;
	(void) src_len;
	(void) level;
	(void) dst;
	(void) dst_cap;
	*out_len = 0;
	rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED,
				  "zstd compression is not available in the embedded host",
				  NULL, "Use PostgreSQL host for compressed column chunks.");
	return SIFT_STATUS_ERR_UNSUPPORTED;
}

SiftStatus
sift_host_zstd_decompress(const uint8_t *src, size_t src_len,
						  uint8_t *dst, size_t dst_len, SiftErrBuf *err)
{
	(void) src;
	(void) src_len;
	(void) dst;
	(void) dst_len;
	rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED,
				  "zstd decompression is not available in the embedded host",
				  NULL, "Use PostgreSQL host for compressed column chunks.");
	return SIFT_STATUS_ERR_UNSUPPORTED;
}

/* -------------------------------------------------------------------------
 * StringInfo & Limits
 * ------------------------------------------------------------------------- */

SiftStatus
sift_host_stringinfo_append(void *si, const uint8_t *data, size_t len, SiftErrBuf *err)
{
	SiftStatus volatile st = SIFT_STATUS_OK;

	if (si == NULL || len == 0)
		return SIFT_STATUS_OK;
	SQ_TRY();
	{
		appendBinaryStringInfo((StringInfo) si, (const char *) data, (int) len);
	}
	SQ_CATCH();
	{
		st = rs_capture_sq_error(err);
	}
	SQ_END();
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
	(void) name;
	return def;
}

/* -------------------------------------------------------------------------
 * Diagnostics / Logging
 * ------------------------------------------------------------------------- */

SiftStatus
sift_host_ts_stem(void *ts, char *w, int len, int *out_len, SiftErrBuf *err)
{
	(void) ts;
	(void) w;
	(void) err;
	*out_len = len;
	return SIFT_STATUS_OK;
}

void
sift_host_log(uint8_t level, const uint8_t *msg, size_t len)
{
	(void) level;
	(void) msg;
	(void) len;
}

extern void sift_host_register_simd_guc(int *var, int boot, void (*assign)(int, void *));

void
sift_host_register_simd_guc(int *var, int boot, void (*assign)(int, void *))
{
	*var = boot;
	(void) assign;
}

/* Format 1 liveness host bridge (embedded host; calls Rust f1_live) */
#include "f1_live_bridge.c"

/* Portable page init, span bounds failure, and TIDBitmap filter builder */
extern void sift_rs_span_fail_msg(const char *what, size_t need, size_t have, char *out, size_t cap);
extern void sift_rs_filter_add_tbm_page(SiftFilter *f, BlockNumber blockno, bool lossy, const OffsetNumber *offs, int n, int64 maxrows);

void
sift_page_init(Page page, SiftPageType type, uint64 gen)
{
	PageInit(page, BLCKSZ, sizeof(SiftPageOpaqueData));
	SiftPageGetOpaque(page)->type = type;
	SiftPageGetOpaque(page)->gen = gen;
}

void
sift_span_fail(const char *what, size_t need, size_t have)
{
	char		msg[256];

	sift_rs_span_fail_msg(what, need, have, msg, sizeof(msg));
	SIFT_DAMAGE_DATA(NULL, errmsg("%s", msg));
}

SiftFilter *
sift_filter_build(TIDBitmap *tbm, Size maxbytes, MemoryContext mcxt)
{
	SiftFilter *f = sift_filter_create(mcxt);
	SiftTbmIter *it = sift_tbm_begin(tbm);
	BlockNumber blockno;
	bool		lossy;
	int			n;
	OffsetNumber offs[MaxHeapTuplesPerPage];
	int64		maxrows = Min(maxbytes / sizeof(f->row[0]), PG_UINT32_MAX);

	while (sift_tbm_next(it, &blockno, &lossy, offs, &n))
		sift_rs_filter_add_tbm_page(f, blockno, lossy, offs, n, maxrows);
	sift_tbm_end(it);
	return f;
}
