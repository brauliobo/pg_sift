/*
 * col/granule/part/write_stream.h - internal state shared by write.c and write_stream.c.
 */
#ifndef SIFT_COL_GRANULE_PART_WRITE_STREAM_H
#define SIFT_COL_GRANULE_PART_WRITE_STREAM_H

#include "col/granule/part/int.h"
#include "col/f2/aux_budget.h"
#include "col/f2/daymask.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/lookup/build.h"
#include "col/f2/marks.h"

struct SiftPartRowsWriter
{
	Relation	rel;
	uint32		part_id;
	uint64		part_gen;
	uint16		level;
	SiftCompressTier tier;
	MemoryContext cx;
	MemoryContext granule_cx;
	bool		inited;

	int			nc;
	int			nrows;
	int			ng;
	int			gcap;

	/* Schema metadata captured from the first batch */
	SiftColIn  *col_tmpl;
	uint16		sort_cols[SIFT_KEY_ORDER_MAX];
	uint8		sort_flags[SIFT_KEY_ORDER_MAX];
	int			nsort;
	int			time_cols[SIFT_MANIFEST_TIME_COLS];
	int			time_col;
	uint32		part_flags;
	bool		bulk_tail;
	uint8		compress_alg;
	SiftPartAdmission admission;
	bool		has_admission;
	const Oid  *range_types;

	SiftPartBuf gdata;
	SiftPartBuf granule;
	SiftPartBuf range_zones;
	SiftPartBuf tstride;
	SiftPartBuf excs;
	SiftPartBuf vers;

	SiftPartBuf dir_buf;
	SiftPartBuf tix_buf;
	SiftPartBuf tid_end_buf;
	SiftPartBuf tstride_off_buf;
	SiftPartBuf zones_rm_buf;
	SiftPartBuf gstart_buf;

	SiftGranuleDesc *dir;
	SiftTidIndexEntry *tix;
	uint32	   *tid_end;
	uint32	   *tstride_off;
	/* Row-major per-granule zones (g * nc + c), transposed at close(). */
	SiftZone   *zones_rm;

	uint8		kmin[SIFT_BOUND_BYTES];
	uint8		kmax[SIFT_BOUND_BYTES];
	SiftGranuleSummaryState sum;
	SiftF2KeyMarksStream *marks;
	SiftDaymaskBuilder *daymask;

	/* Optional single-batch state for sift_part_write_rows / sift_part_rows_in_memory */
	const SiftRows *single_rows;
	SiftPart  **single_memory;
	int		   *gstart;
	SiftDictEnc **dicts;
	SiftColPromo *promos;
	int			npromo;
	SiftPartCodecs *codecs;
	SiftPartBuf dictsec;
	SiftPreaggBuild *pa;
	SiftDerivedListBuild *dl;
};

extern SiftPartDesc sift_part_rows_writer_finish(SiftPartRowsWriter *w);
extern uint64 sift_part_compressible_bytes(const SiftRows *rows, uint64 data_bytes);

#endif
