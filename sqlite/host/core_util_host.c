/*
 * sqlite/host/core_util_host.c - Embedded host (SQLite & MariaDB) core arena,
 * spool, stream, and error-raise leaf primitives shared from src/host_pg/.
 */
#include "core/host.h"
#include "core/f1/store/store.h"
#include "core/sift_rs_ffi.h"

static SiftStatus
util_capture_sq_err(SiftErrBuf *err)
{
	static const int ec[] = {
		ERRCODE_INDEX_CORRUPTED, ERRCODE_DATA_CORRUPTED, ERRCODE_OUT_OF_MEMORY,
		ERRCODE_PROGRAM_LIMIT_EXCEEDED, ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAMETER_VALUE
	};
	static const SiftStatus ss[] = {
		SIFT_STATUS_ERR_CORRUPT_INDEX, SIFT_STATUS_ERR_CORRUPT_DATA, SIFT_STATUS_ERR_OOM,
		SIFT_STATUS_ERR_LIMIT, SIFT_STATUS_ERR_UNSUPPORTED, SIFT_STATUS_ERR_INVALID_PARAM
	};
	SiftStatus	st = SIFT_STATUS_ERR_HOST_PROPAGATE;
	int			code = sq_errcode();
	const char *msg = sq_errmsg();

	for (size_t i = 0; i < lengthof(ec); i++)
	{
		if (ec[i] == code)
		{
			st = ss[i];
			break;
		}
	}
	if (err != NULL)
	{
		memset(err, 0, sizeof(*err));
		err->status = (uint32_t) st;
		err->arg0 = (uint32_t) code;
		strlcpy(err->msg, msg != NULL ? msg : "", SIFT_RS_ERR_MSG_CAP);
		err->msg_len = (uint32_t) strlen(err->msg);
	}
	return st;
}

#define UTIL_TRY(err_out, st_var) \
	do { \
		SiftStatus *const _u_stp = &(st_var); \
		SiftErrBuf *const _u_ebp = (err_out); \
		*_u_stp = SIFT_STATUS_OK; \
		SQ_TRY(); \
		{
#define UTIL_CATCH() \
		} \
		SQ_CATCH(); \
		{ \
			*_u_stp = util_capture_sq_err(_u_ebp); \
		} \
		SQ_END(); \
	} while (0)

#include "host_pg/core_util_pg.c"

extern SiftStatus sift_util_embed_stream_op(int op, void *target, const void *buf, size_t len, uint64 *u_io, SiftErrBuf *err);

/* op: 0=wt_write_page, 1=sw_write, 2=page_init(len=ptype, *u_io=gen), 3=sw_tell(*u_io=pos) */
SiftStatus
sift_util_embed_stream_op(int op, void *target, const void *buf, size_t len, uint64 *u_io, SiftErrBuf *err)
{
	uint64 volatile res = 0;
	SiftStatus	st;

	if (op == 2)
	{
		sift_page_init((Page) target, (SiftPageType) len, *u_io);
		return SIFT_STATUS_OK;
	}
	if (op == 3)
	{
		*u_io = sift_sw_tell((const SiftStreamWriter *) target);
		return SIFT_STATUS_OK;
	}
	UTIL_TRY(err, st)
	{
		if (op == 0)
			res = (uint64) sift_wt_write_page((SiftWriteTarget *) target, (Page) buf);
		else
			sift_sw_write((SiftStreamWriter *) target, buf, len);
	}
	UTIL_CATCH();
	if (u_io != NULL)
		*u_io = res;
	return st;
}
