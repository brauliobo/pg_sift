/*
 * agg/cost/card.h - the cardinality of a scan of an index of format major 2 from the statistics its parts folded (agg/cost/card_est.h), for the planner: the WHERE clauses of the
 * relation become the predicates of the estimator (integer, date and timestamp columns compared with constants or with an array of constants, IS [NOT] NULL), the others keep
 * PostgreSQL's own selectivity. The estimate replaces PostgreSQL's only when it is trusted (SIFT_AGG_CARD_TRUST), and never for a relation that row security or a security barrier applies
 * to: its counts are those of every tenant, and the rows of a plan are visible in EXPLAIN. A parameter of a generic plan is no predicate: its value is not known, so it proves nothing.
 */
#ifndef SIFT_AGG_COST_CARD_H
#define SIFT_AGG_COST_CARD_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/cost/model.h"
#include "agg/cost/card_est.h"
#include "agg/engine.h"

#define SIFT_AGG_CARD_TRUST	0.5

/* The clauses of a relation as the estimator's query: preds and vals are its storage; rest holds the clauses no predicate describes */
typedef struct SiftAggCardQuery
{
	SiftCardPred preds[SIFT_CARD_MAX_PREDS];
	uint64	   *vals;
	uint32		nvals;
	uint32		cap;			/* the values vals has room for */
	SiftCardQuery q;
	List	   *rest;
	const OpExpr *eq[SIFT_CARD_MAX_PREDS];	/* the clause of each equality to a constant */
} SiftAggCardQuery;

extern void sift_agg_card_query(const List *clauses, Index relid, const IndexOptInfo *ix, SiftAggCardQuery *out);

/* rel->rows from the statistics; false (rel untouched) when the estimate is not trusted or the relation is under row security */
extern bool sift_agg_card_rel(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view);

/* The first leaf of the statistics of the column (0-based) of the index: a column that is an array or a document takes several leaves, so a later column is not at its own position */
extern int sift_agg_card_leaf(const IndexOptInfo *ix, int col);

/* The groups of the keys (Vars of the index) over rows rows, a key without a distinct count of its own taken from PostgreSQL; -1 when no key has one or the relation is under row security */
/*
 * Of each leaf of the index, the share of the rows of the granules the quals keep whose column the scan still decodes to test them: a granule whose zone decides every
 * predicate on the leaf is tested without it (sampled granules; a leaf a clause the statistics cannot describe reads keeps 1). NULL without statistics: every row.
 */
extern double sift_agg_card_groups(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view, const List *group_exprs, double rows);

/* agg/cost/cost.c: the rows of a relation from the statistics of its index (when trusted), the groups of its keys, and the cost of the aggregate scan */
extern double sift_agg_preagg_granule_cells(const SiftCardStatsView *view, const IndexOptInfo *ix, const SiftAggSpec *spec, double g_rows);
/* The attribute of the table the parts of the index are sorted by first (0: none) */
extern AttrNumber sift_agg_lead_heap_att(const IndexOptInfo *ix);

/*
 * The share of the granules (in *sel: of the rows) the quals of rel leave that do not read the key the parts of ix are sorted by first, at most cap: a join that keeps the granules of
 * some keys (sift_agg_join_key_share) keeps that share of them, as the parts hold the rows of each key ordered by the columns after it
 */
extern double sift_agg_off_key_sel(PlannerInfo *root, RelOptInfo *rel, AttrNumber lead, double cap);

/* What the scan pays for the spill of the groups that do not fit the memory of a hash aggregate, priced as PostgreSQL prices its own; *need_bytes: the bytes of the groups */
extern Cost sift_agg_group_spill_cost(const SiftAggSpec *spec, double groups, double rows, double *need_bytes);

/* The inputs of that cost (agg/cost/model.h) for a scan that spreads over workers: the bytes decoded, the share of the decoded rows that pass the quals, and the open the workers do not share */
typedef struct SiftAggAggPrice
{
	SiftCostInputs in;
	double		selectivity;
	Cost		open;
	double		rows_in_units;
	double		budget_rows;	/* rows_in_units before F2 preagg scaling: the granules workers actually claim */
	double		granule_rows;	/* the rows of a granule of the index: what a participant of a parallel scan claims at a time */
	double		answered;		/* the share of the rows of the index its pre-aggregates answer (sift_agg_preagg_answered) */
	double		range_prune;	/* the granule prune share from base/range/join-range quals before route/key_runs */
} SiftAggAggPrice;

/* the price of the scan of an index for a spec whose pruning and route are fixed: one for any groups, which the cost of the scan sets */
extern SiftAggAggPrice sift_agg_agg_price(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec);
extern void sift_agg_price_cost(const SiftAggAggPrice *price, double groups, Cost *startup, Cost *total);

extern void sift_agg_scan_price(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, AttrNumber key, const List *vqual, Cost *open, Cost *total);

/* Per row decoded, the search of the constants of the IN lists among the clauses (over the columns of the table) that a scan of the index ix tests each row against */
extern Cost sift_agg_in_lists_cost(const IndexOptInfo *ix, const List *clauses);

/* What a scan pays to give one row it fetches by its tag: of a sift_table its locate and decode (SIFT_TABLE_FETCH_OPS), of an index the tuple of the heap */
extern Cost sift_agg_fetch_cost(bool is_table);

/* The elements of a constant array (0: NULL or no constant) */
extern uint32 sift_agg_const_array_len(const Node *e);

/* What a sequential read of the relation with its own conditions costs, less the page reads of the share of its pages the cache holds, as sift_agg_dim_cost prices a dimension */
extern Cost sift_agg_rel_read_cost(const RelOptInfo *rel);

/*
 * What the node pays to read a dimension whole: the price of its plan, less the page reads of the share of its pages the cache holds when a sequential scan takes the table or a btree
 * index-only scan reads the whole index (no condition bounds its leading key); a nested loop is its two sides so priced, and either a probe of the cached index of the inner side for
 * each outer row or PostgreSQL's own price of the loop's rescans and joined rows
 */
extern Cost sift_agg_dim_cost(const PlannerInfo *root, const Path *child, const RelOptInfo *fact);

/*
 * The same with the btree reads for the keys of IN lists as the cache holds their pages: their descents (one a key the sorted keys do not find on a page already read), their entries and
 * the heap pages of their rows, as the probes of a nested loop are priced. It chooses among the plans of one dimension (the keyed read or the whole one of a table the statistics say
 * nothing of, whose index PostgreSQL prices for a heap order it does not know; the plans of the join of chained dimensions); the statement keeps PostgreSQL's price of an index read for
 * keys, as the normal plan that reads the same index is priced
 */
extern Cost sift_agg_read_cost(const PlannerInfo *root, const Path *child, const RelOptInfo *fact);

/* What one run of the inner side of a nested loop costs when it probes an index for the row of its outer side (a sub-select run for each row: its plan started again as well); -1 when it does not */
extern Cost sift_agg_probe_run_cost(const Path *inner);

/* The share of the rows of the relation the keys most common values of the column hold above share of its rows: 0 for a flat column of no fewer values than keys/share, or one without statistics */
extern double sift_agg_key_top_excess(PlannerInfo *root, RelOptInfo *rel, AttrNumber att, double keys, double share);

/* The same for the clauses of the sift_table relid: its ctid bounds keep the share of its sampled granules that have a row on a block of the range, as its scan reads them (PostgreSQL prices
 * them by the pages of the relation, which are not its TID space); a format that keeps no TID envelope of its granules, the share of the virtual blocks it handed out that the range covers */
extern double sift_agg_table_prune(PlannerInfo *root, Index relid, const List *clauses, AttrNumber lead_att);
/* The share of the granules of the sift_col index ix the clauses (RestrictInfos of rel) leave: the zones of its sampled granules, its TID envelopes and its lead key */
extern double sift_agg_index_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, List *clauses);

#endif							/* SIFT_AGG_COST_CARD_H */
