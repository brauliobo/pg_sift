#ifndef SIFT_COL_F2_PREAGG_FFI_H
#define SIFT_COL_F2_PREAGG_FFI_H

#include "col/kll.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"
#include "core/sift.h"
#include "core/span.h"
#include "col/f2/preagg/merge.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/preagg/measure.h"
#include "core/host.h"
#include "core/f2/col_delta/col_delta.h"
#include "col/f2/del/delvec.h"
#include "col/f2/sink/sink.h"

extern bool sift_preagg_index_kll(Relation heap, Oid indexoid, AttrNumber att, Snapshot snap, SiftKll *sketch);

typedef struct SiftPreaggCellCountsHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncubes;
	uint32		ngranules;
	uint32		flags;
} SiftPreaggCellCountsHdr;

StaticAssertDecl(sizeof(SiftPreaggCellCountsHdr) == 16,
				 "SiftPreaggCellCountsHdr must be 16 bytes");

typedef struct SiftPreaggGranCount
{
	uint32		ncells;				/* exact total cells in (cube, granule) */
	uint16		min_block_cells;	/* minimum cells in any SoA block (saturated at UINT16_MAX) */
	uint16		prunable_dim_mask;	/* bit d: SoA block zone maps differ across blocks on dim d */
} SiftPreaggGranCount;

StaticAssertDecl(sizeof(SiftPreaggGranCount) == 8,
				 "SiftPreaggGranCount must be 8 bytes");

typedef struct SiftPreaggCellCounts
{
	SiftPreaggCellCountsHdr hdr;
	SiftPreaggGranCount entries[FLEXIBLE_ARRAY_MEMBER];
} SiftPreaggCellCounts;

static inline bool
sift_preagg_cell_counts_get(const SiftPreaggCellCounts *cc, int cube, uint32 g,
							SiftPreaggGranCount *out)
{
	if (cc == NULL || cube < 0 || (uint32) cube >= cc->hdr.ncubes || g >= cc->hdr.ngranules)
		return false;
	*out = cc->entries[(uint64) cube * cc->hdr.ngranules + g];
	return true;
}

/* exact cells of the granule whose directory entries are span[0..1] */
extern void sift_preagg_cell_counts_build_sec(uint16 hdr_ver, SiftSecInput *secs, int *nsec);
extern SiftPreaggCellCounts *sift_preagg_cell_counts_read(Relation rel, const SiftPart *part);

typedef struct SiftPreaggDistinct
{
	uint16		n;
	uint16		cap;
	bool		packed;
	bool		over;
	uint16		bm_bytes;
	int64	   *vals;
	uint8	   *bm;
} SiftPreaggDistinct;

#define SIFT_PDIST_MULT_SAT	UINT32_MAX	/* the multiplicity a 2-bit code of 3 reads as: three or more, not known */

/* A packed integer set read in order, value by value, without unpacking it */
typedef struct SiftPreaggDistIter
{
	SiftSpan	span;			/* the values not read yet */
	const uint8 *counts;		/* 2-bit multiplicities (1, 2, >= 3), NULL when each is `one` or follows its value */
	uint32		n;
	uint32		i;
	int64		last;
	uint8		mode;
	uint8		one;
	bool		fixed;
	bool		bad;
} SiftPreaggDistIter;

extern bool sift_preagg_dist_iter_init(SiftPreaggDistIter *it, const SiftPreaggDistRef *ref, const uint8 *bytes);
extern bool sift_preagg_dist_iter_next(SiftPreaggDistIter *it, int64 *value, uint32 *mult);
extern void sift_preagg_distinct_add(SiftPreaggDistinct *set, int64 value, const SiftDictEnc *dict, uint32 count);
extern uint32 sift_preagg_distinct_unpack(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *values,
										  uint32 *mult, uint32 cap);
/* The values of the set: the codes (U32_LIST, DICT_BM) or the integers (I64_LIST), ascending; at most cap of them, else cap + 1 */
/* The same decoder on a compute thread: UINT32_MAX for a malformed list. */
extern uint32 sift_preagg_dist_values(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap);
extern SiftPreaggDistRef sift_preagg_distinct_write(SiftPartBuf *dist, SiftPreaggDistinct *set, const SiftDictEnc *dict);
/*
 * The integer set less the values taken, written to out as *kept: taken is ascending, a value once for each row that leaves it. A
 * stream merge, in scratch constant past out. False when a value taken is not in the set or is taken more often than it holds. A
 * multiplicity of SIFT_PDIST_MULT_SAT (sets written before multiplicities were exact) means three or more: up to two can be taken
 * and leave the value in; *saturated is then set, as the multiplicity left is not known.
 */
extern bool sift_preagg_distinct_retract(SiftPartBuf *out, const SiftPreaggDistRef *ref, const uint8 *bytes, const int64 *taken,
										 uint32 ntaken, SiftPreaggDistRef *kept, bool *saturated);

/* plan.c: the distinct values of a sample of the n values of an integer column, at most cap + 1; the codes of a string column in the dictionary of the part are kept */
extern uint32 sift_pag_sample_distinct(const SiftColIn *col, int n, uint32 cap);

struct SiftHll;

typedef union SiftPreaggSketch
{
	void	   *state;
	struct SiftHll *hll;
	SiftKll    *kll;
} SiftPreaggSketch;

extern bool sift_preagg_sketch_merge(SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec, const uint8 *blob,
									 uint32 len, MemoryContext cx);

typedef struct SiftPreaggStream SiftPreaggStream;

extern int	sift_test_preagg_cancel_runs;

typedef struct SiftPreaggPathMeasure
{
	const char *name;
	SiftPreaggMeasureFn fn;
	bool		fact;
} SiftPreaggPathMeasure;

typedef struct SiftPreaggPathSpec
{
	const char *unnest;
	const char *const *dims;
	int			ndims;
	const SiftPreaggPathMeasure *measures;
	int			nmeasures;
	const char *bucket;
	const char *element_enum;
	double		cuts[2];
	bool		per_fact;
	const SiftListLookupDecl *list_lookup;
} SiftPreaggPathSpec;

typedef struct SiftPreaggPaths
{
	int			group;
	int			dim[SIFT_PREAGG_MAX_DIMS];
	int		   *measure;
	int			bucket;
	int			enum_leaf;
	int			fk, raw[2], bypass;
} SiftPreaggPaths;

/* Indexed names and canonical paths come from the base relation's schema. */
extern const char *sift_preagg_paths_validate(const SiftColSchema *base, const SiftPreaggPathSpec *spec, SiftPreaggPaths *out);
extern const char *sift_preagg_sketch_path(const SiftColSchema *base, int group, const char *name, bool kll, uint16 k,
										  SiftPreaggSketchSpec *out);

#define SIFT_PREAGG_DEAD_PCT	15

struct SiftPartDict;
struct SiftColDeltaGranMap;

/* What a query reads of the measures and distinct sets of a cube, a bit for each */
typedef struct SiftPreaggReads
{
	uint32		meas;
	uint32		minmax;
	uint32		float_sum;
	uint32		dist;
	bool		per_fact;
	bool		sketches;
	const struct SiftPartDict *const *cell_dict;	/* optional per-dim dictionary of gran->cells */
	const struct SiftColDeltaGranMap *prior_patch;	/* optional col-delta state baked into gran */
	Size       *peak_bytes;
} SiftPreaggReads;

extern bool sift_preagg_v2_subtract(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, const SiftGranuleView *v, const uint16 *rows, uint16 nrows, const SiftPreaggReads *reads);

/*
 * The groups of a cube of a granule after a column delta gave the rows of an ascending list new values of the integer measure m: each row leaves the sum and the count of the values that are
 * not NULL of its group with the value the granule stores (read at the rows, with the dimensions that find the group) and enters them with values[i], or none when isnull[i]. The caller
 * reads neither the minimum nor the maximum of m. False, with the cells untouched, when m is not an integer measure or the group of a row is not in the cube.
 */
extern bool sift_preagg_v2_repatch(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, const SiftGranuleView *v, int m, const uint16 *rows, const int64 *values, const bool *isnull, uint16 nrows);

#endif
