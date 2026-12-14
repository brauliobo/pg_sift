/*
 * table/f2/vac_order.h - O(N log N) ordering of compaction chunks (attaching small overlapping strays to their oldest host).
 */
#ifndef SIFT_TBL_F2_VAC_ORDER_H
#define SIFT_TBL_F2_VAC_ORDER_H

#include "col/f2/f2.h"

typedef struct SiftVacHeld
{
	int			part;			/* the place of the partition in the manifest read */
	FullTransactionId oldest;	/* what it holds, before it is settled */
} SiftVacHeld;

extern int sift_vac_by_age(const void *a, const void *b);
extern int sift_vac_by_held(const void *a, const void *b);

/* Keep each small overlapping part in the same chunk as its oldest host (chosen is age-ascending). */
extern void sift_vac_order_chunks(const SiftPartDesc **chosen, int n, bool *attached);

#endif							/* SIFT_TBL_F2_VAC_ORDER_H */
