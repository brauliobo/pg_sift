/*
 * table/f2/slot.h - the tuple table slot of a sift_table of format major 2: a virtual slot that records which row of which granule it holds and decodes an attribute when an
 * expression asks for it (slot_getsomeattrs reaches it with the number of leading attributes the query reads). A scan or a fetch decodes no column; count(*) reads none, and a
 * lookup that returns one integer reads the blocks of that column, not those of the granule.
 */
#ifndef SIFT_TBL_F2_SLOT_H
#define SIFT_TBL_F2_SLOT_H

#include "executor/tuptable.h"

#include "col/f2/gbuf/gbuf.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/gcache.h"
#include "table/f2/row/pack.h"

extern const TupleTableSlotOps *sift_f2_slot_ops(void);

/* Attribute attnum of the row alone, without the attributes before it: the others are decoded when a read of the leading attributes reaches them (PostgreSQL's callbacks ask for a number of leading ones) */
extern Datum sift_f2_slot_getattr_single(TupleTableSlot *slot, int attnum, bool *isnull);
/* The slot holds the version the running command wrote of its row (the row an UPDATE returns): its system columns name that command, which no snapshot of the command sees */
extern void sift_f2_slot_mark_written(TupleTableSlot *slot, CommandId cid);
extern void sift_f2_slot_note_epq_ack(TupleTableSlot *slot, const RelFileLocator *loc, uint64 tid, CommandId cid);
extern Datum sift_f2_slot_patch_datum(const SiftF2Store *store, Form_pg_attribute att, SiftCellKind kind, uint8 scale, const SiftColDeltaPatch *p, MemoryContext cx);
/* Restrict lazy getsomeattrs decoding on a SiftF2Slot to the attributes in want (1-based attnos). */
extern void sift_f2_slot_set_want(TupleTableSlot *slot, const Bitmapset *want);

#endif							/* SIFT_TBL_F2_SLOT_H */
