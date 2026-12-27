/*
 * col/f1/preagg/preagg.h - pre-aggregates of a unit (docs/COL-PREAGG.md): what the segment writer computes once, when a unit is built, merged
 * or rewritten, and what a reader may answer from it without reading the unit's chunks. Portable (core/host.h only).
 *
 *   - per INT leaf: the exact sum and the sum of squares as 128-bit integers (the zone's int64 sum overflows, this does not);
 *   - per unit: a mini cube, GROUP BY dim -> count and, for the configured measures, (non-NULL count, sum and, from column format minor 7 when
 *     the index asks for it, the minimum and maximum of an integer measure). A dim is a scalar leaf of
 *     a few distinct values in the unit: a dictionary-coded text leaf (the group key is the segment code) or an integer, date or
 *     numeric leaf (the key is the stored integer). So "count per country", "revenue per category", "orders per month" (a leaf that
 *     holds date_trunc('month', ts)) are one add per group and unit instead of one per row;
 *   - per unit, from column format minor 4: for the leaves of a list (an array of objects, an array of scalars, a map; its rows are the
 *     elements) one rollup: the distinct tuples of the values of a few low-cardinality leaves (the dims) that the unit holds, each with its element
 *     count and, per measure, (non-NULL count, sum, min, max). A GROUP BY over any subset of the dims, a filter on the dims and these aggregates
 *     are answered by adding up the tuples (docs/COL-PREAGG.md section 2). Depth 1: a list inside a list has none.
 *
 * Immutable like the unit it describes: never updated in place; whether a unit's pre-aggregate may answer a query is the visibility rule of
 * sift_col_unit_exact (clean unit, every page all-visible) and the predicate rule of the consumer (docs/COL-PREAGG.md section 4).
 */
#ifndef SIFT_COL_PREAGG_H
#define SIFT_COL_PREAGG_H

#include "core/host.h"

#include "col/col.h"
#include "col/api/predicate.h"
#include "col/hll.h"
#include "col/f1/enc/enc.h"

typedef __int128 SiftCI128 __attribute__((aligned(8)));

#define SIFT_PAGG_MAX_DIMS		16			/* dimensions of the top level's cube */
#define SIFT_PAGG_MAX_RDIMS		6			/* dimensions of one rollup */
#define SIFT_PAGG_MAX_ROLLUPS	8			/* rollups of an option: one per list */
#define SIFT_PAGG_ROLLUP_TUPLES	4096		/* the most tuples of a rollup in a unit (explicit rollup(...)); the default takes at most a 32nd of the unit's elements, at least 64 */
#define SIFT_PAGG_MAX_MEAS		8
#define SIFT_KTAB_MEAS			2			/* measures a key table keeps besides the rows (col/f1/ffi.h) */
#define SIFT_PAGG_DEF_GROUPS	256			/* default: a dim with more groups in a unit has no histogram in that unit */
#define SIFT_PAGG_CAL_GROUPS	1024		/* the cells of a calendar dim in a unit: 2.8 years of days, 85 of months */
#define SIFT_PAGG_CUBE_GROUPS	4096		/* explicit cube(...): the same bound */

typedef struct SiftCPaggDim
{
	int16		leaf;
	uint8		nmeas;
	bool		cal;					/* leaf is a date or timestamp leaf and the dim groups it by calendar cells: each unit stores the finest grain (SIFT_CAL_*) that fits, the key of a cell being its first day */
	uint8		grain;					/* cal: 0, the writer chooses the grain; else exactly this grain (a stored dim, which the verify recomputes) */
	bool		no_minmax;				/* the spec asks for min and max, this dim holds none: a table's calendar cells, which the byte budget of the calendar dims fits only without them */
	int16		meas[SIFT_PAGG_MAX_MEAS];
} SiftCPaggDim;

/* The rollup of one list: the dims it may hold (a unit keeps the ones that fit) and its measures */
typedef struct SiftCPaggRollup
{
	int16		list;					/* the GROUP leaf; -1: the rows of the unit (column format minor 8), dims and measures are top-level leaves */
	uint8		ndims;
	int16		dim[SIFT_PAGG_MAX_RDIMS];
	uint8		nmeas;
	int16		meas[SIFT_PAGG_MAX_MEAS];
} SiftCPaggRollup;

/* The reloption `preagg`, resolved against a schema */
typedef struct SiftCPaggSpec
{
	bool		lean;					/* an overlay: written without point directories, whose arrays span the rows of the whole index and cost more than its rows */
	bool		unordered;				/* a small overlay (maint_set_unordered) of an index whose arrays are the choice of the build (gorderauto): written without them either */
	bool		off;					/* no cube (the exact leaf sums are still written: they cost 40 bytes per integer leaf and unit) */
	bool		fixed;					/* cube(...): exactly these dims and measures, no byte budget */
	bool		rfixed;					/* rollup(...): exactly these dims (all or none per unit), no byte budget */
	char	   *skipped;				/* the leaves a rollup option names that no rollup holds, with why ("a" (not a low-cardinality leaf), ...): the build says them; NULL when none */
	bool		measlen;				/* the rollups are written with the length of each measure (column format minor 36) */
	bool		cal_all;				/* every date and timestamp leaf was asked for (calendar_columns = 'all', or its default): the ones past the dimension cap have no calendar dim (sift_cpagg_cal_missing) */
	bool		table;					/* the default of a sift_table (table/seg.c): no exception cubes, which its source does not read, and runs only where they fit the share of the unit that key lists take */
	bool		key_table;				/* the segments keep a key table of each leaf of set (option key_table, column format minor 22; col/f1/ffi.h) */
	bool		minmax;					/* every group of the cube also holds the minimum and maximum of each integer measure (column format minor 7) */
	bool		set[SIFT_COL_MAX_COLS];	/* the leaves that keep their keys in every unit (option key_columns, column format minors 10 and 15; col/f1/ffi.h) */
	uint8		ktn[SIFT_COL_MAX_COLS];		/* the key leaves that get a key table and their measures: how many, which (sift_ktab_spec, for the planner; the writer chooses the same) */
	int16		ktm[SIFT_COL_MAX_COLS][SIFT_KTAB_MEAS];
	bool		keyauto;				/* key_columns is the choice of the build ('auto: a, b'): a leaf keeps only a key list or a bitmap, within the share of the unit, never a filter */
	uint16		super;					/* units per superunit summary (column format minor 12); 0: none */
	uint32		cal_groups;				/* the most cells of a calendar dim (0: SIFT_PAGG_CAL_GROUPS) */
	bool		dsets[SIFT_COL_MAX_COLS];	/* the 32-bit integer dims whose id sets by calendar month the key groups of a scope index keep (col/f1/preagg/dsets.c) */
	bool		lookup[SIFT_COL_MAX_COLS];	/* the leaves whose dictionary of many strings is written to be searched in place (option dict_lookup, column format minor 14); the others have the compact form */
	bool		dict_hash;				/* a sift_col index: a dictionary of many strings written in blocks also keeps the hash of its strings (option dict_lookup other than off, column format minor 25) */
	uint8		lookup_pct;				/* a sift_table: the orders of the dictionaries together take at most this percent of the segment's chunks (the leaves of lookup); 0: no cap */
	bool		pres[SIFT_COL_MAX_COLS];	/* the leaves of set that can keep every distinct key of a unit as a bitmap or a list (column format minor 15; col/f1/ffi.h) */
	bool		run[SIFT_COL_MAX_COLS];	/* the leaves that get a sorted run in every unit (option order_columns, column format minor 13; col/f1/portable.h) */
	bool		hll[SIFT_COL_MAX_COLS];	/* the leaves that keep a HyperLogLog sketch of their values in every unit (option hll_columns, column format minor 20; col/hll.h) */
	bool		gorder[SIFT_COL_MAX_COLS];	/* the leaves that get a global order block in the segment (column format minor 21; col/f1/gorder/gorder.h) */
	uint32		gorder_coll[SIFT_COL_MAX_COLS];	/* ... of a text leaf: the collation its strings are ranked by (the column's) */
	uint8		glayout[SIFT_COL_MAX_COLS];	/* the layout of the global order of each leaf (option order_layout, SIFT_CGORD_OL_*; col/f1/gorder/gorder.h) */
	bool		gorderauto;				/* order_array_columns is the choice of the build ('auto: a, b'): the leaves of it get their sorted run too */
	int			gorder_group;	/* ... sorted by the leaf (this - 1) first (option order_array_group): the rows with no value of it are not in the block; 0: none */
	bool		gorder_group_auto;	/* order_array_group is the choice of the build ('auto: g'): every block of a date, timestamp or integer array is grouped and keeps its plain order beside it */
	bool		gorder_only[SIFT_COL_MAX_COLS];	/* ... and these arrays keep only the ends of the plain order beside the second order ('auto: g, a, b': a time column the units are cut by or that follows the heap order, whose range the zones of the units answer but not an ORDER BY .. LIMIT across the cut) */
	bool		gorder_listed;		/* ... 'auto: g, a, b; c, d': only the arrays named (a, b: beside the ends of their plain order; c, d: beside the whole of it) are grouped, the others keep the plain order alone; without the ';' every array is grouped */
	bool		gorder_with[SIFT_COL_MAX_COLS];
	bool		absent[SIFT_COL_MAX_COLS];	/* the leaves a family of segments keeps no values of (the scope segments of a scope with cols(..), col/scope/ffi.h): no chunk, summary, directory or order in any unit; their zones say all NULL */
	bool		count[SIFT_COL_MAX_COLS];	/* the text leaves whose dictionary of many strings also stores the rows of each string (option count_columns, column format minor 24; col/f1/seg_write/seg_write.c) */
	bool		point_tid[SIFT_COL_MAX_COLS];	/* ... and, of these or others, those whose directory lists heap addresses (option point_tid_columns, column format minor 16) */
	int			ndims;
	SiftCPaggDim dim[SIFT_PAGG_MAX_DIMS];	/* top level only */
	int			nrollups;
	SiftCPaggRollup rollup[SIFT_PAGG_MAX_ROLLUPS];
	uint32		max_groups;
	uint32		permille;				/* default: of the unit's bytes; 0 = no budget */
	uint32		minmax_groups;			/* a dim with more groups than this holds no minimum and maximum, whatever minmax says (0: every dim does): the table of the members of a key group costs ten bytes less a group and measure */
	uint8		dim_rows;				/* a dim has a histogram in a unit only when each of its groups stands for this many rows or more on average; 0: any number of groups up to the cap */
} SiftCPaggSpec;

#define SIFT_SUPER_MAX_FAN		256
#define SIFT_SUPER_DEFAULT_FAN	16			/* the default of the reloption superunit: +1.0% of the index, a whole-table aggregate 4 to 7 times faster, and the groups stay small enough for a range to cut few of them */

/* One INT or text leaf of one group of units, 64 bytes as stored (a text leaf has no sums, and its min and max are bounds of the codes) */
typedef struct SiftCSuperLeaf
{
	int64		min;					/* key domain, of the units that hold a value; 0 when none does */
	int64		max;
	uint32		nnull;
	uint32		nvals;
	uint64		sum_lo;
	uint64		sum_hi;
	uint64		sumsq_lo;				/* 0 with SIFT_CAGG_SUMSQ_OVF */
	uint64		sumsq_hi;
	uint32		flags;					/* SIFT_CAGG_SUMSQ_OVF | SIFT_SUPER_LEAF_OK; 0: the leaf has no summary in this group */
	uint32		zflags;					/* SIFT_COLZ_CONST: one value in all the group */
} SiftCSuperLeaf;

StaticAssertDecl(sizeof(SiftCSuperLeaf) == 64, "a superunit leaf record is 64 bytes");

/* A decoded cube. Group arrays are in ascending key order, the NULL group (when has_null) last with no key */
typedef struct SiftCHistDim
{
	int			leaf;
	uint32		ngroups;
	bool		has_null;
	bool		minmax;					/* the cube holds min and max for the INT measures */
	int			nmeas;
	int16		meas[SIFT_PAGG_MAX_MEAS];
	int64	   *key;					/* [ngroups] (the NULL group's is 0) */
	uint32	   *count;					/* rows of each group */
	uint32	   *nn[SIFT_PAGG_MAX_MEAS];	/* non-NULL values of the measure in each group */
	SiftCI128  *sum[SIFT_PAGG_MAX_MEAS];	/* INT measure: exact sum; NULL for a float measure */
	double	   *sumf[SIFT_PAGG_MAX_MEAS];	/* float measure: sum in row order; NULL for an INT one */
	int64	   *min[SIFT_PAGG_MAX_MEAS];	/* INT measure of a cube with minmax: the smallest and the largest value of each group (key domain; 0 where nn is 0), else NULL */
	int64	   *max[SIFT_PAGG_MAX_MEAS];
} SiftCHistDim;

#endif							/* SIFT_COL_PREAGG_H */
