/*
 * col/f2/part/wide_int.h - internal footer header shared by wide.c and wide_write.c.
 */
#ifndef SIFT_F2_PART_WIDE_INT_H
#define SIFT_F2_PART_WIDE_INT_H

#include "col/f2/part/wide.h"

typedef struct WideIdxHdr
{
	uint32		magic;
	uint16		version;
	uint16		pad;
	uint32		ngranules;
	uint32		nstreams;
	uint32		n_nongran;
	uint32		n_chunks;
	uint32		n_marks;
	uint32		crc32c;
} WideIdxHdr;

StaticAssertDecl(sizeof(WideIdxHdr) == 32, "WideIdxHdr must be 32 bytes");

#endif							/* SIFT_F2_PART_WIDE_INT_H */
