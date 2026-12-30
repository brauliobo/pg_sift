#ifndef SIFT_PEND_DEL_H
#define SIFT_PEND_DEL_H
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
#include "core/host.h"
#include "core/cpu.h"
#include "col/f2/meta.h"
typedef struct SiftScopeRowHits SiftScopeRowHits;
#define SIFT_SCOPE_MAP_KEY_BYTES	64
typedef struct SiftScopeMapMeasure
{
	uint16		slot;
	uint16		val_leaf;
	uint16		key_leaf;
	char		key[SIFT_SCOPE_MAP_KEY_BYTES];
	uint8		has_bins;
	uint8		complete;		/* 1: all keys of val_leaf fit <= SIFT_SCOPE_MEAS_CAP and had zero exceptions/JNULL */
	double		bin_cut[2];
} SiftScopeMapMeasure;
typedef struct SiftScopeMapMeasures
{
	uint16		n;
	uint16		built_n;		/* the entries when the nodes were built: later ones were added to a complete leaf, and older nodes have no slot for them */
	SiftScopeMapMeasure entry[SIFT_SCOPE_MEAS_CAP];
	double		slot_cut[SIFT_SCOPE_MEAS_CAP][2];	/* read: the cuts of the measure of each slot that has bins, the bin_cut of a shape read from the object */
} SiftScopeMapMeasures;
typedef struct SiftScopeBaseBins
{
	SiftMeasMask bin_meas;
	double		bin_cut[SIFT_SCOPE_MEAS_CAP][2];
} SiftScopeBaseBins;
struct SiftScopeSection;
struct SiftScopeMeta;
struct SiftScopeCubeAcc;
extern void sift_scope_meta_fit(const struct SiftScopeMeta *m, struct SiftScopeCubeAcc *a);
#define SIFT_SCOPE_LIST_MAX			4
#define SIFT_SCOPE_LIST_ENUM_MAX	12
#define SIFT_SCOPE_LIST_VAL_BYTES	64
typedef struct SiftScopeListEnum
{
	uint16		leaf;
	uint16		slot;
	char		val[SIFT_SCOPE_LIST_VAL_BYTES];
} SiftScopeListEnum;
typedef struct SiftScopeListMeasure
{
	uint16		parent_leaf;
	uint16		val_leaf;
	uint16		avg_slot;
	uint16		cnt_slot;
	uint8		has_bins;
	uint8		nenums;
	uint8		pad[2];
	uint32		enum_complete_mask;	/* bit e: enums[e].leaf is completely covered across parts */
	double		bin_cut[2];
	SiftScopeListEnum enums[SIFT_SCOPE_LIST_ENUM_MAX];
} SiftScopeListMeasure;
typedef struct SiftScopeListMeasures
{
	uint16		n;
	SiftScopeListMeasure entry[SIFT_SCOPE_LIST_MAX];
} SiftScopeListMeasures;
#include "col/hll.h"
#include "col/ffi.h"
#include "col/granule/granule.h"
typedef __int128 SiftCI128 __attribute__((aligned(8)));
typedef struct SiftScopeMeta SiftScopeMeta;
#define SIFT_SCOPE_META_MAGIC		0x53434D36U
#define SIFT_SCOPE_META_VER			2
#define SIFT_SCOPE_META_VER_V3		3
#define SIFT_SMETA_CLUSTERED_11		(1U << 3)	/* rows stored by key, every member has one key */
#define SIFT_SMETA_CLUSTERED_PP		(1U << 7)	/* rows stored by the first (smallest) key of their member; a member may have more keys */
#define SIFT_SMETA_VAR_TOPK			(1U << 9)	/* a ring holds only its set entries: SEC_SCOPE_TOPK has no zero slots (every object this code writes) */
#define SIFT_SMETA_TOPK_DELTA		(1U << 10)	/* a ring stores its first time raw and each next as the step down from the one before: the steps are small, the objects compress (every object this code writes) */
#define SIFT_SMETA_NATIVE_V3		(1U << 24)	/* Format 2.3 native partition-local ScopeRootV3 (0x041C/0x041D/0x0422) */
#define SIFT_SMETA_CLUSTERED		(SIFT_SMETA_CLUSTERED_11 | SIFT_SMETA_CLUSTERED_PP)
#define SIFT_SCOPE_TOPK_RINGS_CAP	4			/* ring 0 is the time leaf, rings 1..3 the extra order leaves */
#define SIFT_SCOPE_SECTIONS_CAP		32
#define SIFT_SCOPE_NO_MONTH			INT32_MIN
#define SIFT_SCOPE_BUILD_MEM_MIN	(16 * 1024 * 1024)
#define SIFT_SCOPE_DIMS_CAP			8
#define SIFT_SCOPE_ROLLUPS_CAP		4
#define SIFT_SCOPE_RDIMS_CAP		6
#define SIFT_SCOPE_DSETS_CAP		4
#define SIFT_SCOPE_TOPK_CAP			64
#define SIFT_GRANULE_ROW_BITS	13
#include "col/f2/cube/record.h"
typedef struct SiftScopeRollupDef
{
	uint8		nd;
	uint8		dim[SIFT_SCOPE_RDIMS_CAP];
} SiftScopeRollupDef;
typedef struct SiftScopeShape
{
	uint16		nmeas;
	uint16		ndims;
	SiftMeasMask float_meas;	/* bit per measure: its value is the bit pattern of a float8 */
	SiftMeasMask bin_meas;		/* bit per measure: leaf[m].bin_n[5] holds counts for the 5 disjoint bins around the cuts its rows were added with */
	uint8		nrollups;		/* declared rollups: rollup[0..nrollups) */
	uint8		ndsets;			/* declared distinct-id sets: COUNT(DISTINCT) of the rows of the cube without a scan */
	bool		minmax;			/* the groups of the dims and rollups also keep the minimum and maximum of each measure */
	bool		dim_bins;		/* the groups of the dims and rollups also keep bin_n[5] for measures in bin_meas */
	SiftScopeRollupDef rollup[SIFT_SCOPE_ROLLUPS_CAP];
} SiftScopeShape;
typedef struct SiftScopeNeedMask
{
	SiftMeasMask meas_mask;
	uint32		dim_mask;
	SiftMeasMask map_mask;
	uint16		rollup_mask;
	uint8		dset_mask;
	bool		distinct;
	bool		dim_bins;
} SiftScopeNeedMask;
typedef __int128 SiftCI128_a8 __attribute__((aligned(8)));
typedef struct SiftScopeLeafAgg
{
	SiftCI128_a8 sum;
	SiftCI128_a8 sumsq;
	uint64		nnull;
	int64		min, max;		/* float8 bits for a float measure; meaningful when non-NULL */
	double		sum_f;
	uint64		bin_n[5];
	uint32		min_cnt, max_cnt;	/* exact multiplicities; 0 = unknown */
	uint32		min2_pack, max2_pack;	/* [31:24] cnt (0=none/unknown, 255=sat), [23:0] int delta from min/max */
	uint16		zflags;
} SiftScopeLeafAgg;
typedef struct SiftScopeGroup SiftScopeGroup;
typedef struct SiftScopeDim
{
	uint32		ngroups;
	uint32		cap;
	bool		overflow;
	uint8		nk;
	bool		unsorted;		/* groups is append-only and indexed by ht (slot + 1) until sift_sdim_sort */
	uint16	   *ht;
	uint32		ht_cap;
	char	   *groups;
} SiftScopeDim;
typedef struct SiftScopeDSet SiftScopeDSet;
typedef struct SiftScopeCubeAcc
{
	SiftScopeShape shape;
	uint64		row_count;
	int64		time_min, time_max;
	uint64		time_nn, time_min_cnt, time_max_cnt;
	bool		has_time;
	bool		partial;		/* true if optional dsets or groups were skipped on read; must not be serialized */
	SiftMeasMask null_leaves;	/* build groups omit these all-NULL measures from leaf, in measure order */
	SiftScopeLeafAgg *leaf;
	SiftScopeDim dim[SIFT_SCOPE_DIMS_CAP];
	SiftScopeDim rollup[SIFT_SCOPE_ROLLUPS_CAP];
	SiftScopeDSet *dset[SIFT_SCOPE_DSETS_CAP];
} SiftScopeCubeAcc;
typedef struct SiftScopeDictMap
{
	const uint32 *map[SIFT_SCOPE_DIMS_CAP];
	uint32		nmap[SIFT_SCOPE_DIMS_CAP];
} SiftScopeDictMap;
typedef struct SiftScopeDayEntry SiftScopeDayEntry;
typedef struct SiftScopeDayTable
{
	uint32		n;
	uint32		cap;
	uint32		last;
	bool		unsorted;
	SiftScopeShape shape;
	uint32	   *ht;
	uint32		ht_cap;
	Size		bytes;
	SiftScopeDayEntry *e;
	SiftScopeLeafAgg *meas;
} SiftScopeDayTable;
typedef struct SiftScopeMonthEntry SiftScopeMonthEntry;
typedef struct SiftScopeMonthTable
{
	uint32		n;
	uint32		cap;
	uint32		last;			/* the entry the last get hit */
	bool		unsorted;		/* e is append-only and indexed by ht until sift_smonth_sort */
	uint32	   *ht;
	uint32		ht_cap;
	Size		bytes;			/* sift_smonth_bytes, kept as cubes are added to and merged in */
	SiftScopeMonthEntry *e;		/* ascending month_id unless unsorted: read it in order after sift_smonth_sort */
} SiftScopeMonthTable;
typedef struct SiftScopeRows
{
	uint32		n;
	const int64 *member;
	const uint8 *member_null;
	const int64 *time;
	const uint8 *time_null;
	const int64 *dim[SIFT_SCOPE_DIMS_CAP];
	const int64 *meas[SIFT_SCOPE_MEAS_CAP];
	const uint8 *meas_null[SIFT_SCOPE_MEAS_CAP];
	const int64 *dset[SIFT_SCOPE_DSETS_CAP];
	const uint8 *dset_null[SIFT_SCOPE_DSETS_CAP];
	uint8		want_extra;		/* in: bit r - 1 asks for the order leaf of ring r; out: the arrays below of the leaves that were decoded */
	const int64 *extra[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	const uint8 *extra_null[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	bool		want_filter;	/* in: a scope with SIFT_SMETA_NULL_FILTERED asks for excluded */
	const uint8 *excluded;		/* out, when asked: 1 for a row whose null_filter leaf is not NULL: no cube or ring of the scope holds it, so every SiftScopeEntity call treats it as absent (NULL: no row is) */
	bool		has_need;		/* in: when true, decode only the measures/dims/maps in need; else decode all */
	SiftScopeNeedMask need;
	const struct SiftScopeSpan *span;	/* in, granule_rows: when set, only the rows whose time is in it are decoded */
	uint8		dset_filter_meas_p1;	/* 0: none, else measure slot + 1 filtering dset[1] */
	uint8		dset_ovf_mask;	/* bit d: dset[d] overflowed (L1 row buffer materialization) */
	uint32 first_owned_row;
	bool has_first_owners;
	const void *first_owners_pm;
	uint64 first_owners_pos, first_owners_end;
} SiftScopeRows;
#define sift_scope_month_start ((int64 (*)(int32 month_id)) sift_vtbl_f2_scope_host_pg[180])
#define sift_scope_day_of ((int32 (*)(int64 pg_timestamp)) sift_vtbl_f2_scope_host_pg[171])
#define sift_scube_init ((void (*)(SiftScopeCubeAcc *a, SiftScopeShape shape)) sift_vtbl_f2_scope_host_pg[195])
#define sift_scube_free ((void (*)(SiftScopeCubeAcc *a)) sift_vtbl_f2_scope_host_pg[193])
#define sift_scube_add_rows ((void (*)(SiftScopeCubeAcc *a, const SiftScopeRows *r, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map, const double (*bin_cut)[2])) sift_vtbl_f2_scope_host_pg[192])
#define sift_scube_write ((void (*)(StringInfo out, const SiftScopeCubeAcc *a)) sift_vtbl_f2_scope_host_pg[198])
#define sift_scube_read ((bool (*)(const char *p, uint32 len, SiftScopeCubeAcc *a)) sift_vtbl_f2_scope_host_pg[196])
#define sift_scube_group ((const SiftScopeGroup *(*)(const SiftScopeCubeAcc *a, uint32 dim, int64 key)) sift_vtbl_f2_scope_host_pg[194])
#define sift_smonth_init ((void (*)(SiftScopeMonthTable *t)) sift_vtbl_f2_scope_host_pg[206])
#define sift_smonth_free ((void (*)(SiftScopeMonthTable *t)) sift_vtbl_f2_scope_host_pg[204])
#define sift_smonth_get ((SiftScopeCubeAcc *(*)(SiftScopeMonthTable *t, int32 month_id, SiftScopeShape shape)) sift_vtbl_f2_scope_host_pg[205])
#define sift_smonth_find ((const SiftScopeCubeAcc *(*)(const SiftScopeMonthTable *t, int32 month_id)) sift_vtbl_f2_scope_host_pg[203])
#define sift_smonth_merge_cube ((void (*)(SiftScopeMonthTable *t, SiftScopeShape shape, int32 month_id, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map)) sift_vtbl_f2_scope_host_pg[207])
#define sift_sday_init ((void (*)(SiftScopeDayTable *t)) sift_vtbl_f2_scope_host_pg[200])
#define sift_sday_free ((void (*)(SiftScopeDayTable *t)) sift_vtbl_f2_scope_host_pg[199])
#define sift_sday_sort ((void (*)(const SiftScopeDayTable *t)) sift_vtbl_f2_scope_host_pg[202])
#define sift_sday_merge_cube ((void (*)(SiftScopeDayTable *t, SiftScopeShape shape, int32 day_id, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map)) sift_vtbl_f2_scope_host_pg[201])
extern uint64 sift_scope_inline_pool_cap(uint64 maint_eighth);
typedef struct SiftScopeMemberKey
{
	int64		member;
	int64		key;
} SiftScopeMemberKey;
typedef struct SiftScopePairProbe SiftScopePairProbe;
typedef struct SiftScopePairMap
{
	uint32		nmembers;
	uint64		npairs;
	uint32		nkeys;
	int64	   *member_ids;
	uint64	   *offsets;
	uint32	   *key_ordinals;
	int64	   *scope_keys;
	SiftScopePairProbe *probe;
	bool		from_btree;		/* a read can probe the pairs in a btree they lead: the summary does not keep them (SEC_SCOPE_MEMBER_KEYS) */
	const struct SiftScopePairMap *base;
	int64	   *tomb_members;
	uint32		ntomb;
	uint32		base_nkeys;
	int64	   *extra_keys;
	uint32		nextra_keys;
} SiftScopePairMap;
typedef struct SiftScopeOwners
{
	const SiftScopePairMap *pm;
	uint64		pos;
	uint64		end;
} SiftScopeOwners;
extern int64 sift_spm_key_of(const SiftScopePairMap *pm, uint32 ord);
#define sift_spm_range_hits ((bool (*)(const SiftScopePairMap *pm, int64 lo, int64 hi)) sift_vtbl_f2_scope_host_pg[209])
typedef struct SiftScopeDirty
{
	int64		key;
	const int64 *members;
	uint32		nmembers;
	const int64 *held;			/* members whose pairs stay and whose rows changed in the granules of SiftScopeBuildSpec.held */
	uint32		nheld;
	bool		rows_only;		/* no pair of the key changed: only rows of its held members did */
} SiftScopeDirty;
typedef struct SiftScopeZone
{
	int64		min;
	int64		max;
	uint32		nnull;
	bool		has_min_max;
} SiftScopeZone;
typedef struct SiftScopeGranHead
{
	uint32		nrows;
	SiftScopeZone member;
	uint32		member_distinct;	/* distinct members of the granule when the zone says (a clustered granule); 0: not known */
	SiftScopeZone time;
	bool		has_key_zone;	/* the hidden scope key of a clustered scope: its zone */
	SiftScopeZone key;
	SiftScopeZone extra_topk[SIFT_SCOPE_TOPK_RINGS_CAP - 1];	/* the zones of the order leaves of rings 1..3 */
	bool		has_filter_zone;	/* the null_filter leaf of a scope with SIFT_SMETA_NULL_FILTERED: its zone (nnull rows are live, the rest are excluded) */
	SiftScopeZone filter;
	uint32		nabsorbed;		/* the deleted rows of nrows the source leaves out (cube/absorbed.h): the rows are read one by one */
} SiftScopeGranHead;
typedef struct SiftEntHome
{
	int64		entity_id;
	int64		home;			/* the key the rows are stored under: SIFT_SCOPE_UNASSIGNED_KEY for an entity that has none */
} SiftEntHome;
typedef struct SiftScopeGranCube
{
	const SiftScopeCubeAcc *all;
	const SiftScopeMonthTable *months;
	const SiftScopeDayTable *days;
	const SiftScopeDictMap *map;
} SiftScopeGranCube;
typedef struct SiftScopeTail
{
	int64		time;
	uint32		row_ord;
} SiftScopeTail;
typedef struct SiftScopePreaggCell
{
	int64		member;
	int64		time;			/* scaled time, valid when has_time */
	bool		has_time;
	uint64		row_count;
	int64		dim[SIFT_SCOPE_DIMS_CAP];
	SiftScopeLeafAgg leaf[SIFT_SCOPE_MEAS_CAP];
} SiftScopePreaggCell;
typedef void (*SiftScopePreaggCellFn) (void *ctx, const SiftScopePreaggCell *cell);
typedef struct SiftScopeGranSource
{
	void	   *arg;
	void		(*head) (void *arg, uint32 gidx, SiftScopeGranHead *h);
	void		(*cube) (void *arg, uint32 gidx, SiftScopeGranCube *c);
	uint32		(*tail_ring) (void *arg, uint32 gidx, uint32 ring, uint32 max, SiftScopeTail *out);
	void		(*rows) (void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map);
	uint32		(*runs) (void *arg, uint32 gidx, SiftEntHome *out);
	void		(*member_mask) (void *arg, const int64 *members, uint32 n, uint32 first, uint32 ng, bool *keep);
	bool		(*part_preagg) (void *arg, uint32 base_gidx, uint32 ngranules, SiftScopePreaggCellFn emit, void *ctx);
} SiftScopeGranSource;
typedef struct SiftScopeBuildStats
{
	uint64		granules;
	uint64		skipped;
	uint64		pure;
	uint64		impure;
	uint64		cube_reads;
	uint64		tail_reads;
	uint64		route_granules;	/* granules only the entity route read (the heads and runs of the granules of a compaction that no node is built from) */
	uint64		row_decodes;
	uint64		l1_flushes;
	uint64		evictions;
	uint64		l2_spills;		/* evictions of a key's level-2 month/day cubes */
	uint64		l2_spill_bytes;	/* evicted in-memory bytes with full L1 cubes, written spill bytes with measure-only L1 cubes */
	uint64		peak_live;		/* the most bytes the accumulators held at the end of a granule, after eviction and spill */
	uint64		runs;			/* the initial runs written to temporary files, including the tail */
	uint64		between_granules;	/* cuts between granules */
	uint64		split_granules;	/* of runs, those cut between two keys of one granule */
#ifdef SIFT_TESTING
	uint64		before_evict, exact_posting_hit_granules, granules_after_part_expand, granules_after_key_expand, em_repair_rows;
	uint64		internal_full_rebuilds;
	const char *internal_rebuild_reason;
#endif
} SiftScopeBuildStats;
typedef struct SiftScopePoolBudget
{
	uint64		used;
	uint64		peak;
	uint64		limit;
	void	   *live_cx;		/* optional build MemoryContext whose total allocated bytes share limit */
} SiftScopePoolBudget;
typedef struct SiftScopeBuildSpec
{
	SiftScopeShape shape;
	double		bin_cut[SIFT_SCOPE_MEAS_CAP][2];	/* the cuts of the measures of shape.bin_meas, which the rows are binned around */
	const SiftScopeMapMeasures *map_meas;
	const SiftScopeListMeasures *list_meas;
	int16		dset_filter_meas;	/* -1: none, else measure slot filtering dset[1] */
	uint8		scope_ord;
	uint32		flags;
	int16		member_leaf;
	int16		time_leaf;		/* -1: no time leaf, no months and no ring */
	int16		null_filter_leaf;	/* with SIFT_SMETA_NULL_FILTERED: the leaf whose non-NULL rows the scope leaves out; else unused */
	uint8		topk;			/* 0: adaptive ring depth */
	bool		store_l0;		/* retain whole and single-key slices even without base preaggregates */
	bool		row_filter;		/* rows.excluded carries the scope predicate */
	bool		legacy_f2;		/* Format 2.0/2.1: omit Format 2.3 part-local L2 and opt streams */
	bool		opt_stream_v2;	/* Format 2.5: emit separated SEC_SCOPE_OPT_DIR (OptStream v2) */
	bool		delta_journal_ok;	/* Format 2.5: allow O(delta) SEC_SCOPE_DELTA_JOURNAL emission */
	StringInfo	delta_out;		/* optional output buffer for O(delta) SEC_SCOPE_DELTA_JOURNAL */
	bool		no_opt_streams;	/* intermediate worker shard: keep cubes LZ4-compressed inline */
	uint8		ntopk_rings;	/* 0 or 1: the ring of the time leaf; up to SIFT_SCOPE_TOPK_RINGS_CAP with the extra order leaves */
	int16		extra_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];	/* the order leaf of ring 1..ntopk_rings - 1 */
	uint64		schema_hash;
	uint64		meta_epoch;
	uint64		mem_budget;		/* bytes of open accumulators; 0: SIFT_SCOPE_BUILD_MEM_DEF */
	uint64		pool_limit;		/* bytes of the level-0 and level-1 pools each before they spill to a file; 0: an eighth of maintenance_work_mem */
	SiftScopePoolBudget *pool_budget;	/* optional shared in-memory cap across all pools of one build */
	uint64		nrows;			/* the rows of the parts, when known (the depth of the rings follows it); 0: rings of SIFT_SCOPE_TOPK_CAP rows */
	uint32		slice_base;		/* the number of the first level-0 slice this build writes (a refresh continues those of the object it extends) */
	SiftScopeStampImage stamps[3];
	SiftScopeDimDesc dim_desc[SIFT_SCOPE_DIMS_CAP];
	const char *const *append_dict;
	const uint32 *append_dict_len;
	uint32		append_dict_n;
	struct SiftScopeWrite *output, *scratch;
	bool		partial, multi_part_ids, l1_full_shape;
	uint32		key_shard_id;		/* when key_shard_n > 1: only accumulate keys with ord % key_shard_n == key_shard_id */
	uint32		key_shard_n;		/* 0 or 1: all keys (unsharded) */
	uint8      *em_hll;
	volatile uint32 *em_dropped;	/* optional shared parallel abort flag for entity_month */
	uint64	   *end_peak_bytes;		/* optional peak bytes of build context tree during build_end */
	struct SiftMemTracker *envelope;	/* optional: what the build holds with its owner (pairs, scan, pools): the keys take what it leaves of its budget */
	int64	  **dirty_keys_out;		/* optional out: sorted keys rewritten by partial refresh (NULL on full rebuild) */
	uint32	   *ndirty_keys_out;
	bool		(*rebuild_cost) (void *arg, const int64 *keys, uint32 nkeys, uint64 reread, uint64 live);
	void	   *rebuild_arg;
	bool	   *defer_rebuild;		/* optional out: signal caller to run parallel full rebuild instead of serial compact_full_rebuild */
	const char **defer_rebuild_reason;	/* optional out: reason when *defer_rebuild is set (available in release builds) */
	bool		remapped_compaction;	/* true when lineage handoff remapped unchanged granules of a compacted part */
	bool		retired_lossless;	/* true when every retired part is losslessly contained in diff->added (0 folded deletes/deltas) */
	const struct SiftScopeAbsorbed *absorbed;	/* the deleted rows the source leaves out and the object records (cube/absorbed.h), NULL: none */
	const SiftScopeGranSource *old_src;	/* a repair: the rows the old object counts, NULL: those of the source */
	const SiftScopeGranSource *taken_src;	/* a repair: only the rows of old_src the source no longer counts, NULL: none */
	bool		moves;			/* a repair: some rows of taken_src the source still counts, with new values */
	const struct SiftScopeRowHits *held;	/* the granules where the rows of the held members of the dirty keys changed (cube/dirty.h) */
	const struct SiftScopePartSource *source;
} SiftScopeBuildSpec;
typedef struct SiftScopeBuild SiftScopeBuild;
typedef struct SiftScopeSection
{
	const char *p;
	uint64		len;
	uint64		off;
	void (*read) (void *arg, uint64 off, uint64 len, void *dst);
	void	   *arg;
} SiftScopeSection;
typedef struct SiftOptStreamCache
{
	bool		ft_valid;
	bool		block_valid;
	uint32		block;
	uint64		block_off;
	SiftScopeOptStreamFooter ft;
	uint32		lens[SIFT_OPT_STREAM_RESTART];
} SiftOptStreamCache;
struct SiftScopeMeta
{
	SiftScopeMetaHeader hdr;
	SiftScopeMapMeasures map_meas;
	bool		has_base_bins;
	SiftScopeBaseBins base_bins;
	SiftScopeListMeasures list_meas;
	uint64		len;
	MemoryContext owner;
	SiftScopeSection partmap;
	uint64		slices_off, nodes_off, roots_off;
	bool		l0_off64, l1_off64;
	const SiftScopePartMapEntry *parts;
	SiftScopeSection l0, l1, topk, monthmap, l2, keydir, dict;
	SiftScopeSection ent_route, member_keys, dayblocks, l2_year, excl, entity_month, dims_meta;	/* len is zero when absent */
	SiftScopeSection part_owner, part_contrib, pair_ckpt_v2, member_postings;	/* len is zero on legacy objects */
	SiftScopeSection part_dir, part_cubes, key_part_route;	/* Format 2.3 native sections */
	ScopeRootV3 root_v3;
	SiftScopeSection dset_streams, lazy_groups;	/* len is zero on legacy objects (0x041E, 0x0421) */
	SiftOptStreamCache opt_cache[2];	/* 0: dset_streams, 1: lazy_groups */
	SiftScopeSection opt_dir;	/* Format 2.5 separated opt-stream directory (0x0424); len is zero on v1 objects */
	SiftScopeSection absorbed;	/* the deleted rows the cubes no longer count (0x0423, col/f2/cube/absorbed.h); len is zero when none */
	SiftScopeSection list_cube;	/* Format 2.5 per-scope unnest/enum cube (0x0425, col/f2/cube/list_cube.h); len is zero when absent */
	SiftScopeSection l1_dayindex;	/* optional L1 dayindex (0x0427); len is zero when absent */
	struct SiftScopeMeta *delta_overlay;	/* Format 2.5 persistent delta journal overlay (0x0426), NULL when none */
	char	   *delta_buf;		/* owned raw buffer backing delta_overlay */
	uint64		delta_base_gen;	/* base SCT2 part_gen when opened from SEC_SCOPE_DELTA_JOURNAL */
	uint32		delta_base_blk;	/* base SCT2 header_blk when opened from SEC_SCOPE_DELTA_JOURNAL */
	uint32		delta_base_nbytes;	/* base SCT2 nbytes for compaction threshold */
	uint64		delta_journal_bytes;	/* current delta journal byte size */
	SiftScopeDimDesc dim_desc[SIFT_SCOPE_DIMS_CAP];
	SiftScopeRollupDef rollup_def[SIFT_SCOPE_ROLLUPS_CAP];
	uint16		ndims_meta;
	uint8		nrollups_meta;
	uint32		ntopk_rings;	/* the rings of a key: 1, or the count of the header's SiftScopeTopKDesc */
	char	   *topk_raw;		/* topk.p when the section is stored LZ4-compressed: the bytes it was unpacked to */
	uint64		topk_stored;	/* the bytes the section takes in the object */
	MemoryContext topk_cx;		/* topk_packed: the context the rings are unpacked in, that of the bytes of the object */
	bool		topk_packed;	/* opened with SIFT_SMETA_OPEN_LAZY_TOPK and the section is LZ4-compressed: topk is not readable before sift_scope_meta_ensure_topk */
	const SiftScopeL2Root *roots;
	const SiftScopeL1Node *nodes;
	const SiftScopeL0SliceEntry *slices;
	void	   *chunk_reader;	/* non-NULL when opened from chunked Hot/Cold v2 part */
	void	  (*chunk_close) (void *arg);
	void	  (*chunk_rebind) (void *arg, void *rel);
	void	  (*chunk_trim) (void *arg);
	void	   *hot_pin;		/* pinned entry in cross-query hot LRU cache */
	void	  (*hot_unpin) (void *pin);
	SiftScopeSection member_list_cube;	/* Format 2.5 per-member unnest/enum cube (0x0429); len is zero when absent */
};
#include "core/sift.h"
typedef struct SiftScopeWrite
{
	void		(*append) (void *arg, const void *bytes, uint64 n);
	void	   *arg;
	uint64		len;
	void		(*read) (void *arg, uint64 off, uint64 n, void *dst);
	void		(*write_at) (void *arg, uint64 off, const void *bytes, uint64 n);
	void		(*mark) (void *arg, uint64 off, uint64 len, uint16 tag);
	bool		(*mark_reused) (void *arg, uint64 old_off, uint64 len, uint16 tag);
	bool		reference_reused;
	bool		(*borrow) (void *arg, const SiftScopeSection *section, uint64 off, uint64 len);
	const void *borrow_source;
	bool		(*stop) (void);
} SiftScopeWrite;
static inline void
sift_scope_write(SiftScopeWrite *out, const void *bytes, uint64 n)
{
	if (n != 0)
		out->append(out->arg, bytes, n);
	out->len += n;
}
static inline void
sift_scope_write_pad(SiftScopeWrite *out)
{
	const uint64 zero = 0;
	sift_scope_write(out, &zero, (8 - (out->len & 7)) & 7);
}
static inline bool
sift_scope_bytes_fit(const SiftScopeSection *s, uint64 off, uint64 len)
{
	return off <= s->len && len <= s->len - off;
}
static inline void
sift_scope_bytes_check(const SiftScopeSection *s, uint64 off, uint64 len)
{
	if (unlikely(!sift_scope_bytes_fit(s, off, len)))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: %llu bytes at %llu lie outside a section of %llu bytes",
									   (unsigned long long) len, (unsigned long long) off, (unsigned long long) s->len));
}
static inline void
sift_scope_bytes_read(const SiftScopeSection *s, uint64 off, uint64 len, void *dst)
{
	sift_scope_bytes_check(s, off, len);
	if (len == 0)
		return;
	if (s->p != NULL)
		memcpy(dst, s->p + off, len);
	else
		s->read(s->arg, s->off + off, len, dst);
}
static inline void
sift_scope_index_check(uint32 i, uint32 count)
{
	if (unlikely(i >= count))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: entry %u of a table of %u", i, count));
}
extern void sift_v3_part_at(const SiftScopeMeta *m, uint32 i, SiftScopePartMapEntry *out);
static inline const SiftScopeL1Node *
sift_scope_node_at(const SiftScopeMeta *m, uint32 i, SiftScopeL1Node *out)
{
	sift_scope_index_check(i, m->hdr.nl1_nodes);
	if (m->nodes != NULL)
		return &m->nodes[i];
	sift_scope_bytes_read(&m->l1, m->nodes_off + (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}
static inline const SiftScopeL2Root *
sift_scope_root_at(const SiftScopeMeta *m, uint32 i, SiftScopeL2Root *out)
{
	sift_scope_index_check(i, m->hdr.nkeys);
	if (m->roots != NULL)
		return &m->roots[i];
	sift_scope_bytes_read(&m->l2, m->roots_off + (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}
typedef struct SiftScopeWrite SiftScopeWrite;
#define sift_scope_meta_open ((bool (*)(SiftScopeMeta *m, const char *base, uint64 len)) sift_vtbl_f2_scope_host_pg[179])
#define SIFT_SMETA_OPEN_LAZY_TOPK	1
#define sift_scope_meta_close ((void (*)(SiftScopeMeta *m)) sift_vtbl_f2_scope_host_pg[178])
#define sift_scope_l2_find ((const SiftScopeL2Root *(*)(const SiftScopeMeta *m, int64 scope_key, SiftScopeL2Root *out)) sift_vtbl_f2_scope_host_pg[177])
#define sift_scope_gidx_part ((bool (*)(const SiftScopeMeta *m, uint32 gidx, uint64 *part_gen, uint32 *granule_id)) sift_vtbl_f2_scope_host_pg[173])
#define sift_scope_node_refs ((uint32 (*)(const SiftScopeMeta *m, const SiftScopeL1Node *n, SiftScopeGranRef *out)) sift_vtbl_f2_scope_host_pg[182])
#define sift_scope_key_refs ((uint32 (*)(const SiftScopeMeta *m, const SiftScopeL2Root *r, SiftScopeGranRef *out)) sift_vtbl_f2_scope_host_pg[176])
#define sift_scope_key_cube ((bool (*)(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, SiftScopeCubeAcc *out)) sift_vtbl_f2_scope_host_pg[175])
#define sift_scope_entity_month_cube ((bool (*)(const SiftScopeMeta *m, int64 entity_id, int32 month_lo, int32 month_hi, bool include_live, bool include_excl, SiftScopeShape shape, SiftScopeCubeAcc *out)) sift_vtbl_f2_scope_host_pg[172])
#define sift_scope_node_cube ((bool (*)(const SiftScopeMeta *m, const SiftScopeL1Node *n, int32 month, SiftScopeCubeAcc *out)) sift_vtbl_f2_scope_host_pg[181])
typedef struct SiftScopeNewest
{
	int64 time;
	uint32 gidx;
	uint32 row_ord;
} SiftScopeNewest;
typedef enum SiftScopeGone { SIFT_GONE_NONE, SIFT_GONE_ROWS, SIFT_GONE_MANY, SIFT_GONE_ABORT } SiftScopeGone;
typedef struct SiftScopeSpan
{
	bool all;
	bool hi_open;
	int64 lo;
	int64 hi;
} SiftScopeSpan;
#define SIFT_SPAN_ALL	((SiftScopeSpan) {.all = true})
typedef struct SiftScopeEntity
{
	void	   *arg;
	bool		(*live) (void *arg, uint32 gidx, uint32 row_ord);
	uint32		(*strides) (void *arg, uint32 gidx, const SiftTimeStride **s);
	uint32		(*scan_stride) (void *arg, uint32 gidx, uint32 stride, bool impure, int64 scope_key, SiftScopeNewest *out);
	bool		(*member_cube) (void *arg, int64 member, SiftScopeSpan span, SiftScopeCubeAcc *out);
	bool		(*part_dirty) (void *arg, uint64 part_gen);
	uint32		(*dead_count) (void *arg, uint32 gidx, uint32 *nrows);
	void		(*dead_rows) (void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map);
	void		(*granule_rows) (void *arg, uint32 gidx, SiftScopeRows *r, const uint8 **dead, const SiftScopeDictMap **map);
	bool		(*granule_cube) (void *arg, uint32 gidx, int32 month, SiftScopeCubeAcc *out, const SiftScopeDictMap **map);
	bool		(*owns) (void *arg, int64 member, int64 scope_key);
	bool		(*ring_zone) (void *arg, uint32 gidx, uint32 ring, int64 *min, int64 *max);
	uint32		(*scan_ring) (void *arg, uint32 gidx, uint32 ring, bool impure, int64 scope_key, int64 lo, int64 hi, SiftScopeNewest *out);
	bool		(*added_cube) (void *arg, int64 scope_key, SiftScopeSpan span, SiftScopeCubeAcc *out);
	uint32		(*added_months) (void *arg, int64 scope_key, const int32 **months);
	SiftScopeGone (*gone_cube) (void *arg, int64 scope_key, int32 month, SiftScopeCubeAcc *out);
	uint32		(*owns_count) (void *arg, int64 member, const int64 *keys, uint32 nkeys, bool semi);
	void		(*members_cubes) (void *arg, const int64 *members, uint32 n, SiftScopeSpan span, SiftScopeCubeAcc *out, bool *has);
	bool		(*old_owns) (void *arg, int64 member, int64 scope_key, bool *owns);
	bool		(*any_dirty) (void *arg);
	bool		meta_excl_covered;
} SiftScopeEntity;
#define sift_tstride_write ((void (*)(StringInfo out, uint32 ngranules, const uint32 *nstrides, const SiftTimeStride *const *strides)) sift_vtbl_f2_storage_host_pg[417])
#define sift_tstride_read ((bool (*)(const char *p, uint64 len, uint32 gidx, SiftTimeStride *out, uint32 *n)) sift_vtbl_f2_storage_host[14])
typedef struct SiftScopeQueryNeeds
{
	bool		minmax;			/* the query reads a MIN or MAX */
	int32		month;			/* SIFT_SCOPE_NO_MONTH: all time */
	bool		distinct;		/* the query reads a COUNT(DISTINCT) of a declared set */
	bool		dim_bins;		/* the query reads histogram bin counts over a dim or rollup */
	bool		has_need;		/* when true, only measures/dims/maps in need are read */
	SiftScopeNeedMask need;
	bool		unfiltered_excl; /* true when reading Live+Excluded merged on SIFT_SMETA_DUAL_EXCL */
} SiftScopeQueryNeeds;
typedef struct SiftScopeDeltaStats
{
	uint64		dead_total;
	uint32		granule_scans;	/* granules of a level-1 node that was rebuilt from its granules, a scan of their live rows when they have dead rows */
	uint32		node_descents;
	uint32		subtracted;		/* granules whose few dead rows were taken out */
	uint32		surgical;		/* granules replaced alone: their cube out, their live rows in */
	bool		aborted;
	bool		clean;			/* no part has a deletion vector: the cube of the key was returned as it is */
} SiftScopeDeltaStats;
typedef struct SiftPartGidxMap SiftPartGidxMap;
typedef struct SiftScopeMergeSrc
{
	const SiftScopeMeta *meta;
	uint32		gidx_shift;
	const SiftPartGidxMap *part_gidx_map;
	uint32		npart_gidx_map;
} SiftScopeMergeSrc;
typedef struct SiftScopeMergeJob
{
	const SiftScopeBuildSpec *spec;	/* the spec of every source; its output takes the object */
	const SiftScopePairMap *pm;
	const SiftScopePartMapEntry *parts;	/* the part map of the object */
	const uint64 *part_ids;				/* optional base partition id per part (parallel to parts) */
	uint32		nparts;
	const SiftScopeMergeSrc *src;	/* of disjoint granules */
	uint32		nsrc;
	uint64	   *peak_bytes;		/* optional: high-water mark of CurrentMemoryContext tree during merge */
	void		(*range_done) (void);
	void		(*await_ranges) (const struct SiftScopeMergeJob *job, void *arg);
	void	   *range_arg;
} SiftScopeMergeJob;
#define SIFT_SLC_MAX_STR		3
#define SIFT_SLC_MAX_VAL		2
typedef struct SiftScopeListCubeGroup
{
	uint16		parent_leaf;
	uint8		nstr;
	uint8		nval;
	uint8		complete;
	uint8		pad[3];
	uint16		str_leaf[SIFT_SLC_MAX_STR];
	uint16		val_leaf[SIFT_SLC_MAX_VAL];
	uint8		val_is_float[SIFT_SLC_MAX_VAL];
	uint8		pad2[2];
} SiftScopeListCubeGroup;
typedef struct SiftScopeListCubeHdr
{
	uint32		magic;
	uint16		version;
	uint16		ngroups;
	uint32		nkeys;
	uint32		nstrings;
	uint32		flags;
	uint32		pad;
	uint64		groups_off;
	uint64		dict_off;
	uint64		dict_bytes;
	uint64		key_dir_off;
	uint64		payload_off;
} SiftScopeListCubeHdr;
typedef struct SiftScopeListCubeCell
{
	uint8		group_idx;
	uint8		pad[3];
	int32		month;
	int32		str_id[SIFT_SLC_MAX_STR];
	uint64		elem_count;
	uint64		val_count[SIFT_SLC_MAX_VAL];
	double		val_sum[SIFT_SLC_MAX_VAL];
	double		val_min[SIFT_SLC_MAX_VAL];
	double		val_max[SIFT_SLC_MAX_VAL];
} SiftScopeListCubeCell;
extern bool sift_slc_read_header(const struct SiftScopeSection *sec, SiftScopeListCubeHdr *hdr, SiftScopeListCubeGroup *groups);
extern bool sift_slc_read_dict(const struct SiftScopeSection *sec, const SiftScopeListCubeHdr *hdr, uint32 **offs_out, char **data_out);
extern bool sift_slc_read_key(const struct SiftScopeSection *sec, const SiftScopeListCubeHdr *hdr, int64 scope_key, SiftScopeListCubeCell **cells_out, uint32 *ncells_out);
#define SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS	2048U
#define SIFT_SCOPE_DUE_PAIR_EDITS			1024U
typedef enum SiftScopeServeMode
{
	SIFT_SERVE_CLEAN_CUBE,
	SIFT_SERVE_DELTA_CUBE
} SiftScopeServeMode;
typedef struct SiftScopeReadMask
{
	uint32		n;				/* the granules of the summary; a granule at n or past it is one the summary does not know: it is read */
	uint64	   *want;
	uint64		kept;			/* granules with want set */
} SiftScopeReadMask;
#include "core/cachebudget.h"
#include "core/f2/meta.h"
#include "core/span.h"
#define SIFT_PEND_DEL_MAGIC		0x5044454CU		/* "PDEL" */
#define SIFT_PEND_DEL_SEALED	(UINT16_C(1) << 0)
#define SIFT_PEND_DEL_WAITING	(UINT16_C(1) << 5)
#define SIFT_PEND_DEL_WAIT_INDEX	(UINT16_C(1) << 6)
#define SIFT_PEND_DEL_WAIT_SLAB	(UINT16_C(1) << 7)
#define SIFT_PEND_DEL_WAIT_MASK	(SIFT_PEND_DEL_WAITING | SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB)
#define SIFT_PEND_DEL_PAGES_MASK	UINT16_C(0xFF00)
StaticAssertDecl((SIFT_PEND_DEL_WAIT_MASK & SIFT_PEND_DEL_PAGES_MASK) == 0, "waiting flags must preserve the reverse-chain count");
typedef struct SiftPendDelRec
{
	uint64		tid;			/* (block << 16) | offset */
	TransactionId xmax;
	CommandId	cmax;
} SiftPendDelRec;
StaticAssertDecl(sizeof(SiftPendDelRec) == 16, "SiftPendDelRec must be 16 bytes");
typedef struct SiftPendDelPageData
{
	uint32		magic;
	uint16		flags;
	uint16		nrecs;
	uint32		crc32c;
	union
	{
		BlockNumber next_blk;	/* a forward chain (flags bits 8..15 are 0): the newer page */
		BlockNumber prev_blk;	/* a reverse chain: the older page; flags bits 8..15 are the pages of the chain */
	};
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	SiftPendDelRec recs[FLEXIBLE_ARRAY_MEMBER];
} SiftPendDelPageData;
StaticAssertDecl(offsetof(SiftPendDelPageData, recs) == 32, "SiftPendDelPageData header is 32 bytes");
#define SIFT_PEND_DEL_CAP		((SIFT_PAGE_PAYLOAD - offsetof(SiftPendDelPageData, recs)) / sizeof(SiftPendDelRec))
typedef struct SiftXlPdAppend
{
	uint64		gen;
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	BlockNumber prev_blk;
	uint32		part_id;
	uint16		take;
	uint16		held;
	uint16		add_flags;
	uint16		is_new;
} SiftXlPdAppend;
StaticAssertDecl(sizeof(SiftXlPdAppend) == 40, "SiftXlPdAppend must be 40 bytes");
extern void sift_pd_apply(Page page, const SiftXlPdAppend *rec, const SiftPendDelRec *enc);
extern Buffer sift_pd_lock_page(Relation rel, BlockNumber blk, uint32 part_id, int lockmode);
extern void sift_pd_xlog_append(Relation rel, Buffer buf, const SiftXlPdAppend *rec, const SiftPendDelRec *enc);
typedef struct SiftMetaNew
{
	BlockNumber blk;
	uint64		gen;
} SiftMetaNew;
#define sift_pend_del_read ((SiftPendDelRec * (*)(Relation rel, uint64 part_id, BlockNumber head, int *n, BlockNumber **pages, int *npages)) sift_vtbl_f2_storage_host_pg[277])
extern SiftPendDelRec *sift_pend_del_read_live(Relation rel, uint64 part_id, BlockNumber head, int *n);
extern uint16 sift_pend_del_wait_reason(Relation rel, bool slab_busy);
extern void sift_pend_del_request_ready(Relation rel, uint64 part_id, const uint8 *key_lo);
extern void sift_pend_del_request_ready_at(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, bool head_ready);
#ifdef SIFT_TESTING
extern uint64 sift_pend_del_reads;
#endif
typedef struct SiftPendDelIndex
{
	uint64		tid_min;
	uint64		tid_max;
	uint64		blk_bloom;
	uint32		n;
	uint32		mask;			/* the slots of htab less one: a power of two, at least twice n */
	uint64	   *htab;			/* an address in the slot of its hash, 0 for a free one (an address has an offset, so is not 0) */
	bool		(*lookup) (void *, uint64);
	void	   *arg;
	const struct SiftPendDelIndex *parent;	/* a set built once for a scan (its transaction's staged deletes) that this one adds to; not owned */
} SiftPendDelIndex;
static inline SiftPendDelIndex *
sift_pdel_lookup(bool (*lookup) (void *, uint64), void *arg)
{
	sift_phase_visit(sift_resource_id(col_stage_delete, pdel_lookup_visits, count));
	if (lookup == NULL)
		return NULL;
	SiftPendDelIndex *px = palloc0(sizeof(*px));
	px->lookup = lookup;
	px->arg = arg;
	px->tid_max = px->blk_bloom = PG_UINT64_MAX;
	return px;
}
extern SiftPendDelIndex *sift_pdel_idx_build(const uint64 *tids, int n);
extern void sift_pdel_idx_release(SiftPendDelIndex *px, const SiftPendDelIndex *parent);
static inline bool
sift_pdel_idx_may_hit_granule(const SiftPendDelIndex *px, const SiftTidIndexEntry *ix)
{
	return ix->tid_max >= px->tid_min && ix->tid_min <= px->tid_max && (ix->blk_bloom & px->blk_bloom) != 0;
}
static inline bool
sift_pdel_idx_has(const SiftPendDelIndex *px, uint64 tid)
{
	for (; px != NULL; px = px->parent)
	{
		if (px->lookup != NULL)
			return px->lookup(px->arg, tid);
		for (uint32 slot = (uint32) ((tid * UINT64CONST(0x9E3779B97F4A7C15)) >> 32) & px->mask; px->htab[slot] != 0; slot = (slot + 1) & px->mask)
			if (px->htab[slot] == tid)
				return true;
	}
	return false;
}
#endif /* SIFT_PEND_DEL_H */
