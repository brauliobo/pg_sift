/*
 * mariadb/host/rs_store.c - MariaDB mmap-backed storage callbacks for src/core/span.h.
 *
 * Paired with sqlite/host/rs_host.c compiled with -DSIFT_RS_EXTERNAL_STORE.
 */
#include "store.h"
#include "core/span.h"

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

