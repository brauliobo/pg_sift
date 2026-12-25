/*
 * agg/expr/str.h - the keys and arguments the scan of Sift Aggregate computes from its columns (SiftAggDerive of agg/engine.h), over the active rows of a batch:
 *   length(text)          the characters of each string (AVX2 over UTF-8: the bytes that are not continuation bytes), the bytes in a single-byte encoding;
 *   regexp_replace(c, '^https?://(?:www\.)?([^/]+)/.*$', '\1')   the host of an URL as a view into the bytes of the column (a string that does not match is itself, as for regexp_replace);
 *   extract(minute | hour FROM timestamp)   the unit of the microseconds, NULL for an infinite timestamp;
 *   CASE WHEN c1 = k1 AND .. THEN text ELSE constant END   the view of the text of a row whose conditions hold and the constant's else, no byte copied.
 */
#ifndef SIFT_AGG_EXPR_STR_H
#define SIFT_AGG_EXPR_STR_H

#include "postgres.h"

#include "agg/engine.h"
#include "agg/vec.h"

/* The characters of len bytes of UTF-8: those that are not continuation bytes (10xxxxxx) */
extern uint32 sift_vx_utf8_len(const uint8 *p, uint32 len);
/* Folds ASCII 'a'..'z' to 'A'..'Z' from src[0..len) to dst[0..len) */
extern void sift_vx_fold_ascii_upper(const uint8 *src, uint8 *dst, size_t len);
extern void sift_vx_str_init(void);

/* The result of the regexp of SVD_URL_HOST on len bytes at p, in *host and *hlen (the host when the string matches, else the string itself); whether it matched */
extern bool sift_vx_url_host(const uint8 *p, uint32 len, const uint8 **host, uint32 *hlen);

/* length(text) of len bytes at p: the characters of a UTF-8 string, the bytes in a single-byte encoding */

/* The view of len bytes at p (the bytes of a short string are in the view, a long one is a pointer) */
extern SiftStrView sift_vx_strview(const uint8 *p, uint32 len);

/* The period of the unit of extract: the minutes of an hour, else the hours of a day */

/* extract(minute or hour FROM ts) of a timestamp: its unit of unit_us microseconds from the floor; false for an infinite timestamp */

/* The first key of a statement with elided keys is in the range where none of them overflows */

/* The vector a derived key or argument is, for the rows of bs: out is the room the vector's data and validity are in */
typedef struct SiftVxOut
{
	SiftVec		vec;
	void	   *data;
	uint64		valid[SIFT_VEC_WORDS];
	uint64		nan[SIFT_VEC_WORDS];	/* a numeric's NaN rows (vec.nan points here when there are any) */
} SiftVxOut;

extern void sift_vx_out_init(SiftVxOut *o, MemoryContext cx);
extern void sift_vx_out_init_sized(SiftVxOut *o, MemoryContext cx, Size elem_bytes);
/* src is the vector of d->src, cond[i] that of d->cond[i] */
extern void sift_vx_derive(const SiftAggDerive *d, const SiftVec *src, SiftVec *const *cond, const SiftBatchSel *bs, SiftVxOut *out);

/* Returns false when any valid active row in key lies outside [lo, hi] */
extern bool sift_vx_affine_check_range(const SiftVec *key, const SiftBatchSel *bs, int64 lo, int64 hi);

/* The first key (of the keys left after an affine collapse) of every active row is in [aff_lo, aff_hi] of the spec: else one of the keys that were elided overflows, and raises as PostgreSQL does */
static inline void
sift_vx_affine_check(const SiftAggSpec *spec, const SiftVec *key, const SiftBatchSel *bs)
{
	if (!sift_vx_affine_check_range(key, bs, spec->aff_lo, spec->aff_hi))
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE),
						errmsg(spec->aff_type == INT8OID ? "bigint out of range" : "integer out of range")));
}

#endif							/* SIFT_AGG_EXPR_STR_H */
