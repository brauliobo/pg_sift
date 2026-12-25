/*
 * agg/sip_int.h - internal declarations shared between agg/sip_scan.c and agg/sip_exec.c.
 */
#ifndef SIFT_AGG_SIP_INT_H
#define SIFT_AGG_SIP_INT_H

#include "agg/agg.h"
#include "agg/sip_scan.h"

enum
{
	SIFT_SIP_PRIV_INTS = 0,		/* source oid, fact rti, dimension relid, dimension rti, fact key attno, dimension key attno, estimated dimension rows, is_table, covered */
	SIFT_SIP_PRIV_FACT_QUALS = 1,
	SIFT_SIP_PRIV_DIM_QUALS = 2
};

extern int sift_agg_sip_add_key_col(SiftAggInput *in, const Var *v);
extern bool sift_agg_sip_covered(SiftAggInput *in, Index relid, Oid heapoid, const AttrNumber *atts, int n, int *slots);
extern int sift_agg_sip_read_attrs(Relation heap, const List *exprs, Index relid, AttrNumber *atts);
extern CustomScan *sift_agg_sip_plan_init(RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses,
										  const CustomScanMethods *methods, int priv_a, int priv_b);
extern void sift_agg_sip_begin_attrs(Relation rel, const CustomScan *cs, AttrNumber **attnos, int *nattrs, Datum **fvals, bool **fnull);
extern TupleTableSlot *sift_agg_sip_emit_row(TupleTableSlot *slot, SiftAggSource *src, const SiftAggBatch *b, uint16 *pos,
											 const AttrNumber *attnos, int nattrs, Datum *fvals, bool *fnull,
											 const int *slots, const SiftAggInCol *cols, MemoryContext per_tuple_mcx,
											 uint64 *fetches);

#endif							/* SIFT_AGG_SIP_INT_H */
