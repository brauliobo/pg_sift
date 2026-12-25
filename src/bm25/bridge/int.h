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

#define FOLD_MAX_LEN	((PG_INT32_MAX - 1) / 3)
#define WBUF_LEN		(SIFT_MAX_TERM_BYTES + 1)

typedef struct SiftBm25Limits
{
	int32		fields;
	int32		fold_bytes;
	int32		doc_terms;
	uint32		doc_length;
	uint32		term_tf;
	int32		term_bytes;
	int64		query_bytes;
	int64		query_any_bytes;
	int32		query_leaves;
	int32		query_depth;
	int32		phrase_terms;
	int32		regex_bytes;
	double		boost;
} SiftBm25Limits;

static inline SiftBm25Limits
bm25_limits(void)
{
	SiftBm25Limits l;

	l.fields = (int32) sift_limit(fields, SIFT_MAX_FIELDS);
	l.fold_bytes = (int32) sift_limit(fold_bytes, FOLD_MAX_LEN);
	l.doc_terms = (int32) sift_limit(doc_terms, SIFT_MAX_DOC_TERMS);
	l.doc_length = (uint32) sift_limit(doc_length, SIFT_MAX_DL);
	l.term_tf = (uint32) sift_limit(term_tf, SIFT_MAX_TF);
	l.term_bytes = (int32) sift_limit(term_bytes, SIFT_MAX_TERM_BYTES);
	l.query_bytes = (int64) sift_limit(query_bytes, SIFT_QUERY_MAX_BYTES);
	l.query_any_bytes = (int64) sift_limit(query_any_bytes, SIFT_QUERY_ANY_MAX_BYTES);
	l.query_leaves = (int32) sift_limit(query_leaves, SIFT_MAX_LEAVES);
	l.query_depth = (int32) sift_limit(query_depth, SIFT_MAX_DEPTH);
	l.phrase_terms = (int32) sift_limit(phrase_terms, SIFT_MAX_PHRASE);
	l.regex_bytes = (int32) sift_limit(regex_bytes, SIFT_MAX_REGEX_BYTES);
	l.boost = (double) sift_limit(boost, SIFT_MAX_BOOST);
	return l;
}

extern void *sift_rs_analyzer_ts(const SiftAnalyzer *a);
extern void sift_rs_vec_u8_free(uint8 *ptr, size_t len, size_t cap);

extern void bm25_raise(SiftStatus st, const SiftErrBuf *err) __attribute__((noreturn));
#define BM25_CHECK(expr) \
	do { \
		SiftErrBuf eb = {0}; \
		SiftStatus _bm25_st = (expr); \
		if (_bm25_st != SIFT_STATUS_OK) \
			bm25_raise(_bm25_st, &eb); \
	} while (0)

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
