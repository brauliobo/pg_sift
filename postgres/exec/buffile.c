#include "postgres/ffi.h"

SiftStatus sift_host_pg_buffile_write(BufFile *f, const void *data, Size len, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(BufFileWrite(f, data, len));
}
SiftStatus sift_host_pg_buffile_read(BufFile *f, void *dst, Size len, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(BufFileReadExact(f, dst, len));
}
