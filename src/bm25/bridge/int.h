/*
 * bm25/bridge/int.h - shared helpers for the portable C <-> Rust BM25 FFI bridges.
 */
#ifndef SIFT_BM25_BRIDGE_INT_H
#define SIFT_BM25_BRIDGE_INT_H

#include "core/host.h"

#include "core/limits.h"
#include "core/sift_rs_ffi.h"

#include "bm25/analyze/analyze.h"
#include "bm25/query/query.h"

#define WBUF_LEN		(SIFT_MAX_TERM_BYTES + 1)

extern void *sift_rs_analyzer_ts(const SiftAnalyzer *a);

extern void bm25_raise(SiftStatus st, const SiftErrBuf *err) __attribute__((noreturn));

extern void rs_register_drop(MemoryContext mcxt, void *ptr, void (*drop_fn) (void *));

static inline void
analyzer_ts_begin(SiftAnalyzer *a)
{
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	void	   *ts = sift_rs_analyzer_ts(a);

	if (ts != NULL)
		sift_ts_begin((SiftTsStem *) ts);
#else
	(void) a;
#endif
}

#endif							/* SIFT_BM25_BRIDGE_INT_H */
