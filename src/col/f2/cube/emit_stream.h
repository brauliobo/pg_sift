/*
 * col/f2/cube/emit_stream.h - O(1 key) streaming scope summary emitter (emit_stream.c).
 * Private to col/f2/cube/. Keeps per-key section payloads in LZ4-backed SiftScopePool
 * buffers and only compact fixed-size descriptor arrays in RAM, writing the exact
 * on-disk format of sift_emit_object() on finish.
 */
#ifndef SIFT_COL_SCOPE_EMIT_STREAM_H
#define SIFT_COL_SCOPE_EMIT_STREAM_H

#include "col/f2/cube/int.h"

/* Per-section inline cap before spilling to LZ4-backed BufFile (2 MiB * <=6 buffered sections <= 12 MiB inline) */
#define SIFT_EMIT_STREAM_POOL_CAP	(2U * 1024U * 1024U)

typedef struct SiftEmitStream SiftEmitStream;

/* Starts a streaming emit: writes SEC_SCOPE_L0_SLICE and opens SEC_SCOPE_L1 directly on flat/stream */
extern SiftEmitStream *sift_emit_stream_begin(StringInfo flat, SiftScopeWrite *stream,
											  const SiftEmit *em, uint64 pool_limit);

/* Streams one key's L1 directly to out and TopK, MonthMap, L2, Year, DayBlock, Excl into section pools */
extern void sift_emit_stream_key(SiftEmitStream *st, SiftKeyRec *rec);

/* Finishes SEC_SCOPE_L1, streams remaining section pools out, writes tail sections and trailer, and frees state */
extern void sift_emit_stream_finish(SiftEmitStream *st, SiftEmit *em);

/* Closes all open section pools and deletes the stream's MemoryContext without writing output */
extern void sift_emit_stream_abort(SiftEmitStream *st);

/* Explicitly frees heap allocations owned by a SiftKeyRec (free_node_blocks: true when nr->block was palloc'd) */
extern void sift_key_rec_free(SiftKeyRec *rec, bool free_node_blocks);

/* Shared emit helpers exported by emit.c */
extern void sift_emit_block(SiftScopeWrite *out, const char *p, const SiftScopeSection *section, uint64 lo, uint32 len,
							uint32 base_off, uint32 cells, uint32 nmonths, int64 delta);
extern uint64 sift_emit_begin_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag);
extern void sift_emit_end_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint64 start);
extern void sift_emit_l0_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, const SiftEmit *em, bool *off64);
extern void sift_emit_l1_node(SiftScopeWrite *out, uint64 l1_start, uint32 node_id, uint32 key_ord,
							  const SiftKeyNodeRec *nr, SiftScopeL1Node *out_desc, uint32 *out_hi, bool *l1_off64);
extern void sift_emit_l2_root(SiftScopeWrite *out, uint64 l2_start, const SiftKeyRec *rec,
							  SiftScopeL2Root *out_root, bool *off64);
extern void sift_emit_tail_sections(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, const SiftEmit *em,
									SiftScopeMetaHeader *hdr, uint32 nkeys, uint32 nnodes,
									const int64 *keydir, uint32 nkeydir);

/* Per-key streaming helpers exported by dayblock_emit.c */
extern void sift_emit_years_key(uint32 key_ord, const SiftKeyRec *r, SiftScopeWrite *out, uint64 base,
								SiftScopeYearCell **cells, uint32 *nc, uint32 *cap, MemoryContext dir_mcxt);
extern void sift_emit_dayblocks_key(uint32 key_ord, const SiftKeyRec *r, SiftScopeWrite *out, uint64 base,
									SiftScopeDayBlockEntry **entries, uint32 *ne, uint32 *cap, MemoryContext dir_mcxt);
extern void sift_emit_excl_key(uint32 key_ord, const SiftKeyRec *r, SiftScopeWrite *out, uint64 base,
							   SiftScopeExclKey **keys, uint32 *nk, uint32 *ck,
							   SiftScopeYearCell **years, uint32 *ny, uint32 *cy,
							   SiftScopeExclMonthCell **months, uint32 *nm, uint32 *cm,
							   SiftScopeDayBlockEntry **dbs, uint32 *ndb, uint32 *cdb, MemoryContext dir_mcxt);

#endif							/* SIFT_COL_SCOPE_EMIT_STREAM_H */
