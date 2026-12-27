#ifndef SIFT_COL_F2_PART_FFI_H
#define SIFT_COL_F2_PART_FFI_H
extern void (*const sift_vtbl_f2_agg_leaf[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root[])(void);
#include "core/store/ops.h"
typedef struct SiftParPartRef SiftParPartRef;
#include "postgres.h"
#include "access/transam.h"
#include "access/tupdesc.h"
#include "storage/relfilelocator.h"
#include "utils/relcache.h"
#include "utils/snapshot.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/v2.h"
#include "core/f2/meta.h"
#include "core/f2/meta.h"
#include "agg/ext.h"
#include "core/store/ops.h"
#include "catalog/pg_type.h"
#include "col/hll.h"
#include "col/pg.h"
#define SIFT_F2_WIDE_THRESHOLD		4096
#define SIFT_F2_TAG_WIDE_RAW		0xFD
typedef enum SiftF2HostKind
{
	SIFT_F2_HOST_INDEX = 0,
	SIFT_F2_HOST_TABLE = 1
} SiftF2HostKind;
struct SiftF2Store;
struct SiftF2ColMap;
struct SiftExtVec;
struct SiftColSchema;
struct SiftColShred;
struct SiftScopeDecl;
struct SiftConnDecl;
struct SiftCompressPolicy;
struct SiftSkipPolicy;
struct SiftSketchPolicy;
typedef struct SiftF2HostOps
{
	SiftF2HostKind host_kind;
	SiftAmKind	am_kind;
	uint64		base_compat_flags;
	bool		hot_tier;		/* partitions rows into hot/cold tiers along time_unit[0] */
	struct SiftF2ColMap *(*build_col_map) (const struct SiftF2Store *store, Relation rel, const SiftPart *part, MemoryContext cx);
	void		(*reclaim_dead_blobs) (Relation rel, const struct SiftF2Store *store, const SiftGranuleView *v, const uint64 *dropped_mask, struct SiftExtVec *release);
	void		(*release_wide_ref) (Relation rel, const char *ref_bytes, uint32 ref_len, struct SiftExtVec *release);
	void		(*on_vacuum_dead_tids) (void *vac_ctx, const uint64 *tids, uint32 ntids);
	uint16		(*filter_granule_vis) (void *vis_ctx, const SiftTidIndexEntry *tidx, const uint64 *tids, uint16 nrows, uint64 *sel_mask);
	bool		(*needs_heap_vet) (const struct SiftF2Store *store, const SiftColMetaPageData *meta);
	Datum		(*read_wide_blob) (Relation rel, const char *ref_bytes, uint32 ref_len, Oid typid, int16 typlen, MemoryContext dst_cx);
	void		(*spill_wide_blobs) (Relation rel, SiftRowBuf *rb);
	void		(*on_stage_written) (Relation rel);
	void		(*load_options) (Relation rel, struct SiftF2Store *store, MemoryContext cx);
	const struct SiftColRemap *(*build_col_remap) (const struct SiftF2Store *store, Relation rel, const SiftPart *part, MemoryContext cx);
	void		(*reset_shred_keys) (Relation rel, const struct SiftF2Store *store);
	int			(*key_leaf) (const struct SiftF2Store *store, int attno, const char *key, int len);
} SiftF2HostOps;
typedef struct SiftF2StoreOpts
{
	char	   *key_order;		/* "" or "auto", "off", or "c1, c2 DESC, ..." */
	char	   *paths;
	char	   *compression;
	char	   *scope;
	char	   *connect;
	char	   *preagg;
	char	   *sketches;
	char	   *skip_index;
	char	   *time_slice;
	int			compact_l0_threshold;
	double		dead_scale_factor;
	int			dead_rewrite_pct;	/* 0: sift.dead_rewrite_pct */
	bool		auto_maint;
	bool		vacuum_truncate;
	bool		track_changes;
} SiftF2StoreOpts;
typedef struct SiftF2Store
{
	Oid			relid;
	RelFileLocator locator;
	const SiftF2HostOps *host;
	MemoryContext cx;
	MemoryContext row_cx;
	SiftF2StoreOpts opts;
	struct SiftColSchema *schema;
	struct SiftColShred *shred;
	struct SiftColShredAdapter *paths;	/* a table: the shredder of the declared paths of its jsonb columns, whose leaves follow the leaf of their column; NULL: none declared */
	int		   *path_first;		/* [natts + 1] the first leaf the shredder fills for attribute a, -1: none */
	struct SiftColDef *path_def;	/* [ncols] the definition of a leaf of a declared path, zeroed for the others; NULL: none declared */
	uint32		schema_hash;
	int			ncols;
	int			natts;
	int		   *att_first;		/* [natts + 1]: first leaf of attribute a (1-based), -1 when dropped */
	int16	   *leaf_attno;		/* [ncols] */
	SiftCellKind *kinds;
	uint8	   *hints;
	uint8	   *scales;
	int16	   *parent;
	bool	   *key_leaf;
	const char **key_name;
	uint16	   *key_len;
	int16	   *key_attno;
	bool		has_keys;
	bool		has_groups;
	bool		has_jsonb;
	bool		headerless;		/* sift_table (SIFT_COMPAT_NATIVE_STRINGS): text, varchar, char(n), bytea and name keep their bytes bare and a uuid its 16 bytes, as a sift_col index does */
	uint16		key_cols[SIFT_KEY_ORDER_MAX];
	int			nkey;
	int64		time_unit[SIFT_MANIFEST_TIME_COLS];
	SiftEpochKind epoch_kind;
	uint32		epoch_mult;
	int			nscopes;
	struct SiftScopeDecl *scopes;
	int			nconns;
	struct SiftConnDecl *conns;
	struct SiftF2Packer *packers;	/* a table: how each attribute with a leaf becomes a cell, made with the first row packed (f2_store.c); NULL before */
	int			npackers;
	struct SiftCompressPolicy *comp_policy;
	struct SiftSkipPolicy *skip_policy;
	struct SiftSketchPolicy *sketch_policy;
	Oid		   *opfamily;		/* [natts + 1]: the default btree operator family of each attribute and its equality operator, InvalidOid for an attribute without a leaf or an order; NULL on an index store */
	Oid		   *eq_opno;
	SiftPartSpec spec;
	void	   *host_data;		/* sift_col: SiftColRel; sift_table: SiftTblF2Extra */
} SiftF2Store;
#define sift_f2_store_open ((SiftF2Store *(*)(Relation rel)) sift_vtbl_f2_storage_host_pg[170])
extern SiftF2Store *sift_f2_store_from_oid(Oid relid);
extern SiftCompactCut sift_f2_store_cut(const SiftF2Store *s);
extern void sift_f2_rel_invalidate(Oid relid);
extern bool sift_f2_leaf_is_path(const SiftF2Store *s, int leaf);
extern bool *sift_f2_path_key_leaves(const SiftF2Store *s);
extern SiftCellKind sift_f2_kind_of_attribute(Form_pg_attribute att);
static inline bool
sift_f2_attr_is_virtual(Form_pg_attribute att)
{
#ifdef ATTRIBUTE_GENERATED_VIRTUAL
	return att->attgenerated == ATTRIBUTE_GENERATED_VIRTUAL;
#else
	(void) att;
	return false;
#endif
}
static inline int16
sift_f2_delta_attnum(const SiftF2Store *store, int leaf)
{
	return store->host->host_kind == SIFT_F2_HOST_TABLE ? store->leaf_attno[leaf] : (int16) (leaf + 1);
}
static inline bool
sift_f2_attr_has_leaf(Form_pg_attribute att)
{
	return !att->attisdropped && !sift_f2_attr_is_virtual(att);
}
extern void sift_f2_cell_of_datum(const SiftF2Store *store, Form_pg_attribute att, Datum d, MemoryContext row_cx, bool spill, SiftCell *c);
extern Datum sift_f2_bare_datum(Form_pg_attribute att, const char *bytes, uint32 len, MemoryContext cx);
extern Datum sift_f2_bare_datum_of(Oid typid, const char *bytes, uint32 len, MemoryContext cx);
typedef void (*SiftF2Invalidator) (uint32 hashvalue);
extern void sift_f2_invalidator_register(SiftF2Invalidator fn);
extern uint32 sift_f2_rel_hash(Relation rel);
extern void sift_f2_invalidate_now(Relation rel);
extern bool sift_f2_inval_hits(uint32 relhash, uint32 hashvalue);
extern const int16 *sift_f2_store_part_phys(const SiftF2Store *store, const struct SiftF2ColMap *map, MemoryContext cx);
extern PGDLLIMPORT const SiftF2HostOps sift_col_host_ops;
extern PGDLLIMPORT const SiftF2HostOps sift_tbl_host_ops;
extern const SiftStoreOps sift_f2_store_ops;
extern const SiftOrderOps sift_f2_order_ops;
extern const SiftPreaggOps sift_f2_preagg_ops;
extern const SiftScopeOps sift_f2_scope_ops;
extern const SiftHybridOps sift_f2_hybrid_ops;
extern const SiftGpuOps sift_f2_gpu_ops;
extern const SiftZoneOps sift_f2_zone_ops;
extern const SiftDictOps sift_f2_dict_ops;
extern const SiftStoreParOps sift_f2_par_ops;
extern const SiftJsonbOps sift_f2_jsonb_ops;
extern bool sift_f2_ops_sorted_by(Oid relid, bool is_table, const int *atts, int n);
extern bool sift_f2_ops_leaf_holds(Oid relid, bool is_table, int att, int cls);
extern bool sift_f2_jsonb_paths_plan_cheap(Relation rel, bool is_table);
extern bool sift_f2_jsonb_paths_exact(Relation rel, bool is_table, const Bitmapset *paths);
extern bool sift_f2_jsonb_recordset_exact(Relation rel, bool is_table, int group_leaf, const Bitmapset *paths);
extern bool sift_f2_jsonb_float8_paths_bounded(Relation rel, bool is_table, const Bitmapset *paths, double limit);
extern int	sift_f2_jsonb_member_leaf(Oid relid, int att, const List *path);
extern bool sift_f2_jsonb_path_declared(Oid relid, bool is_table, int att, const List *path);
struct SiftCompressPolicy;
struct SiftScopeDecl;
struct SiftSketchPolicy;
struct SiftSkipPolicy;
struct SiftColShred;
extern bool sift_f2_attr_num64(Form_pg_attribute att, uint8 *scale);
extern void sift_f2_num64_cell(Datum d, uint8 scale, MemoryContext row_cx, SiftCell *c);
extern Datum sift_f2_num64_datum(int64 key, uint8 scale);
extern Datum sift_f2_num64_exception_datum(const char *payload, uint32 len, MemoryContext cx);
static inline bool
sift_f2_type_bare_bytes(Oid typid)
{
	return typid == TEXTOID || typid == VARCHAROID || typid == BPCHAROID || typid == BYTEAOID || typid == NAMEOID;
}
static inline bool
sift_f2_attr_bare_bytes(Form_pg_attribute att)
{
	return sift_f2_type_bare_bytes(att->atttypid);
}
extern int	sift_f2_store_attr_leaves(const SiftF2Store *store, int att);
#include "lib/stringinfo.h"
#include "port/pg_bitutils.h"
#include "utils/rel.h"
#include "col/ffi.h"
#include "col/granule/granule.h"
#include "core/cpu.h"
typedef struct SiftTidHashHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		log2_buckets;
	uint32		nrows;
} SiftTidHashHdr;
StaticAssertDecl(sizeof(SiftTidHashHdr) == 16, "the address hash header is 16 bytes");
StaticAssertDecl(offsetof(SiftTidHashHdr, log2_buckets) == 8, "log2_buckets is at byte 8");
typedef struct SiftTidHashSlotV2
{
	uint32		row_idx;		/* the row of the part, from 0 */
	uint16		fp16;			/* the low 16 bits of the hash of the address */
	uint16		granule_id;
} SiftTidHashSlotV2;
StaticAssertDecl(sizeof(SiftTidHashSlotV2) == 8, "an address hash entry is 8 bytes");
StaticAssertDecl(offsetof(SiftTidHashSlotV2, fp16) == 4, "fp16 is at byte 4");
StaticAssertDecl(offsetof(SiftTidHashSlotV2, granule_id) == 6, "granule_id is at byte 6");
typedef struct SiftTidHashSlotV3
{
	uint32		row_idx;		/* the row of the part, from 0 */
	uint32		granule_id;
	uint16		fp16;			/* the low 16 bits of the hash of the address */
	uint16		pad;
} SiftTidHashSlotV3;
StaticAssertDecl(sizeof(SiftTidHashSlotV3) == 12, "a v3 address hash entry is 12 bytes");
StaticAssertDecl(offsetof(SiftTidHashSlotV3, granule_id) == 4, "granule_id is at byte 4");
StaticAssertDecl(offsetof(SiftTidHashSlotV3, fp16) == 8, "fp16 is at byte 8");
typedef struct SiftTidHashHit SiftTidHashHit;
extern char *sift_tid_hash_build(const SiftRows *rows, uint16 level, const int *gstart, int ng, bool rpack, uint64 *len);
typedef struct SiftTidHashBuild SiftTidHashBuild;
extern void sift_tid_hash_build_begin(SiftTidHashBuild *b, uint64 nrows, uint32 ng, uint64 *len);
extern void sift_tid_hash_build_add(SiftTidHashBuild *b, const uint64 *tids, uint32 n);
extern char *sift_tid_hash_build_end(SiftTidHashBuild *b, const SiftGranuleDesc *dir, uint32 ng);
#include "lib/ilist.h"
#include "utils/memutils.h"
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
#define sift_f2_pin_open ((SiftF2PartPin *(*)(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id)) sift_vtbl_f2_storage_host_pg[146])
extern const SiftDv *sift_f2_pin_dv(Relation rel, SiftF2PartPin *pin);
extern const SiftDvGran *sift_f2_pin_dv_granule(Relation rel, SiftF2PartPin *pin, uint32 g);
#define sift_f2_pin_tidx ((const SiftTidIndexEntry *(*)(Relation rel, SiftF2PartPin *pin)) sift_vtbl_f2_storage_host_pg[147])
extern void sift_f2_pin_release(SiftF2PartPin *pin);
#define sift_f2_pin_hold ((SiftF2PartPin *(*)(SiftF2PartPin *pin)) sift_vtbl_f2_storage_host_pg[145])
#define sift_f2_pin_unhold ((void (*)(SiftF2PartPin *pin)) sift_vtbl_f2_storage_host_pg[148])
#define sift_f2_gbuf_hold ((SiftF2GranuleBuf * (*)(SiftF2GranuleBuf *gb)) sift_vtbl_f2_storage_host_pg[113])
extern SiftF2GranuleBuf *sift_f2_gbuf_hold_ref(SiftF2GranuleBuf *gb);
#define sift_f2_gbuf_unhold ((void (*)(SiftF2GranuleBuf *gb)) sift_vtbl_f2_storage_host_pg[118])
#define sift_f2_gbuf_load ((SiftF2GranuleBuf *(*)(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g)) sift_vtbl_f2_storage_host_pg[115])
extern SiftF2GranuleBuf *sift_f2_gbuf_open_sliced(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, MemoryContext parent);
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
#include "core/host.h"
#include "core/f2/ffi.h"
#include "core/runtime.h"
typedef struct SiftAggTotalsHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncols;
	uint32		ngranules;
	uint32		flags;
} SiftAggTotalsHdr;
StaticAssertDecl(sizeof(SiftAggTotalsHdr) == 16, "SiftAggTotalsHdr must be 16 bytes");
typedef struct SiftAggTotalsCol
{
	uint16		leaf;
	uint8		kind;
	uint8		flags;
	int32		scale;
	uint64		sums_off;
	uint64		nn;
	uint64		sum_lo;
	int64		sum_hi;
	int64		min;
	int64		max;
	uint32		sums_crc;
	uint32		reserved;
} SiftAggTotalsCol;
StaticAssertDecl(sizeof(SiftAggTotalsCol) == 64, "SiftAggTotalsCol must be 64 bytes");
typedef struct SiftGranSum
{
	uint64		lo;
	int64		hi;
} SiftGranSum;
StaticAssertDecl(sizeof(SiftGranSum) == 16, "SiftGranSum must be 16 bytes");
typedef struct SiftAggTotalsBuilder SiftAggTotalsBuilder;
extern SiftAggTotalsBuilder *sift_part_agg_totals_begin(int nc, const SiftColIn *cols, uint32 ng_hint);
extern void sift_part_agg_totals_add_granule(SiftAggTotalsBuilder *b, uint32 g, int cnt, int nc, const SiftColIn *gcols);
extern void *sift_part_agg_totals_finish(SiftAggTotalsBuilder *b, uint32 ngranules, uint64 *len_out);
#define sift_f2_scan_pin ((SiftF2PartPin * (*)(Relation rel, const SiftPartDesc *d, uint32 part_id)) sift_vtbl_f2_storage_storage_root[24])
#define sift_f2_pin_exc ((const SiftVariantExcSummary * (*)(Relation rel, SiftF2PartPin *pin, int *nexc)) sift_vtbl_f2_storage_storage_root[20])
#define sift_f2_exc_has ((bool (*)(const SiftVariantExcSummary *ex, int nex, uint32 g, int col)) sift_vtbl_f2_storage_host_pg[111])
#define sift_f2_pin_range_zone ((const struct SiftRangeZone * (*)(Relation rel, SiftF2PartPin *pin, uint32 g, int col, Oid type)) sift_vtbl_f2_storage_storage_root[22])
#define sift_f2_pin_zones ((const SiftZone * (*)(Relation rel, SiftF2PartPin *pin, int leaf)) sift_vtbl_f2_storage_storage_root[23])
struct SiftPointDir;
extern const struct SiftPointDir *sift_f2_pin_point(Relation rel, SiftF2PartPin *pin);
struct SiftDynPart;
struct SiftDaymask;
extern const struct SiftDaymask *sift_f2_pin_daymask(Relation rel, SiftF2PartPin *pin);
typedef struct SiftGranuleStateHeader
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		count;
	uint32		col_count;
} SiftGranuleStateHeader;
typedef struct SiftGranuleColDigest
{
	int16		attnum;
	uint16		reserved[3];
	uint64		hash_lo;
	uint64		hash_hi;
} SiftGranuleColDigest;
typedef struct SiftGranuleState
{
	uint32		slot;
	uint32		flags;
	uint64		dv_gen;
	uint64		delta_cut;
	uint64		hash_lo;
	uint64		hash_hi;
	uint32		ndead;
	uint32		dv_slice;
	uint32		col_off;
	uint32		col_count;
} SiftGranuleState;
typedef struct SiftGranuleStateSec
{
	SiftGranuleStateHeader hdr;
	SiftGranuleState entries[FLEXIBLE_ARRAY_MEMBER];
} SiftGranuleStateSec;
StaticAssertDecl(sizeof(SiftGranuleStateHeader) == 16, "SiftGranuleStateHeader must be 16 bytes");
StaticAssertDecl(sizeof(SiftGranuleColDigest) == 24, "SiftGranuleColDigest must be 24 bytes");
StaticAssertDecl(sizeof(SiftGranuleState) == 56, "SiftGranuleState must be 56 bytes");
StaticAssertDecl(offsetof(SiftGranuleStateSec, entries) == 16, "SiftGranuleStateSec entries must follow 16-byte header");
typedef enum SiftVisClass
{
	SIFT_VIS_PART_CLEAN = 1,	/* every row visible, none dead: O(1) */
	SIFT_VIS_PART_SETTLED_DV,	/* every row visible, the vector's rows dead outright */
	SIFT_VIS_GRANULE_SETTLED,	/* the same, judged for one granule */
	SIFT_VIS_PER_ROW			/* the inserters and deleters are asked one row at a time */
} SiftVisClass;
#define sift_vis_snap_xmin ((FullTransactionId (*)(Snapshot snap)) sift_vtbl_f2_storage_host_pg[432])
extern SiftVisClass sift_vis_part_class(const SiftPartDesc *d, bool has_pend_del, FullTransactionId snap_xmin);
extern SiftVisClass sift_vis_granule_class(const SiftPartDesc *d, const SiftGranuleDesc *g, FullTransactionId dv_xid_max, bool pend_hit, FullTransactionId snap_xmin);
#define sift_vis_part_inserts_settled ((bool (*)(const SiftPartDesc *d, FullTransactionId snap_xmin)) sift_vtbl_f2_storage_host_pg[431])
#define sift_vis_inserted ((bool (*)(uint32 xmin, uint32 cmin, Snapshot snap)) sift_vtbl_f2_storage_host_pg[429])
#define sift_vis_deleted ((bool (*)(TransactionId xmax, CommandId cmax, Snapshot snap)) sift_vtbl_f2_storage_host_pg[426])
#define sift_vis_inserted_cached ((bool (*)(SiftXidCache *c, uint32 xmin, uint32 cmin)) sift_vtbl_f2_storage_host_pg[430])
#define sift_vis_deleted_cached ((bool (*)(SiftXidCache *c, TransactionId xmax, CommandId cmax)) sift_vtbl_f2_storage_host_pg[427])
extern bool sift_part_inserts_visible(Relation rel, const SiftPart *part, Snapshot snap);
#define sift_part_try_seal ((bool (*)(Relation rel, uint32 part_id, SiftPartDesc *d, SiftXidHorizonCache *hc)) sift_vtbl_f2_storage_storage_root[28])
#define SIFT_PART_IDX_MIN_PARTS	16
typedef struct SiftPartGenIndex
{
	const SiftPartDesc *parts;
	int			nparts;
	uint32	   *slots;			/* the place in parts plus one, 0: empty; NULL for at most SIFT_PART_IDX_MIN_PARTS parts, which are walked */
	uint32		mask;
} SiftPartGenIndex;
static inline void
sift_part_gen_idx_init(SiftPartGenIndex *ix, const SiftPartDesc *parts, int nparts)
{
	*ix = (SiftPartGenIndex) {.parts = parts,.nparts = nparts};
	if (nparts <= SIFT_PART_IDX_MIN_PARTS)
		return;
	ix->mask = pg_nextpower2_32(2 * (uint32) nparts) - 1;
	ix->slots = palloc0((ix->mask + 1) * sizeof(uint32));
	for (int i = 0; i < nparts; i++)
	{
		uint32		h = (uint32) (sift_fmix64(parts[i].part_gen) & ix->mask);
		while (ix->slots[h] != 0)
			h = (h + 1) & ix->mask;
		ix->slots[h] = i + 1;
	}
}
static inline const SiftPartDesc *
sift_part_gen_idx_find(const SiftPartGenIndex *ix, uint64 part_gen)
{
	if (ix->slots == NULL)
	{
		for (int i = 0; i < ix->nparts; i++)
			if (ix->parts[i].part_gen == part_gen)
				return &ix->parts[i];
		return NULL;
	}
	for (uint32 h = (uint32) (sift_fmix64(part_gen) & ix->mask); ix->slots[h] != 0; h = (h + 1) & ix->mask)
		if (ix->parts[ix->slots[h] - 1].part_gen == part_gen)
			return &ix->parts[ix->slots[h] - 1];
	return NULL;
}
static inline void
sift_part_gen_idx_free(SiftPartGenIndex *ix)
{
	if (ix->slots != NULL)
		pfree(ix->slots);
	ix->slots = NULL;
}
typedef struct SiftWideMeta
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nstreams;				/* nchunks = ncols + 1 */
	uint32		ngranules;
	uint32		block_size;				/* SIFT_WIDE_BLOCK_SIZE (65536) */
	uint32		granule_bytes_target;	/* index_granularity_bytes */
	uint32		n_adaptive_marks;
	uint32		crc32c;
	uint64		idx_phys_off;			/* physical offset of WideIdxHdr in part->extents[] */
	uint64		idx_phys_len;			/* physical byte length of footer index blob */
	uint64		phys_bytes;				/* total physical bytes stored in SIFT_PT_DATA pages */
	uint64		granules_sec_off;		/* virtual offset of SEC_GRANULES in logical stream */
	uint64		granules_sec_len;		/* virtual length of SEC_GRANULES */
	uint64		stream_bytes;			/* total logical stream bytes */
} SiftWideMeta;
StaticAssertDecl(sizeof(SiftWideMeta) == 80, "SiftWideMeta must be 80 bytes");
typedef struct SiftWideStreamLoc
{
	uint64		phys_off;
	uint64		phys_len;
} SiftWideStreamLoc;
StaticAssertDecl(sizeof(SiftWideStreamLoc) == 16, "SiftWideStreamLoc must be 16 bytes");
typedef struct SiftWideStreamHdr
{
	uint32		magic;
	uint16		version;
	uint16		pad;
	uint32		stream_id;
	uint32		block_size;
	uint32		nblocks;
	uint32		crc32c;
	uint64		raw_bytes;
	uint64		disk_bytes;
} SiftWideStreamHdr;
StaticAssertDecl(sizeof(SiftWideStreamHdr) == 40, "SiftWideStreamHdr must be 40 bytes");
typedef struct SiftWideBlockDesc
{
	uint64		file_off;				/* offset relative to stream start */
	uint32		comp_len;
	uint32		raw_len;
	uint32		crc32c;
	uint16		alg;					/* SIFT_CC_ALG_NONE or SIFT_CC_ALG_LZ4 */
	uint16		flags;
} SiftWideBlockDesc;
StaticAssertDecl(sizeof(SiftWideBlockDesc) == 24, "SiftWideBlockDesc must be 24 bytes");
typedef struct SiftWideNonGranSeg
{
	uint64		virt_off;
	uint64		len;
	uint64		hdr_raw_off;
} SiftWideNonGranSeg;
StaticAssertDecl(sizeof(SiftWideNonGranSeg) == 24, "SiftWideNonGranSeg must be 24 bytes");
typedef struct SiftWideGranIdx
{
	uint64		virt_off;		/* offset within full logical part stream */
	uint64		hdr_raw_off;	/* offset of granule header+chunk table in hdr_stream */
	uint32		data_len;
	uint32		hdr_len;
	uint32		chunk_base;		/* first entry in chunks[] */
	uint32		nchunks_stored;	/* non-empty chunks for this granule */
} SiftWideGranIdx;
StaticAssertDecl(sizeof(SiftWideGranIdx) == 32, "SiftWideGranIdx must be 32 bytes");
typedef struct SiftWideChunkLoc
{
	uint32		virt_off;		/* offset relative to granule start */
	uint32		len;
	uint64		raw_off;		/* 64-bit uncompressed offset inside column stream */
	uint16		stream_id;
	uint16		pad;
	uint32		pad2;
} SiftWideChunkLoc;
StaticAssertDecl(sizeof(SiftWideChunkLoc) == 24, "SiftWideChunkLoc must be 24 bytes");
typedef struct SiftWideAdaptiveMark
{
	uint64		row_start;
	uint64		cum_bytes;
	uint32		first_granule;
	uint32		ngranules;
} SiftWideAdaptiveMark;
StaticAssertDecl(sizeof(SiftWideAdaptiveMark) == 24, "SiftWideAdaptiveMark must be 24 bytes");
typedef struct SiftWidePart SiftWidePart;
extern void sift_wide_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst);
#include <math.h>
#include "access/relscan.h"
#include "col/col.h"
#include "core/cachebudget.h"
#include "core/scan_types.h"
#include "core/f2/ffi.h"
#include "agg/vec.h"
typedef void (*SiftF2BatchLoadLeaves) (void *ctx, const int *leaves, int nleaves, const uint64 *mask, int n);
typedef void (*SiftF2BatchLoadElems) (void *ctx, int leaf, const uint16 *elems, int nelems);
typedef bool (*SiftF2BatchLeafZone) (void *ctx, int leaf, SiftZone *zone_out, uint32 *nrows_out);
typedef struct SiftF2Batch
{
	const ColView *views;
	const uint64 *tid;
	const uint64 *live;
	const float4 *scores;		/* a scan with a TID bridge: the score of each row of the bridge (what the bridge keeps, 0 without), the rows not in it already dropped from live; NULL without a bridge */
	const uint64 *maybe;		/* the rows a predicate could not decide on the stored values (a value the leaf could not hold: a NaN): neither live nor dead; always empty for sift_f2_scan_sink */
	const SiftPartDesc *part;	/* the part the rows are of; NULL for the slab of a partition */
	int			n;
	SiftF2BatchLoadLeaves load_leaves;	/* optional: demand-load deferred sink leaves for surviving rows */
	SiftF2BatchLoadElems load_elems;	/* optional: demand-load element leaf for matching elements only */
	SiftF2BatchLeafZone leaf_zone;		/* optional: per-granule unpatched, exception-free zone for leaf */
	void	   *load_ctx;
} SiftF2Batch;
typedef void (*SiftF2Sink) (void *arg, const SiftF2Batch *b);
extern void sift_f2_scan_sink(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves);
typedef bool (*SiftF2PartSink) (void *arg, const SiftPartDesc *d, bool countable, bool *tids_unneeded);
typedef bool (*SiftF2PartDictSink) (void *arg, const SiftPartDesc *d, const SiftGranuleDict *dicts);
typedef enum SiftF2GranVis
{
	SIFT_GVIS_HEAP,				/* a sift_col index: the heap says what each row is, so the consumer knows them when the heap pages of the granule are all-visible */
	SIFT_GVIS_SETTLED,			/* a sift_table: the inserters of every row are settled for the snapshot, and the deletes it sees are those of the deletion vector and the pending deletes */
	SIFT_GVIS_PER_ROW			/* a sift_table: the rows are asked one by one (an inserter that is not settled, a snapshot that is not MVCC, a serializable transaction) */
} SiftF2GranVis;
typedef struct SiftF2GranOffer
{
	Relation	rel;
	const SiftPart *part;
	const SiftPartDesc *desc;
	const struct SiftColSchema *schema;
	uint32		g;
	const SiftGranuleDesc *gd;
	const SiftDvGran *dead;
	Snapshot	snap;
	const SiftColPred *preds;
	struct SiftPredSet *psets;
	int			npreds;
	const bool *decided;
	const SiftZone *const *zones;
	const bool *exceptions;
	bool		pend_hit;		/* a pending delete may be in the granule */
	const struct SiftColDeltaGranMap *patch;	/* the column deltas of the granule the snapshot sees, NULL: none */
	const int16 *patch_attno;	/* the attribute a patch names for each leaf of the scan; NULL: any patch may change any leaf */
	const struct SiftPendDelIndex *px;	/* the addresses the pending deletes and the deletes of the transaction take from the snapshot; NULL: none */
	SiftF2GranVis vis;
	const int16 *phys;			/* the column of the part that holds each leaf the scan names, -1: none that holds its cells as they are; NULL: the part has the leaves of the scan */
	bool		rows_pass;		/* a pull (col/f2/sink/ext.h): the zones of the granule say that every row passes the predicates of the rows of the pull */
} SiftF2GranOffer;
typedef bool (*SiftF2GranSink) (void *arg, const SiftF2GranOffer *offer);
typedef struct SiftF2PartZone SiftF2PartZone;
typedef bool (*SiftF2ZoneSink) (void *arg, const SiftPartDesc *d, const SiftF2PartZone *zone);
typedef struct SiftF2GranCounts
{
	uint64		scanned;
	uint64		pruned_zone;
	uint64		pruned_bloom;
	uint64		pruned_skip;
	uint64		pruned_dict;
	uint64		pruned_search;	/* the granules none of whose rows is in the match set of a bridge: not read, or only their TIDs */
	uint64		pruned_tid;		/* granules ruled out by TID range or row mask */
	uint64		pruned_router;	/* granules ruled out by scope router */
	uint64		l0_slabs_read;	/* write-buffer L0 slabs read (not counted as granules) */
	uint64		bytes_compressed;	/* compressed chunk bytes loaded from storage */
	uint64		bytes_decoded;	/* decoded column bytes materialized in memory */
	SiftScanCacheStats cache;	/* per-scan cache hits/misses by class */
	uint64		bridge_rows;	/* the rows of the granules read that the bridge keeps */
	uint64		point_rows;		/* the rows of the granules read that the point directory named for a predicate: the others were not looked at */
	uint64		aio_batches;	/* async prefetch read batches and blocks */
	uint64		aio_blocks;
	uint64		dirty_rows;
	uint64		sparse_decodes;	/* framed chunks read via partial frame-only I/O */
} SiftF2GranCounts;
extern void sift_f2_par_plan_build(IndexScanDesc scan, SiftParPlan *out);
extern void sift_f2_scan_morsel_begin(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int nleaves, const struct SiftPendDelIndex *staged);
extern void sift_f2_scan_morsel(IndexScanDesc scan, const SiftParPartRef *ref, uint32 first, uint32 n);
struct SiftPlanSnapshot;
extern void sift_f2_scan_set_plan(IndexScanDesc scan, const struct SiftPlanSnapshot *plan);
struct SiftColPred;
#define SIFT_F2_PULL_MAX_CHILD	16
typedef struct SiftF2PullCol
{
	int			leaf;
	SiftVecType type;
	int16		scale;
	bool		kind;			/* an element leaf: not its values but, as SVEC_I64 for each element, whether it holds a value (1), the member is a JSON null (7) or it is missing (0); the leaf is also a column of the spec that is not a kind */
	bool		null_raises;
	bool		jtype;			/* table column: the JSON type name ("string", "number", ...) of the leaf as SVEC_STRVIEW */
	uint8		jbase;			/* jtype: the SIFT_COLTAG_* of a row that holds a value of the leaf */
	uint8		int_bits;		/* an element column of type SVEC_F64 read as the integers of this many bits its jsonb cast gives (sift_unnest_int_cells); 0: as it is */
	bool		nan;			/* a numeric column read as its scaled integer: a null cell tagged SIFT_COLTAG_UNSURE is a NaN (SiftVec.nan), which the consumer folds or refuses */
} SiftF2PullCol;
typedef struct SiftF2PullMask SiftF2PullMask;
typedef struct SiftF2PullGroup
{
	int			leaf;
	SiftArrKind image;			/* 0: a leaf of lengths */
	bool		absent_empty;	/* the consumer takes the array of a document through ->: one that is no object has no element and is no poison (a lax jsonpath unwraps an array: it reads the row) */
	int			nchild;
	SiftF2PullCol child[SIFT_F2_PULL_MAX_CHILD];
} SiftF2PullGroup;
typedef struct SiftF2PullSpec
{
	int			ncols;
	SiftF2PullCol *col;			/* [ncols], caller-owned */
	int			nmasks;
	SiftF2PullMask *mask;		/* [nmasks], caller-owned */
	int			ngroups;
	SiftF2PullGroup *group;		/* [ngroups], caller-owned */
	int			npred;
	const SiftColPred *pred;
	int			nzones;
	const SiftColPrune *zones;	/* multi-range / disjunctive zone tests (col/col.h), ANDed with pred */
	int			nelem_pred;
	const SiftColPred *elem_pred;
	SiftF2GranSink gran_sink;
	void		(*gran_flush) (void *arg);	/* completes offered answers while their part is open */
	void	   *gran_arg;
	const bool *gran_bail;		/* set by gran_sink to stop the pull before prefetching/decoding raw granules */
	const struct SiftScopeRouter *router;
	const uint64 *skip_gens;
	int			nskip_gens;
	const struct SiftPlanSnapshot *plan;
	bool		skip_slabs;		/* skip L0 slabs already resolved and fanned out by a lead shared scan */
} SiftF2PullSpec;
typedef struct SiftF2ElemStream SiftF2ElemStream;
typedef struct SiftF2ExtBatch
{
	uint16		n;
	const SiftVec *col;
	const SiftVexprMaskIn *masks;
	const uint64 *tid;
	const uint64 *live;
	const SiftF2ElemStream *elem;	/* one for each group of the spec; NULL when it names none */
	bool		visible;		/* live is what the snapshot sees (a sift_table): no row needs the heap to say it */
	const SiftPartDesc *part;	/* the part the rows are of; NULL for the slab of a partition */
	uint32		granule;		/* granule ordinal within part when part != NULL */
} SiftF2ExtBatch;
typedef struct SiftF2PullStats
{
	int64		partitions_skipped;		/* by the key range of the partition, or by the time bounds of its parts when it has no slab */
	int64		parts_skipped;			/* by the key range or the time bounds of the part */
	int64		granules_key_skipped;	/* of the parts read: outside the key marks, or the zones of the lead key column */
	int64		granules_router_skipped; /* ruled out by the scope router */
	SiftScanCacheStats cache;
	int64		granules_zone_skipped;	/* by the zones of the leaves of pred */
	int64		granules_dict_skipped;	/* by the dictionary of a leaf of pred in the part */
	int64		granules_bloom_skipped;	/* by a bloom or trigram skip index of a leaf of pred */
	int64		granules_skip_skipped;	/* by an exact-set or bitset skip index of a leaf of pred */
	int64		granules_elem_skipped;	/* by the zones of the element leaves of elem_pred: no element passes, and no row the layout cannot hold is live: nothing of the granule was read */
	int64		granules_elem_dict_skipped;	/* the same by the dictionary of an element leaf in the part */
	int64		granules_elem_elided;	/* the same, but a live row the layout cannot hold: its columns were read, and no element chunk */
	int64		granules_read;
	int64		child_chunks;			/* the chunks of element columns asked of the storage: none when the spec names the lengths and no element column, or the granule has no element */
	int64		child_streams_skipped;	/* element streams skipped because row masks left no surviving elements */
	int64		child_dict_granules;	/* element columns decoded as dictionary codes, and as strings in a granule whose chunk is no dictionary */
	int64		child_dict_sparse;		/* element dictionary columns decoded only across surviving runs */
	int64		child_str_granules;
	int64		dirty_rows;
	int64		aio_batches;			/* the read-ahead batches asked of the storage for the granules about to be read, and their blocks */
	int64		aio_blocks;
} SiftF2PullStats;
typedef struct SiftF2Pull SiftF2Pull;
#define sift_f2_pull_begin ((SiftF2Pull * (*)(Relation rel, Snapshot snap, const SiftF2PullSpec *spec)) sift_vtbl_f2_agg_leaf[0])
#define sift_f2_pull_next ((const SiftF2ExtBatch * (*)(SiftF2Pull *p)) sift_vtbl_f2_agg_leaf[2])
struct SiftPendDelIndex;
#define sift_f2_pull_end ((void (*)(SiftF2Pull *p)) sift_vtbl_f2_agg_leaf[1])
#endif /* SIFT_COL_F2_PART_FFI_H */
