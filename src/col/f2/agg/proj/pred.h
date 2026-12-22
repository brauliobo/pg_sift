/*
 * col/f2/agg/proj/pred.h - the predicates of a statement as the cells of a projection can be tested for them: a comparison of one column with a constant (=, <>, <, <=, >, >=) or with a list of
 * constants (IN), on a column compared as integers (integers, dates, timestamps, booleans, a numeric as its scaled integer), floats (float4, float8), or as bytes (text, bytea, uuid). A NULL cell
 * satisfies none of them, as in a WHERE clause; a cell that carries an exception tag (a value the column could not hold) cannot be judged, and the statement is then read from the base.
 */
#ifndef SIFT_COL_F2_AGG_PROJ_PRED_H
#define SIFT_COL_F2_AGG_PROJ_PRED_H

#include "core/host.h"

#include "col/f2/proj/proj.h"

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

extern bool sift_proj_pred_pass(const SiftProjPred *p, const SiftCell *row);
extern bool sift_proj_preds_pass(const SiftProjPred *p, int n, const SiftCell *row);

/* False when a predicate is on a cell of the row that holds an exception tag: no verdict can be given for the row */
extern bool sift_proj_preds_decidable(const SiftProjPred *p, int n, const SiftCell *row);

/* What a sorted source does with a row: hand it out (it passes, or a predicate cannot be decided on it and the caller decides), leave it, or end (no later row can pass) */
typedef enum SiftProjRowVerdict
{
	SRV_TAKE = 0,
	SRV_SKIP,
	SRV_END
} SiftProjRowVerdict;

extern SiftProjRowVerdict sift_proj_row_verdict(const SiftProjKey *first, const SiftProjPred *p, int n, const SiftCell *row);

#endif							/* SIFT_COL_F2_AGG_PROJ_PRED_H */
