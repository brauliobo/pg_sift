/*
 * col/f2/l0/stage_int.h - what l0_stage.c (the stage of a transaction: its rows by partition and by address, its deletes) and l0_stage_flush.c (writing them) share.
 */
#ifndef SIFT_L0_STAGE_INT_H
#define SIFT_L0_STAGE_INT_H

#include "col/f2/l0/stage.h"
#include "core/spool.h"

extern void sift_stage_queue_update(SiftTxnStage *st, SiftSpoolPool *pool, uint64 tid, SiftStageBy by);
extern void sift_cdi_restore_updates(Relation index, SiftTxnStage *st);
extern void sift_stage_drain_updates(Relation rel, SiftTxnStage *st);
extern void sift_stage_updates_end_sub(SiftTxnStage *st, SubTransactionId sub, SubTransactionId parent);

extern void sift_stage_del_stream(SiftTxnStage *st, Snapshot snap, void (*emit) (void *, uint64 *, int), void *arg);
extern void sift_stage_del_index_reset(SiftTxnStage *st);

#endif							/* SIFT_L0_STAGE_INT_H */
