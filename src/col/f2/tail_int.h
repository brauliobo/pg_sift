#ifndef SIFT_COL_F2_TAIL_INT_H
#define SIFT_COL_F2_TAIL_INT_H

#include "col/f2/meta.h"
#include "col/f2/op_host.h"
#include "col/f2/tail_plan.h"
#include "core/f2/manifest/manifest.h"

#define SIFT_TAIL_MOVE_HOLDERS	32
#define SIFT_TAIL_MOVE_BLOCKS	((UINT64_C(64) << 20) / BLCKSZ)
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

/* The primitives of a rehome run (flip3_f2_storage/tail_rehome_ffi.rs) */
typedef enum SiftRehomeOp
{
	SIFT_REHOME_STANDBY_BLOCKS_TAIL,
	SIFT_REHOME_STANDBY_STREAMS,
	SIFT_REHOME_VACUUM_READING,
	SIFT_REHOME_SCANNED_HERE,
	SIFT_REHOME_CHECK_INTERRUPTS,
	SIFT_REHOME_MARK_IO,
	SIFT_REHOME_ACCOUNT_IO,
	SIFT_REHOME_META,
	SIFT_REHOME_SAME_FILE,
	SIFT_REHOME_SLAB_START,
	SIFT_REHOME_CUT,
	SIFT_REHOME_READY,
	SIFT_REHOME_SLAB_ROOM,
	SIFT_REHOME_META_SHORT,
	SIFT_REHOME_META_USED,
	SIFT_REHOME_REUSABLE,
	SIFT_REHOME_NBLOCKS,
	SIFT_REHOME_SPACE,
	SIFT_REHOME_SUFFIX_MATURED,
	SIFT_REHOME_DRAIN_RECLAIM,
	SIFT_REHOME_RECLAIM_EXCLUSIVE,
	SIFT_REHOME_META_MOVE,
	SIFT_REHOME_LISTS,
	SIFT_REHOME_TAIL_SHRINK,
	SIFT_REHOME_OWNERS,
	SIFT_REHOME_COLLECT,
	SIFT_REHOME_MANIFEST,
	SIFT_REHOME_HOLDERS,
	SIFT_REHOME_OPEN_WINDOW,
	SIFT_REHOME_LOCK_YIELD,
	SIFT_REHOME_CLOSE_WINDOW,
	SIFT_REHOME_COUNTERS,
	SIFT_REHOME_RESET_WINDOW,
	SIFT_REHOME_RELIST,
	SIFT_REHOME_REPORT,
	SIFT_REHOME_GATE
} SiftRehomeOp;

typedef struct SiftF2rsMeta
{
	uint32		high_water;
	uint64		manifest_version;
	int			nscopes;
} SiftF2rsMeta;

typedef struct SiftF2rsSpace
{
	uint32		nblocks;
	uint64		reusable, quarantine, struct_pending, meta_free;
} SiftF2rsSpace;

typedef struct SiftF2rsCollected
{
	int			holders, lists, offset, scope;
	bool		checkpoint, incomplete, directory_done;
} SiftF2rsCollected;

typedef struct SiftF2rsLock
{
	bool		lock_skipped, standby_skipped;
} SiftF2rsLock;

typedef struct SiftF2rsCounters
{
	uint64		list_pages, page_writes, owner_writes, owner_peak;
} SiftF2rsCounters;

typedef struct SiftF2rsOwners
{
	uint64		cursor;
	int			moved;
	bool		done;
} SiftF2rsOwners;

extern SiftStatus sift_f2rs_tail_rehome_run(SiftOpHost host, SiftRehomeStats *stats, bool *lock_skipped, bool *done, SiftErrBuf *err);
extern SiftStatus sift_f2rs_tail_reclaimable(SiftOpHost host, uint32 high_water, uint32 top, uint64 *blocks, SiftErrBuf *err);
extern SiftStatus sift_f2rs_tail_rehome_settled(SiftOpHost host, bool *settled, SiftErrBuf *err);

/* How much of one partition list a locked window takes (sift_f2_wire::tail_pass::admit) */
typedef struct SiftF2rsTailList
{
	uint32		parts;
	int			listed;
	BlockNumber highest, tail, head_block;
	bool		head_packed;
	uint32		page_parts;
} SiftF2rsTailList;

typedef struct SiftF2rsTailWindow
{
	int			holders, pages;
	BlockNumber cut;
	int			offset, limit;
	bool		streamed;
} SiftF2rsTailWindow;

typedef struct SiftF2rsAdmission
{
	bool		admitted, sliced;
	int			take, skip, offset;
} SiftF2rsAdmission;

extern SiftF2rsAdmission sift_f2rs_tail_admit(const SiftF2rsTailList *list, const SiftF2rsTailWindow *window, int *left);
extern bool sift_f2rs_tail_packed_swap(const SiftF2rsTailList *list, BlockNumber cut);
extern bool sift_f2rs_tail_needs_checkpoint(const SiftF2rsTailList *list, int pages, BlockNumber cut);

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
