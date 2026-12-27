#ifndef SIFT_COL_F2_JOURNAL_H
#define SIFT_COL_F2_JOURNAL_H

#include "postgres.h"
#include "access/htup.h"
#include "utils/rel.h"
#include "col/am/ffi.h"
#include "core/page.h"
#include "col/f2/meta.h"
#include "host_pg/ffi_pg.h"
#include "col/f2/portable.h"
#include "core/f2/manifest/manifest.h"

#define SIFT_KJ_SLOTS		16

#define SIFT_KJ_SPEC_ENC_TAG			UINT64CONST(1)

static inline uint64
sift_kj_make_spec(AttrNumber lk_attr, AttrNumber key0, AttrNumber key1)
{
	return (SIFT_KJ_SPEC_ENC_TAG << 48) |
		((uint64) (uint16) lk_attr << 32) |
		((uint64) (uint16) key0 << 16) |
		(uint64) (uint16) key1;
}

typedef struct SiftJournalDirty
{
	bool		ok;
	bool		unchanged;
	bool		has_unkeyed_add;
	bool		map_exact;
	SiftConnKeys keys;
	SiftConnKeys map_hashes;
} SiftJournalDirty;

typedef struct SiftKeyJrnlHeader
{
	uint32		magic;
	uint16		version;
	uint16		nslots;
	uint32		crc32c;
	uint32		flags;
	TransactionId trim;			/* the records of the transactions from this id on are complete */
	uint32		witness[2];		/* the identities of the triggers (core/track_hear.h) the journal was made under */
	TransactionId baseline_xid;
	uint64		lineage;
	BlockNumber slot_blk[SIFT_KJ_SLOTS];
} SiftKeyJrnlHeader;

typedef struct SiftKeyJrnlRec
{
	int64		key;
	TransactionId xid;
	uint32		kind;
} SiftKeyJrnlRec;

typedef struct SiftKeyJrnlEdit
{
	TransactionId xid;
	uint16		flags;
	uint8		operation;
	uint8		domain;
	uint64		spec;
	int64		before_key;
	int64		after_key;
} SiftKeyJrnlEdit;

typedef struct SiftKeyJrnlPage
{
	uint32		magic;
	uint16		version;
	uint16		nrec;
	uint32		crc32c;
	TransactionId trim;			/* the records of the transactions before it were dropped from this page */
	uint64		lineage;
	SiftKeyJrnlRec rec[FLEXIBLE_ARRAY_MEMBER];
} SiftKeyJrnlPage;

typedef struct SiftKeyJrnlSummary
{
	TransactionId min_xid;
	TransactionId max_xid;
	uint64		attrs;
} SiftKeyJrnlSummary;

StaticAssertDecl(sizeof(SiftKeyJrnlSummary) == sizeof(SiftKeyJrnlRec), "one journal record reserves the slot summary");
StaticAssertDecl(sizeof(SiftKeyJrnlEdit) == 32, "a KJRN v2 LookupEdit record is 32 bytes");

static inline uint64
sift_journal_attr(AttrNumber att)
{
	return att > 0 && att <= 64 ? UINT64_C(1) << (att - 1) : UINT64_MAX;
}

extern bool sift_f2_journal_unaffected(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint64 attrs);

StaticAssertDecl(offsetof(SiftKeyJrnlPage, crc32c) == 8, "the checksum of a page sits where sift_page_seal puts it");
StaticAssertDecl(offsetof(SiftKeyJrnlHeader, crc32c) == 8, "the checksum of a page sits where sift_page_seal puts it");
StaticAssertDecl(sizeof(SiftKeyJrnlRec) == 16, "a journal record is 16 bytes");

extern const SiftColJournalOps sift_f2_journal_ops;

/* Is the journal of the index kept (the lineage is read once for each relcache entry) */
extern bool sift_f2_journal_on(Relation index);

/* Whether the index has the journal its table's triggers feed: a connection to it needs no lock of the table */
extern bool sift_f2_journal_ready(Relation heap, Relation index);
/* ... made for a connection when it is not ready: the caller locked the table in ShareLock before the index (col/f2/connect.c) */
extern void sift_f2_journal_enable(Relation heap, Relation index, AttrNumber referenced_key);

/* The writes of the transaction: old is a version of a row of the table that a statement ended, att the column of the table that is the key of the index (sift_f2_journal_key); a row was inserted. Held until sift_f2_journal_flush */
extern Oid sift_f2_journal_key(Relation heap, Relation index, AttrNumber *key);
extern void sift_f2_journal_added(Relation index, Relation heap, const Datum *values, const bool *isnull, ItemPointer heap_tid);
extern SiftConnWhy sift_f2_journal_take(Relation heap, Relation index, Snapshot snap, bool latest, SiftConnStamp *stamp);
extern SiftConnWhy sift_f2_journal_dirty(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint64 attrs,
										 uint32 spec_sig, uint64 spec64, SiftJournalDirty *out);

/* sift.check: the header and every record page are what they should be */
extern void sift_f2_journal_check(Relation index);

#define SIFT_TAIL_MOVE_BLOCKS	((UINT64_C(64) << 20) / BLCKSZ)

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

extern BlockNumber sift_tail_slab_run_start(Relation rel, BlockNumber high_water);

extern Tail sift_tail_collect(Relation rel, const SiftColMetaPageData *meta, BlockNumber slab_lo, uint8 *key, TailResume *resume);

#ifdef SIFT_TESTING

#include "access/genam.h"
#include "access/relation.h"
#include "access/transam.h"
#include "access/xact.h"
#include "fmgr.h"
#include "funcapi.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/tuplestore.h"

#include "col/f2/meta.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/f2.h"
#include "col/pg.h"
#include "col/f2/l0/ffi.h"
#include "col/f2/part/ffi.h"
#include "col/f2/preagg/ffi.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/f2/fsm/fsm.h"
#include "core/quarantine/ffi.h"
#include "core/page_io.h"

#define F2_NCOLS 4

extern Relation f2t_open_index(FunctionCallInfo fcinfo, int lockmode);
extern Relation f2t_open_col_index(FunctionCallInfo fcinfo, int lockmode);
extern Datum f2t_record_result(FunctionCallInfo fcinfo, Datum *values, bool *nulls);
extern ReturnSetInfo *f2t_srf_begin(FunctionCallInfo fcinfo);
extern void f2t_srf_put(ReturnSetInfo *rsi, Datum *values, bool *nulls);
extern SiftPartDesc *f2t_find_parts(Relation rel, FunctionCallInfo fcinfo, int idarg, int loarg, int *n, SiftPartitionEntry *entry);
extern SiftPartDesc *f2t_find_gen(SiftPartDesc *parts, int n, uint64 gen);
extern uint64 f2t_tid(int64 base, int i);
extern SiftPartSpec f2t_spec(bool preagg);
extern void f2t_key(int64 v, uint8 *out);
extern void f2t_check_compact_locks(Relation rel, uint64 part_id);
extern const uint8 *f2t_arg_bound(FunctionCallInfo fcinfo, int n, uint8 *buf);
extern uint64 *f2t_arg_gens(FunctionCallInfo fcinfo, int argno, int *ng);

static inline void
f2t_require_nonnull(FunctionCallInfo fcinfo, int argno, const char *what)
{
	if (PG_ARGISNULL(argno))
		ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED), errmsg("sift: %s must not be null", what)));
}

static inline uint64 *
f2t_compact_gens(Relation rel, FunctionCallInfo fcinfo, int *ng)
{
	if (sift_col_is_index(rel) && sift_col_format_major(rel) != SIFT_FORMAT2_MAJOR)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift_col index \"%s\" is not in format major 2", RelationGetRelationName(rel)),
						errhint("Run REINDEX INDEX to rebuild it in format major 2.")));
	f2t_require_nonnull(fcinfo, 1, "part_id");
	return f2t_arg_gens(fcinfo, 3, ng);
}

#endif							/* SIFT_TESTING */

#endif	/* SIFT_COL_F2_JOURNAL_H */
