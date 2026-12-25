/*
 * mariadb/host/rs_store.c - MariaDB mmap-backed storage callbacks for src/core/sift_rs_ffi.h.
 *
 * Paired with sqlite/host/rs_host.c compiled with -DSIFT_RS_EXTERNAL_STORE.
 */
#include "store.h"
#include "core/sift_rs_ffi.h"

static void
mdb_rs_errbuf_set(SiftErrBuf *err, SiftStatus st, const char *msg)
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
	err->detail[0] = '\0';
	err->detail_len = 0;
	err->hint[0] = '\0';
	err->hint_len = 0;
}

static SiftStatus
mdb_capture_error(SiftErrBuf *err)
{
	SiftStatus	st = sq_errcode() == ERRCODE_INDEX_CORRUPTED
		? SIFT_STATUS_ERR_CORRUPT_INDEX
		: sq_errcode() == ERRCODE_DATA_CORRUPTED
		? SIFT_STATUS_ERR_CORRUPT_DATA
		: SIFT_STATUS_ERR_HOST_PROPAGATE;

	mdb_rs_errbuf_set(err, st, sq_errmsg());
	return st;
}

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
		st = mdb_capture_error(err);
	}
	SQ_END();
	return st;
}

SiftStatus
sift_host_buf_read_batch(HostRel *rel, const SiftHostBlockRead *reqs,
						 uint32_t nreqs, HostBuf *outs, SiftErrBuf *err)
{
	SiftStatus volatile st = SIFT_STATUS_OK;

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
		}
	}
	SQ_CATCH();
	{
		st = mdb_capture_error(err);
	}
	SQ_END();
	return st;
}

void
sift_host_buf_release(HostBuf *buf)
{
	if (buf == NULL)
		return;
	buf->id = 0;
	buf->page = NULL;
	buf->lock_mode = SIFT_BUF_LOCK_NONE;
	buf->flags = 0;
}

void
sift_host_buf_release_batch(HostBuf *bufs, uint32_t nbufs)
{
	for (uint32_t i = 0; i < nbufs; i++)
		sift_host_buf_release(&bufs[i]);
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
			mdb_rs_errbuf_set(err, SIFT_STATUS_ERR_RANGE,
							  "sift_host_buf_read_slices: slice out of bounds");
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
		}
	}
	SQ_CATCH();
	{
		st = mdb_capture_error(err);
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
		st = mdb_capture_error(err);
	}
	SQ_END();
	return st;
}

SiftStatus
sift_host_xlog_start(HostRel *rel, HostXlog **out, SiftErrBuf *err)
{
	(void) rel;
	(void) err;
	*out = NULL;
	return SIFT_STATUS_OK;
}

SiftStatus
sift_host_xlog_register(HostXlog *xlog, HostBuf *buf, uint32_t flags,
						uint8_t **page_out, SiftErrBuf *err)
{
	(void) xlog;
	(void) flags;
	(void) err;
	*page_out = buf->page;
	buf->flags |= 1U;
	return SIFT_STATUS_OK;
}

SiftStatus
sift_host_xlog_finish(HostXlog *xlog, SiftErrBuf *err)
{
	(void) xlog;
	(void) err;
	return SIFT_STATUS_OK;
}

void
sift_host_xlog_abort(HostXlog *xlog)
{
	(void) xlog;
}
