/*
 * col/f2/test_int.h - what the test-only SQL functions of format major 2 share (col/f2/core_test.c and the files of col/f2/): the generated rows of a test part and the helpers of the functions.
 */
#ifndef SIFT_COL_F2_TEST_INT_H
#define SIFT_COL_F2_TEST_INT_H

#ifdef SIFT_TESTING

#include "access/genam.h"
#include "access/relation.h"
#include "access/transam.h"
#include "access/xact.h"
#include "fmgr.h"
#include "funcapi.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/tuplestore.h"

#include "col/f2/meta.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delete.h"
#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/pg.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/f2/preagg/delta.h"
#include "core/catname.h"
#include "core/extlock.h"
#include "core/f2/fsm/fsm.h"
#include "core/quarantine/set.h"
#include "core/page_io.h"

#define F2_NCOLS 4

extern Relation f2t_open_index(FunctionCallInfo fcinfo, int lockmode);
extern Relation f2t_open_col_index(FunctionCallInfo fcinfo, int lockmode);
/* The allocator as sift.check() judges it: the metadata pages of the pool are given back first, so what it reports does not depend on whether the shared lease registry had a slot for the file */
extern SiftFsmStats f2t_fsm_check(Relation rel);
extern Datum f2t_record_result(FunctionCallInfo fcinfo, Datum *values, bool *nulls);
extern ReturnSetInfo *f2t_srf_begin(FunctionCallInfo fcinfo);
extern void f2t_srf_put(ReturnSetInfo *rsi, Datum *values, bool *nulls);
extern SiftPartDesc *f2t_find_parts(Relation rel, FunctionCallInfo fcinfo, int idarg, int loarg, int *n, SiftPartitionEntry *entry);
extern SiftPartDesc *f2t_find_gen(SiftPartDesc *parts, int n, uint64 gen);
extern void f2t_gen_row(int mode, int64 k, int64 *m, bool *mnull, int64 *d, bool *dnull, char *s, bool *snull);
extern uint64 f2t_tid(int64 base, int i);
extern SiftPartSpec f2t_spec(bool preagg);
extern uint32 f2t_xmin_of(int64 arg);
extern void f2t_key(int64 v, uint8 *out);
extern void f2t_check_compact_locks(Relation rel, uint64 part_id);
extern const uint8 *f2t_arg_bound(FunctionCallInfo fcinfo, int n, uint8 *buf);
extern uint64 *f2t_arg_gens(FunctionCallInfo fcinfo, int argno, int *ng);
extern uint16 *f2t_dir_rows(Relation rel, const SiftPart *p);

static inline void
f2t_require_nonnull(FunctionCallInfo fcinfo, int argno, const char *what)
{
	if (PG_ARGISNULL(argno))
		ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED), errmsg("sift: %s must not be null", what)));
}

static inline uint64 *
f2t_compact_gens(Relation rel, FunctionCallInfo fcinfo, int *ng)
{
	if (sift_col_is_index(rel) && sift_col_format_major(rel) != SIFT_FORMAT2_MAJOR)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift_col index \"%s\" is not in format major 2", RelationGetRelationName(rel)),
						errhint("Run REINDEX INDEX to rebuild it in format major 2.")));
	f2t_require_nonnull(fcinfo, 1, "part_id");
	return f2t_arg_gens(fcinfo, 3, ng);
}

#endif							/* SIFT_TESTING */
#endif							/* SIFT_COL_F2_TEST_INT_H */
