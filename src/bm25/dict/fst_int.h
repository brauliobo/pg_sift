/*
 * bm25/dict/fst_int.h - test-only FST hash override declaration (used by test/unit/bm25/f21_64bit_roundtrip.c).
 */
#ifndef SIFT_BM25_DICT_FST_INT_H
#define SIFT_BM25_DICT_FST_INT_H

#include "bm25/dict/fst.h"

/* Optional hash override for collision testing in unit tests */
typedef uint64 (*SiftFstHashFn) (const uint8 *p, Size n);
extern void sift_fst_builder_set_hash(SiftFstBuilder *b, SiftFstHashFn fn);

#endif							/* SIFT_BM25_DICT_FST_INT_H */
