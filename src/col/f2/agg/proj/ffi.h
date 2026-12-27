#ifndef SIFT_COL_F2_AGG_PROJ_FFI_H
#define SIFT_COL_F2_AGG_PROJ_FFI_H

#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "core/host.h"
#include "col/f2/proj/proj.h"
#include "col/f2/key/plan.h"
#include "access/skey.h"
#include "access/tupdesc.h"
#include "col/f2/store/store.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "col/f2/cache.h"
#include "col/f2/sink/sink.h"
#include "col/f2/del/pend.h"
#include "col/f2/vacuum/vm.h"
#include "core/f2/vis.h"

extern const CustomPathMethods sift_agg_proj_sort_path_methods;

typedef struct SiftProjConst
{
	int64		i;
	double		f;
	const char *s;
	uint32		len;
} SiftProjConst;

typedef struct SiftProjPred
{
	int16		leaf;
	uint8		op;				/* SiftProjOp */
	SiftCellKind kind;			/* SIFT_CELL_INT, SIFT_CELL_F8, or SIFT_CELL_STR */
	int			nvals;			/* 1 but for IN */
	const SiftProjConst *vals;
} SiftProjPred;

#define SAGG_P_MAX	SIFT_PROJ_MAX_COLS

typedef struct SiftAggProjPred
{
	int16		leaf;
	uint8		op;				/* SiftAggPredOp */
	int			nvals;			/* IN: the values; else 1 */
	double		sel;			/* the selectivity the planner estimates */
} SiftAggProjPred;

typedef struct SiftAggProjQuery
{
	int			npred;
	SiftAggProjPred pred[SAGG_P_MAX];
	int			norder;
	SiftProjKey order[SAGG_P_MAX];
	int64		limit;			/* -1: none */
	int			nread;			/* the columns of the relation the query reads (a row query) */
	int16		read[SIFT_PROJ_MAX_COLS * 2];
} SiftAggProjQuery;

typedef struct SiftAggProjChoice
{
	int			cand;			/* the index of the candidate, -1: the base parts */
	double		cost;
	double		base_cost;
	int			served;			/* base parts the chosen projection stands for */
	int			fallback[SPW_WHERE_EXC + 1];	/* base parts read from the base, by SiftProjWhy */
} SiftAggProjChoice;

extern int sift_agg_proj_seek_prepare(const SiftProjPartSpec *pps, const SiftProjSpec *spec, const SiftProjPred *p, int n, SiftKeySpec *ks_out, SiftKeyPred **kp_out);

/* Whether the bytes of a cell of the type stand for its values: equal (grouped) or, when ordered, in order under the collation; bpchar ignores trailing blanks, so its bytes do neither */
extern bool sift_proj_type_supported(Oid typid, Oid collid, bool ordered);

typedef struct SiftAggProjHost
{
	Relation	derived;
	uint64		preagg_inputs;
	const SiftF2GranOffer *filter;
	bool        live;
	Relation	rel;			/* the sift_col index, or the sift_table */
	SiftF2Store *store;
	Relation	heap;			/* a sift_col: its heap; NULL for a sift_table */
	Snapshot	snap;
	ScanKey		keys;			/* a sift_col: the keys of the statement's scan, which decide its predicates on the rows the projection does not stand for */
	int			nkeys;
	const SiftProjPred *preds;	/* the same predicates for the cells of a projection; a sift_table's own scan has no keys, so these decide its rows too */
	int			npreds;
} SiftAggProjHost;

/*
 * The parts of every partition one after the other with the facts the rules of f2_proj.h are made of: the partition each is in, the host's view of its visibility, the attributes the
 * column patches of the part touch (a sift_table), the pending deletes of its partition the snapshot sees, and for an AGG part on a sift_col its heap blocks that are not all-visible.
 */
typedef struct SiftAggBaseParts
{
	SiftPartDesc *part;
	uint32	   *part_id;
	int		   *part_seg;		/* the partition of each part */
	SiftProjHostVis *vis;
	uint64	   *cd_bloom;
	int			n;
	int		   *seg_start;		/* nseg + 1 entries: the first part of each partition */
	const SiftPendDelIndex **seg_pdel;	/* of each partition: NULL when the snapshot sees no pending delete in it */
	SiftVmDirtySet dirty;
	int			nseg;
} SiftAggBaseParts;

/* A row the scan found visible: its address and one cell for each column of the relation, of which only the leaves asked for are set; valid until the callback returns */
typedef void (*SiftAggRowFn) (void *arg, uint64 tid, const SiftCell *row);

typedef struct SiftAggProjSource
{
	Relation    rel;
	char        name[SIFT_PROJ_NAME_LEN];
	SiftProjSpec spec;
	SiftProjParts parts;
	uint64      att_bloom;
	uint64      key_bloom;
	SiftProjPartServe *serve;	/* for each base part */
	int			nserved;
} SiftAggProjSource;

typedef struct SiftAggProjCtx
{
	const SiftAggProjHost *h;
	SiftProjColumns cols;
	const SiftPlanSnapshot *plan;
	SiftAggBaseParts base;
	SiftAggProjSource *src;
	int			nsrc;
} SiftAggProjCtx;

/* The cheapest source for the query: ch->cand indexes c->src, -1 for the relation */
extern SiftAggProjChoice sift_agg_proj_ctx_choose(const SiftAggProjCtx *c, const SiftAggProjQuery *q);

/* The generations of the base parts the source stands for, ascending */
extern uint64 *sift_agg_proj_served_gens(const SiftAggProjCtx *c, const SiftAggProjSource *s, int *n);

/*
 * Whether the row at tid is visible in the relation (a HOT chain followed from its root) and, when quals, satisfies the statement's quals: for a row whose cells cannot judge them. guard: the
 * base part of the row, whose visibility map is trusted while the part is current (core/f2/vis.h); NULL for a row of no base part, which the heap decides
 */
typedef bool (*SiftAggSortVetFn) (void *arg, SiftVisF2Guard *guard, uint64 tid, bool quals);

#endif
