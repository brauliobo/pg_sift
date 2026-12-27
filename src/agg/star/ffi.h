#ifndef SIFT_AGG_STAR_FFI_H
#define SIFT_AGG_STAR_FFI_H

#include "postgres.h"
#include "core/host.h"
#include "agg/bytes.h"
#include "agg/spill.h"
#include "agg/star/star.h"
#include "access/skey.h"
#include "utils/relcache.h"
#include "agg/ext.h"
#include "executor/tuptable.h"
#include "utils/typcache.h"
#include "executor/executor.h"
#include "agg/join/ffi.h"
#include "agg/pipe.h"

typedef struct SiftStarRadix
{
	MemoryContext cx;
	SiftSpillSet *parts;		/* radix-partitioned non-NULL-key rows (nparts partitions) */
	SiftSpillSet *nulls;		/* 1-partition spill set for NULL-key rows of preserved dims */
	uint32		nparts;
	uint32		nnull;
	uint64		nrows;
	uint64		bytes;
	uint8	   *scan_buf;
	uint32		scan_cap;
	SiftBytes	rec;
	bool		has_pending;
	SiftStarRow pend_row;
	MemoryContext pend_cx;
} SiftStarRadix;

/* Stream NULL-key rows from rx->nulls BufFile in budget-sized batches into emit callback (zero ExecReScan) */
typedef void (*SiftStarUnmatchedFn) (void *ctx, int d, const SiftStarDim *batch);

/*
 * Fits a raw push (or sift_star_push(d, k)) of column k of table d into *out for the fact column of xd; false when the types cannot push.
 */
extern bool sift_agg_star_fit_raw_push(const SiftAggXDim *xd, const SiftStarDim *d, int k, SiftStarPush push, SiftStarPush *out);
extern bool sift_agg_star_fit_push(const SiftAggXDim *xd, const SiftStarDim *d, int k, SiftStarPush *out);

/*
 * Emits the scan keys of push for key k of xd on index into out[*n] (with at most in_max integers in an IN list); false when push produces no scan key.
 */

struct SiftStarDim;
struct SiftStarProbe;

typedef struct SiftStarLazy SiftStarLazy;

extern uint32 sift_star_lazy_probe(struct SiftStarDim *d, const struct SiftStarProbe *p, uint32 *match);
extern void sift_star_lazy_close(SiftStarLazy *lz);

typedef struct StarCell
{
	SiftStarCls cls;
	Oid			typid;
	bool		native;
	int16		typlen;
} StarCell;

typedef struct StarRead
{
	SiftStarShape shape;
	StarCell	key[SIFT_STAR_MAX_KEYS];
	StarCell	pay[SIFT_STAR_MAX_PAY];
	TypeCacheEntry *range_tc;
} StarRead;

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

/* The run of the dimensions of x read from the plans children, in cx; first: the fact rows PostgreSQL reads when one has no row (agg/star/ffi.h; NULL in a worker, which opens no pass) */
extern SiftAggStarRun *sift_agg_star_begin(const SiftAggExt *x, PlanState *const *children, struct CustomScanState *css, struct SiftAggFirstRow *first, MemoryContext cx);
/* The scan of the fact table the dimensions are joined to: the found flags of its index may answer a dimension (agg/join/ffi.h) from the first pass on */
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
 * keys prove (agg/star/ffi.h; in_max is SiftZoneOps.in_keys_max). Palloc'd; *n of them.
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

#define STAR_MAX_PARTS	(1 << 16)

/* The node (its sub-plans run the quals) and the table of the fact rows; the quals are compiled the first time a pass reads them */
typedef struct SiftAggFirstRow
{
	PlanState  *ps;
	Relation	heap;
	ExprState  *qual;
} SiftAggFirstRow;

#endif
