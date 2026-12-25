/*
 * col/f2/compact/transform_log_internal.h - internal helpers shared between
 * transform_log.c and transform_log_gc.c.
 */
#ifndef SIFT_COL_F2_COMPACT_TRANSFORM_LOG_INTERNAL_H
#define SIFT_COL_F2_COMPACT_TRANSFORM_LOG_INTERNAL_H

#include "col/f2/compact/transform_log.h"
#include "col/f2/meta.h"

typedef struct CW14XformOp
{
	void	   *p0;
	void	   *p1;
	const void *cp0;
	uint64		u0;
	uint64		u1;
	uint64		u2;
	uint64		u3;
	int			i0;
	int			i1;
	BlockNumber blk0;
	BlockNumber blk1;
	bool		b0;
	bool		b1;
	uint8		_pad[6];
	SiftManifestScopeRef sref0;
	SiftManifestScopeRef sref1;
} CW14XformOp;

extern SiftManifestScopeRef sift_transform_write_root_part_merged(Relation rel, uint64 next_seq, uint64 retired_seq,
																  const SiftTransformDirEntry *prev_dir, uint32 prev_ndir,
																  const SiftTransformDirEntry *new_dir, uint32 nnew_dir,
																  const SiftTransformOutEntry *prev_out, uint32 prev_nout,
																  const SiftTransformOutEntry *new_out, uint32 nnew_out,
																  void **raw_out, uint64 *raw_len_out);

#endif
