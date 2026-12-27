#include "postgres/ffi.h"

SiftStatus sift_host_buffile_create_temp(bool inter_xact, HostBufFile **out, SiftErrBuf *err) {
	SiftStatus	st;
	*out = NULL;
	SIFT_HOST_TRY(err, st) {
		*out = (HostBufFile *) BufFileCreateTemp(inter_xact);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_host_buffile_write(HostBufFile *f, const uint8_t *data, size_t len, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(BufFileWrite((BufFile *) f, data, len));
}
SiftStatus sift_host_buffile_read_exact(HostBufFile *f, uint8_t *dst, size_t len, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(BufFileReadExact((BufFile *) f, dst, len));
}
SiftStatus sift_host_buffile_seek(HostBufFile *f, int32_t fileno, int64_t offset, int32_t whence, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (BufFileSeek((BufFile *) f, fileno, (off_t) offset, whence) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek temporary spill file")));
	); }
void sift_host_buffile_close(HostBufFile *f) {
	if (f != NULL)
		BufFileClose((BufFile *) f);
}
