/* The error channel of the codec (sift_codec_corrupt), which the extension's host provides: the standalone tools stop at the first corrupt byte. */
#include <stdio.h>
#include <stdlib.h>

#include "postgres.h"

#include "bm25/runs.h"
#include "core/span.h"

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

__attribute__((weak)) void sift_bm25_raise_err(SiftStatus st pg_attribute_unused(), const SiftErrBuf *err pg_attribute_unused())
{
	abort();
}

__attribute__((weak)) SiftStatus
sift_bm25_host_try(void (*fn) (void *), void *arg, SiftErrBuf *err pg_attribute_unused())
{
	fn(arg);
	return SIFT_STATUS_OK;
}
