/* The error channel of the codec (sift_codec_corrupt), which the extension's host provides: the standalone tools stop at the first corrupt byte. */
#include <stdio.h>
#include <stdlib.h>

#include "postgres.h"

#include "bm25/bitmap/bitmap.h"
#include "core/sift_rs_ffi.h"

void sift_codec_corrupt(const char *what)
{
	fprintf(stderr, "corrupt posting data: %s\n", what);
	abort();
}

/* The error state of the PG_TRY blocks of bm25/bridge: weak, the server stand-ins of test/common define their own */
__attribute__((weak)) MemoryContext CurrentMemoryContext;
__attribute__((weak)) sigjmp_buf *PG_exception_stack;
__attribute__((weak)) ErrorContextCallback *error_context_stack;

__attribute__((weak)) SiftStatus r3_capture_err(SiftErrBuf *err pg_attribute_unused())
{
	abort();
}

__attribute__((weak)) void r3_raise_err(SiftStatus st pg_attribute_unused(), const SiftErrBuf *err pg_attribute_unused())
{
	abort();
}

__attribute__((weak)) SiftStatus
r3_host_try(void (*fn) (void *), void *arg, SiftErrBuf *err pg_attribute_unused())
{
	fn(arg);
	return SIFT_STATUS_OK;
}

__attribute__((weak)) SiftStatus
r3_cur_seek_ext_try(sift_cur *c, uint32_t target, const sift_grp **out, SiftErrBuf *err pg_attribute_unused())
{
	*out = c->seek(c, target);
	return SIFT_STATUS_OK;
}

__attribute__((weak)) SiftStatus
r3_cur_locate_try(sift_cur *c, uint32_t start, uint32_t target, uint32_t *out, SiftErrBuf *err pg_attribute_unused())
{
	*out = c->gr.locate(c, start, target);
	return SIFT_STATUS_OK;
}

__attribute__((weak)) SiftStatus
r3_cur_group_read_try(sift_cur *c, uint64_t off, uint32_t len, const uint8_t **out, SiftErrBuf *err pg_attribute_unused())
{
	*out = c->group_read(c, off, len);
	return SIFT_STATUS_OK;
}

__attribute__((weak)) SiftStatus
r3_cur_group_peek_try(const sift_cur *c, uint64_t off, uint8_t *out, SiftErrBuf *err pg_attribute_unused())
{
	c->group_peek(c, off, out);
	return SIFT_STATUS_OK;
}
