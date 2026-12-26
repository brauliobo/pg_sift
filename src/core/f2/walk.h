/*
 * core/f2/walk.h - the bound of a walk down a chain of pages of an index. A chain names each page once, so it never has more pages than the relation has blocks: a damaged link that
 * loops back is found at the step past that count and raised as damage, instead of a backend that spins forever. Each step can be cancelled (outside a held buffer lock, which holds
 * interrupts off by itself). The count of blocks is asked for only once a walk is longer than SIFT_WALK_EAGER pages, so a short chain on a hot path pays one compare a page.
 */
#ifndef SIFT_F2_WALK_H
#define SIFT_F2_WALK_H

#include "core/host.h"

#define SIFT_WALK_EAGER		1024

typedef struct SiftWalk
{
	Relation	rel;
	const char *what;			/* the chain, for the report: "the L0 slab chain", ... */
	uint64		steps;
	uint64		bound;
} SiftWalk;

/* The walk is past its bound at step blk: the bound becomes the blocks of the relation now, and a walk past those is damage */
extern void sift_walk_grow(SiftWalk *w, BlockNumber blk);

#endif							/* SIFT_F2_WALK_H */
