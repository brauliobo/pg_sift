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

#ifndef SIFT_RS_SHIM_HOST_PG
const void *
sift_sr_get(SiftStreamReader *sr pg_attribute_unused(), uint64 off pg_attribute_unused(),
            size_t len pg_attribute_unused(), void *scratch pg_attribute_unused())
{
	abort();
}

void
sift_sr_unlock(SiftStreamReader *sr pg_attribute_unused())
{
	abort();
}

SiftStatus
sift_bm25_pg_limits(int64 op pg_attribute_unused(), int64 *i1 pg_attribute_unused(),
                    int64 *i2 pg_attribute_unused(), int64 *i3 pg_attribute_unused(),
                    int64 *i4 pg_attribute_unused(), int64 *i5 pg_attribute_unused(),
                    int64 *i6 pg_attribute_unused(), uint64 *u0 pg_attribute_unused(),
                    bool *flag pg_attribute_unused(), uint64 *u1 pg_attribute_unused(),
                    uint64 *u2 pg_attribute_unused(), uint64 *u3 pg_attribute_unused(),
                    uint64 *u4 pg_attribute_unused(), uint64 *u5 pg_attribute_unused(),
                    SiftErrBuf *err pg_attribute_unused())
{
	abort();
}
#endif
