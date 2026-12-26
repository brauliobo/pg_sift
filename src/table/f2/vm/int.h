/*
 * table/f2/vm/int.h - private helpers shared across table/f2/vm/.
 */
#ifndef SIFT_TBL_F2_VM_INT_H
#define SIFT_TBL_F2_VM_INT_H

#include "core/f2/manifest/manifest.h"
#include "core/f2/vm_xlog.h"
#include "table/f2/vm/vm.h"

#define SIFT_VM_EVEN_BITS UINT64CONST(0x5555555555555555)

typedef struct Span
{
	uint64		lo;
	uint64		hi;
	TransactionId xid;			/* the newest transaction whose rows the span makes visible to everyone */
	uint32		part_id;
	const SiftPartDesc *part;	/* of a clean span: the part, to count its rows */
} Span;

typedef struct Spans
{
	Span	   *v;
	int			n;
	int			cap;
} Spans;

typedef struct VmPartial
{
	BlockNumber vblock;
	TransactionId horizon;
	bool		frozen;
	bool		publish;
} VmPartial;

typedef struct VmOrphanSweep
{
	const VmPartial *entries;
	uint32		n;
	uint64	   *live;			/* n * SIFT_TBL_OFFMASK_WORDS */
	SiftVmClearRange *gaps;
	int			ngaps;
} VmOrphanSweep;

/* Marks that the relation may have orphans; it never turns the map on, which a server without the resource manager could not log */
extern void sift_vm_mark_orphans(Relation rel);

#endif
