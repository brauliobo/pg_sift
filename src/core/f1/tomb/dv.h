/*
 * core/f1/tomb/dv.h - the deletion record of the tombstone log: one record says that rows of one part (a unit of a segment) were ended by one transaction.
 *
 * A record is a run of slots of the log (core/f1/tomb/tomb.h): a head of kind SIFT_TOMB_DVEC that carries the transaction and command, then body slots of kind SIFT_TOMB_DVEC_BODY that carry
 * the bytes of the rows (a list of 16-bit positions or a bitmap, whichever is smaller). A record never crosses a page of the log, so the appenders cannot interleave two of them, and it
 * is never split by the sort of the log: every slot has the key of the part, and the slots of one key stay in the order they were appended in.
 *
 * The record names a part by two numbers and knows nothing of what the part is: the generation of the segment and the unit's number today, the tail of a partition later.
 */
#ifndef SIFT_CORE_TOMB_DV_H
#define SIFT_CORE_TOMB_DV_H

#include "core/f1/tomb/tomb.h"

/* The bytes a record carries (the slots of a page less the head and the descriptor, 16 bytes each) */
#define SIFT_DV_DATA_MAX		((SIFT_TOMB_CAP - 2) * SIFT_DV_SLOT_BYTES)
#define SIFT_DV_SLOT_BYTES		16

/* Head flags */
#define SIFT_DV_BITMAP			0x0001	/* the bytes are a bitmap of span rows from row_lo, else count 16-bit positions after row_lo */

/* The key of every slot of the records of a part: above KEYS_KEY, ordered by generation and then unit, so that all the records of one segment lie in one range of the sorted log */
#define SIFT_TOMB_DV_BASE		(UINT64CONST(1) << 49)
#define SIFT_DV_UNIT_BITS		24

typedef struct SiftDvDesc
{
	uint32		part;
	uint32		row_lo;			/* the first row the record covers */
	uint32		count;			/* rows it names */
	uint32		span;			/* rows from row_lo to its last row, inclusive */
} SiftDvDesc;

StaticAssertDecl(sizeof(SiftDvDesc) == SIFT_DV_SLOT_BYTES, "the descriptor fills one slot");

typedef struct SiftDvRec
{
	uint64		gen;
	TransactionId xid;
	CommandId	cid;
	SiftDvDesc	desc;
	bool		bitmap;
	uint8		data[SIFT_DV_DATA_MAX];
} SiftDvRec;

/* The slots of the record whose head is at e[0]; 0 when the slots do not describe one */
extern uint32 sift_dv_slots_of(const SiftTomb *e, uint32 avail);

/* Reads the record at e (slots_of(e) slots) */
extern void sift_dv_decode(const SiftTomb *e, uint32 nslots, SiftDvRec *r);

#endif							/* SIFT_CORE_TOMB_DV_H */
