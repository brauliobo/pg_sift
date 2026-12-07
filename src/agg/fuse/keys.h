/*
 * agg/fuse/keys.h - what arms of different scan keys need to read the index in one pass (agg/fuse/fuse.h): each arm says which values of the lead key column its quals allow and which quals
 * it has besides; the pass reads with the other quals as they are (the arms have equal ones) and with the union of the lead key values, and each arm then takes of the rows of the pass those
 * its own quals on the lead key allow (its gate, a SiftClause over the columns the quals read).
 */
#ifndef SIFT_AGG_FUSE_KEYS_H
#define SIFT_AGG_FUSE_KEYS_H

#include "postgres.h"

#include "utils/rel.h"

#include "agg/engine.h"
#include "agg/fuse/fuse.h"

struct SiftClause;
struct SiftAggScanSrc;

/* Plan-time check: true when no expression, key, aggregate, derivation, or join/unnest item in spec may raise */
extern bool sift_agg_fuse_plan_ok(PlannerInfo *root, const SiftAggSpec *spec, bool *date_range_raises);

extern bool sift_agg_group_order_may_raise(const SiftAggSpec *spec);

/* Execution-time raising classes an arm may hit after plan-time checks pass */
#define FUSE_RAISE_DATE		0x01
#define FUSE_RAISE_OVF		0x02
#define FUSE_RAISE_UNNEST	0x04
#define FUSE_RAISE_OTHER	0x08

/* True when executing under a cursor or rescannable partial-fetch context */
extern bool sift_agg_fuse_cursor_exec(const EState *estate, int eflags);

/* Exec-time check: true when the arm may safely share a scan pass (no raising expression, cast, or unnest element) */
extern bool sift_agg_fuse_arm_ok(const SiftAggSpec *spec, const struct SiftAggScanSrc *sources, int nsources,
								 EState *estate, const Plan *arm_plan, int eflags, uint8 *raise_mask_out);

/* Fills the key set and the quals of the arm from the quals of the spec, and the check of arms that may fuse with different keys */
extern void sift_agg_fuse_describe(SiftAggFuseArm *arm, Relation rel, bool is_table, const SiftAggSpec *spec);

/* True when the cohort has at least one qual shared by every arm */
extern bool sift_agg_fuse_has_common(const SiftAggFuseCohort *c);

/* Common quals, ScanKeys, and per-arm gates for one source of a fused cohort (arms[i].spec must already hold each arm's source spec) */
extern ScanKey sift_agg_fuse_prep_pass(SiftAggFuseCohort *c, SiftAggScanArm *arms, PlanState *ps, MemoryContext cx, const struct SiftAggScanSrc *src, bool is_part, int *nkeys);

/* The spec of an arm for the pass (the spec with the columns its gate reads added) and its gate: the quals of the arm that are not common; false when the arm has none */
extern bool sift_agg_fuse_gates_fit(const SiftAggFuseCohort *cohort);

#endif							/* SIFT_AGG_FUSE_KEYS_H */
