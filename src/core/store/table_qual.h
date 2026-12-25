/*
 * core/store/table_qual.h - the quals of a sift_table its store decides as they are written (a comparison of a column with a constant, an IN list of constants, a NULL test), read off the
 * schema of the store (SiftStoreSchema) alone: the planner of the aggregate and the executor of a plain scan of the table judge a clause alike.
 */
#ifndef SIFT_CORE_STORE_TABLE_QUAL_H
#define SIFT_CORE_STORE_TABLE_QUAL_H

#include "postgres.h"

#include "nodes/primnodes.h"

#include "core/store/ops.h"

/* A column of a sift_table whose comparisons its store decides: a number or a time held as it is (not LOSSY, not wide, not a string, whose order a collation may decide) */
extern bool sift_store_table_col_exact(const SiftStoreSchema *t, AttrNumber attno);

/*
 * Does the store decide a comparison of a column of type coltype (numeric: of the scale) with the operand exactly, for = when eq? col/am/preds.c tests the keys it cannot (a NaN, a
 * numeric past the leaf, a timestamptz against a timestamp) as IS NOT NULL and leaves them to a recheck that no scan of a table makes: a parameter is decided only for a type of no such value
 */
extern bool sift_store_table_operand_exact(Oid coltype, int scale, const Node *operand, bool eq);

/* The clause as the store decides it (the column on the left, without a relabel), NULL when it does not */
extern bool sift_store_commute_opexpr(OpExpr *q, Node **lp, Node **rp);
extern void sift_store_deconstruct_array(ArrayType *arr, Oid elemtype, Datum **el, bool **nl, int *n);
extern OpExpr *sift_store_bool_qual(Expr *clause);
extern Expr *sift_store_table_qual(const SiftStoreSchema *t, Expr *clause);

#endif							/* SIFT_CORE_STORE_TABLE_QUAL_H */
