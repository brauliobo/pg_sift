#ifndef SIFT_F2_GBUF_H
#define SIFT_F2_GBUF_H
#include "postgres.h"
#include "lib/ilist.h"
#include "storage/relfilelocator.h"
#include "utils/memutils.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/store/store.h"
#include "col/f2/part/format.h"
#include "col/f2/tid/hash.h"
#include "col/granule/granule.h"
#include "nodes/pg_list.h"
#include "utils/hsearch.h"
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
	void		(*patch) (struct SiftF2GranuleBuf *gb, int phys);
	const void *patch_arg;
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
extern SiftF2PartPin *sift_f2_pin_open(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id);
extern const SiftDv *sift_f2_pin_dv(Relation rel, SiftF2PartPin *pin);
extern const SiftDvGran *sift_f2_pin_dv_granule(Relation rel, SiftF2PartPin *pin, uint32 g);
extern const SiftTidIndexEntry *sift_f2_pin_tidx(Relation rel, SiftF2PartPin *pin);
extern void sift_f2_pin_release(SiftF2PartPin *pin);
extern SiftF2PartPin *sift_f2_pin_hold(SiftF2PartPin *pin);
extern void sift_f2_pin_unhold(SiftF2PartPin *pin);
extern SiftF2GranuleBuf *sift_f2_gbuf_hold(SiftF2GranuleBuf *gb);
extern SiftF2GranuleBuf *sift_f2_gbuf_hold_ref(SiftF2GranuleBuf *gb);
extern void sift_f2_gbuf_unhold(SiftF2GranuleBuf *gb);
extern SiftF2GranuleBuf *sift_f2_gbuf_load(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g);
extern SiftF2GranuleBuf *sift_f2_gbuf_open_sliced(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, MemoryContext parent);
/*
 * The granule of the point cache: the header and the chunk table only, then _tid; the other chunks are read when a row asks for a column of them, so a lookup
 * of one row reads the blocks of the columns it returns, not those of the granule. parent holds the buffer (the cache's context, or one of the statement).
 */
extern SiftF2GranuleBuf *sift_f2_gbuf_load_lazy(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, MemoryContext parent);
typedef struct SiftF2Loc
{
	SiftPartitionEntry entry;
	SiftF2GranuleBuf *gb;
	uint16		row;
	uint64		captured_version;	/* only during the check of a protected candidate */
} SiftF2Loc;
typedef void (*SiftF2RowCheck) (Relation rel, uint64 tid, const SiftF2Loc *loc, void *arg);
typedef bool (*SiftF2RowAccept) (const SiftF2GranuleBuf *gb, const SiftPartitionEntry *entry, int row, void *arg);
struct SiftPlanSnapshot;
typedef bool (*SiftF2LocateRemap) (const struct SiftPlanSnapshot *view, const SiftStructRead *read, uint64 tid, SiftF2Loc *loc, void *arg);
typedef bool (*SiftF2GranuleVisit) (SiftF2GranuleBuf *gb, const SiftPartitionEntry *entry, const SiftPartTailView *tail, void *arg);
typedef SiftF2GranuleBuf *(*SiftF2GranuleLoader) (Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g);
struct SiftPlanSnapshot;
extern void f2_gbuf_register_invalidation(void);
extern void sift_f2_pin_uncache(SiftF2PartPin *pin);
#endif	/* SIFT_F2_GBUF_H */
