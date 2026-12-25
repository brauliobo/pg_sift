/*
 * col/f2/compact/corr_row.h - Format 2.4 folded delete/update row-delta capture.
 *
 * Captures compact scalar row contributions during compaction's existing pass
 * whenever dead rows are excised or column-delta updates are folded, so derived
 * pre-aggregate consumers can apply exact signed corrections without rescanning
 * base parts.
 */
#ifndef SIFT_COMPACT_CORR_ROW_H
#define SIFT_COMPACT_CORR_ROW_H

#include "core/host.h"
#include "col/f2/compact/dead.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/rowbuf/rowbuf.h"

typedef struct SiftCorrRowHdr
{
	uint16		nvals;
	uint16		flags;
	uint32		str_bytes;
} SiftCorrRowHdr;

#define SIFT_CORR_ROW_F_HAS_ELEMS	UINT16_C(0x0001)

StaticAssertDecl(sizeof(SiftCorrRowHdr) == 8, "SiftCorrRowHdr must be 8 bytes");

typedef struct SiftCorrVal
{
	uint16		leaf;
	uint8		kind;
	uint8		isnull;
	uint32		str_len;
	int64		val;
} SiftCorrVal;

#define SIFT_CORR_VAL_NULL			UINT8_C(0x01)
#define SIFT_CORR_VAL_GROUP			UINT8_C(0x02)	/* val holds element count, str_len unused */
#define SIFT_CORR_VAL_CHILD			UINT8_C(0x04)	/* one element value of a child column (parent in order) */

StaticAssertDecl(sizeof(SiftCorrVal) == 16, "SiftCorrVal must be 16 bytes");
StaticAssertDecl(sizeof(SiftCorrRowHdr) % _Alignof(SiftCorrVal) == 0 && SIFT_TRANSFORM_CORR_PAYLOAD_ALIGN % _Alignof(SiftCorrVal) == 0,
				 "the values of a correction row sit at their own alignment");

typedef struct SiftCorrRowBuf
{
	MemoryContext cx;
	SiftTransformCorrection *corrs;
	uint32		ncorrs;
	uint32		corr_cap;
	uint8	   *payload;
	uint32		payload_len;
	uint32		payload_cap;
	bool		overflow;
	bool		enabled;
} SiftCorrRowBuf;

typedef struct SiftCorrSnap SiftCorrSnap;

extern void sift_corr_row_init(SiftCorrRowBuf *buf, Relation rel, MemoryContext cx);
extern void sift_corr_row_capture_dead(SiftCorrRowBuf *buf, const SiftRowBuf *one,
									   uint64 src_gen, uint32 granule, uint32 r0, DeadBits dead);
extern SiftCorrSnap *sift_corr_row_snapshot_before_fold(const SiftCorrRowBuf *buf, const SiftRowBuf *one,
														uint64 src_gen, uint32 granule, void *fold);
extern void sift_corr_row_diff_after_fold(SiftCorrRowBuf *buf, SiftCorrSnap *snap, const SiftRowBuf *after,
										  uint64 src_gen, uint32 granule, uint32 r0, DeadBits dead);
extern void sift_corr_row_attach_draft(SiftTransformDraft *d, const SiftCorrRowBuf *buf);

#endif
