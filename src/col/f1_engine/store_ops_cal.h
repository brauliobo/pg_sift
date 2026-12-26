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

#endif							/* SIFT_F1_STORE_OPS_CAL_H */
