/*
 * col/f2/gbuf/gbuf.h - the part pin and the decoded granule of the shared Format 2.0 cache, for sift_col and sift_table alike (merged into col/f2/cache.h at integration).
 *
 * A pin holds a part opened once (header and granule directory, with the TID index, dictionaries and deletion vector read on demand) and no Buffer; a granule buffer is reference counted by the scan cursor and by
 * every slot that points into it, and is freed when the last reference goes.
 */
#ifndef SIFT_F2_GBUF_H
#define SIFT_F2_GBUF_H

#include "postgres.h"

#include "lib/ilist.h"
#include "storage/relfilelocator.h"
#include "utils/memutils.h"

#include "col/f2/del/delvec.h"
#include "col/f2/store/store.h"
#include "col/f2/part/format.h"
#include "col/f2/tid/hash.h"
#include "col/granule/granule.h"

typedef struct SiftF2PartPin
{
	RelFileLocator locator;
	uint64		part_gen;
	uint32		part_id;
	uint32		refcnt;
	bool		stale;			/* its relation was invalidated while it was held: dropped when the last holder lets go */
	bool		uncached;		/* not in the cache (forgotten while held, or the pin of a micro-slab a standby made): the last release deletes it */
	uint64		lru_tick;
	MemoryContext cx;
	MemoryContext dv_cx;
	MemoryContext dv_old;		/* the vectors a reload replaced while another holder may still read them: freed when the last holder lets go */
	struct PinEntry *entry;		/* its place in the cache of pins (f2_gbuf.c): a release finds it without a search */
	struct SiftGranIntervalIdx *gidx;	/* the granules by their addresses, made when a lookup first meets a part of many granules (f2_locate.c); lives in cx */
	dlist_node	xact_node;
	SubTransactionId subid;
	bool		on_xact_list;
	int			ext_holds;
	MemoryContextCallback gone;
	dlist_head	holds;			/* SiftF2PinSlot holders cleared if pin->cx goes before them */

	SiftPart   *part;
	SiftPartDesc desc;
	SiftGranuleDesc *gdir;
	SiftTidIndexEntry *tidx;
	SiftTidHashHdr tid_hash;
	struct SiftF2ColMap *col_map;	/* NULL when the part has the schema of the store */
	uint64		tid_min;
	uint64		tid_max;

	bool		dv_current;
	BlockNumber dv_blk;
	uint64		dv_gen;
	uint32		dv_len;			/* the bytes of the vector the pin decoded, delta tail included: a delta changes them and not dv_gen */
	SiftDv	   *dv;
	uint64	   *dv_cov_bits;	/* DV v2 dirty-granule bitmap cached in pin->cx (NULL if v1 or not yet read) */
	uint32		dv_cov_nwords;
	uint32		dv_cov_len;
	uint64		dv_cov_gen;
	BlockNumber dv_cov_blk;
	bool		dv_cov_valid;

	/* What a scan reads of the part before a granule (f2_part_pin_scan.c), read when first asked for */
	SiftVariantExcSummary *exc;
	int			nexc;
	bool		exc_read;
	void	   *exc_class;		/* Format 2.1 per-exc typed/blob classifier cache (col/f2/part/pin_scan.c) */
	const struct SiftRangeZone *range_zones;
	int			nrange_zones;
	bool		range_zones_read;
	SiftZone  **zones;			/* per leaf of the part, the zones of its granules; NULL: not read */
	struct SiftPointDir *point;	/* SEC_POINT: the header of the point directory, NULL when the part has none */
	bool		point_read;
	struct SiftTidDir *tdir;	/* the granule of every address of the part, made when a lookup finds the envelopes of no use (f2_tid_dir.c); lives in cx */
	bool		tdir_denied;	/* the budget had no room for it: the lookups use the envelopes */
	struct SiftRescanPart *rescan;	/* the granules an ordered scan decoded (scan/rescan_cache.c) */
	struct SiftDynPart *dyn;	/* SEC_DYN_JSONB: automatic Format 2.1 dynamic JSONB subcolumns; lives in cx */
	bool		dyn_read;
	struct SiftDaymask *daymask;	/* SEC_TIME_DAYMASK: per-granule day-presence bitset; lives in cx */
	bool		daymask_read;
} SiftF2PartPin;

typedef struct SiftF2PinSlot
{
	SiftF2PartPin *pin;
	SiftF2PartPin **slot;
	dlist_node	node;
} SiftF2PinSlot;

static inline void
sift_f2_pin_slot_attach(SiftF2PartPin *pin, SiftF2PinSlot *s, SiftF2PartPin **slot)
{
	if (slot != NULL)
		*slot = pin;
	s->pin = pin;
	s->slot = slot;
	if (pin == NULL)
		return;
	if (pin->holds.head.next == NULL)
		dlist_init(&pin->holds);
	dlist_push_tail(&pin->holds, &s->node);
}

static inline void
sift_f2_pin_slot_detach(SiftF2PinSlot *s)
{
	if (s->pin == NULL)
		return;
	dlist_delete(&s->node);
	if (s->slot != NULL)
		*s->slot = NULL;
	s->pin = NULL;
	s->slot = NULL;
}

typedef struct SiftF2GranuleBuf
{
	struct SiftLruHold *cache_hold;
	uint32		refcnt;
	MemoryContext cx;
	const SiftF2Store *store;
	SiftF2PartPin *pin;
	SiftF2PinSlot pin_slot;

	uint32		granule_id;
	uint16		nrows;
	uint16		ncols;

	char	   *rec;
	char	  **chunk_slices;	/* per-column chunk buffers [nchunks] in cx (NULL when monolithic or lazy) */
	uint32		nchunks;
	uint32		prefix_len;		/* bytes of the granule already read into rec */
	uint64		gran_base;		/* stream offset of granule record (SEC_GRANULES.off + gdesc.data_off) */
	SiftGranuleView view;
	SiftGranuleDesc gdesc;
	uint64	   *tids;
	SiftRowVer *vers;
	TransactionId single_xmin;
	CommandId	single_cmin;
	bool		is_single_xact;
	bool		is_all_frozen;
	bool		maint_io;		/* true for ANALYZE / maintenance scans: skip SHM block-cache insertion */

	uint16		point_reads;	/* the cells read alone from a granule of the point cache (sift_f2_gbuf_cell) */
	bool	   *col_decoded;
	int64	  **col_i;
	double	  **col_f;
	SiftStrCell **col_s;
	uint8	  **col_tag;
	bool	  **col_isnull;

	/* What the host lays over a column as it is decoded: for a table the column deltas its scan's snapshot sees on this granule; NULL for none (one branch in the decode) */
	void		(*patch) (struct SiftF2GranuleBuf *gb, int phys);
	const void *patch_arg;

	/* A granule of the point cache (sift_f2_gbuf_load_lazy): only the chunks asked for are read */
	SiftLazyGranule *lazy;		/* NULL: rec holds every chunk */
	bool		tids_sorted;	/* the addresses do not descend, set where they are read */
	uint16	   *tid_ht;			/* when they do: the rows by address, plus one (open addressing), made at the first lookup */
	uint32		tid_ht_mask;
	bool		cached;
	void	   *cache_entry;
	void		(*on_idle) (void *entry, bool idle);
	dlist_node	xact_node;
	SubTransactionId subid;
	bool		on_xact_list;
	int			ext_holds;
} SiftF2GranuleBuf;

/* What a TRUNCATE of a table made in the transaction leaves: the file stays and its generations start again. The pins and the address index of the file are dropped (the ones a lookup or a granule holds go when it is done) */
extern void sift_f2_gbuf_forget(Relation rel);

/* The part of the descriptor opened once (cached under sift.backend_cache_kb) and given back; the pin of a granule is held until it is released */
extern SiftF2PartPin *sift_f2_pin_open(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id);
extern void sift_f2_pin_mark_scan(SiftF2PartPin *pin);
/* VACUUM reads each part once: while this is set, pin_open does not keep the part in sift.backend_cache_kb */
extern void sift_f2_pin_cache_off(bool off);
extern bool sift_f2_pin_is_cached(Relation rel, const SiftF2Store *store, const SiftPartDesc *d);

/* The descriptor a holder opens the pin with: a pin other holders share keeps the newer deletion vector, as its entries are judged by each snapshot */
extern void sift_f2_pin_take_desc(SiftF2PartPin *pin, const SiftPartDesc *d);
extern const SiftDv *sift_f2_pin_dv(Relation rel, SiftF2PartPin *pin);
extern const SiftDvGran *sift_f2_pin_dv_granule(Relation rel, SiftF2PartPin *pin, uint32 g);
extern const SiftTidIndexEntry *sift_f2_pin_tidx(Relation rel, SiftF2PartPin *pin);

/* A pin of the part that no other statement finds and the cache never counts: it holds its memory in the transaction until its last release, for the caller that reads a part once (a VACUUM pass) */
extern SiftF2PartPin *sift_f2_pin_open_uncached(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id);
extern void sift_f2_pin_release(SiftF2PartPin *pin);

/*
 * A reference a scan, a fetch or a slot keeps across the calls of its executor node, a resource of the current owner (as the buffer pins of a heap scan
 * are): a (sub)transaction that aborts deletes the memory of its nodes without ending them, and its owner gives the reference back. hold takes over a
 * reference the caller has, hold_ref takes a new one (the owner has room for it before the count moves), unhold releases it, disown gives it back to the caller unreleased.
 */
extern SiftF2PartPin *sift_f2_pin_hold(SiftF2PartPin *pin);
extern SiftF2PartPin *sift_f2_pin_hold_ref(SiftF2PartPin *pin);
extern void sift_f2_pin_unhold(SiftF2PartPin *pin);
extern void sift_f2_pin_disown(SiftF2PartPin *pin);
extern SiftF2GranuleBuf *sift_f2_gbuf_hold(SiftF2GranuleBuf *gb);
extern SiftF2GranuleBuf *sift_f2_gbuf_hold_ref(SiftF2GranuleBuf *gb);
extern void sift_f2_gbuf_unhold(SiftF2GranuleBuf *gb);

/* The addresses of the rows of granule g of the pin's part, ascending as the granule keeps them, in out (at most SIFT_GRANULE_ROWS of them); reads the address chunk only, in the current memory context */
extern void sift_f2_pin_granule_tids(Relation rel, SiftF2PartPin *pin, uint32 g, uint64 *out);


extern SiftF2GranuleBuf *sift_f2_gbuf_load(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g);
extern SiftF2GranuleBuf *sift_f2_gbuf_load_cols(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, const bool *want);
/* Header + SEC_VERS only; caller loads individual chunks on demand with sift_f2_gbuf_ensure_chunks. */
extern SiftF2GranuleBuf *sift_f2_gbuf_open_sliced(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, MemoryContext parent);
/* Load any missing chunks into per-column slices in gb->cx; returns bytes read from storage. */
extern uint64 sift_f2_gbuf_ensure_chunks(Relation rel, SiftF2GranuleBuf *gb, const int *chunks, int nchunks);
/* Every chunk of a sliced gb read as maintenance I/O (an ANALYZE sample): gb */
extern SiftF2GranuleBuf *sift_f2_gbuf_load_maint(Relation rel, SiftF2GranuleBuf *gb);
struct SiftRowBuf;
extern SiftF2GranuleBuf *sift_f2_gbuf_single_row(Relation rel, const SiftPartitionEntry *e, BlockNumber l0_head, const struct SiftRowBuf *rb, int r);
extern SiftF2GranuleBuf *sift_f2_gbuf_ref(SiftF2GranuleBuf *gb);
extern void sift_f2_gbuf_unref(SiftF2GranuleBuf *gb);

static inline bool
sift_f2_gbuf_drop_ref(SiftF2GranuleBuf *gb)
{
	Assert(gb->refcnt > 0);
	if (--gb->refcnt == 1 && gb->on_idle != NULL)
		gb->on_idle(gb->cache_entry, true);
	return gb->refcnt == 0;
}
extern const uint64 *sift_f2_gbuf_tids(SiftF2GranuleBuf *gb);

/* The first row of the granule that has the address, or -1: a binary search when the granule's addresses ascend, else a table of the rows by address */
extern int	sift_f2_gbuf_row_of(SiftF2GranuleBuf *gb, uint64 tid);

/* The first row with the address after row `after` (-1: from the first), or -1: the rows of an address VACUUM gave to a later row are walked one by one */
extern int	sift_f2_gbuf_row_next(SiftF2GranuleBuf *gb, uint64 tid, int after);

/* Decode column phys of the granule, including any tags stored in its chunk. */
extern void sift_f2_gbuf_decode(SiftF2GranuleBuf *gb, int phys, SiftCellKind kind);

/*
 * The granule of the point cache: the header and the chunk table only, then _tid; the other chunks are read when a row asks for a column of them, so a lookup
 * of one row reads the blocks of the columns it returns, not those of the granule. parent holds the buffer (the cache's context, or one of the statement).
 */
extern SiftF2GranuleBuf *sift_f2_gbuf_load_lazy(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, MemoryContext parent);

/* A cell of a column of the granule: the value of its kind (i, f, or s), whether it is NULL, and for a column that may hold exceptions the tag of the row */
typedef struct SiftF2Cell
{
	bool		isnull;
	uint8		tag;
	int64		i;
	double		f;
	SiftStrCell s;
} SiftF2Cell;

/*
 * The cell of row of column phys, in the current memory context. A granule of the point cache (sift_f2_gbuf_load_lazy) that has not decoded the column gives it from the column's chunk alone, a
 * row at a time, until SIFT_F2_POINT_READS cells have been read this way, and decodes the column whole after that, as a granule that is not lazy does at once. True when it decoded the column whole.
 */
#define SIFT_F2_POINT_READS	64
extern bool sift_f2_gbuf_cell(Relation rel, SiftF2GranuleBuf *gb, int phys, SiftCellKind kind, uint16 row, SiftF2Cell *cell);

/* The bytes of the buffer and what it holds, for the budget of the cache */
extern Size sift_f2_gbuf_bytes(const SiftF2GranuleBuf *gb);

/* The row at an address, if it is in the manifest read now: its granule (a reference the caller gives back with sift_f2_gbuf_unref), the row in it and its partition */
typedef struct SiftF2Loc
{
	SiftPartitionEntry entry;
	SiftF2GranuleBuf *gb;
	uint16		row;
	uint64		captured_version;	/* only during the check of a protected candidate */
} SiftF2Loc;

typedef void (*SiftF2RowCheck) (Relation rel, uint64 tid, const SiftF2Loc *loc, void *arg);
struct SiftF2PackedTry;
extern bool sift_f2_locate_checked(Relation rel, SiftF2Store *store, uint64 tid, SiftF2RowCheck check, void *arg, SiftF2Loc *loc, uint64 *version);
extern bool sift_f2_locate_checked_packed(Relation rel, SiftF2Store *store, uint64 tid, SiftF2RowCheck check, void *arg, struct SiftF2PackedTry *packed, SiftF2Loc *loc, uint64 *version);

/* The row as the parts the manifest lists have it, without writing the stage or the slabs: a row they hold is not found */
extern bool sift_f2_locate_published(Relation rel, SiftF2Store *store, uint64 tid, SiftF2Loc *loc);

/*
 * A row that has the address (with live_only, one whose deletion the snapshot of xc does not see; xc NULL: one that is not dead), for the caller to take or leave: of the rows of one address the heap gave to rows in turn, the first that accept takes.
 * remap looks further, in the same manifest version, when no part holds the address; it may find a row it names without loading it (loc->gb NULL).
 */
typedef bool (*SiftF2RowAccept) (const SiftF2GranuleBuf *gb, const SiftPartitionEntry *entry, int row, void *arg);
struct SiftPlanSnapshot;
struct SiftF2KeyRange;
typedef bool (*SiftF2LocateRemap) (const struct SiftPlanSnapshot *view, const SiftStructRead *read, uint64 tid, SiftF2Loc *loc, void *arg);
struct SiftXidCache;
extern bool sift_f2_locate_published_if(Relation rel, SiftF2Store *store, uint64 tid, bool live_only, const struct SiftF2KeyRange *range, SiftF2RowAccept accept, SiftF2LocateRemap remap, void *arg, SiftF2Loc *loc);
extern bool sift_f2_locate_ordinal(Relation rel, SiftF2Store *store, const SiftPartitionEntry *entry, const SiftPartDesc *desc, uint32 granule, uint16 row, SiftF2Loc *loc);

/* The row of the address in a part of an index that the column delta chain has not moved on to another address; a table has no such rows, and finds the first (col/f2/col_delta/srv.c) */

/*
 * Calls cb for every granule that may hold an address of [tid_lo, tid_hi], with the partition of its part; cb returns true to stop. The parts are found by the envelope of the
 * addresses in their descriptors (SiftPartDesc.tid_min, tid_max): the ones that cannot hold an address are not opened, and a lookup of one address on parts that do not overlap
 * is O(log parts). Of an opened part the granules are told by the TID index of the part and its bloom.
 */
typedef bool (*SiftF2GranuleVisit) (SiftF2GranuleBuf *gb, const SiftPartitionEntry *entry, const SiftPartTailView *tail, void *arg);
extern void sift_f2_visit_granules(Relation rel, SiftF2Store *store, uint64 tid_lo, uint64 tid_hi, SiftF2GranuleVisit cb, void *arg);

typedef SiftF2GranuleBuf *(*SiftF2GranuleLoader) (Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g);
typedef struct SiftF2TidScan SiftF2TidScan;
extern SiftF2TidScan *sift_f2_tid_scan_open(Relation rel, SiftF2Store *store, MemoryContext cx);
extern const struct SiftPlanSnapshot *sift_f2_tid_scan_view(const SiftF2TidScan *scan);
extern void sift_f2_tid_scan_visit(const SiftF2TidScan *scan, uint64 tid_lo, uint64 tid_hi, SiftF2GranuleLoader load, SiftF2GranuleVisit cb, void *arg);

/* Look up a live address in parts, slabs and remaps of one view. Reset visit after the lookup. */
extern bool sift_f2_locate_read_in(MemoryContext visit, Relation rel, SiftF2Store *store, uint64 tid, struct SiftXidCache *live,
								   SiftF2LocateRemap remap, void *arg, SiftF2Loc *loc);

/* Where the row at an address lies in the parts as published, as a key whose high bits tell its part and whose low bits its granule (UINT64_MAX: in no part, a row of a slab): sorting addresses by it puts those of one granule together */
extern uint64 sift_f2_locate_order(Relation rel, SiftF2Store *store, uint64 tid);

/* The manifest as of now with the slabs written out as parts: valid until mcxt is reset */
struct SiftPlanSnapshot;
extern const struct SiftPlanSnapshot *sift_f2_view_matching(Relation rel, SiftF2Store *store, SiftPlanPartMatch match, void *arg, MemoryContext mcxt);
extern const struct SiftPlanSnapshot *sift_f2_view(Relation rel, SiftF2Store *store, MemoryContext mcxt);

#endif							/* SIFT_F2_GBUF_H */
