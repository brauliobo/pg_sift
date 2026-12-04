#ifndef SIFT_CORE_F2_PAR_PART_H
#define SIFT_CORE_F2_PAR_PART_H

#include "core/f2/manifest/manifest.h"
#include "core/scan_types.h"

/* The worker can reopen a part or L0 slab from its ref without rewalking the manifest. */
#define SIFT_PAR_PART_L0_SLAB		(UINT16_C(1) << 0)
#define SIFT_PAR_PART_ALL_VISIBLE	(UINT16_C(1) << 2)
#define SIFT_PAR_PART_HAS_PEND_DEL	(UINT16_C(1) << 3)

typedef struct SiftParPartRef
{
	SiftParPartHdr hdr;
	SiftPartDesc desc;
	uint64		part_id;
	BlockNumber l0_slab_blk;
	BlockNumber pend_del_blk;
	uint32		g_base;			/* the first granule of the unit, in its part */
	uint32		entry_flags;	/* SIFT_PARTENTRY_* of its partition: a participant reads the column delta chain the partition has, as the serial scan does */
	uint64		manifest_gen;	/* where the chain's anchor is read: the partition's list (core/f2/manifest/manifest.h) */
	uint64		manifest_ver;	/* the version of the manifest the leader read the parts at: a participant's visibility fence starts from it */
	BlockNumber manifest_blk;
	uint32		pad2[5];
} SiftParPartRef;

StaticAssertDecl(offsetof(SiftParPartRef, hdr) == 0, "the scheduler reads the header at the start of a ref");
StaticAssertDecl(sizeof(SiftParPartRef) == 384, "a scan unit is six cache lines");

#endif
