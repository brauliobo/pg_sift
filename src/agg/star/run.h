/*
 * agg/star/run.h - the dimensions of a star join read from the plans of the node (custom_plans) into the tables of agg/star/star.h, and the passes a dimension too big for its share of
 * work_mem is read in: its keys fall into as many classes as it takes for one class to fit, and each pass joins the fact rows of one class (every fact row is in one pass). A class that is still
 * more than work_mem (the rows of one key) is read in chunks that each fit, and the fact rows of the class are joined to each chunk in a pass of its own, as an inner join (a right one when the join
 * keeps the rows of the dimension: those of a chunk no fact row matched come out at the end of its pass). A left, full, semi or anti join whose condition is its keys then joins the fact rows to the
 * distinct keys of the class in a last pass, as an anti join (a fact row of a key the class has no row of comes out once) or a semi join; a range semi or anti join, or one of those with a condition on the
 * pairs, fails naming work_mem.
 */
#ifndef SIFT_AGG_STAR_RUN_H
#define SIFT_AGG_STAR_RUN_H

#include "postgres.h"

#include "executor/executor.h"

#include "agg/ext.h"
#include "agg/join/found.h"
#include "agg/pipe.h"

typedef struct SiftAggStarRun SiftAggStarRun;
struct CustomScanState;
struct SiftAggFirstRow;
struct SiftAggScanSrc;

typedef enum SiftStarOpen
{
	SSO_DONE,					/* no pass is left */
	SSO_EMPTY,					/* the pass joins no fact row: an inner join of a dimension with no row of it */
	SSO_SCAN					/* the dimensions of the pass are read: scan the fact table */
} SiftStarOpen;

/* The run of the dimensions of x read from the plans children, in cx; first: the fact rows PostgreSQL reads when one has no row (agg/star/first_row.h; NULL in a worker, which opens no pass) */
extern SiftAggStarRun *sift_agg_star_begin(const SiftAggExt *x, PlanState *const *children, struct CustomScanState *css, struct SiftAggFirstRow *first, MemoryContext cx);
/* The scan of the fact table the dimensions are joined to: the found flags of its index may answer a dimension (agg/join/found.h) from the first pass on */
extern void sift_agg_star_fact(SiftAggStarRun *r, const SiftAggSpec *spec, const SiftAggFoundFact *fact, const struct SiftAggScanSrc *src);
/* The column of the fact scan that holds the found flag dimension d is answered by; false when it is read from its plan */
extern bool sift_agg_star_found_col(const SiftAggStarRun *r, int d, SiftAggCol *col);
/* Reads the dimensions of the pass, which the node joins in scans fact scans (one for each partition of a partitioned fact); the first call (pass 0) chooses the classes of the ones that do not fit */
extern SiftStarOpen sift_agg_star_open(SiftAggStarRun *r, uint32 pass, uint32 scans);
extern void sift_agg_star_open_raw(SiftAggStarRun *r);
extern bool sift_agg_star_next_raw(SiftAggStarRun *r);
extern PlanState *sift_agg_star_dim_ps(const SiftAggStarRun *r, int d);
extern const List *sift_agg_star_dim_states(const SiftAggStarRun *r);
/* No fact row of the pass gets past the dimensions before the first one whose rows the join keeps: one of them is an inner or semi join with no row; a scan then reads no fact row, unless
 * PostgreSQL's plan reads every one (SAGG_EMPTY_ALL) */
extern bool sift_agg_star_joins_none(const SiftAggStarRun *r);
/* A scan of the pass has read its fact rows: the last one sends the rows of the dimensions of a RIGHT or FULL join that no scan matched through the pipe of that scan */
extern void sift_agg_star_scan_end(SiftAggStarRun *r, SiftAggPipe *p);
/*
 * The keys of a scan of the pass of the fact index: keys and, for each key column of the index an inner or semi dimension ahead of the first RIGHT or FULL one is joined by, what its
 * keys prove (agg/star/keys.h; in_max is SiftZoneOps.in_keys_max). Palloc'd; *n of them.
 */
extern ScanKey sift_agg_star_scan_keys(SiftAggStarRun *r, Relation index, ScanKey keys, int nkeys, uint32 in_max, int *n);
/*
 * The keys a fact scan can test its columns by: of each inner or semi dimension ahead of the first RIGHT or FULL one keyed by a fact column (SAGG_SRC_ATTR), the attribute (att[i]),
 * the table and its key (dim[i], key[i]), the dimension description (xdim[i]), and the fitted push (push[i]).
 */
extern int	sift_agg_star_attr_pushes(const SiftAggStarRun *r, int *att, const SiftAggXDim **xdim, const SiftStarDim **dim, int *key, SiftStarPush *push);
/*
 * The keys an unnest scan of the pass can test the elements by: of each inner or semi dimension ahead of the first RIGHT or FULL one keyed by a column of the element (SAGG_SRC_ELEM), the column
 * (elem[i]), the table and its key (dim[i], key[i]) and what its keys prove (push[i]), at most SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS of them; the scan adds the columns it filtered.
 */
extern int	sift_agg_star_elem_pushes(const SiftAggStarRun *r, int *elem, const SiftStarDim **dim, int *key, SiftStarPush *push);
/* The dimensions of the pass for a pipe */
extern void sift_agg_star_attach(const SiftAggStarRun *r, SiftAggPipe *p);
/* After pass 0: every dimension fits in one pass (no class of keys or chunk is left for another) */
extern bool sift_agg_star_one_pass(const SiftAggStarRun *r);
/* The whole row table, if materialized. The required lookup raises when work_mem limited the table. */
extern const SiftStarDim *sift_agg_star_dim_try(const SiftAggStarRun *r, int d);

#endif							/* SIFT_AGG_STAR_RUN_H */
