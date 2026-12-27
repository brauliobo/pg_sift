/*
 * table/f2/lock/int.h - what the row locks of a transaction touched (f2_lock_touched.c), for f2_lock.c: the rows it holds in tier 1, to give back at its end, the ones of a
 * subtransaction in a list of their own so that its end costs what it holds.
 */
#ifndef SIFT_TABLE_F2_LOCK_INT_H
#define SIFT_TABLE_F2_LOCK_INT_H

#include "postgres.h"

#include "access/xact.h"

#include "table/f2/lock/esc.h"

extern void sift_rowlock_spill_reset(void);

#endif
