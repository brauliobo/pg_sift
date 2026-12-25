/*
 * agg/batch_source.h - what a storage format is asked for and gives back to the operators of Sift Aggregate: the columns of a scan (SiftAggInput), the batches of rows (SiftAggBatch) and the source
 * that opens them (SiftAggSource). A format (col/f1/, col/f2/, a test store) includes this file and nothing of agg/; the operators include it through agg/vexpr.h.
 */
#ifndef SIFT_AGG_BATCH_SOURCE_H
#define SIFT_AGG_BATCH_SOURCE_H

#include "postgres.h"

#include "access/attnum.h"
#include "nodes/execnodes.h"

#include "agg/vclass.h"
#include "agg/vec.h"
#include "agg/vexpr/vexpr.h"

#define SIFT_AGG_MAX_COLS	256
#define SIFT_AGG_MAX_MASKS	SIFT_VEXPR_MAX_MASKS

/* A column the scan decodes for the operator: the attribute of the index and how it decodes */
typedef struct SiftAggInCol
{
	AttrNumber	attno;			/* of the index, 1-based, as SiftAggCol.attno */
	Oid			typid;
	SiftVecType type;
	int16		scale;
	uint8		prec;
	const List *path;			/* attno is a jsonb document's leaf (SIFT_AGG_JLEAF_VATT + its leaf), the column the float8 of the member these keys lead to: the document's heap row gives it when the leaf cannot */
	const Const *numeric_match; /* attno is a float8 leaf or map member tested for jsonb_eq with an exact integer constant */
	bool		jsonb_cast;		/* attno is a key's leaf read as (doc -> 'key')::float8 (SiftAggCol.jsonb_cast): a value the leaf cannot hold is cast from its jsonb, not from its `->>` text */
	bool		jint;			/* attno is a key's integer leaf read as an integer cast (SiftAggCol.jint); false for JHELD containment integer read */
} SiftAggInCol;

/* The vector of n rows of column ic of a batch: an SVEC_DATUM column carries its type (typlen, typbyval of ic->typid) */
static inline SiftVec
sift_agg_in_vec(const SiftAggInCol *ic, void *data, uint64 *valid, uint64 *nan, uint16 n, int16 typlen, bool typbyval)
{
	const bool	datum = ic->type == SVEC_DATUM;

	return (SiftVec) {.data = data,.valid = valid,.nan = nan,.len = n,.dense = true,.type = ic->type,.scale = ic->scale,
		.typid = datum ? ic->typid : InvalidOid,.typlen = datum ? typlen : 0,.typbyval = datum && typbyval};
}

/* A boolean the scan decodes as a bitmap: a boolean column, or the presence of a key in a jsonb column */
typedef struct SiftAggInMask
{
	AttrNumber	attno;
	char	   *key;			/* NULL: the boolean column itself */
} SiftAggInMask;

struct SiftSipFilter;
struct SiftSipStats;

/* Shared DSM work-stealing descriptor for parallel SiftAggSource scans (NULL for serial) */
typedef struct SiftSourceParState
{
	const void *refs;			/* nrefs pointer-free format refs (ref_bytes stride each) */
	uint32		nrefs;
	uint32		ref_bytes;
	const uint64 *staged_dead;	/* leader transaction's staged dead row addresses */
	uint32		nstaged;
	uint64	   *next_unit;		/* atomic cursor in DSM: next logical granule index to claim */
} SiftSourceParState;

/* The columns and booleans of one scan, in the order the batches give them */
typedef struct SiftAggInput
{
	Oid			indexoid;		/* the table when is_table: its attributes are the columns, as the attributes of an index are */
	bool		is_table;
	int			nkeys;			/* the columns of the index: the attribute of the table each holds, 0 for an expression; the attributes of a table (keys is not used) */
	AttrNumber	keys[INDEX_MAX_KEYS];
	int			ncols;
	SiftAggInCol col[SIFT_AGG_MAX_COLS];
	int			nmasks;
	SiftAggInMask mask[SIFT_AGG_MAX_MASKS];
	EState	   *estate;			/* the execution the program runs in (the values of PARAM_EXEC): NULL while a path is made */
	const AttrNumber *part_att;	/* a table read as a partition that numbers its columns otherwise (SiftAggRelSource.part_att): its attribute for each attribute the program names; NULL: the same */
	const struct SiftSipFilter *sip;	/* runtime join filter for Layer A granule pruning; NULL: none */
	int			sip_slot;		/* column slot in col[] carrying the join key */
	struct SiftSipStats *sip_stats;	/* optional granule probe/prune counters */
	const SiftSourceParState *par;	/* parallel unit plan & atomic cursor in DSM; NULL: serial */
} SiftAggInput;

/* One batch of a scan: rows the visibility of the heap and the deletions of the index leave, the columns of the input as vectors (col[i] is input column i), the booleans as bitmaps */
typedef struct SiftAggBatch
{
	uint16		n;
	const SiftVec *col;
	const SiftVexprMaskIn *masks;
	const uint64 *mask;			/* the rows taken, NULL: all n */
	const uint64 *tag;			/* a number per row that names it to fetch (a row id of the source), NULL when the operator reads no other column */
	const uint64 *const *raises;	/* of each column, the rows taken whose value the cast of the statement raises for (NULL: none of the column); NULL: no column raises. The operator raises
									 * one of them (SiftAggSource.raise) for a row PostgreSQL casts the value of */
} SiftAggBatch;

typedef struct SiftAggSource SiftAggSource;
typedef struct SiftAggVexpr SiftAggVexpr;

/* The granules (units) a source read, and those its zones and its summaries of key columns ruled out before it read them; the rows of the granules it read, of those the rows it checked against the heap, and
 * the rows it read again from the heap */
typedef struct SiftAggGranCounts
{
	uint64		read;
	uint64		pruned_zone;
	uint64		pruned_skip;
	uint64		pruned_search;	/* the units none of whose rows is in the match set of the scan's bridge (SiftAggScanStats.grans_pruned_search) */
	uint64		bridge_rows;	/* the rows of the units read that the bridge keeps */
	uint64		rows;
	uint64		vetted;
	uint64		log_vetted;
	uint64		reread;			/* the rows whose value the leaves cannot hold, read again from the heap row */
	uint64		point_rows;		/* the rows a point directory named for a key (SiftAggScanStats.point_rows) */
} SiftAggGranCounts;

struct SiftAggSource
{
	/* the next batch, valid until the next call; false at the end. The rows come in the order of the parts when the operator asked for a sorted scan */
	bool		(*next) (SiftAggSource *s, SiftAggBatch *out);
	/* the rows of the partition of this key that have not been given are not wanted (NULL: the source cannot pass over them) */
	void		(*skip) (SiftAggSource *s, const int64 *part_key, const bool *part_nulls);
	/* the columns attnos[0 .. n-1] of the table for the row of the tag, as the Datums of their types */
	bool		(*fetch) (SiftAggSource *s, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull);
	void		(*close) (SiftAggSource *s);
	/* raises the error of the cast of column col at the row of the tag, one of the raises of a batch (NULL: the source gives no raises) */
	void		(*raise) (SiftAggSource *s, int col, uint64 tag);
	/* adds the granules the source read so far to out (NULL: the format counts none) */
	void		(*granules) (SiftAggSource *s, SiftAggGranCounts *out);
};

/* The rows of the batch that pass quals (NULL: the batch's own), written to out as a bitmap of the batch rows; returns how many */
extern uint16 sift_agg_vexpr_filter(SiftVexprCtx *ctx, const SiftAggVexpr *quals, const SiftAggBatch *b, uint64 *out);

/* A copy of the program in cx: the quals an operator hands to a source live as long as the source, not as long as the call */
extern SiftAggVexpr *sift_agg_vexpr_dup(MemoryContext cx, const SiftAggVexpr *quals);

/* A source calls this on a batch before sift_agg_vexpr_filter: the instants of the timestamps of the batch are the zone a program that reads one covers */
extern void sift_agg_vexpr_cover(const SiftAggVexpr *quals, const SiftAggInput *in, const SiftAggBatch *b);

static inline void
sift_agg_release_src_cx(SiftAggSource **src, MemoryContext *cx)
{
	if (*src != NULL)
	{
		(*src)->close(*src);
		*src = NULL;
	}
	if (*cx != NULL)
	{
		MemoryContextDelete(*cx);
		*cx = NULL;
	}
}

#endif							/* SIFT_AGG_BATCH_SOURCE_H */
