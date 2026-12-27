#include "postgres.h"
#include "utils/tuplesort.h"
#include "utils/wait_event.h"
#include "core/bounds.h"
#include "access/subtrans.h"
#include "access/twophase.h"
#include "commands/tablespace.h"
#include "optimizer/optimizer.h"
#include "pgstat.h"
#include "utils/syscache.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/agg/unnest/ffi.h"
#include "col/f2/ffi.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/pred/prior.h"
#include "col/f2/scan/bridge_core.h"
#include "col/f2/scan/int.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/ffi.h"
#include "col/f2/store/store.h"
#include "col/f2/store/scan.h"
#include "col/f2/vacuum/ffi.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/page_io.h"
#include "host_pg/ffi_pg.h"

extern void sift_cd_pg_stage_fields(SiftTxnStage *stage, bool set_cache, void *cache, void **cd, const void **host, uint64 *part_id);
void sift_cd_pg_stage_fields(SiftTxnStage *stage, bool set_cache, void *cache, void **cd, const void **host, uint64 *part_id)
{
	if (set_cache)
		stage->cd_cache = cache;
	if (cd)
		*cd = stage->cd_cache;
	if (host)
		*host = stage->host_stage;
	if (part_id)
		*part_id = stage->routing.entry.part_id;
}
extern SiftStatus sift_cd_pg_stage_peek_route(Relation rel, SiftTxnStage *stage, const uint8 *key, SiftErrBuf *err);
SiftStatus sift_cd_pg_stage_peek_route(Relation rel, SiftTxnStage *stage, const uint8 *key, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(void) sift_plan_cache_peek_route(rel, key, &stage->routing);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_upd_tuple_info(const SiftF2DiffEnv *env, HeapTuple oldt, HeapTuple newt, Relation *index, uint64 *tid, bool *all_keys, TransactionId *xid, CommandId *cmax, bool *sub, SiftErrBuf *err);
SiftStatus sift_cd_pg_upd_tuple_info(const SiftF2DiffEnv *env, HeapTuple oldt, HeapTuple newt, Relation *index, uint64 *tid, bool *all_keys, TransactionId *xid, CommandId *cmax, bool *sub, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*index = env->index;
		*tid = sift_f2_tid(&newt->t_self);
		*all_keys = IndexRelationGetNumberOfKeyAttributes(env->index) == IndexRelationGetNumberOfAttributes(env->index);
		*sub = GetCurrentTransactionNestLevel() > 1;
		*xid = GetCurrentTransactionId();
		*cmax = HeapTupleHeaderGetCmax(oldt->t_data);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern uint64 sift_cd_pg_top_xid(void);
uint64 sift_cd_pg_top_xid(void) { return U64FromFullTransactionId(GetTopFullTransactionIdIfAny()); }
extern SiftStatus sift_cd_pg_tmp_open(File *fd, SiftErrBuf *err);
SiftStatus sift_cd_pg_tmp_open(File *fd, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		PrepareTempTablespaces();
		*fd = OpenTemporaryFile(false);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_tmp_close(File *fd, SiftErrBuf *err);
SiftStatus sift_cd_pg_tmp_close(File *fd, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (*fd >= 0)
		{
			FileClose(*fd);
			*fd = -1;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_tmp_read(File fd, void *buf, int64 off, int64 *nread, SiftErrBuf *err);
SiftStatus sift_cd_pg_tmp_read(File fd, void *buf, int64 off, int64 *nread, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ssize_t r = FileRead(fd, buf, BLCKSZ, (off_t) off, WAIT_EVENT_BUFFILE_READ);
		if (r < 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not read validation remaps: %m")));
		*nread = (int64) r;
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_tmp_write(File fd, void *buf, int64 off, SiftErrBuf *err);
SiftStatus sift_cd_pg_tmp_write(File fd, void *buf, int64 off, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (FileWrite(fd, buf, BLCKSZ, (off_t) off, WAIT_EVENT_BUFFILE_WRITE) != BLCKSZ)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not write validation remaps: %m")));
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_cd_pg_l0_scan_try(Relation index, uint32 part_id, BlockNumber head, void (*page)(void *, BlockNumber, const char *), void (*after_page)(void *, BlockNumber), void *arg, SiftErrBuf *err);
SiftStatus sift_cd_pg_l0_scan_try(Relation index, uint32 part_id, BlockNumber head, void (*page)(void *, BlockNumber, const char *), void (*after_page)(void *, BlockNumber), void *arg, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SiftHrefIo io;
		SiftL0ScanVisitor v = {.page = page, .after_page = after_page, .ctx = arg};
		sift_href_io_init(&io, index, part_id);
		sift_l0_scan(&io.io, head, &v, true);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern void sift_cd_pg_validate_consts(uint64 *tuples, int *worker, Size *kb);
void sift_cd_pg_validate_consts(uint64 *tuples, int *worker, Size *kb)
{
	*tuples = (uint64) MaxHeapTuplesPerPage;
	*worker = ParallelWorkerNumber;
	*kb = (uint64) sift_limit_or(validation_tid_kb, 32);
}
extern const SiftF2Rel *sift_cd_pg_diff_env_info(const SiftF2DiffEnv *env, Relation *index, const SiftF2KeyRange **range);
const SiftF2Rel *sift_cd_pg_diff_env_info(const SiftF2DiffEnv *env, Relation *index, const SiftF2KeyRange **range)
{
	*index = env->index;
	*range = env->range;
	return env->f;
}
extern const char *sift_cd_pg_rel_name(Relation rel);
const char *sift_cd_pg_rel_name(Relation rel) { return RelationGetRelationName(rel); }
extern SiftStatus sift_cd_pg_corrupt_try(Relation rel, const char *msg, uint64 part_id, bool has_part, SiftErrBuf *err);
SiftStatus sift_cd_pg_corrupt_try(Relation rel, const char *msg, uint64 part_id, bool has_part, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (has_part)
			SIFT_CORRUPT((Relation) rel, "%s (partition %llu).", (const char *) msg, (unsigned long long) part_id);
		else
			SIFT_CORRUPT((Relation) rel, "%s", (const char *) msg);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern void sift_cd_pg_locate_gate(void);
void sift_cd_pg_locate_gate(void) { SIFT_F2_GATE(SIFT_F2_GATE_CD_LOCATE); }
extern void sift_cd_pg_moved_gate(void);
void sift_cd_pg_moved_gate(void) { SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_MOVED); }
extern void sift_scan_pg_set(F2Scan *s, int field, uintptr_t val);
void sift_scan_pg_set(F2Scan *s, int field, uintptr_t val)
{
	if (field == 0)
		s->collected = val != 0;
	else if (field == 1)
		s->tids_unneeded = val != 0;
	else if (field == 2)
		s->part = (const SiftPartDesc *) val;
	else if (field == 3)
		s->cands = (const struct SiftPointCands *) val;
	else if (field == 4)
		s->caller_cx = (MemoryContext) val;
	else if (field == 5)
		s->pinned_plan = (const struct SiftPlanSnapshot *) val;
	else if (field == 6)
		s->part_cx = (MemoryContext) val;
	else if (field == 7)
		s->ntids += (int64) val;
	else if (field == 8)
		s->compiled = val != 0;
	else if (field == 9)
		s->last_manifest_ver = (uint64) val;
}
