#ifndef SIFT_COL_F1_FFI_H
#define SIFT_COL_F1_FFI_H
#include "core/sift.h"
#include "catalog/pg_type_d.h"
#include "col/col.h"
#include "access/transam.h"
#include "core/f1/store/store.h"
#include "col/f1/preagg/preagg.h"
#include "col/ffi.h"
#include "nodes/bitmapset.h"
#include "col/f1/seg/seg.h"
#include "core/host.h"
#include "col/f1/enc/enc.h"
#include "core/runtime.h"
#include "datatype/timestamp.h"
#include "col/f1/conn/conn.h"
#include "access/genam.h"
#include "nodes/execnodes.h"
#include "port/atomics.h"
#include "storage/s_lock.h"
#include "utils/snapshot.h"
#include "postgres.h"
#include "storage/itemptr.h"
#include "utils/relcache.h"
#include "agg/planning.h"
#include "col/pg.h"
#include "storage/condition_variable.h"
#include "col/scope/ffi.h"
#include "core/f1/lane.h"
struct SiftCGOrdBuf;
struct SiftCGOrdWant;
struct SiftCGOrdCuts;
#define SIFT_COLSRC_MAX_LEAVES		128
typedef enum SiftSrcVecType
{
	SCV_I32,					/* int32: int2, int4, date, bool (0/1) */
	SCV_I64,					/* int64: int8, timestamp, timestamptz */
	SCV_F64,					/* double: float4 (widened exactly) and float8 */
	SCV_CODE					/* uint32 code into the unit's dictionary of the leaf: text, varchar, char(n), name */
} SiftSrcVecType;
typedef enum SiftSrcLeafKind
{
	SCL_SCALAR,					/* a value per row (or per element, for a child leaf) */
	SCL_ARRAY,					/* a jsonb array of objects: element count per row; children are its fields */
	SCL_OBJECT					/* a jsonb object with free keys: element count per row; two children, "key" (CODE) and "value" */
} SiftSrcLeafKind;
typedef struct SiftSrcLeaf
{
	int			id;
	int			attno;			/* 1-based index column (table: heap column) the leaf is read from */
	int			parent;			/* -1, or the id of the SCL_ARRAY / SCL_OBJECT leaf this leaf is a child of */
	SiftSrcLeafKind kind;
	SiftSrcVecType vtype;		/* of the values; of the counts (SCV_I32) for a group leaf */
	Oid			typid;			/* SQL type of the values: what the query's expression has to produce for a match. InvalidOid for a wide leaf: no
								 * expression reads its values (wtypid) */
	int			shape;			/* the head of a range (1) or a network (2) that also keeps the lanes its containment operators test (SIFT_COLW_R_*, SIFT_COLW_N_*; col/shape.c); else 0 */
	Oid			wtypid;			/* a wide leaf: its SQL type, which only the source tests (SAP_WIDE); else InvalidOid */
	bool		wide;			/* numeric of more than 18 digits or any other shape, interval: an SCV_CODE leaf whose dictionary entries are
								 * not text: only an expression PostgreSQL evaluates reads it, no kernel, native aggregate, histogram or text test */
	bool		arrhead;		/* the image of an array that keeps its lengths: the leaves id + 1 and id + 2 are its arrlen lanes */
	bool		noimage;		/* ... and the head is NULL for every array a list of one dimension from 1 holds (SIFT_COLD_NOIMAGE) */
	int			arrlen;			/* 1: this leaf is cardinality(x) of the array whose image is leaf id - 1, 2: array_length(x, 1) of the one at id - 2; else 0 */
	int			scale;			/* numeric leaf (typid NUMERICOID, SCV_I64): digits after the decimal point, the value is the number times 10^scale */
	bool		lossy;			/* the shredder may have left values out of the leaf (overflow): no predicate may use it */
	bool		astext;			/* a text leaf of the `->>` text of any scalar: not the strings a jsonpath, `@>` or `?` compares */
	bool		scope;			/* the derived key of a scope (SIFT_COLD_SCOPE) on the member's column: none of the attribute's values */
	List	   *path;			/* jsonb path below the attribute, a list of String nodes; NIL for a plain attribute.
								 * Array/object leaf: the path of the array; child: NIL and name set */
	char		name[NAMEDATALEN];	/* child leaf of a group: the object field name ("key"/"value" for SCL_OBJECT) */
	const char *colpath;		/* a leaf of a declared path: its path in the column schema (col/jsonb.c), which the planner seeds the elements of an unnest by; else NULL */
} SiftSrcLeaf;
typedef struct SiftSrcLayout
{
	Oid			heapoid;		/* the table the rows belong to */
	bool		is_table;		/* a sift_table table (rows already visible) rather than an index over a heap */
	int			natts;			/* attributes of the index (table: columns of the table) */
	List	   *attexprs;		/* natts expressions over the heap row (Var nodes with varno 1, or the index expressions
								 * with varno 1); a jsonb attribute's leaves are described by path. Copies, palloc'd */
	List	   *attalias;		/* NIL or natts entries: a second expression that denotes the same attribute (NULL: none). A sift_table keeps the
								 * generation expression of a stored generated column, so that the column is read where the query writes the expression */
	int			nleaves;
	SiftSrcLeaf *leaf;
} SiftSrcLayout;
typedef struct SiftSrcStats
{
	double		nrows;			/* rows in the source (dead included) */
	double		nunits;			/* units */
	double		bytes;			/* stored (compressed) bytes of the leaves together, 0 when unknown */
	double		keyed_frac;		/* share of the rows in units a declared key cuts: they span the whole heap (0 for a table) */
	double		allvisible_frac;	/* share of the heap pages that are all-visible (1 for a table) */
	double		row_frac;		/* share of the pages of a table that are write buffer rows, which no zone prunes (0 for an index) */
	double		exact_frac;		/* share of the units whose pre-aggregates may answer: those on all-visible pages of a heap, the plain superblocks of a table */
	bool		scope;			/* the statistics of the scope units of a scope index (SiftSrcProvider.scope_stats): the fields a read of them prices by its units, not the entity units' */
	double		ndistinct[SIFT_COLSRC_MAX_LEAVES];	/* distinct values of a scalar leaf: its dictionary's, or the span of an integer range no wider than its rows (0: unknown) */
	double		null_frac[SIFT_COLSRC_MAX_LEAVES];	/* the share of the values of a leaf that are NULL (of its elements, for a child) */
	double		min[SIFT_COLSRC_MAX_LEAVES];		/* numeric leaves: smallest and largest value as double (0, 0 unknown) */
	double		max[SIFT_COLSRC_MAX_LEAVES];
	double		set_cover[SIFT_COLSRC_MAX_LEAVES];	/* the share of the units that hold a small-set summary of the leaf (0: none do) */
	double		set_keys[SIFT_COLSRC_MAX_LEAVES];	/* ... and the distinct keys such a unit holds on average */
	double		head_cover[SIFT_COLSRC_MAX_LEAVES];	/* the share of the units whose sorted run of the leaf holds a head, the best 32 keys at each end with their heap addresses (order_columns): ORDER BY .. LIMIT 32 or less reads the head of a few units (0: none does) */
	double		gord_cover[SIFT_COLSRC_MAX_LEAVES];	/* the share of the values of a leaf that the segments keep in a plain global order (order_array_columns): ORDER BY .. LIMIT reads n entries of it, not the units (0: none does) */
	double		gord_free[SIFT_COLSRC_MAX_LEAVES];	/* ... of which the rows of the segments that keep no order of the leaf (written lean): a walk of the order sorts them in memory, a few instructions a row (AGG_GORD_MEM_ROW), and counts them as covered */
	uint32		gord_coll[SIFT_COLSRC_MAX_LEAVES];	/* the collation of the text order arrays of a leaf (UINT32_MAX: they differ), 0: the leaf's are not text */
	bool		gord_bygroup[SIFT_COLSRC_MAX_LEAVES];	/* the leaf, with a value in every row, is the group of the second order of a leaf that holds every row: ORDER BY it reads those orders group after group (gord_open) */
	int			gord_group[SIFT_COLSRC_MAX_LEAVES];	/* the leaf by which most of the values are also (or only) kept in an order sorted by group (order_array_group): a scan that pins that leaf reads n entries of its group, -1: none */
	double		elems_per_row[SIFT_COLSRC_MAX_LEAVES];	/* group leaves: average elements per row */
	double		unheld_rows[SIFT_COLSRC_MAX_LEAVES];	/* estimated rows whose overflow values need a heap read */
	bool		ovf[SIFT_COLSRC_MAX_LEAVES];	/* some unit holds values the leaf cannot store (overflow): reading it raises an error, a numeric leaf's NaNs apart */
	bool		jnull[SIFT_COLSRC_MAX_LEAVES];	/* some unit may hold a JSON null in the leaf (a write buffer, or a segment that cannot tell it from a missing key, may): its cast to a number raises before PostgreSQL 18 */
	double		rootless[SIFT_COLSRC_MAX_LEAVES];	/* the share of the rows that lie where a document that is a string cannot be told from a missing key (doc ? 'k' reads them again from the heap) */
	bool		nokinds[SIFT_COLSRC_MAX_LEAVES];	/* some segment may not tell a JSON null from a missing key in the leaf, or the type of an astext value: a test that needs it raises the REINDEX error */
} SiftSrcStats;
typedef struct SiftSrcDict
{
	const void *id;
	uint32		n;
	const uint32 *off;			/* n + 1 entries */
	const char *bytes;
	const uint32 *(*order) (const void *octx, uint64 rows);	/* the codes in byte order of their strings (SiftColDict.order), NULL: none */
	const void *octx;
	const char *(*get) (const void *gctx, uint32 code, uint32 *len, char *buf);
	void		(*full) (const void *gctx, struct SiftSrcDict *self);
	const void *gctx;
} SiftSrcDict;
typedef struct SiftSrcVec
{
	const void *data;			/* int32[n] / int64[n] / double[n] / uint32[n] by the leaf's vtype; SIFT_SIMD_ALIGN aligned */
	const uint8 *isnull;		/* NULL: none is null; else n flags, 1 = null (the data slot is readable, content undefined) */
	const SiftSrcDict *dict;	/* SCV_CODE leaves */
	int64		n;
	const uint64 *ovf;
	const uint32 *eoff;
} SiftSrcVec;
typedef struct SiftSrcUnit
{
	uint32		sb;
	int			nrow;
	uint32		nsu;			/* a superunit (sift_colsrc_super): the units it stands for; it has pre-aggregates only. 0 for a unit */
	void	   *priv;			/* the source's */
} SiftSrcUnit;
typedef struct SiftSrcPrune
{
	int			leaf;
	int64		lo;
	int64		hi;
	int			nvals;
	const int64 *vals;
	bool		any;
	int			nkids;
	const struct SiftSrcPrune *kids;
	int			nulltest;		/* SSN_ISNULL: the entry tests the NULLs of the unit's zone (a unit with none, or with only NULLs, is skipped); lo and hi are unused */
	SiftColValue *strs;			/* the nvals strings of an IN of a text leaf (vals, lo and hi unused): the dictionaries and the point directory of a segment answer it */
} SiftSrcPrune;
typedef struct SiftSrcZone
{
	int64		min;			/* meaningless when nnull == nvals */
	int64		max;
	uint32		nvals;
	uint32		nnull;
	bool		inexact;		/* some value is outside what min/max describe (overflow): no bound */
} SiftSrcZone;
typedef __int128 SiftSrcI128 __attribute__((aligned(8)));
#define SIFT_SRC_MAX_DIMS		32
#define SIFT_SRC_MAX_MEAS		8
#define SIFT_SRC_MAX_RDIMS		6
#define SIFT_SRC_MAX_ROLLUPS	8
typedef struct SiftSrcUnitAgg
{
	int64		nvals;			/* rows of the unit (elements, for a child leaf) */
	int64		nnull;
	bool		has_minmax;		/* some value is not NULL and the leaf is not text: min and max are set */
	int64		min;			/* SCV_I32 / SCV_I64 leaves: the values as stored (numeric: times 10^scale) */
	int64		max;
	double		min_f;			/* SCV_F64 leaves (NaN is the largest value, as in PostgreSQL's order) */
	double		max_f;
	bool		has_sums;		/* integer leaf: sum and sumsq are exact */
	SiftSrcI128 sum;
	SiftSrcI128 sumsq;
	double		sum_f;			/* SCV_F64: the sum in the unit's row order (the order caveat of a parallel sum) */
	bool		has_nan;
	bool		overflow;		/* some NULL slot holds a value the zone does not describe (a numeric NaN, or one too large for its integers): it is no NULL */
	bool		is_const;		/* every non-NULL value equal */
	bool		loose;			/* a unit net of its dead rows: min and max only bound the values left (the counts and the integer sums are exact) */
} SiftSrcUnitAgg;
typedef struct SiftSrcPresence
{
	int64		wbase;
	uint64		nwords;
	const uint8 *words;
	uint32		nkeys;
	const int64 *keys;
} SiftSrcPresence;
typedef struct SiftSrcHist
{
	uint32		ngroups;
	bool		has_null;
	const int64 *key;			/* group value as stored; SCV_CODE dims: a code of dict (the executor translates by value) */
	const SiftSrcDict *dict;	/* SCV_CODE dims */
	const uint32 *count;
	int			nmeas;
	int			meas[SIFT_SRC_MAX_MEAS];	/* leaf ids */
	const uint32 *nn[SIFT_SRC_MAX_MEAS];
	const SiftSrcI128 *sum[SIFT_SRC_MAX_MEAS];	/* integer measure (numeric: times 10^scale), else NULL */
	const double *sumf[SIFT_SRC_MAX_MEAS];		/* float measure, else NULL */
	const int64 *min[SIFT_SRC_MAX_MEAS];		/* integer measure: the smallest and largest value of each group, NULL when the unit does not store them; meaningless where nn is 0 */
	const int64 *max[SIFT_SRC_MAX_MEAS];
	int			grain;			/* a calendar dim: the grain of the cells (SIFT_CAL_*, in col/f1/preagg/preagg.h: 1 day, 2 month, 3 year), else 0 */
} SiftSrcHist;
typedef struct SiftSrcRollup
{
	uint32		ntuples;
	int			ndims;
	int			dim[SIFT_SRC_MAX_RDIMS];	/* leaf ids */
	const int64 *key[SIFT_SRC_MAX_RDIMS];	/* [ntuples] as stored; SCV_CODE dims: a code of dict[j] (the executor translates by value) */
	const uint8 *isnull[SIFT_SRC_MAX_RDIMS];	/* [ntuples], NULL: no tuple has a NULL there */
	const SiftSrcDict *dict[SIFT_SRC_MAX_RDIMS];	/* SCV_CODE dims, else NULL */
	const uint32 *count;
	int			nmeas;
	int			meas[SIFT_SRC_MAX_MEAS];	/* leaf ids */
	const uint32 *nn[SIFT_SRC_MAX_MEAS];
	const SiftSrcI128 *sum[SIFT_SRC_MAX_MEAS];	/* integer measure (numeric: times 10^scale), else NULL */
	const double *sumf[SIFT_SRC_MAX_MEAS];		/* float measure, else NULL */
	const int64 *min[SIFT_SRC_MAX_MEAS];		/* integer measure; meaningless where nn is 0 */
	const int64 *max[SIFT_SRC_MAX_MEAS];
	const double *minf[SIFT_SRC_MAX_MEAS];		/* float measure */
	const double *maxf[SIFT_SRC_MAX_MEAS];
} SiftSrcRollup;
typedef struct SiftSrcRollupNeed
{
	bool		all;			/* more leaves than the arrays hold: every column */
	int			ndims;
	int			dim[SIFT_SRC_MAX_RDIMS + SIFT_SRC_MAX_MEAS];	/* leaf ids: the dims of the query and the leaves of count(leaf) */
	int			nmeas;
	struct
	{
		int			leaf;
		bool		sums;			/* sum / sumf */
		bool		minmax;			/* min and max, minf and maxf */
	}			meas[SIFT_SRC_MAX_MEAS];	/* nn is always given */
} SiftSrcRollupNeed;
#define SIFT_SRC_CAL	128			/* unit_hist(dim): the calendar cells of a date or timestamp leaf, at the grain the unit has, are SIFT_SRC_CAL + the leaf */
typedef struct SiftSrcPreagg
{
	bool		aggs;
	int			npres;			/* the integer leaves whose units keep every distinct value as a key list or bitmap (key_columns), answered by unit_presence */
	int			pres[SIFT_SRC_MAX_DIMS];
	bool		dsets[SIFT_SRC_CAL];	/* by leaf: the leaves whose id sets by calendar month the key groups keep, answered by unit_dset */
	bool		hll[SIFT_SRC_CAL];	/* by leaf: the leaves whose units keep a HyperLogLog sketch (hll_columns), answered by unit_hll */
	int			ndims;
	struct
	{
		int			leaf;
		int			nmeas;
		int			meas[SIFT_SRC_MAX_MEAS];
		bool		minmax;			/* the units written from now on store min and max of the integer measures per group */
		bool		ktab;			/* the dim is only the key table of the segments (a key leaf of the index with no cube dim): a whole segment answers, no unit */
		bool		cal;			/* leaf is a date or timestamp leaf and the histogram groups it by calendar cells (keys: the first day of a cell, days since 2000-01-01; SiftSrcHist.grain), asked for as unit_hist(SIFT_SRC_CAL + leaf) */
	}			dim[SIFT_SRC_MAX_DIMS];
	int			nrollups;
	struct
	{
		int			list;			/* the SCL_ARRAY / SCL_OBJECT leaf; -1: the rollup of the rows of a unit */
		int			ndims;
		int			dim[SIFT_SRC_MAX_RDIMS];
		int			nmeas;
		int			meas[SIFT_SRC_MAX_MEAS];
	}			rollup[SIFT_SRC_MAX_ROLLUPS];
} SiftSrcPreagg;
enum
{
	SSF_RANGES = SIFT_COLOP_SHAPE + 1	/* set holds nset / 2 pairs (lo, hi), inclusive, ascending and apart, PG_INT64_MIN / PG_INT64_MAX where a side is open */
};
typedef struct SiftXStamp
{
	TransactionId next;			/* InvalidTransactionId: the segment does not say */
	TransactionId base;
	uint64		open;
} SiftXStamp;
static inline bool
sift_seg_xstamp(const SiftSegEntry *e, TransactionId *xid)
{
	if (!(e->flags & SIFT_SEG_XSTAMP))
		return false;
	*xid = e->reserved;
	return true;
}
extern SiftXStamp sift_xstamp_pack(TransactionId top, const TransactionId *xid, int n);
extern bool sift_xstamp_union(SiftXStamp *a, const SiftXStamp *b);
#define SIFT_SRCZONE_MAX	(2 * SIFT_COLSRC_MAX_LEAVES)
typedef struct SiftSrcZoneTests
{
	const SiftSrcPrune *zfor;	/* the prune entries of the last begin, and the zone trees made of those that are junctions */
	SiftColPrune *zone;
	int			nzone;
	SiftColPred *zpred;			/* the zone tests of the other entries, kept while the entries are the same */
	int			nzpred;
	const int64 *zvals[SIFT_SRCZONE_MAX];	/* the set of values zpred[i] was made from: the same array is the same values (the entries are made once), so a begin does not compare them */
} SiftSrcZoneTests;
typedef struct SiftSrcConst
{
	bool		unknown;
	bool		isnull;
	int64		v;
} SiftSrcConst;
extern int	sift_srczone_preds(SiftSrcZoneTests *z, MemoryContext cxt, const int *col, const SiftSrcConst *absent, const SiftSrcPrune *prune, int nprune,
							   SiftColPred *out);
extern void sift_ktab_spec(const SiftColSchema *s, SiftCPaggSpec *spec);
#define SIFT_CSET_EXACT			1		/* the sorted distinct keys, as offsets from the smallest in 1, 2, 4 or 8 bytes each */
#define SIFT_CSET_BLOOM			2		/* a bloom filter of the keys */
#define SIFT_CSET_LIMIT			32		/* up to this many distinct keys a unit keeps them exactly in a summary, a bloom filter beyond (a key list has no such limit: it takes the bytes of the unit's share) */
#define SIFT_CSET_LIMIT_MAX		1024	/* a stored exact summary has at most this many keys */
#define SIFT_CSET_PRES_PCT		3		/* the key lists and bitmaps of all the leaves of a unit take at most this share of its bytes together */
typedef struct SiftCSet
{
	uint8		kind;
	uint8		aux;			/* EXACT: bytes of a key offset; BLOOM: probes */
	uint32		n;				/* distinct keys */
	int64		base;			/* EXACT, RUNS: the smallest key; PRES: the key of bit 0 (a multiple of 64) */
	uint64		nbits;			/* BLOOM, PRES: bits */
	const uint8 *data;			/* PRES: little endian words, not aligned */
	uint32		dlen;			/* RUNS: bytes of data */
} SiftCSet;
extern bool sift_cset_build(const int64 *keys, uint32 nd, uint32 limit, StringInfo out);
extern bool sift_cset_build_pres(const SiftCPaggCol *c, Size max_bytes, StringInfo out);
extern bool sift_cset_open(const uint8 *blob, uint32 len, SiftCSet *s);
extern bool sift_cset_matches(const SiftCSet *s, const int64 *keys, uint32 nd);
extern int sift_f1_max_leaves(void);
extern void sift_f1_init_rel(Relation index, SiftColRel *r, const SiftColDef *defs, char **names);
extern bool sift_f1_stored_layout(Relation index, uint32 *hash, uint32 *flags);
extern bool sift_f1_rekey_layout(Relation index, const SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to);
extern void sift_f1_alter_check(Relation index, Datum before);
extern int sift_f1_derived_leaves(Relation index, SiftColRel *r, SiftColDef *defs, int n, int max);
extern void sift_f1_check_build_features(Relation heap, Relation index);
extern int	sift_col_unit_net_rows(const SiftColUnit *unit);
typedef struct SiftColRange
{
	bool		str;
	int64		lo;
	int64		hi;
	const char *slo;
	const char *shi;
	uint32		slolen;
	uint32		shilen;
	bool		slo_excl;
	bool		shi_excl;
	Oid			collid;
} SiftColRange;
struct RelationData;
extern void sift_col_pagg_spec(struct RelationData *index, SiftCPaggSpec *spec);
typedef struct SiftCWbufHint
{
	uint64		gen;			/* 0: unknown */
	BlockNumber hdr;
	BlockNumber tail[SIFT_LANES];
	uint64		ovf_gen;		/* the write buffer whose overflow leaves ovf_known describes */
	uint32		ovf_known;
	uint32		jnull_known;	/* the same for the leaves with a JSON null */
	uint64		ref_gen;		/* the write buffer whose directory entry is marked as one that holds references (SIFT_COL_FORMAT_REFBUF) */
	uint16		format;			/* the format of the buffer gen: the head of its pages (SIFT_COL_FORMAT_WBUFKEY) */
} SiftCWbufHint;
typedef struct SiftCWbufKeys
{
	int			leaf;
	int64		lo;
	int64		hi;
} SiftCWbufKeys;
#ifdef SIFT_TESTING
extern int sift_test_wbuf_key_leaf;
#endif
extern bool sift_cwbuf_append(Relation index, SiftCWbufHint *hint, const SiftColSchema *schema, const SiftColRow *row, TransactionId xmin, bool ref);
extern PGDLLIMPORT bool sift_col_wbuf_ref;
extern PGDLLIMPORT bool sift_col_wbuf_key_range;
extern bool sift_cwbuf_pend(Relation index, SiftCWbufHint *hint, const SiftColSchema *schema, const SiftColRow *row, TransactionId xmin, bool ref, bool *crossed);
extern bool sift_cwbuf_flush(Relation index);
extern bool sift_cwbuf_pending(Oid *index);
/*
 * Provided by the maintenance of the index AM, the counterpart of sift_maint_make_room: waits for the maintenance lock and merges until the
 * directory has room for the active segment; false when it cannot get any. Called without index locks held.
 */
extern bool sift_col_maint_make_room(Relation index);
/* The slots of the write buffer arena (col/f1/wbuf/arena.c): given back when no row finds one; called after a row is written, with no lock held */
extern bool sift_cwbuf_arena_gc_wanted(void);
extern void sift_cwbuf_arena_gc(void);
extern uint64 sift_cwbuf_seal(Relation index, bool force);
extern uint64 sift_cwbuf_seal_vacuum(Relation index);
extern uint64 sift_cwbuf_rotate(Relation index);
typedef struct SiftCWbufToken
{
	uint64		serial;
	uint32		fills;
} SiftCWbufToken;
extern void sift_cwbuf_summary(Relation index, const SiftSegEntry *entry, uint64 *nrows, uint64 *npages);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_cwbuf_fail_grow;
#endif
typedef struct SiftColF1Rel
{
	int			nconn;			/* connections of the index (col/f1/conn/conn.h) and the leaves of each */
	int			conn_found[SIFT_CONN_MAX_CONNECTIONS];	/* the leaf of the found flag of each connection */
	SiftCcPolicy *policy;		/* [ncols] compression policy of each leaf (the compression option) */
	SiftCPaggSpec pagg;			/* the pre-aggregates of every unit the index writes (the preagg option, docs/COL-PREAGG.md) */
	SiftCWbufHint hint;
	int			cut[SIFT_COL_CUT_MAX];	/* the leaves of the option key_cut, most significant first; ncut 0: units are cut by superblock */
	int			ncut;
	uint16		journal_tagatt;	/* the column the records of the journal are tagged by (SIFT_TOMB_KEYS_TAGATT): 0 for none */
} SiftColF1Rel;
struct SiftTombLog;
extern struct SiftTombLog *sift_col_log(Relation index);
extern struct SiftTombLog *sift_col_log_header(Relation index);
extern void sift_col_log_create(Relation index);
extern struct SiftTombLog *sift_col_log_appender(Relation index);
extern void sift_col_tomb_hold_tid(Relation index, ItemPointer tid);
extern void sift_col_track_old_keys(Relation index, Relation heap, Relation old_rel, struct Tuplestorestate *old_rows, bool tombstone);
typedef struct SiftColDead SiftColDead;
extern SiftColDead *sift_col_dead_begin(Relation index, struct SiftTombLog *log, Relation old_rel);
extern void sift_col_dead_note_row(SiftColDead *d, TupleTableSlot *old, AttrNumber upto);
extern void sift_col_dead_add(SiftColDead *d, uint64 key);
extern void sift_col_dead_end(SiftColDead *d);
/* Are the units this index writes now cut by key? The option names the key, and sift.col_format_minor lets minor 17 be written (a lowered setting writes superblock units again, for a rollback) */
static inline bool
sift_col_key_cut(const SiftColRel *r)
{
	return r->f1->ncut > 0 && sift_col_format_minor >= SIFT_COL_FORMAT_PRESENCE;
}
static inline int
sift_col_int_cut_leaf(const SiftColRel *r)
{
	const SiftColDef *def;
	if (!sift_col_key_cut(r))
		return -1;
	def = &r->schema->cols[r->f1->cut[0]];
	return def->parent < 0 && def->kind == SIFT_COLK_SCALAR && def->store == SIFT_COLS_INT ? r->f1->cut[0] : -1;
}
extern uint32 sift_colk_aim_rows(Relation index);
extern uint64 sift_colk_heap_sbs(Relation index);
extern void sift_col_merge_segments(Relation rel, const SiftColSchema *schema, const SiftCcPolicy *policy, const SiftCPaggSpec *pagg,
									const SiftSegEntry *in, int n, int format, SiftColFreezeFn freeze, void *freeze_arg);
extern void sift_col_maint_after_seal(Relation index);
extern bool sift_col_maint_make_room(Relation index);
/* The rows whose delete or update every snapshot sees as committed are cleared in the segments and the write buffer and their tombstones dropped, without waiting for a VACUUM (maintenance lock free) */
extern void sift_col_reads_flush(Relation index);
struct SiftColSource;
extern void sift_col_scan_note(Relation index, const struct SiftColSource *src);
extern bool sift_col_fold_tick(Relation index);
extern PGDLLIMPORT int sift_col_unit_rows;	/* sift.col_unit_rows */
extern Size sift_col_merge_writer_budget(int nparticipants);
extern void sift_col_merge_slice(Relation index, const SiftSegEntry *in, int n, int i, int nslices, int nparticipants, int nmax, SiftSegEntry *out);
extern SiftSegEntry *sift_col_merge_from(Relation index, Relation from, const SiftSegEntry *in, int n, int nfrom, int *nout);
extern void sift_col_merge_switch(Relation index, const SiftSegEntry *in, int n, const SiftSegEntry *out, int nout, TimestampTz start, int part_first, int part_n, const SiftBound *lo0,
								 const uint8 (*known)[SIFT_BOUND_BYTES]);
extern void sift_col_maint_tick(Oid indexoid, int64 dirty_rows);
extern bool sift_col_promote_tick(Relation index);
#define SIFT_BUILD_SOURCE_AUTO	0
#define SIFT_BUILD_SOURCE_HEAP	1
extern PGDLLIMPORT int sift_col_build_source;
extern void sift_col_build_define_gucs(void);
#define SIFT_COL_BTREE_WORKERS	15
/*
 * A segment is cut when its writer holds more than budget bytes. segs: NULL, the build keeps its segments in an array that grows; else the entries of a participant of a parallel build,
 * segcap of them (sift_colb_segs_bound). shared: a participant of a parallel build, which writes through a SHARED target and takes the generations of its
 * segments from the metapage; the rows and heap blocks it did go to the progress of the leader.
 */
#define SIFT_COL_SCAN_LEAVES	64
typedef struct ColScanAcc
{
	slock_t		mutex;
	SiftCcScanSum sum[SIFT_SCAN_KINDS][SIFT_COL_SCAN_LEAVES][2];
} ColScanAcc;
extern bool sift_colp_merge(Relation index, const SiftSegEntry *in, int n, int nworkers, int nslices, TimestampTz start, bool partitions);
#ifdef SIFT_TESTING
/*
 * The superblock (1 = the first) whose participant fails (0 = none); kB the writer of a segment holds before the segment is cut (0 = by maintenance_work_mem)
 */
extern PGDLLIMPORT char sift_test_col_open_stats[256];	/* what the last build by open units did */
extern PGDLLIMPORT int sift_test_col_merge_workers;	/* workers that merge the segments of a parallel build (-1 = those that built them, 0 = the leader alone) */
extern PGDLLIMPORT int sift_test_col_build_source_used;
extern PGDLLIMPORT int sift_test_col_build_spill_said;	/* 1: the NOTICE of the last build's choice said that the segment writer sorts entries on temporary files */
extern PGDLLIMPORT int sift_test_col_choose_mutant;
extern PGDLLIMPORT int sift_test_col_build_btree;	/* the build by a btree on the key (col/f1/build/btree.c): 0 the chooser decides, 1 whenever a btree can, -1 never */
extern PGDLLIMPORT int sift_test_col_btree_entries;	/* entries of the btree the last build read, tuples it found visible and heap blocks it asked for */
extern PGDLLIMPORT int sift_test_col_btree_visible;
extern PGDLLIMPORT int sift_test_col_btree_blocks;
extern PGDLLIMPORT bool sift_test_col_btree_gate_open;	/* a mutant: any btree passes for one that gives the key's order */
extern PGDLLIMPORT int sift_test_col_pick_cache_blocks;	/* heap blocks the cache of the choice holds (-1 = shared_buffers), and what the last choice walked and predicted (col/f1/build/btree_pick.c) */
extern PGDLLIMPORT int sift_test_col_pick_entries;
extern PGDLLIMPORT int sift_test_col_pick_blocks;
extern PGDLLIMPORT int sift_test_col_pick_reads;
extern PGDLLIMPORT int sift_test_col_pick_random;
extern PGDLLIMPORT int sift_test_col_pick_walk_bytes;	/* the bytes the walk of the last choice held: the simulated cache and the keys of the boundaries */
extern PGDLLIMPORT int sift_test_col_pick_spool_bytes;	/* the bytes the last choice estimated the key ranges write */
extern PGDLLIMPORT double sift_test_col_pick_random_us;	/* the costs the choice is made at, in microseconds (-1: measured) */
extern PGDLLIMPORT double sift_test_col_pick_seq_us;
extern void sift_col_btree_test_gucs(void);
#endif
typedef struct SiftF1ReaderOps
{
	SiftSrcLayout *(*layout) (Relation rel);
	void		(*stats) (Relation rel, SiftSrcStats *st);
	void		(*preagg) (Relation rel, SiftSrcPreagg *pa);
	int			(*key_leaf) (Relation rel);
	void	   *(*open) (Relation heap, Relation index, Snapshot snapshot, MemoryContext mcxt, const void *view);
	Size		(*view_size) (void *impl);
	void		(*view_export) (void *impl, void *buf);
	void		(*close) (void *impl);
	void		(*pruned) (void *impl, SiftAggGranCounts *out);
	const SiftSrcLayout *(*source_layout) (const void *impl);
	uint32		(*nsb) (void *impl);
	void		(*select) (void *impl, const SiftFilter *keep);
	void		(*begin) (void *impl, uint32 sb_lo, uint32 sb_hi, const SiftSrcPrune *prune, int nprune);
	void		(*elems) (void *impl, const SiftColPrune *z);
	bool		(*next) (void *impl, SiftSrcUnit *unit);
	void		(*zone) (void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcZone *z);
	void		(*live) (void *impl, const SiftSrcUnit *unit, uint64 *bits);
	bool		(*vet_needed) (void *impl, const SiftSrcUnit *unit);
	void		(*vet) (void *impl, const SiftSrcUnit *unit, uint64 *bits);
	bool		(*filter_types) (void *impl, const SiftSrcUnit *unit, int leaf, uint32 types, uint64 *bits, bool *known);
	void		(*read) (void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcVec *vec);
	bool		(*dict_match) (void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *lut);
	bool		(*filter_text) (void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, bool negate, uint64 *bits, bool *left);
	void		(*tids) (void *impl, const SiftSrcUnit *unit, const uint32 *rows, int n, ItemPointerData *tids);
	bool		(*unit_head) (void *impl, const SiftSrcUnit *unit, int leaf, bool desc, uint32 want, SiftCHeadEnt *out);
	int			(*unit_rows) (void *impl, const SiftSrcUnit *unit);
	bool		(*unit_agg) (void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcUnitAgg *agg);
	bool		(*unit_hist) (void *impl, const SiftSrcUnit *unit, int dim, const SiftSrcRollupNeed *need, SiftSrcHist *h);
	bool		(*unit_rollup) (void *impl, const SiftSrcUnit *unit, int list, const SiftSrcRollupNeed *need, SiftSrcRollup *r);
	bool		(*unit_presence) (void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcPresence *p);
	const void *(*unit_seg) (void *impl, const SiftSrcUnit *unit);
	void		(*super) (void *impl, bool on);
	void		(*split) (void *impl, const SiftSrcUnit *unit);
	bool		(*unit_except) (void *impl, const SiftSrcUnit *unit, int leaf);
	bool		(*unit_keeps_except) (void *impl, const SiftSrcUnit *unit, int leaf);	/* the unit keeps exceptions of leaf, whether or not unit_except can answer net of them */
	bool		(*unit_hll) (void *impl, const SiftSrcUnit *unit, int leaf, const uint8 **blob);
	bool		(*unit_bridge) (void *impl, const SiftSrcUnit *unit, const struct SiftTidBridge *bridge);
	bool		(*seg_count) (void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *rows);
	bool		(*seg_elem_count) (void *impl, const SiftSrcUnit *unit, const SiftColPred *p, uint64 *rows);
	/* count(*) of the rows of that segment whose key of leaf lies in r, from the global order of the leaf: the entries of its exact units, and the superblocks of the others in *read (in cx),
	 * which are read (sift_col_unit_seg_range); false: the segment is read */
	bool		(*seg_range_count) (void *impl, const SiftSrcUnit *unit, int leaf, const SiftColRange *r, MemoryContext cx, uint64 *rows, Bitmapset **read);
	bool		(*seg_hist) (void *impl, const SiftSrcUnit *unit, int dim, SiftSrcHist *h);
} SiftF1ReaderOps;
extern const SiftF1ReaderOps sift_f1_idx_reader;
extern const SiftF1ReaderOps sift_f1_tbl_reader;
extern SiftColSource *sift_f1_idx_colsource(void *impl);
extern SiftSrcLayout *sift_f1_idx_layout(Relation index);
extern void sift_f1_idx_stats(Relation index, SiftSrcStats *st);
extern bool sift_f1_idx_scope_stats(Relation index, SiftSrcStats *st);
typedef struct SiftColParGate
{
	pg_atomic_uint32 ready;
	ConditionVariable readycv;
	slock_t		mutex;
	double		reltuples;
	double		indexed;
} SiftColParGate;
typedef struct SiftColPageHead
{
	SiftLanePageHead lane;
	int64		kmin;
	int64		kmax;
} SiftColPageHead;
#define SiftColPageKeys(page)	((SiftColPageHead *) SiftPageGetData(page))
typedef struct WbufKey
{
	int			leaf;
	bool		has;
	bool		unknown;
	int64		v;
} WbufKey;
static inline uint64
elem_count(const SiftColValue *v)
{
	return v->isnull ? 0 : v->v.i;
}
extern void	wbuf_put_piece(Page page, const ItemPointerData *tid, uint16 flags, const char *payload, Size len, const WbufKey *key);
typedef struct FlipCtx {
	Relation index;
	const SiftSegEntry *entry;
	uint64 at;
	uint8 mask;
	MemoryContext cx;
	bool super_only;
} FlipCtx;
extern void sift_test_flip_segment(void *arg);
typedef struct OrderCtx
{
	const SiftColSchema *schema;
	const int  *leaf;
	int			nleaf;
} OrderCtx;
typedef struct BoundKey
{
	int64		k[SIFT_BOUND_COMPS];
	bool		nul[SIFT_BOUND_COMPS];
	bool		has_tid;
	uint64		tid;
	uint32		rows;			/* the rows of the unit the point stands for, a share of the points of the unit */
} BoundKey;
extern bool sift_colk_segment_bound(SiftColSegment *seg, bool last, SiftBound *out);
extern bool sift_colk_rows_within(SiftColSegment *seg, const SiftBound *lo, const SiftBound *hi);
extern uint32 sift_colk_first_unit(const OrderCtx *ctx, SiftColSegment *seg, const BoundKey *lo);
extern void sift_colk_unit_head(const OrderCtx *ctx, SiftColSegment *seg, uint32 u, BoundKey *bk);
extern BoundKey *sift_colk_slice_bounds(const OrderCtx *ctx, SiftColSegment *const *seg, int nseg, uint64 *n);
#ifdef SIFT_TESTING
extern int64 sift_test_cut_sort_rows;	/* sift._test_col_cut_sorts(): the rows the merges of this backend sorted by a sort, and the kB of temporary files it used */
extern int64 sift_test_cut_sort_disk_kb;
extern int64 sift_test_cut_sort_cut;	/* ... and the rows of an input a window of the merge cut, which the sort did not take */
#endif
#endif	/* SIFT_COL_F1_FFI_H */
