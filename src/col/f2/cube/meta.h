/*
 * col/f2/cube/meta.h - the immutable scope summary, storing each key's aggregates once. Portable (core/host.h only).
 *
 *   level 0   a granule that holds one member is pure: its own pre-aggregate cube serves every key that owns the member, no bytes are
 *             stored; a granule that holds several members stores one thin slice cube for each (granule, key) it only partly belongs to
 *   level 1   16..64 granule refs of one key, merged into an all-time cube and one cube per calendar month, with the member bounds
 *   level 2   one root per key: the merged cubes of its level-1 nodes, so a whole-key or one-month aggregate is one lookup
 *   top-k     the newest 64 rows of every key, and for every key the granules of each month, newest month first
 *
 * The object is a byte string: sections, then the section directory, then a trailer. It is built by appending only (no temporary file) and
 * read in place. SiftScopeGranSource and SiftScopeEntity callbacks provide storage and entity I/O.
 */
#ifndef SIFT_COL_SCOPE_META_H
#define SIFT_COL_SCOPE_META_H
#include "core/host.h"
#include "core/f2/col_delta/ordinals.h"
#include "core/popcount.h"
#include "col/f2/part/tags.h"
#include "col/f2/cube/list_meas.h"
#include "col/f2/cube/map_meas.h"
#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/granule/tstride.h"
typedef __int128 SiftCI128 __attribute__((aligned(8)));
typedef struct SiftScopeMeta SiftScopeMeta;
#define SIFT_SCOPE_META_MAGIC		0x53434D36U
#define SIFT_SCOPE_META_VER			2
#define SIFT_SCOPE_META_VER_V3		3
/* bit 0 is retired and never written */
#define SIFT_SMETA_CODED_MEM		(1U << 1)
#define SIFT_SMETA_TWO_HOP			(1U << 2)
#define SIFT_SMETA_CLUSTERED_11		(1U << 3)	/* rows stored by key, every member has one key */
#define SIFT_SMETA_TOPK_WIDE		(1U << 4)
#define SIFT_SMETA_MULTISET			(1U << 5)
#define SIFT_SMETA_NULL_FILTERED	(1U << 6)	/* the cubes and rings hold only the rows whose null_filter leaf is NULL (the live rows of a soft-delete column); reserved[1] is that leaf */
#define SIFT_SMETA_CLUSTERED_PP		(1U << 7)	/* rows stored by the first (smallest) key of their member; a member may have more keys */
#define SIFT_SMETA_MULTI_TOPK		(1U << 8)	/* the ring of a key is followed by the rings of the extra order leaves */
#define SIFT_SMETA_VAR_TOPK			(1U << 9)	/* a ring holds only its set entries: SEC_SCOPE_TOPK has no zero slots (every object this code writes) */
#define SIFT_SMETA_TOPK_DELTA		(1U << 10)	/* a ring stores its first time raw and each next as the step down from the one before: the steps are small, the objects compress (every object this code writes) */
#define SIFT_SMETA_MAP_MEAS		(1U << 11)
#define SIFT_SMETA_OFF64		(1U << 12)	/* monthmap_off high 32 bits in SiftScopeL2Root.reserved1[1] */
#define SIFT_SMETA_DICT64		(1U << 13)	/* SEC_SCOPE_DICT uses uint64 offsets */
#define SIFT_SMETA_DUAL_EXCL	(1U << 14)	/* primary holds Live (excl IS NULL), SEC_SCOPE_EXCL holds sparse Excluded (excl IS NOT NULL) */
#define SIFT_SMETA_ENTITY_MONTH	(1U << 15)	/* SEC_SCOPE_ENTITY_MONTH shared per-entity monthly summary is present */
/* bit 16 is retired and never written */
#define SIFT_SMETA_L0_OFF64		(1U << 17)	/* SEC_SCOPE_L0_SLICE footer carries uint32 hi[nl0_slices] */
#define SIFT_SMETA_L1_OFF64		(1U << 18)	/* SEC_SCOPE_L1 footer carries uint32 hi[nl1_nodes] */
#define SIFT_SMETA_DSETS		(1U << 19)	/* cubes carry SiftScopeDSet[0] */
#define SIFT_SMETA_LIST_MEAS	(1U << 20)
#define SIFT_SMETA_L1_MEAS_ONLY		(1U << 21)	/* Format 2.1: L1 node cubes omit dims, rollups, and dsets (measure-only) */
#define SIFT_SMETA_L2_ONLY			(1U << 22)
#define SIFT_SMETA_PART_ALIGNED		(1U << 23)	/* L1 nodes do not cross base partition boundaries; SEC_SCOPE_PART_OWNER present */
#define SIFT_SMETA_NATIVE_V3		(1U << 24)	/* Format 2.3 native partition-local ScopeRootV3 (0x041C/0x041D/0x0422) */
#define SIFT_SMETA_CLUSTERED		(SIFT_SMETA_CLUSTERED_11 | SIFT_SMETA_CLUSTERED_PP)
/* A scope that is not asked to cluster is clustered by primary key when at least this share of its members has one key */
#define SIFT_SCOPE_PP_AUTO_PCT		75
#define SIFT_SCOPE_TOPK_RINGS_CAP	4			/* ring 0 is the time leaf, rings 1..3 the extra order leaves */
#define SIFT_SCOPE_RING_NONNULL_PCT	50			/* an order leaf is a ring candidate when at least this share of its rows is not NULL */
#define SIFT_SCOPE_RING_RISING_PCT	80			/* an integer leaf is a ring candidate when at least this share of its granule zones start above the zone before */
#define SIFT_SCOPE_SECTIONS_CAP		32
/* SiftScopeGranRef.slice_id: a level-0 slice below SIFT_SCOPE_INLINE_SCAN; PURE_GRANULE: the key owns the whole granule; INLINE_SCAN: it owns fewer than SIFT_SCOPE_MIN_SLICE_ROWS rows, no slice is stored and a read of them decodes the rows */
#define SIFT_SCOPE_PURE_GRANULE		UINT32_MAX
#define SIFT_SCOPE_INLINE_SCAN		(UINT32_MAX - 1U)
#define SIFT_SCOPE_MIN_SLICE_ROWS	32

/* The rows a key must own in a granule of nrows for its slice to be stored: the floor on small granules (<= 512 rows), or a quarter of a large granule (at most 3 slices per 8192-row granule) */
static inline uint32
sift_scope_min_slice_rows(uint32 nrows)
{
	return nrows <= 512 ? SIFT_SCOPE_MIN_SLICE_ROWS : Max(SIFT_SCOPE_MIN_SLICE_ROWS, nrows / 4);
}
#define SIFT_SCOPE_REF_SLICED(id)	((id) < SIFT_SCOPE_INLINE_SCAN)
#define SIFT_SCOPE_UNASSIGNED_KEY	INT64_MIN
#define SIFT_SCOPE_NO_MONTH			INT32_MIN

#define SIFT_SCOPE_L1_MIN			16
#define SIFT_SCOPE_L1_CAP			64
#define SIFT_SCOPE_EXACT_MEMBERS	32
#define SIFT_SCOPE_MEMBERS_BATCH	256
#define SIFT_SCOPE_BUILD_MEM_MIN	(16 * 1024 * 1024)
#define SIFT_SCOPE_BUILD_MEM_DEF	(64 * 1024 * 1024)
#define SIFT_SCOPE_DIMS_CAP			8
#define SIFT_SCOPE_DIM_GROUPS		4096
#define SIFT_SCOPE_ROLLUPS_CAP		4
#define SIFT_SCOPE_RDIMS_CAP		6
#define SIFT_SCOPE_ROLLUP_TUPLES	4096
#define SIFT_SCOPE_DSETS_CAP		4
#define SIFT_SCOPE_DSET_CAP			65536

#define SIFT_SCUBE_LZ4				(1U << 0)
#define SIFT_SCUBE_HAS_DSETS		(1U << 1)
#define SIFT_SCUBE_HAS_ROLLUP		(1U << 2)
#define SIFT_SCUBE_MINMAX			(1U << 3)
#define SIFT_SCUBE_SPARSE_DIM		(1U << 4)
#define SIFT_SCUBE_DIM_BINS			(1U << 5)
#define SIFT_SCUBE_NULL_LEAVES		(1U << 6)
#define SIFT_SCUBE_COLUMNS			(1U << 7)
#define SIFT_SCUBE_DSET_FRAME		(1U << 8)
#define SIFT_SCUBE_EXTERNAL_DSETS	(1U << 9)
#define SIFT_SCUBE_EXTERNAL_GROUPS	(1U << 10)
#define SIFT_SCUBE_EXTREMA_COUNTS	(1U << 11)
#define SIFT_SCUBE_FLOAT_BITS		(1U << 12)
#define SIFT_SCUBE_COMPACT			(1U << 13)	/* varint cube header + compact day-aligned timestamps */
#define SIFT_SCUBE_KNOWN			(SIFT_SCUBE_LZ4 | SIFT_SCUBE_HAS_DSETS | SIFT_SCUBE_HAS_ROLLUP | SIFT_SCUBE_MINMAX | SIFT_SCUBE_SPARSE_DIM | SIFT_SCUBE_DIM_BINS | SIFT_SCUBE_NULL_LEAVES | SIFT_SCUBE_COLUMNS | SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS | SIFT_SCUBE_FLOAT_BITS | SIFT_SCUBE_EXTREMA_COUNTS | SIFT_SCUBE_COMPACT)
#define SIFT_SCUBE_LZ4_MIN			256
/* what sift_scube_sub could not keep exact */
#define SIFT_SUB_BOUNDS				1		/* a minimum, maximum or time bound may have been one of the subtracted rows' */
#define SIFT_SUB_DSETS				2		/* a distinct set may still hold an id that only the subtracted rows had */
#define SIFT_SUB_FLOAT				4		/* a float8 sum cancelled to a small share of what it was, or is not a number */

#define SIFT_L1_HAS_BLOOM			(1U << 0)
#define SIFT_L1_HAS_IMPURE			(1U << 1)
#define SIFT_L1_ALL_PURE			(1U << 2)
#define SIFT_L1_HAS_MONTHS			(1U << 3)
/* bit 4 is retired and never written */
#define SIFT_L1_MONTHS_FROM_DAYS	(1U << 7)	/* measure-only L1 months are derived from L1 days; month_dir_off/nmonths omitted */

#define SIFT_L2_SINGLE_L1			(1U << 0)
#define SIFT_L2_HAS_TOPK			(1U << 1)
#define SIFT_L2_HAS_MONTHMAP		(1U << 2)
#define SIFT_L2_HAS_MONTHS			(1U << 3)
/* bit 4 is retired and never written */
#define SIFT_L2_NULL_TIME_KNOWN		(1U << 6)
#define SIFT_L2_HAS_NULL_TIME		(1U << 7)
#define SIFT_L2_TOPK_PARTIAL		(1U << 5)

#define SIFT_SCOPE_TOPK_CAP			64
#define SIFT_GRANULE_ROW_BITS	13
#define SIFT_GRANULE_ROW_MASK		((1U << SIFT_GRANULE_ROW_BITS) - 1U)
#define SIFT_TOPK_COMPACT_GRANS		(1U << 19)		/* granules a 4-byte ring location can name: past this the object uses the wide ring */

#define SIFT_MMAP_BITSET			(1U << 0)
#define SIFT_MMAP_LIST16			(1U << 1)
#define SIFT_MMAP_LIST32			(1U << 2)

#define SIFT_SCOPE_DELTA_GRAN_MAX	1024
#define SIFT_SCOPE_DELTA_GRAN_PCT	5
#define SIFT_SCOPE_DELTA_NODE_MAX	512
#define SIFT_SCOPE_DELTA_ROOT_MAX	2048
/* The rows a read decodes to answer for the snapshot what the object does not hold (added rows) or holds too many (inserters not settled): a tenth of the object's, at least 16,384, at most 2^22 (4,194,304); and the pending deletes it looks up */
#define SIFT_SCOPE_OVERLAY_PCT		10
#define SIFT_SCOPE_OVERLAY_MIN_ROWS	16384
#define SIFT_SCOPE_OVERLAY_MAX_ROWS	(4 << 20)
#define SIFT_SCOPE_PATCH_MEMBERS	64

/* ---------------------------------------------------------------------------
 * 1. On-disk records
 * ------------------------------------------------------------------------- */
#include "col/f2/cube/record.h"

/* ---------------------------------------------------------------------------
 * 2. Cubes
 * ------------------------------------------------------------------------- */

/* A rollup: the cells of the combinations of the values of nd of the cube's dims */
typedef struct SiftScopeRollupDef
{
	uint8		nd;
	uint8		dim[SIFT_SCOPE_RDIMS_CAP];
} SiftScopeRollupDef;

typedef struct SiftScopeShape
{
	uint16		nmeas;
	uint16		ndims;
	uint32		float_meas;		/* bit per measure: its value is the bit pattern of a float8 */
	uint32		bin_meas;		/* bit per measure: leaf[m].bin_n[5] holds counts for the 5 disjoint bins around the cuts its rows were added with */
	uint8		nrollups;		/* declared rollups: rollup[0..nrollups) */
	uint8		ndsets;			/* declared distinct-id sets: COUNT(DISTINCT) of the rows of the cube without a scan */
	bool		minmax;			/* the groups of the dims and rollups also keep the minimum and maximum of each measure */
	bool		dim_bins;		/* the groups of the dims and rollups also keep bin_n[5] for measures in bin_meas */
	SiftScopeRollupDef rollup[SIFT_SCOPE_ROLLUPS_CAP];
} SiftScopeShape;

#define SIFT_SLA_FLOAT				1
#define SIFT_SLA_SUMSQ_OVF			2
#define SIFT_SLA_SKIP				4
#define SIFT_SLA_BINS				8

typedef struct SiftScopeNeedMask
{
	uint32		meas_mask;
	uint32		dim_mask;
	uint32		map_mask;
	uint16		rollup_mask;
	uint8		dset_mask;
	bool		distinct;
	bool		dim_bins;
} SiftScopeNeedMask;

#define SIFT_SCOPE_NEED_ALL ((SiftScopeNeedMask) {.meas_mask = UINT32_MAX,.dim_mask = UINT32_MAX,.map_mask = UINT32_MAX,.rollup_mask = UINT16_MAX,.dset_mask = UINT8_MAX,.distinct = true,.dim_bins = true})

typedef __int128 SiftCI128_a8 __attribute__((aligned(8)));

typedef struct SiftScopeLeafAgg
{
	SiftCI128_a8 sum;
	SiftCI128_a8 sumsq;
	uint64		nnull;
	int64		min, max;		/* float8 bits for a float measure; meaningful when non-NULL */
	uint64		min_cnt, max_cnt;	/* exact multiplicities; 0 = unknown */
	double		sum_f;
	uint64		bin_n[5];
	uint16		zflags;
} SiftScopeLeafAgg;

typedef struct SiftScopeGroupM
{
	uint64		nn;
	union
	{
		SiftCI128_a8 sum;
		double		sum_f;
	};
} SiftScopeGroupM;

/* Per-measure min/max stored right after SiftScopeGroupM[nmeas] when shape.minmax is true */
typedef struct SiftScopeGroupExt
{
	int64		min, max;		/* meaningful when shape.minmax and nn > 0; float8 bits for float */
	uint64		min_cnt, max_cnt;	/* exact multiplicities; 0 = unknown */
} SiftScopeGroupExt;

/* Per-binned-measure histogram bin counts stored right after SiftScopeGroupExt[nmeas] (or GroupM[nmeas]) when shape.dim_bins is true */
typedef struct SiftScopeGroupBins
{
	uint64		bin_n[5];
} SiftScopeGroupBins;

typedef struct SiftScopeGroup
{
	int64		key;
	uint64		cnt;
	SiftScopeGroupM m[FLEXIBLE_ARRAY_MEMBER];
} SiftScopeGroup;

/* A dim (nk 1, records are SiftScopeGroup) or a rollup (nk values of its dims): ngroups records of the size the shape and nk give, ascending by key */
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

/* The ids of the rows of a cube for one declared set, ascending; sorted..n is unsorted tail */
typedef struct SiftScopeDSet
{
	uint32		n;
	uint32		sorted;
	uint32		cap;
	int64	   *ids;
	bool		overflow;
} SiftScopeDSet;

typedef struct SiftScopeCubeAcc
{
	SiftScopeShape shape;
	uint64		row_count;
	int64		time_min, time_max;
	uint64		time_nn, time_min_cnt, time_max_cnt;
	bool		has_time;
	bool		partial;		/* true if optional dsets or groups were skipped on read; must not be serialized */
	uint32		null_leaves;	/* build groups omit these all-NULL measures from leaf, in measure order */
	SiftScopeLeafAgg *leaf;
	SiftScopeDim dim[SIFT_SCOPE_DIMS_CAP];
	SiftScopeDim rollup[SIFT_SCOPE_ROLLUPS_CAP];
	SiftScopeDSet *dset[SIFT_SCOPE_DSETS_CAP];
} SiftScopeCubeAcc;

extern void sift_scube_merge_leaves(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src);

/* part-local dictionary code -> canonical code, for the dims that are dictionary-coded text (NULL entry: the key is a value) */
typedef struct SiftScopeDictMap
{
	const uint32 *map[SIFT_SCOPE_DIMS_CAP];
	uint32		nmap[SIFT_SCOPE_DIMS_CAP];
} SiftScopeDictMap;

typedef enum SiftScopeDimKind
{
	SIFT_SDIM_INT = 0,
	SIFT_SDIM_DICT = 1,
	SIFT_SDIM_KEY_EXISTS = 2,
	SIFT_SDIM_ARR_FLAGS = 3
} SiftScopeDimKind;

typedef struct SiftScopeDayEntry
{
	int32		day_id;
	uint32		slot;
	uint64		row_count;
	int64		time_min, time_max;
	uint32		time_nn, time_min_cnt, time_max_cnt;
	bool		has_time;
} SiftScopeDayEntry;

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

typedef struct SiftScopeYearEntry
{
	int32		year;
	SiftScopeCubeAcc cube;
} SiftScopeYearEntry;

typedef struct SiftScopeYearTable
{
	uint32		n;
	uint32		cap;
	SiftScopeYearEntry *e;
} SiftScopeYearTable;

typedef struct SiftScopeMonthEntry
{
	int32		month_id;
	SiftScopeCubeAcc cube;
} SiftScopeMonthEntry;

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

/* meas_null[m][row]: 0 non-NULL, 1 SQL NULL, 2 aside/exception value (NaN, Infinity, wide numeric) */
#define SIFT_MEAS_ASIDE				2

/* The rows of a granule (or of a part of it): the leaves the cubes and the ring read */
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
	uint32		first_owned_row; bool has_first_owners; const void *first_owners_pm; uint64 first_owners_pos, first_owners_end;
} SiftScopeRows;

/* A value of a time leaf in microseconds: unit is a day for a date, whose infinities (and days no timestamp reaches) become DT_NOBEGIN and DT_NOEND */
static inline int64
sift_scope_scale_time(int64 v, int64 unit)
{
	return v < PG_INT64_MIN / unit ? PG_INT64_MIN : v > PG_INT64_MAX / unit ? PG_INT64_MAX : v * unit;
}

/* A bucket that holds PG_INT64_MIN or PG_INT64_MAX holds no finite timestamp: its start is DT_NOBEGIN or DT_NOEND, the value of its rows */
extern int32 sift_scope_month_of(int64 pg_timestamp);
/* A month's start is its label (date_trunc's, the base of its days): +infinity for the month of +infinity, whose first instant is finite; its end holds +infinity (sift_scope_ends_by) */
extern int64 sift_scope_month_first(int32 month_id);
extern int64 sift_scope_month_start(int32 month_id);
extern int64 sift_scope_month_end(int32 month_id);
extern int32 sift_scope_day_of(int64 pg_timestamp);
extern int64 sift_scope_day_start(int32 day_id);
extern int64 sift_scope_day_end(int32 day_id);
extern int32 sift_scope_year_of(int32 month_id);
extern int64 sift_scope_year_start(int32 year);
extern int64 sift_scope_year_end(int32 year);
/* Month cells are UTC months: a read by local month of a timestamptz asks sift_scope_monthmap_tz_safe(zoned, tz_is_utc) first, and when it is false takes only the cells sift_scope_months_inside gives and scans the rest. The ring/month map of ORDER BY ts LIMIT needs no guard */
extern bool sift_scope_monthmap_tz_safe(bool zoned, bool tz_is_utc);
extern bool sift_scope_months_inside(int64 lo, int64 hi, int32 *first, int32 *last);
extern void sift_scube_init(SiftScopeCubeAcc *a, SiftScopeShape shape);
/* An empty cube over the caller's leaf[shape.nmeas]: never given to sift_scube_free */
extern void sift_scube_view(SiftScopeCubeAcc *a, SiftScopeShape shape, SiftScopeLeafAgg *leaf);
/* The cube of a read that found no rows: every measure a reader asks for is zero; never freed */
extern const SiftScopeCubeAcc *sift_scube_none(void);
extern void sift_scube_clear(SiftScopeCubeAcc *a);
extern void sift_scube_free(SiftScopeCubeAcc *a);
extern void sift_scube_free_tables(SiftScopeCubeAcc *a);
extern void sift_scube_flatten_leaves(SiftScopeCubeAcc *a);
extern void sift_scube_copy(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src);
/* A cube read in key order has its tables ascending: building leaves one append-only and hashed, and this puts it right (no change to what the cube holds) */
extern void sift_scube_sort(const SiftScopeCubeAcc *a);
extern Size sift_scube_bytes(const SiftScopeCubeAcc *a);
extern void sift_scube_add_rows(SiftScopeCubeAcc *a, const SiftScopeRows *r, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map, const double (*bin_cut)[2]);
extern void sift_scube_add_row(SiftScopeCubeAcc *a, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map, const double (*bin_cut)[2]);
extern void sift_scube_merge(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map);
/* Subtracts src (a cube of rows dst holds); returns the SIFT_SUB_* bits of what dst can no longer say exactly (0: all of it) */
extern uint32 sift_scube_sub(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src);
extern uint32 sift_scube_sub_masked(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, SiftScopeNeedMask need);
/* The distinct ids of declared set d, and the cells of rollup r (and the rows of one of them) */
extern uint32 sift_scube_distinct(const SiftScopeCubeAcc *a, uint32 d);
extern const int64 *sift_scube_dset_ids(const SiftScopeCubeAcc *a, uint32 d, uint32 *n);
extern void sift_scube_dset_append(SiftScopeCubeAcc *a, uint32 d, const int64 *ids, uint32 n);
extern uint32 sift_scube_rollup_cells(const SiftScopeCubeAcc *a, uint32 r);
extern uint64 sift_scube_rollup_rows(const SiftScopeCubeAcc *a, uint32 r, const int64 *tuple);
extern bool sift_scube_equal(const SiftScopeCubeAcc *a, const SiftScopeCubeAcc *b);
/* Equal but for the parts a subtraction cannot keep (SIFT_SAME_*: the time bounds, the minimums and maximums, the distinct sets) */
#define SIFT_SAME_TIME				1
#define SIFT_SAME_EXTREMES			2
#define SIFT_SAME_DSETS				4
extern bool sift_scube_same(const SiftScopeCubeAcc *a, const SiftScopeCubeAcc *b, uint32 ignore);
extern void sift_scube_write(StringInfo out, const SiftScopeCubeAcc *a);
extern bool sift_scube_read(const char *p, uint32 len, SiftScopeCubeAcc *a);
extern void sift_scube_dump(StringInfo out, const SiftScopeCubeAcc *a);
extern bool sift_scube_undump(const char *p, uint32 len, SiftScopeCubeAcc *a);
extern bool sift_scube_read_bytes(const char *p, uint32 len, SiftScopeCubeAcc *a, bool distinct, bool dim_bins);
extern bool sift_scube_read_leaf_nn(const char *p, uint32 len, uint32 meas_mask, uint64 *row_count_out, uint64 *nnull_out, uint16 *zflags_out, uint16 *nmeas_out);
extern const SiftScopeGroup *sift_scube_group(const SiftScopeCubeAcc *a, uint32 dim, int64 key);

extern void sift_smonth_init(SiftScopeMonthTable *t);
extern void sift_smonth_free(SiftScopeMonthTable *t);
extern void sift_smonth_clear(SiftScopeMonthTable *t);
extern SiftScopeCubeAcc *sift_smonth_get(SiftScopeMonthTable *t, int32 month_id, SiftScopeShape shape);
extern const SiftScopeCubeAcc *sift_smonth_find(const SiftScopeMonthTable *t, int32 month_id);
extern void sift_smonth_sort(const SiftScopeMonthTable *t);
extern void sift_smonth_merge_cube(SiftScopeMonthTable *t, SiftScopeShape shape, int32 month_id, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map);
extern void sift_smonth_add_rows(SiftScopeMonthTable *t, SiftScopeShape shape, const SiftScopeRows *r, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map, const double (*bin_cut)[2]);
extern void sift_smonth_merge(SiftScopeMonthTable *dst, SiftScopeShape shape, const SiftScopeMonthTable *src, const SiftScopeDictMap *map);
extern Size sift_smonth_bytes(const SiftScopeMonthTable *t);

extern void sift_sday_init(SiftScopeDayTable *t);
extern void sift_sday_free(SiftScopeDayTable *t);
extern void sift_sday_clear(SiftScopeDayTable *t);
extern void sift_sday_sort(const SiftScopeDayTable *t);
extern void sift_sday_write_cube(const SiftScopeDayTable *t, uint32 idx, StringInfo out);
extern void sift_sday_merge_cube(SiftScopeDayTable *t, SiftScopeShape shape, int32 day_id, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map);
extern void sift_sday_add_rows(SiftScopeDayTable *t, SiftScopeShape shape, const SiftScopeRows *r, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map, const double (*bin_cut)[2]);
extern void sift_sday_merge(SiftScopeDayTable *dst, SiftScopeShape shape, const SiftScopeDayTable *src, const SiftScopeDictMap *map);
extern Size sift_sday_bytes(const SiftScopeDayTable *t);
extern void sift_syear_from_months(SiftScopeYearTable *y, SiftScopeShape shape, const SiftScopeMonthTable *months);
extern void sift_syear_free(SiftScopeYearTable *y);
extern uint64 sift_scope_inline_pool_cap(uint64 maint_eighth);

/* ---------------------------------------------------------------------------
 * 3. The pair map
 * ------------------------------------------------------------------------- */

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
	/* a patch (sift_spm_patched): own tables hold only the members of tomb_members, the rest is base's; keys past base_nkeys are extra_keys; read it through sift_spm_owners and sift_spm_key_of */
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

extern SiftScopeOwners sift_spm_owners(const SiftScopePairMap *pm, int64 member);
extern bool sift_spm_next(SiftScopeOwners *it, uint32 *ord);

/* pairs is sorted in place; multiset keeps the repeated pairs (a member of the relation twice counts twice) */
extern SiftScopePairMap *sift_spm_build(SiftScopeMemberKey *pairs, uint64 n, bool multiset);
extern void sift_spm_free(SiftScopePairMap *pm);
/* A patch of pm (borrowed, never copied) with the pairs of members (ascending, distinct) replaced by now (by member, then key), for the reads of one statement only, never for a build or refresh */
extern SiftScopePairMap *sift_spm_patched(const SiftScopePairMap *pm, const int64 *members, uint32 nm, const SiftScopeMemberKey *now, uint32 nnow);
extern bool sift_spm_find(SiftScopePairMap *pm, int64 member, uint64 *lo, uint64 *hi);
extern int64 sift_spm_key_of(const SiftScopePairMap *pm, uint32 ord);
extern bool sift_spm_owns_key(const SiftScopePairMap *pm, int64 member, int64 key);
extern bool sift_spm_range_hits(const SiftScopePairMap *pm, int64 lo, int64 hi);
extern int32 sift_spm_key_ordinal(const SiftScopePairMap *pm, int64 scope_key);
/* A key whose pairs changed and the members that were added to it or taken out (ascending, distinct) */
typedef struct SiftScopeDirty
{
	int64		key;
	const int64 *members;
	uint32		nmembers;
	const int64 *held;			/* members whose pairs stay and whose rows changed in the granules of SiftScopeBuildSpec.held_hits */
	uint32		nheld;
} SiftScopeDirty;

/* A granule (global index) where rows of a member changed */
typedef struct SiftScopeRowHit
{
	int64		member;
	uint32		granule;
} SiftScopeRowHit;

typedef struct SiftScopeRowHits
{
	SiftScopeRowHit *v;
	uint32		n;
	uint32		cap;
} SiftScopeRowHits;

extern int	sift_scope_row_hit_cmp(const void *a, const void *b);

/* The keys whose members differ between two snapshots of the pairs (ascending, palloc'd; the count is returned): the keys to refresh */
extern uint32 sift_spm_diff_keys(const SiftScopePairMap *a, const SiftScopePairMap *b, int64 **keys);
/* The same keys with their changed members, one entry for each key ascending */
extern uint32 sift_spm_diff(const SiftScopePairMap *a, const SiftScopePairMap *b, SiftScopeDirty **dirty);
/* A clustered scope allows one key a member: the first member that has two, or false */
extern bool sift_spm_first_multi(const SiftScopePairMap *pm, int64 *member);
/* The first (smallest) key of a member, SIFT_SCOPE_UNASSIGNED_KEY when it has none; *multi: it has more than one */
extern int64 sift_spm_primary_key(SiftScopePairMap *pm, int64 member, bool *multi);
/* The share of the members of the pair map that have exactly one key, in percent (100 when it has no member) */
extern uint32 sift_spm_single_pct(const SiftScopePairMap *pm);
/* The clustering a scope that asks for one gets: SIFT_SMETA_CLUSTERED_11 when no member has two keys, else SIFT_SMETA_CLUSTERED_PP */
extern uint32 sift_spm_cluster_flags(const SiftScopePairMap *pm);
/* The clustering a scope gets by default: sift_spm_cluster_flags when at least SIFT_SCOPE_PP_AUTO_PCT percent of the members have one key, else 0 (always 0 for the pairs of a multiset) */
extern uint32 sift_spm_cluster_auto(const SiftScopePairMap *pm);

/* ---------------------------------------------------------------------------
 * 4. The sources of a build: the granules of the entity parts
 * ------------------------------------------------------------------------- */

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

/* A run of rows of a clustered granule that one entity has under one key: what the entity route is made of */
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

/* What the build reads of a granule. head: the zones. cube: its pre-aggregate cube. tail_ring: the newest rows of a ring's order leaf, at most max. rows: the member, time, cube and ordered leaves, for an impure granule. runs: the (entity, key) runs of a clustered granule */
typedef struct SiftScopeGranSource
{
	void	   *arg;
	void		(*head) (void *arg, uint32 gidx, SiftScopeGranHead *h);
	void		(*cube) (void *arg, uint32 gidx, SiftScopeGranCube *c);
	uint32		(*tail_ring) (void *arg, uint32 gidx, uint32 ring, uint32 max, SiftScopeTail *out);
	void		(*rows) (void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map);
	uint32		(*runs) (void *arg, uint32 gidx, SiftEntHome *out);
	void		(*member_mask) (void *arg, const int64 *members, uint32 n, uint32 first, uint32 ng, bool *keep);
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

#define EM_HLL_BITS 11
#define EM_HLL_M (1U << EM_HLL_BITS)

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
	bool		partial, multi_part_ids;
	uint32		key_shard_id;		/* when key_shard_n > 1: only accumulate keys with ord % key_shard_n == key_shard_id */
	uint32		key_shard_n;		/* 0 or 1: all keys (unsharded) */
	uint8      *em_hll;
	volatile uint32 *em_dropped;	/* optional shared parallel abort flag for entity_month */
	uint64	   *end_peak_bytes;		/* optional peak bytes of build context tree during build_end */
	int64	  **dirty_keys_out;		/* optional out: sorted keys rewritten by partial refresh (NULL on full rebuild) */
	uint32	   *ndirty_keys_out;
	bool		(*rebuild_cost) (void *arg, const int64 *keys, uint32 nkeys, uint64 reread, uint64 live);
	void	   *rebuild_arg;
	bool	   *defer_rebuild;		/* optional out: signal caller to run parallel full rebuild instead of serial compact_full_rebuild */
	const char **defer_rebuild_reason;	/* optional out: reason when *defer_rebuild is set (available in release builds) */
	bool		remapped_compaction;	/* true when lineage handoff remapped unchanged granules of a compacted part */
	const struct SiftScopeAbsorbed *absorbed;	/* the deleted rows the source leaves out and the object records (cube/absorbed.h), NULL: none */
	const SiftScopeGranSource *old_src;	/* a repair: the rows the old object counts, NULL: those of the source */
	const SiftScopeRowHit *held_hits;	/* the granules where the rows of the held members of the dirty keys changed, by member */
	uint32		nheld_hits;
	const struct SiftScopePartSource *source;
} SiftScopeBuildSpec;

typedef struct SiftScopeBuild SiftScopeBuild;

extern SiftScopeBuild *sift_scope_build_begin(const SiftScopeBuildSpec *spec, SiftScopePairMap *pm);
/* What a build of shape keeps of each key it has seen until its end, whatever its budget: a builder that sees nkeys keys needs nkeys times this */
extern Size sift_scope_build_key_bytes(SiftScopeShape shape, bool timed);
/* Registers the next entity part and returns the global index of its granule 0 */
extern uint32 sift_scope_build_add_part(SiftScopeBuild *b, uint64 part_gen, uint32 ngranules);
extern uint32 sift_scope_build_add_part_owned(SiftScopeBuild *b, uint64 part_gen, uint32 ngranules, uint64 part_id);
extern void sift_scope_build_set_last_phys_first(SiftScopeBuild *b, uint32 phys_first);
/* The canonical codes of the n strings of a part's dictionary, in the order of its local codes (the map of SiftScopeGranCube) */
extern const uint32 *sift_scope_dict_map(SiftScopeBuild *b, uint32 n, const char *const *strs);
/* Continues the canonical dictionary of an object: its codes stay valid */
extern void sift_scope_build_seed_dict(SiftScopeBuild *b, const SiftScopeMeta *old);
/* Pre-seeds canonical dictionary strings in exact code order 0..n-1 */
extern void sift_scope_build_seed_strs(SiftScopeBuild *b, const char *const *strs, const uint32 *lens, uint32 n);
/* The hook of a granule just finished (plain CREATE INDEX: the source holds hot arrays) and the pass over cold parts (CREATE INDEX CONCURRENTLY) */
extern void sift_scope_build_on_granule(SiftScopeBuild *b, const SiftScopeGranSource *src, uint32 gidx);
extern bool sift_scope_build_reports_granule(const SiftScopeBuild *b, uint32 gidx);
extern void sift_scope_build_pass2(SiftScopeBuild *b, const SiftScopeGranSource *src);

/* The granules a key takes in a rebuild of some of its nodes: for the key of ordinal k of the pair map, gidx[off[k]..off[k + 1]) ascending */
typedef struct SiftScopeGranMask
{
	const uint32 *off;
	const uint32 *gidx;
	uint32		all_lo;			/* and every key takes the granules of [all_lo, all_hi) */
	uint32		all_hi;
} SiftScopeGranMask;

/* Limits the build to the granules of the mask (a granule of a key outside its list is not the key's), and passes over gidx[0..n) ascending only */
extern void sift_scope_build_set_mask(SiftScopeBuild *b, const SiftScopeGranMask *mask);
extern void sift_scope_build_pass_list(SiftScopeBuild *b, const SiftScopeGranSource *src, const uint32 *gidx, uint32 n);
/* Writes the object to out (appended) and releases the builder */
extern void sift_scope_build_end(SiftScopeBuild *b, StringInfo out, SiftScopeBuildStats *stats);
/* The rows the ring of a key keeps (ring 0: the time leaf) in a build of spec over a pair map of nkeys keys */
extern uint32 sift_scope_ring_depth(const SiftScopeBuildSpec *spec, uint32 nkeys, uint32 ring);

typedef struct SiftScopeSection
{
	const char *p;
	uint64		len;
	uint64		off;
	void (*read) (void *arg, uint64 off, uint64 len, void *dst);
	void	   *arg;
} SiftScopeSection;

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
	SiftScopeSection absorbed;	/* the deleted rows the cubes no longer count (0x0423, col/f2/cube/absorbed.h); len is zero when none */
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
	void	   *hot_pin;		/* pinned entry in cross-query hot LRU cache */
	void	  (*hot_unpin) (void *pin);
};
#include "col/f2/cube/access.h"

typedef struct SiftScopeWrite SiftScopeWrite;
extern bool sift_scope_meta_open_range(SiftScopeMeta *m, const SiftScopeSection *obj, uint32 flags);
extern bool sift_scope_meta_open(SiftScopeMeta *m, const char *base, uint64 len);
#define SIFT_SMETA_OPEN_LAZY_TOPK	1
#define SIFT_SMETA_OPEN_NO_CACHE_PUT	2
extern bool sift_scope_meta_open_ex(SiftScopeMeta *m, const char *base, uint64 len, uint32 flags);
extern bool sift_scope_meta_ensure_topk(SiftScopeMeta *m);
extern int sift_scope_null_filter_leaf(const SiftScopeMeta *m);
extern bool sift_scope_serves_null_filter(const SiftScopeMeta *m, int is_null_leaf);
extern int sift_scope_dset_filter_meas(const SiftScopeMeta *m);
extern int sift_dset_filter_pick(const SiftScopeMapMeasures *maps, const SiftScopeListMeasures *lists);
extern void sift_scope_meta_close(SiftScopeMeta *m);
extern const SiftScopeL2Root *sift_scope_l2_find(const SiftScopeMeta *m, int64 scope_key, SiftScopeL2Root *out);
extern bool sift_scope_gidx_part(const SiftScopeMeta *m, uint32 gidx, uint64 *part_gen, uint32 *granule_id);
extern uint32 sift_scope_node_refs(const SiftScopeMeta *m, const SiftScopeL1Node *n, SiftScopeGranRef *out);
extern uint32 sift_scope_key_refs(const SiftScopeMeta *m, const SiftScopeL2Root *r, SiftScopeGranRef *out);
extern bool sift_scope_node_hits_any(const SiftScopeMeta *m, const SiftScopeL1Node *n, const int64 *sorted, uint32 nm);
extern bool sift_scope_node_has_member(const SiftScopeMeta *m, const SiftScopeL1Node *n, int64 member);
extern const char *sift_scope_dict_get(const SiftScopeMeta *m, uint32 code, uint32 *len, char **owned);
extern uint32 sift_scope_dict_count(const SiftScopeMeta *m);
extern int64 sift_scope_dict_find(const SiftScopeMeta *m, const char *s, uint32 len);
extern bool sift_scope_key_cube(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, SiftScopeCubeAcc *out);
extern bool sift_scope_key_cube_mask(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, SiftScopeNeedMask need, SiftScopeCubeAcc *out);
extern bool sift_scope_key_year_cube(const SiftScopeMeta *m, uint32 key_ord, int32 year, bool distinct, SiftScopeCubeAcc *out);
extern bool sift_scope_key_year_cube_mask(const SiftScopeMeta *m, uint32 key_ord, int32 year, SiftScopeNeedMask need, SiftScopeCubeAcc *out);
extern bool sift_scope_key_dayrange_cube(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out);
extern bool sift_scope_excl_cube(const SiftScopeMeta *m, uint32 key_ord, int32 month, bool distinct, SiftScopeCubeAcc *out);
extern bool sift_scope_excl_cube_mask(const SiftScopeMeta *m, uint32 key_ord, int32 month, SiftScopeNeedMask need, SiftScopeCubeAcc *out);
extern bool sift_scope_excl_year_cube(const SiftScopeMeta *m, uint32 key_ord, int32 year, bool distinct, SiftScopeCubeAcc *out);
extern bool sift_scope_excl_year_cube_mask(const SiftScopeMeta *m, uint32 key_ord, int32 year, SiftScopeNeedMask need, SiftScopeCubeAcc *out);
extern bool sift_scope_excl_dayrange_cube(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out);
extern bool sift_scope_key_days_cubes(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has);
extern bool sift_scope_excl_days_cubes(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has);
extern uint32 sift_scope_excl_months(const SiftScopeMeta *m, uint32 key_ord, int32 **months);
extern bool sift_scope_entity_month_cube(const SiftScopeMeta *m, int64 entity_id, int32 month_lo, int32 month_hi, bool include_live, bool include_excl, SiftScopeShape shape, SiftScopeCubeAcc *out);
extern bool sift_scope_entity_month_presence(const SiftScopeMeta *m, int64 entity_id, int32 month_lo, int32 month_hi, bool include_live, bool include_excl, uint32 meas_mask, const uint32 *grp_masks, int ngrps, uint32 *present_mask_out, uint32 *skip_mask_out);
extern uint32 sift_scope_entity_months(const SiftScopeMeta *m, int64 entity_id, bool include_live, bool include_excl, int32 *months, uint32 max);
extern uint32 sift_scope_root_ordinal(const SiftScopeMeta *m, const SiftScopeL2Root *r);
extern bool sift_scope_node_cube(const SiftScopeMeta *m, const SiftScopeL1Node *n, int32 month, SiftScopeCubeAcc *out);
extern bool sift_scope_node_cube_needs(const SiftScopeMeta *m, const SiftScopeL1Node *n, int32 month, bool distinct, bool dim_bins, SiftScopeCubeAcc *out);
extern bool sift_scope_slice_cube(const SiftScopeMeta *m, uint32 slice_id, SiftScopeCubeAcc *out);
extern bool sift_scope_slice_cube_needs(const SiftScopeMeta *m, uint32 slice_id, bool distinct, bool dim_bins, SiftScopeCubeAcc *out);
typedef struct SiftScopeNewest { int64 time; uint32 gidx; uint32 row_ord; } SiftScopeNewest;
typedef enum SiftScopeGone { SIFT_GONE_NONE, SIFT_GONE_ROWS, SIFT_GONE_MANY, SIFT_GONE_ABORT } SiftScopeGone;
typedef struct SiftScopeSpan { bool all; bool hi_open; int64 lo; int64 hi; } SiftScopeSpan;
#define SIFT_SPAN_ALL	((SiftScopeSpan) {.all = true})
static inline SiftScopeSpan sift_scope_span_month(int32 month) { return month == SIFT_SCOPE_NO_MONTH ? SIFT_SPAN_ALL : (SiftScopeSpan) {.lo = sift_scope_month_first(month),.hi = sift_scope_month_end(month),.hi_open = month >= sift_scope_month_of(PG_INT64_MAX)}; }
static inline bool sift_scope_span_empty(SiftScopeSpan s) { return !s.all && !s.hi_open && s.lo >= s.hi; }

/* The smallest span that holds a and b */
static inline SiftScopeSpan
sift_scope_span_union(SiftScopeSpan a, SiftScopeSpan b)
{
	if (a.all || b.all)
		return SIFT_SPAN_ALL;
	if (sift_scope_span_empty(a))
		return b;
	if (sift_scope_span_empty(b))
		return a;
	return (SiftScopeSpan) {.lo = Min(a.lo, b.lo),.hi = Max(a.hi, b.hi),.hi_open = a.hi_open || b.hi_open};
}

typedef struct SiftScopeEntity
{
	void	   *arg;
	/* the row is live: it is in no deletion vector */
	bool		(*live) (void *arg, uint32 gidx, uint32 row_ord);
	/* the strides of a granule's time leaf, ascending by row; the last one may hold fewer than SIFT_TSTRIDE_ROWS rows */
	uint32		(*strides) (void *arg, uint32 gidx, const SiftTimeStride **s);
	/* decodes stride s of a granule: appends to out the (time, row_ord) of the rows that pass the query filter, are live and (impure) belong to scope_key; returns how many */
	uint32		(*scan_stride) (void *arg, uint32 gidx, uint32 stride, bool impure, int64 scope_key, SiftScopeNewest *out);
	/* the cube of the rows of a member in the span, canonical codes; false when it has none */
	bool		(*member_cube) (void *arg, int64 member, SiftScopeSpan span, SiftScopeCubeAcc *out);
	/* the part has a deletion vector or pending deletes: a part that has none is read as it is, with no call below for its granules */
	bool		(*part_dirty) (void *arg, uint64 part_gen);
	/* the rows of a granule that a deletion vector holds; *nrows: the rows of the granule */
	uint32		(*dead_count) (void *arg, uint32 gidx, uint32 *nrows);
	/* only the rows a deletion vector holds, decoded (r->n of them) with the dictionary map of the part: nothing else of the granule is read */
	void		(*dead_rows) (void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map);
	/* every row of a granule, decoded, and a flag for each that says it is dead (NULL: none is); the dictionary map of its part */
	void		(*granule_rows) (void *arg, uint32 gidx, SiftScopeRows *r, const uint8 **dead, const SiftScopeDictMap **map);
	/* the cube of a whole granule from its part's pre-aggregate (month SIFT_SCOPE_NO_MONTH: all time) */
	bool		(*granule_cube) (void *arg, uint32 gidx, int32 month, SiftScopeCubeAcc *out, const SiftScopeDictMap **map);
	/* the member belongs to the scope key in the snapshot of the object */
	bool		(*owns) (void *arg, int64 member, int64 scope_key);
	/* the zone of the order leaf of ring (1..3) in a granule; false when every row of it is NULL */
	bool		(*ring_zone) (void *arg, uint32 gidx, uint32 ring, int64 *min, int64 *max);
	/* decodes the order leaf of ring of a granule: appends to out (gidx, row_ord and the value) the rows that pass the query filter, are live,
	 * hold a value of [lo, hi] and (impure) belong to scope_key; at most 1 << SIFT_GRANULE_ROW_BITS of them; returns how many */
	uint32		(*scan_ring) (void *arg, uint32 gidx, uint32 ring, bool impure, int64 scope_key, int64 lo, int64 hi, SiftScopeNewest *out);
	/* the rows the object lacks that the snapshot sees (NULL: it lacks none): the cube of those of a key in the span, false when it has none */
	bool		(*added_cube) (void *arg, int64 scope_key, SiftScopeSpan span, SiftScopeCubeAcc *out);
	/* the months those rows of a key are in, ascending and distinct */
	uint32		(*added_months) (void *arg, int64 scope_key, const int32 **months);
	/* the rows of the key that the object counts and the snapshot does not see, read once for all keys: their cube in a month (SIFT_SCOPE_NO_MONTH: all time) (NULL: the entity has none to hand) */
	SiftScopeGone (*gone_cube) (void *arg, int64 scope_key, int32 month, SiftScopeCubeAcc *out);
	/* how many of keys (ascending, distinct) the member belongs to, at most one when semi (NULL: owns for each key) */
	uint32		(*owns_count) (void *arg, int64 member, const int64 *keys, uint32 nkeys, bool semi);
	/* member_cube for members (ascending, distinct, at most SIFT_SCOPE_MEMBERS_BATCH) in one pass over the granules: out[i] is initialized, and has[i] set when it holds a row (NULL: member_cube for each) */
	void		(*members_cubes) (void *arg, const int64 *members, uint32 n, SiftScopeSpan span, SiftScopeCubeAcc *out, bool *has);
	/* Returns true when the base can tell whether the member belonged to the key. */
	bool		(*old_owns) (void *arg, int64 member, int64 scope_key, bool *owns);
	bool		(*any_dirty) (void *arg);
	bool		meta_excl_covered;
} SiftScopeEntity;

/* The ring of a key, decoded from the compact or the wide slot: the entries newest first in out[0..SIFT_SCOPE_TOPK_CAP), the rest zero; returns how many are set */
extern uint32 sift_scope_topk_get(const SiftScopeMeta *m, const SiftScopeL2Root *r, SiftScopeNewest *out);
extern uint32 sift_scope_monthmap_buckets(const SiftScopeMeta *m, const SiftScopeL2Root *r, SiftScopeMonthBucket *out, uint32 max);
/* The month map of a key, newest month first; a key of one granule has none stored and these answer from its month cells */
extern uint32 sift_scope_monthmap_nmonths(const SiftScopeMeta *m, const SiftScopeL2Root *r);
/* The granules the map names (0: the key has no months) */
extern uint32 sift_scope_monthmap_ngranules(const SiftScopeMeta *m, const SiftScopeL2Root *r);
/* The local granule ordinals of one month bucket of a key; returns how many */
extern uint32 sift_scope_monthmap_granules(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, uint32 *out, uint32 max);
/* The same for a bucket that sift_scope_monthmap_buckets returned */
extern uint32 sift_scope_monthmap_bucket_granules(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeMonthBucket *b, uint32 *out, uint32 max);

/* The newest n live rows of a key, newest first: from the ring, then the month map and strides below its last entry; a filtered query reads the month map and strides alone. *from_ring: how many came from the ring alone */
extern uint32 sift_scope_latest(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 n, bool filtered, const SiftScopeEntity *e, SiftScopeNewest *out, uint32 *from_ring);

/* The ring of order leaf ring (0: the time leaf) of a key: the entries largest first, the rest zero; returns how many are set */
extern uint32 sift_scope_topk_get_ring(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ring, SiftScopeNewest *out);
extern uint64 sift_scope_ring_excl_mask(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ring);
/* Every ring is ORDER BY leaf DESC NULLS LAST: a query that does not say NULLS LAST is served by a ring only when the leaf cannot be NULL (leaf_not_null, the planner's proof) */
extern bool sift_scope_ring_nulls_last(const SiftScopeMeta *m, uint32 ring);
extern bool sift_scope_ring_serves(const SiftScopeMeta *m, uint32 ring, bool nulls_first, bool leaf_not_null);
/* The ring of the key is there, and whether it stopped short of the largest rows (rows were taken out of it) */
extern bool sift_scope_ring_present(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ring);
extern bool sift_scope_ring_partial(const SiftScopeL2Root *r, uint32 ring);
/* The n live rows of a key with the largest value of the order leaf of ring (ring 0: sift_scope_latest), largest first; *from_ring: how many came from the ring alone; tie_at_cut (may be NULL): the last row has the value of a live row not returned, so a query that breaks ties by another order reads sift_scope_ring_ties */
extern uint32 sift_scope_latest_ring(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ring, uint32 n, bool filtered, const SiftScopeEntity *e, SiftScopeNewest *out, uint32 *from_ring, bool *tie_at_cut);
/* Every live row of the key (that passes the filter) with this value of the leaf of ring, in no order: only the granules whose zone (ring 0: the month of the value and the strides) holds it are read; palloc'd */
extern uint32 sift_scope_ring_ties(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ring, int64 value, const SiftScopeEntity *e, SiftScopeNewest **out);

/* A leaf that can be a ring: its position among the leaves of the index, its kind and its rows */
#define SIFT_RING_KIND_TIMESTAMP	1
#define SIFT_RING_KIND_DATE			2
#define SIFT_RING_KIND_ORDINAL		3
typedef struct SiftScopeRingCand
{
	int16		leaf;
	uint8		kind;			/* SIFT_RING_KIND_*: any other leaf is not offered */
	uint64		nrows;
	uint64		nnull;
} SiftScopeRingCand;

/* The default rings: of the candidates the ones with at least SIFT_SCOPE_RING_NONNULL_PCT percent of rows set (timestamps, dates, ordinals; the more complete first), at most SIFT_SCOPE_TOPK_RINGS_CAP - 1; sets spec->ntopk_rings and extra_leaf */
extern uint32 sift_scope_rings_pick(SiftScopeBuildSpec *spec, const SiftScopeRingCand *cand, uint32 ncand);

/* The route of an entity: where its rows are stored (SIFT_ROUTE_NONE: none known in the parts the object covers; PURE: under one key; SPILL: under several) */
typedef enum SiftEntRouteKind
{
	SIFT_ROUTE_NONE,
	SIFT_ROUTE_PURE,
	SIFT_ROUTE_SPILL
} SiftEntRouteKind;

/* homes[0..min(max, *nhomes)) are the keys, ascending; *nhomes is how many the entity has */
extern SiftEntRouteKind sift_scope_ent_route(const SiftScopeMeta *m, int64 entity_id, int64 *homes, uint32 max, uint32 *nhomes);
/* The parts the route covers: the rows of a part of a later generation are not in it */
extern bool sift_scope_ent_route_gen(const SiftScopeMeta *m, uint64 *max_part_gen);
/* The keys the pairs of the summary give member (SEC_SCOPE_MEMBER_KEYS) into keys[0..min(max, n)); n is how many it has, 0 for a member of no key */
extern uint32 sift_scope_member_keys(const SiftScopeMeta *m, int64 member, int64 *keys, uint32 max);
extern bool sift_scope_member_keys_exact(const SiftScopeMeta *m);
/* The pairs SEC_SCOPE_MEMBER_KEYS keeps, as a pair map (each pair once); NULL when the summary has no such section (its pairs were probed) */
extern SiftScopePairMap *sift_scope_member_pairmap(const SiftScopeMeta *m);

extern uint32 sift_tstride_build(const int64 *time, const uint8 *time_null, uint32 nrows, SiftTimeStride *out);
/* The strides of the granules as one section body: offsets (padded to 8), then each granule's strides delta coded and bit-packed */
extern void sift_tstride_write(StringInfo out, uint32 ngranules, const uint32 *nstrides, const SiftTimeStride *const *strides);
/* The strides of granule gidx into out[SIFT_GRANULE_STRIDES]; false when the section is not what sift_tstride_write wrote */
extern bool sift_tstride_read(const char *p, uint64 len, uint32 gidx, SiftTimeStride *out, uint32 *n);

/* ---------------------------------------------------------------------------
 * 7. Deletes, pair edits and refresh
 * ------------------------------------------------------------------------- */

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

/* The cube of a key with the dead rows of the entity parts taken out, valid for the query's needs; false when the key has no live row in the month */
extern bool sift_scope_key_gross_cube(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeQueryNeeds *q, SiftScopeCubeAcc *out);
extern bool sift_scope_node_gross_cube(const SiftScopeMeta *m, const SiftScopeL1Node *n, const SiftScopeQueryNeeds *q, SiftScopeCubeAcc *out);
extern bool sift_scope_object_cube_live(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeQueryNeeds *q, const SiftScopeEntity *e, SiftScopeCubeAcc *out, SiftScopeDeltaStats *st);
extern bool sift_scope_cube_live(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeQueryNeeds *q, const SiftScopeEntity *e, SiftScopeCubeAcc *out, SiftScopeDeltaStats *st);
/* The months of a key as the object and the rows it lacks hold them: ascending, distinct, palloc'd; the count is returned */
extern uint32 sift_scope_months_live(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeEntity *e, int32 **months);

typedef enum SiftScopePatch { SIFT_PATCH_OK, SIFT_PATCH_RESCAN } SiftScopePatch;
typedef struct SiftScopeNewPart { uint64 part_gen; uint32 ngranules; uint64 part_id; uint32 phys_first; } SiftScopeNewPart;
typedef struct SiftScopePartSwap { const uint64 *old_gens; uint32 nold; const SiftScopeNewPart *added; uint32 nadded; } SiftScopePartSwap;

/* The cube of a key after pair edits: removed members taken out, added members put in (at most SIFT_SCOPE_PATCH_MEMBERS together) */
extern SiftScopePatch sift_scope_cube_patch(SiftScopeCubeAcc *acc, const SiftScopeQueryNeeds *q, const SiftScopeEntity *e, const int64 *added, uint32 nadded, const int64 *removed, uint32 nremoved);
/* acc less the cube sub of rows it holds; false when what is left may be wrong for the query (a minimum or maximum, a float sum, a distinct set the rows may have held) */
extern bool sift_scope_cube_take_out(SiftScopeCubeAcc *acc, const SiftScopeCubeAcc *sub, const SiftScopeQueryNeeds *q);
/* The medium path: the sum of the level-1 nodes of a key that hold none of the changed members; touched[i] marks the nodes that do */
extern void sift_scope_cube_untouched(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, const int64 *changed, uint32 nchanged, SiftScopeCubeAcc *out, bool *touched);
/* A member that is in several of the queried keys is counted once: takes out (mult - 1) copies of its cube */
extern SiftScopePatch sift_scope_cube_dedupe(SiftScopeCubeAcc *acc, const SiftScopeQueryNeeds *q, const SiftScopeEntity *e, const int64 *members, const uint32 *mult, uint32 n);

/* The refresh of the keys whose pairs changed (dirty, ascending; pm is the new pair map): a key with no changed member is copied in bytes; of a dirty key only the level-1 nodes holding changed members are built again; unused level-0 slices are dropped or renumbered */
extern void sift_scope_refresh_dirty(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats);


/* The refresh after a compaction: each ref to a retired part becomes a ref to the granules of the new parts; only nodes with a retired ref are built again, every other node is copied */
extern void sift_scope_refresh_parts(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopePartSwap *swap, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats);
/* A compaction and pair edits in one pass (sift_scope_refresh_parts): the nodes of a key with a retired ref or a changed member of dirty (ascending by key) are built again, every other node and key is copied as bytes */
extern void sift_scope_refresh_combined(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopePartSwap *swap, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats);

/* The keys of old whose summary may hold one of the members, or whose pairs in pm now list one, each with the members that may touch it: the dirty set of a refresh */
extern uint32 sift_scope_dirty_fast(const SiftScopeMeta *old, SiftScopePairMap *pm, const int64 *members, uint32 nm, SiftScopeDirty **out);
extern uint32 sift_scope_dirty_rows(const SiftScopeMeta *old, SiftScopePairMap *pm, const int64 *members, uint32 nm,
								   const SiftScopeRowHit *held, uint32 nh, bool whole, SiftScopeDirty **out);

#include "col/f2/cube/merge.h"
#endif							/* SIFT_COL_SCOPE_META_H */
