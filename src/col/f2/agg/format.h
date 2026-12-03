/*
 * col/f2/agg/format.h - the registration of the storage format of the relations of format major 2: a sift_col index and a sift_table, both read through their SiftF2Store.
 */
#ifndef SIFT_F2_FORMAT_H
#define SIFT_F2_FORMAT_H

#include "postgres.h"

#include "agg/vexpr.h"

/* Registers the format at load, so that the operators of Sift Aggregate that read through it (the joins among them) are offered */
extern void sift_f2_agg_format_init(void);

/* The batches of the input over the relation (SiftStoreOps.open); the source is closed by its close */
extern SiftAggSource *sift_f2_agg_source_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted);
extern void sift_f2_agg_source_par_plan(EState *estate, const SiftAggInput *in, SiftParPlan *out);

#endif							/* SIFT_F2_FORMAT_H */
