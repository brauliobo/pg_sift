/*
 * bm25/deadkeys.h - the docs of immutable segments that a heap check found dead to every snapshot, kept by the backend for its next searches.
 */
#ifndef SIFT_BM25_DEADKEYS_H
#define SIFT_BM25_DEADKEYS_H

#include "bm25/segment/segment.h"

/*
 * A delete leaves the doc in its segment, live, until a VACUUM of the index clears it, and a ranked search verifies in the heap every doc that outscores its K-th live hit:
 * with the best docs deleted it reads their heap pages again at every statement. A doc whose tuple is dead to every snapshot stays dead (its TID is not reused before the
 * VACUUM that clears the doc, and a segment never takes a doc back), so the search that finds it dead remembers it under the segment (the index file and the generation
 * name it for good), and the next ones leave it out of the docs they score.
 */
extern void sift_deadkeys_note(const SiftSegment *seg, SiftKey key);

/* Clears from res (the offsets of the SIFT_BLK_PAGES pages of block b of superblock sb) the docs the backend knows dead; returns true if any dead doc was recorded in this block */
extern bool sift_deadkeys_clear(const SiftSegment *seg, uint32 sb, int b, uint64 (*res)[SIFT_OFFMASK_WORDS]);

/* True when the backend has recorded any tightened live block bounds for this segment */
extern bool sift_deadkeys_has_bounds(const SiftSegment *seg);

/* Applies any cached tightened live block bounds for (seg, term_off, sb) onto disk into out; returns true when an override existed */
extern bool sift_deadkeys_apply_bounds(const SiftSegment *seg, uint64 term_off, uint32 sb,
									   const uint8 disk[SIFT_BLKS_PER_SB], uint8 out[SIFT_BLKS_PER_SB]);

/* Records a tightened live uint8 upper bound for (seg, term_off, sb, b) computed over all not-all-dead postings */
extern void sift_deadkeys_note_bound(const SiftSegment *seg, uint64 term_off, uint32 sb, int b, uint8 bound);

/* Masks tm into tmc by deadkeys and (if dc->dirty) live2; returns true iff at least one posting was cleared, setting *live_pages */
extern bool sift_deadkeys_live_block(SiftSegment *seg, const SiftDocChunk *dc, int b,
									 const uint64 (*tm)[SIFT_OFFMASK_WORDS], uint64 (*tmc)[SIFT_OFFMASK_WORDS],
									 uint32 *live_pages);

/* Recomputes and caches a tightened live uint8 bound for (seg, term_off, dc->sb, b) when < cur_bound; returns the effective bound */
extern uint8 sift_deadkeys_tighten_bound(SiftSegment *seg, const SiftDocChunk *dc, int b, uint64 term_off,
										 float4 k1, float4 bm_b, uint8 field, uint8 cur_bound,
										 const uint64 (*tm)[SIFT_OFFMASK_WORDS],
										 const uint64 (*tmc)[SIFT_OFFMASK_WORDS], uint32 live_pages,
										 const uint8 *tf, const uint16 *zero);

/* The index file is built again in place: the docs known dead in its segments were of the contents before */
extern void sift_deadkeys_drop_file(const RelFileLocator *loc);

#endif							/* SIFT_BM25_DEADKEYS_H */
