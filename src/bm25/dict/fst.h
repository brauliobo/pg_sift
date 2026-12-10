/*
 * bm25/dict/fst.h - Format 2.1 streaming minimal acyclic FST term dictionary & automaton intersection.
 *
 * Maps sorted terms -> dictionary block index (uint64) so prefix, wildcard,
 * fuzzy (Levenshtein), and regex queries decode only matching dictionary blocks
 * without scanning the full dictionary.
 */
#ifndef SIFT_BM25_DICT_FST_H
#define SIFT_BM25_DICT_FST_H

#include "core/sift.h"
#include "bm25/query/query.h"
#include "core/f1/store/store.h"

#define SIFT_FST_MAGIC		UINT32_C(0x46535431)	/* "FST1" */
#define SIFT_FST_VERSION	1

typedef struct SiftFstHeader
{
	uint32		magic;
	uint32		version;
	uint64		fst_bytes;		/* byte length of FST payload immediately following this header */
} SiftFstHeader;

StaticAssertDecl(sizeof(SiftFstHeader) == 16, "SiftFstHeader must be 16 bytes");

typedef struct SiftFstBuilder SiftFstBuilder;
typedef struct SiftFst SiftFst;

/* Streaming builder: terms must arrive in strictly ascending byte order */
extern SiftFstBuilder *sift_fst_builder_begin(void);
extern SiftFstBuilder *sift_fst_builder_spool(SiftSpool *spool);
extern SiftFstBuilder *sift_fst_builder_stream(SiftStreamWriter *sw);
extern uint64 sift_fst_builder_finish_stream(SiftFstBuilder *b);
extern void sift_fst_builder_add(SiftFstBuilder *b, const char *term, int len, uint64 val);
extern uint64 sift_fst_builder_bytes(const SiftFstBuilder *b);
/* Writes SiftFstHeader + FST payload to sw and frees the builder; returns total bytes written */
extern uint64 sift_fst_builder_finish(SiftFstBuilder *b, SiftStreamWriter *sw);
/* Discards the FST payload and frees the builder without writing to the segment */
extern void sift_fst_builder_abort(SiftFstBuilder *b);

/* Reader over an in-memory FST payload (allocated in mcxt) */
extern SiftFst *sift_fst_open_mem(const uint8 *data, uint64 len, MemoryContext mcxt);
extern SiftFst *sift_fst_open_stream(SiftStreamReader *sr, uint64 off, uint64 len, MemoryContext mcxt);
extern bool sift_fst_lookup(const SiftFst *fst, const char *term, int len, uint64 *val);

/*
 * Intersects fst with an expansion leaf (SQ_PREFIX, SQ_WILDCARD, SQ_FUZZY, SQ_REGEX),
 * invoking cb(arg, block_id) for each distinct matching dictionary block in ascending order.
 * Returns true if the automaton handled the leaf (even if 0 blocks matched), false if the
 * caller should fall back to a range scan (e.g., unsupported regex syntax).
 */
typedef bool (*SiftFstBlockCb) (void *arg, uint64 block_id);
extern bool sift_fst_scan_blocks(const SiftFst *fst, const SiftQNode *leaf, char field,
								 SiftFstBlockCb cb, void *arg);

#endif							/* SIFT_BM25_DICT_FST_H */
