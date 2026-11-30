/*
 * col/f1_engine/store_ops_cal.h - a key or a test of Sift Aggregate that is an expression of one date or timestamp leaf of a Format 1 unit (date_trunc, extract, ::date: agg/qual/grain.h), answered
 * from the groups of the leaf's histogram or from its calendar cells (col/f1_engine/store_ops_preagg.c): the key of a group is the expression of its value, the key of a cell the expression of
 * its first instant, which is the key of every row of the cell when the expression keeps its value over cells of that grain; a test is decided the same way.
 */
#ifndef SIFT_F1_STORE_OPS_CAL_H
#define SIFT_F1_STORE_OPS_CAL_H

#include "postgres.h"

#include "agg/engine.h"
#include "col/f1/src_exec.h"
#include "col/f1_engine/store_ops_preagg_pred.h"

typedef struct SiftF1CalKey SiftF1CalKey;
typedef struct SiftF1CalTest SiftF1CalTest;

/* The first key of spec as such a key, in cx, and its leaf of the layout in *leaf; NULL for any other key */
extern SiftF1CalKey *sift_f1_cal_key_open(MemoryContext cx, const SiftAggSpec *spec, const SiftSrcLayout *lay, int *leaf);

/* The groups of h give the key of their rows: the values of the leaf, or calendar cells of a grain the expression keeps its value over */
extern bool sift_f1_cal_key_fits(const SiftF1CalKey *k, const SiftSrcHist *h);

/* Row row of the next keys is the key of group r of h */
extern void sift_f1_cal_key_put(SiftF1CalKey *k, const SiftSrcHist *h, uint32 r, int row);

/* The keys of rows 0 .. n - 1 put since the last call, valid until the next one */
extern SiftVec *sift_f1_cal_key_vec(SiftF1CalKey *k, int n);

/* The boolean clause of the column vars (its one Var of the heap, varno 1) of type typid as such a test, in the current context; NULL for any other clause */
extern SiftF1CalTest *sift_f1_cal_test_of(const Node *clause, const List *vars, Oid typid);

/* Whether the rows of group r of h pass the test: a value of the leaf (a histogram) or the NULL group */
extern bool sift_f1_cal_test_passes(SiftF1CalTest *t, const SiftSrcHist *h, uint32 r);

/* What the test says of the rows of the calendar cell r of h: SF1V_SOME when it does not keep its value over cells of its grain */
extern SiftF1Verdict sift_f1_cal_test_cell(SiftF1CalTest *t, const SiftSrcHist *h, uint32 r);

#endif							/* SIFT_F1_STORE_OPS_CAL_H */
