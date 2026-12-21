#ifndef SIFT_COL_F2_TAIL_INT_H
#define SIFT_COL_F2_TAIL_INT_H

#include "col/f2/meta.h"
#include "col/f2/tail_plan.h"
#include "core/f2/manifest/manifest.h"

#define SIFT_TAIL_MOVE_HOLDERS	32
#define SIFT_TAIL_MOVE_BLOCKS	((UINT64_C(64) << 20) / BLCKSZ)
#define SIFT_TAIL_STEP_IDLE_WINDOWS 2
#define SIFT_TAIL_MAX_STALL_SWEEPS 128
#define SIFT_TAIL_LIST_PAGES	(SIFT_TAIL_MOVE_BLOCKS / 64)

typedef struct TailItem
{
	const SiftPartitionEntry *entry;	/* TAIL_PART */
	bool		packed;
	uint16		level;			/* TAIL_PART */
	uint64		gen;			/* TAIL_PART, TAIL_SCOPE, TAIL_SCOPE_CHUNK */
	int			scope_ord;		/* TAIL_SCOPE */
	BlockNumber scope_header;	/* TAIL_SCOPE, TAIL_SCOPE_CHUNK */
	uint32		inline_extents;
	uint32		scope_slot;
	uint64		scope_root_blocks;
} TailItem;

typedef struct SiftRehomeStats
{
	uint64		requests, windows, holders, peak_holders, pages, peak_pages, peak_bytes, peak_writes;
	uint64		changes, advances, before, after, moved, cut, used, reusable;
	uint64		key_advances, offset_advances, checkpoints, checkpoint_pages;
	uint64		hits, reads, dirtied, written, wal, temp_read, temp_written;
	const char *reason;
} SiftRehomeStats;

extern SiftRehomeStats sift_rehome_stats;

typedef struct TailResume
{
	uint8		key[SIFT_BOUND_BYTES];
	int			offset;
	int			scope;
	uint32		chunk;
	int			limit;
	uint64		blocks;
	Size		budget;
	Size		peak;
	bool		directory_done;
	bool		incomplete;
	SiftPartitionEntry checkpoint;
	uint64		prepared;
} TailResume;

typedef struct TailList
{
	SiftPartitionEntry entry;
	BlockNumber	path_hi;
	BlockNumber	highest;
	SiftPartDesc *parts;
	int			nparts;
} TailList;

/* The holders found: the spans and the items are kept in cx; what one holder is read with (its opened part, its extents) lives in scan until the next holder, so that the parts of the relation are not open together */
typedef struct Tail
{
	TailResume *resume;
	TailList   *lists;
	int			nlists;
	bool		complete;
	MemoryContext cx;
	MemoryContext scan;
	BlockNumber high_water;
	BlockNumber slab_lo;		/* the first block of the metadata slabs that end the file, high_water when none does */
	bool		slab_pins;		/* slabs end the file and their pages in use do not fit in the free pages of the slabs below */
	SiftTailSpan *span;
	TailItem   *item;
	SiftTailPart *part;			/* of each holder: what a move of the pieces of its stream needs */
	int			n;
	int			cap;
} Tail;

static inline void
sift_tail_sample(const Tail *t)
{
	if (t->resume)
	{
		Size		bytes = MemoryContextMemAllocated(t->cx, true);

		t->resume->peak = Max(bytes, t->resume->peak);
	}
}

extern bool sift_tail_relist(Relation rel, const SiftPartitionEntry *e, uint64 version);
extern bool sift_tail_rehome_manifest(Relation rel, BlockNumber lo, const Tail *t);
extern BlockNumber sift_tail_slab_run_start(Relation rel, BlockNumber high_water);
#define HEADER_ONLY		MaxBlockNumber	/* a cut that no piece of a stream reaches: the move gives the part a new header and extent list and nothing else */

typedef enum PiecesMove
{
	PIECES_MOVED,
	PIECES_NO_ROOM,				/* the free space below the cut is not in extents that take the pieces */
	PIECES_SKIPPED				/* the part is busy, gone or not one to move */
} PiecesMove;

extern PiecesMove sift_f2_tail_move_pieces(Relation rel, SiftTailKind kind, const TailItem *it, const SiftTailPart *part, BlockNumber cut, const SiftTailPick *whole);
extern uint64 sift_f2_reclaimable_blocks(Relation rel, const SiftColMetaPageData *meta, BlockNumber top);
extern bool sift_f2_tail_rehome_run(Relation rel, bool *lock_skipped);
extern Tail sift_tail_collect(Relation rel, const SiftColMetaPageData *meta, BlockNumber slab_lo, uint8 *key, TailResume *resume);

#endif
