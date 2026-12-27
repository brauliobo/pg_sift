#ifndef SIFT_AGG_UNNEST_FFI_H
#define SIFT_AGG_UNNEST_FFI_H

#include "postgres.h"
#include "nodes/pathnodes.h"
#include "agg/plan/int.h"
#include "agg/unnest/jsonb.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "agg/ext.h"
#include "agg/expr/pg.h"
#include "agg/vec.h"
#include "col/col.h"
#include "nodes/execnodes.h"

/*
 * True if node n contains a PARAM_EXEC that belongs to sp->parParam (a column/expression of the outer fact row).
 */
extern bool sift_agg_exists_has_subplan_param(const Node *n, const SubPlan *sp);

extern List *sift_agg_unnest_path_bounds(const SiftAggExt *x);

struct SiftUnnestIn;
struct SiftAggStarRun;
struct SiftPred;

typedef struct SiftAggElemEval SiftAggElemEval;

/* The quals (SiftAggExt.elem_where) over the element columns, in their order; they compiled when the statement was planned */
extern SiftAggElemEval *sift_agg_elem_eval_open(MemoryContext cx, const List *quals);
/* Compute a 6-bit bin mask when every qual in ee only reads col and pred_mask matches every predicate */
extern bool sift_agg_elem_eval_where_mask(const SiftAggElemEval *ee, int col,
										  bool (*pred_mask) (const struct SiftPred *p, const void *ctx, uint8 *mask_out),
										  const void *ctx, uint8 *mask_out);
/* True when ee consists of a single native equality predicate col = 'str' */
extern bool sift_agg_elem_eval_where_eq_str(const SiftAggElemEval *ee, int col,
											const char **val_out, uint32 *len_out);
/*
 * bit e of keep, for the elements [lo, hi), is whether element e passes the quals; ev: the element columns. Each qual PostgreSQL evaluates runs, as in the normal plan, only on the elements the quals
 * before it keep, of the rows of rows (its parent_mask, poison and doc_valid; the elements of rows read from the heap: NULL, all of them): an error it raises is one the normal plan raises
 */
extern void sift_agg_elem_eval(SiftAggElemEval *ee, const SiftVec *ev, uint32 lo, uint32 hi, const struct SiftUnnestIn *rows, uint64 *keep);

typedef struct SiftAggRowTests SiftAggRowTests;

extern SiftAggRowTests *sift_agg_row_tests_open_exec(MemoryContext cx, const SiftAggSpec *spec);
typedef int (*SiftAggTestColumnSlot) (void *arg, const SiftAggCol *col);
extern void sift_agg_row_tests_bind_dims(SiftAggRowTests *t, const struct SiftAggStarRun *star, SiftAggTestColumnSlot slot, void *arg);
/* The elements of one stream of a batch (SiftAggExt: an array of the rows): its layout, the rows that have the array, and the element columns of the granule */
typedef struct SiftAggStreamIn
{
	const SiftArrayLayout *lay;
	const uint64 *doc_valid;
	const SiftVec *ev;
} SiftAggStreamIn;

/*
 * The tests of the rows of the batch that are in rows, each on the elements of its stream (in[stream]): yes[k] bit r is whether test k is true of row r, known[k] whether the row has a document (a
 * test of a NULL document is not true). col: the columns of the batch, outer[k * SIFT_AGG_XCMPS + c] the one comparison c of test k is with.
 */
extern void sift_agg_row_tests_eval(SiftAggRowTests *t, const SiftAggStreamIn *in, const SiftVec *col, const int *outer, const uint64 *rows, uint64 yes[][SIFT_VEC_WORDS],
								   uint64 known[][SIFT_VEC_WORDS]);
extern void sift_agg_row_tests_eval_mask(SiftAggRowTests *t, const SiftAggStreamIn *in, const SiftVec *col, const int *outer, const uint64 *rows, uint32 test_mask,
										 uint64 yes[][SIFT_VEC_WORDS], uint64 known[][SIFT_VEC_WORDS]);
/*
 * Test k of one row whose nel elements are ev, with the one value outer[c] each comparison c is with. late[e] (late NULL: none) is the error the members of element e raised
 * (sift_agg_recfn_values): as PostgreSQL's EXISTS, which stops at the first element that passes, it is the statement's when no element before it passes
 */
extern bool sift_agg_row_test_one(SiftAggRowTests *t, int k, const SiftVec *ev, uint32 nel, const SiftVec *outer, const SiftVec *col, uint32 row, ErrorData *const *late, ErrorData **err);

/*
 * The equalities `element column = constant` (OpExprs over SIFT_AGG_ELEM_VATT + the column) of the tests of stream s that every row the statement keeps passes (need 1, or a WHERE that reads the
 * flag as true): a row the layout holds none of whose elements passes one of them is not kept, so a format may leave unread the units whose elements cannot pass one. calls: one of those tests
 * is an EXISTS, which a row whose list the layout cannot hold decides by calling its function (that may raise for a JSON null), not by a containment
 */
extern List *sift_agg_ext_required_elems(const SiftAggExt *x, int s, bool *calls);

/*
 * An equality eq of sift_agg_ext_required_elems as the predicate p of the leaf of its element column, its value in v: false when the column has no leaf of its own (a kind, an array the index
 * keeps as its image alone, whose leaf holds the whole images) or the leaf cannot decide it
 */
extern bool sift_agg_elem_leaf_pred(const SiftAggXElem *el, const OpExpr *eq, SiftColPred *p, SiftColValue *v);

typedef struct SiftAggLateProbe SiftAggLateProbe;

/* The items and the quals of the element (SiftAggExt.late_where) over the members of rec, the evaluation of the function of the rows read from the heap */
extern SiftAggLateProbe *sift_agg_late_probe_open(const List *items, const List *where, EState *estate, const SiftAggRecFn *rec);

/*
 * The elements of a chunk of nel members of rec, read from the heap, that the quals ee keep (NULL: all), and in *late the error of the late columns of each kept member (NULL: rec computes none).
 * When the quals read a late column, a member whose cast raised is tested by the quals as the statement has them: the error is the statement's when they reach the cast, as they do in its plan.
 */
extern uint64 *sift_agg_late_keep(SiftAggLateProbe *lp, SiftAggElemEval *ee, SiftAggRecFn *rec, ExprContext *econtext, MemoryContext cx, SiftVec *ev, uint32 nel, ErrorData ***late);

#endif
