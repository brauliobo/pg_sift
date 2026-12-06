/*
 * agg/sip_int.h - internal declarations shared between agg/sip_scan.c and agg/sip_exec.c.
 */
#ifndef SIFT_AGG_SIP_INT_H
#define SIFT_AGG_SIP_INT_H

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

#endif							/* SIFT_AGG_SIP_INT_H */
