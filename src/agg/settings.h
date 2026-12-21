/*
 * agg/settings.h - the settings every aggregate scan reads
 */
#ifndef SIFT_AGG_SETTINGS_H
#define SIFT_AGG_SETTINGS_H

#include "postgres.h"

#include "nodes/pathnodes.h"

extern PGDLLIMPORT bool sift_enable_agg;
extern bool sift_planning_without_sift_agg;
extern PGDLLIMPORT bool sift_enable_dim_cache;
extern PGDLLIMPORT bool sift_agg_exact_float;
extern PGDLLIMPORT bool sift_agg_force;

extern void sift_agg_define_gucs(void);

/* sift.agg_force: the price of a path of the aggregate scan against the normal plan's */
extern void sift_agg_force_price(Path *p);
extern Cost sift_agg_forced(Cost c);
extern Cost sift_agg_unforced(Cost c);

#endif							/* SIFT_AGG_SETTINGS_H */
