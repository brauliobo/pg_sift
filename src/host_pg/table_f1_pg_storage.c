#include "postgres.h"
#include "access/detoast.h"
#include "access/heapam.h"
#include "access/multixact.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "pgstat.h"
#include "rewrite/rewriteHandler.h"
#include "storage/condition_variable.h"
#include "storage/lmgr.h"
#include "storage/predicate.h"
#include "storage/procarray.h"
#include "storage/read_stream.h"
#include "tcop/utility.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/varlena.h"
#include "col/api/rel.h"
#include "col/f1/am.h"
#include "col/f1/src_wide.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/catname.h"
#include "core/f1/lane.h"
#include "core/f1/store/int.h"
#include "core/inspect.h"
#include "core/maint/dir_maint.h"
#include "core/maint/maint.h"
#include "core/maint/vacuum.h"
#include "core/parbuild.h"
#include "core/reads.h"
#include "core/sql/sql.h"
#include "core/test_phase.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "core/xlog.h"
#include "host_pg/ffi_pg.h"
#include "table/f1/cost.h"
#include "table/f1/reader.h"
#include "table/f1/scan_int.h"


typedef void (*TableLinkFn)(Page, Page, Page, void *);
typedef bool (*TableFinalFn)(void *, TransactionId, CommandId);

extern SiftStatus sift_table_pg_dir_copy(const SiftDirSnapshot *siftdirsnapshot, SiftDirSnapshot **out_value,
                                         SiftErrBuf *err);

SiftStatus
sift_table_pg_dir_copy(const SiftDirSnapshot *siftdirsnapshot, SiftDirSnapshot **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_dir_copy(siftdirsnapshot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_dir_update(Relation in_relation, const SiftDirChange *siftdirchange,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_dir_update(Relation in_relation, const SiftDirChange *siftdirchange, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_dir_update(in_relation, siftdirchange);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_lane_grow(Relation in_relation, TableLinkFn tablelinkfn, void *in_arg,
                                          BlockNumber in_block, uint64 in_amount, int in_number,
                                          Buffer in_buffer, Buffer *out_buffer, bool *out_created,
                                          SiftErrBuf *err);

SiftStatus
sift_table_pg_lane_grow(Relation in_relation, TableLinkFn tablelinkfn, void *in_arg, BlockNumber in_block,
                        uint64 in_amount, int in_number, Buffer in_buffer, Buffer *out_buffer,
                        bool *out_created, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		bool cr = false;
		Buffer b = sift_lane_grow(in_relation, in_amount, in_block, in_number, in_buffer, TBL_PAGE_INIT,
		                          PG_UINT32_MAX, tablelinkfn, in_arg, &cr);
		*out_created = cr;
		*out_buffer = b;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_lane_tail(Relation in_relation, BlockNumber in_block, uint64 in_amount,
                                          Buffer *out_buffer, int *out_lane, SiftErrBuf *err);

SiftStatus
sift_table_pg_lane_tail(Relation in_relation, BlockNumber in_block, uint64 in_amount, Buffer *out_buffer,
                        int *out_lane, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		BlockNumber tail = in_block;
		int lane = 0;
		Buffer b = sift_lane_lock_tail(in_relation, in_amount, &tail, 1, &lane);
		*out_lane = lane;
		*out_buffer = b;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_read_locked(Relation in_relation, BlockNumber in_block, int in_number,
                                            Buffer *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_read_locked(Relation in_relation, BlockNumber in_block, int in_number, Buffer *out_value,
                          SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_lane_read_locked(in_relation, in_block, in_number);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_tomb_append(Relation in_relation, SiftTombLog *tomblog, uint64 in_amount,
                                            TransactionId in_xid, CommandId commandid, uint16 in_uint16,
                                            uint64 in_amount2, SiftTombKind tombkind, SiftErrBuf *err);

SiftStatus
sift_table_pg_tomb_append(Relation in_relation, SiftTombLog *tomblog, uint64 in_amount, TransactionId in_xid,
                          CommandId commandid, uint16 in_uint16, uint64 in_amount2, SiftTombKind tombkind,
                          SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_tomb_append(in_relation, tomblog, in_amount, in_xid, commandid, tombkind, in_uint16, in_amount2);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_tomb_edit(const SiftTombAppend *sifttombappend, const SiftTomb *sifttomb,
                                          SiftPageEdit *pageedit, SiftErrBuf *err);

SiftStatus
sift_table_pg_tomb_edit(const SiftTombAppend *sifttombappend, const SiftTomb *sifttomb,
                        SiftPageEdit *pageedit, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_tomb_edit(sifttombappend, sifttomb, pageedit);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_tomb_init(SiftTombLog *tomblog, MemoryContext in_parent,
                                          SiftDirSnapshot **dirsnapshot, SiftErrBuf *err);

SiftStatus
sift_table_pg_tomb_init(SiftTombLog *tomblog, MemoryContext in_parent, SiftDirSnapshot **dirsnapshot,
                        SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_tomb_init(tomblog, in_parent, dirsnapshot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_tomb_segment(Relation in_relation, SiftSegEntry *segentry, uint8 in_flags,
                                             SiftSegKind segkind, SiftErrBuf *err);

SiftStatus
sift_table_pg_tomb_segment(Relation in_relation, SiftSegEntry *segentry, uint8 in_flags, SiftSegKind segkind,
                           SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*segentry = sift_tomb_new_segment(in_relation, segkind, in_flags);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_tomb_prepare(Relation in_relation, SiftTombLog *tomblog,
                                             SiftTombAppend *tombappend, const SiftTomb *sifttomb,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_tomb_prepare(Relation in_relation, SiftTombLog *tomblog, SiftTombAppend *tombappend,
                           const SiftTomb *sifttomb, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*tombappend = sift_tomb_prepare_update(in_relation, tomblog, sifttomb);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_tomb_release(Relation in_relation, const SiftTombAppend *sifttombappend,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_tomb_release(Relation in_relation, const SiftTombAppend *sifttombappend, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_tomb_release_update(in_relation, sifttombappend);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_maint_lock(Relation in_relation, bool in_bool, bool *out_value,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_maint_lock(Relation in_relation, bool in_bool, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_maint_lock(in_relation, in_bool != 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_maint_unlock(Relation in_relation);

void
sift_table_pg_maint_unlock(Relation in_relation)
{
	sift_maint_unlock(in_relation);
}

extern SiftStatus sift_table_pg_maint_replace(Relation in_relation, SiftWriteTarget *writetarget,
                                              const uint64 *in_uint64, const SiftSegEntry *siftsegentry,
                                              SiftExtent *extent, const char *in_str, int in_number,
                                              TimestampTz timestamptz, uint64 in_amount, int in_number2,
                                              SiftErrBuf *err);

SiftStatus
sift_table_pg_maint_replace(Relation in_relation, SiftWriteTarget *writetarget, const uint64 *in_uint64,
                            const SiftSegEntry *siftsegentry, SiftExtent *extent, const char *in_str,
                            int in_number, TimestampTz timestamptz, uint64 in_amount, int in_number2,
                            SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_maint_replace(in_relation, writetarget, in_uint64, in_number2, siftsegentry, extent, in_number,
		                   in_str, timestamptz, in_amount);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_request_worker(Relation in_relation, SiftWorkerKind workerkind,
                                               bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_request_worker(Relation in_relation, SiftWorkerKind workerkind, bool *out_value,
                             SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_maint_request_worker(in_relation, workerkind);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_worker_connect(ErrorContextCallback *errorcontextcallback, Datum in_datum,
                                               Oid *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_worker_connect(ErrorContextCallback *errorcontextcallback, Datum in_datum, Oid *out_value,
                             SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_maint_worker_connect(in_datum, errorcontextcallback);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_free_stats(Relation in_relation, SiftFreeStats *freestats, SiftErrBuf *err);

SiftStatus
sift_table_pg_free_stats(Relation in_relation, SiftFreeStats *freestats, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*freestats = sift_store_free_stats(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_init_meta(SiftWriteTarget *writetarget, const SiftOptions *siftoptions,
                                          const char *in_str, uint32 in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_init_meta(SiftWriteTarget *writetarget, const SiftOptions *siftoptions, const char *in_str,
                        uint32 in_number, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_store_init_meta(writetarget, siftoptions, in_number, in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_net_refresh(Relation in_relation, SiftTblRel *tblrel, SiftErrBuf *err);

SiftStatus
sift_table_pg_net_refresh(Relation in_relation, SiftTblRel *tblrel, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_tbl_net_refresh(in_relation, tblrel);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_parallel_enter(bool in_bool, SiftParLeader **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_parallel_enter(bool in_bool, SiftParLeader **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_par_enter(in_bool != 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_parallel_setup(SiftParLeader *parleader, const char *in_str, Size in_size,
                                               Size in_size2, int in_number, bool *out_value,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_parallel_setup(SiftParLeader *parleader, const char *in_str, Size in_size, Size in_size2,
                             int in_number, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_par_setup(parleader, in_str, in_number, in_size, in_size2, NULL);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_parallel_launch(SiftParLeader *parleader, const char *in_str,
                                                Relation in_relation, int in_number, bool *out_value,
                                                SiftErrBuf *err);

SiftStatus
sift_table_pg_parallel_launch(SiftParLeader *parleader, const char *in_str, Relation in_relation,
                              int in_number, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_par_launch(parleader, in_str, in_relation, in_number, NULL);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_launch_workers(SiftParLeader *parleader, int *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_launch_workers(SiftParLeader *parleader, int *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_par_launch_workers(parleader);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_parallel_wait(SiftParLeader *parleader, SiftErrBuf *err);

SiftStatus
sift_table_pg_parallel_wait(SiftParLeader *parleader, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_par_wait(parleader);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_parallel_end(SiftParLeader *parleader, SiftErrBuf *err);

SiftStatus
sift_table_pg_parallel_end(SiftParLeader *parleader, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_par_end(parleader);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_worker_begin(SiftParWorker *parworker, shm_toc *in_shm_toc, SiftErrBuf *err);

SiftStatus
sift_table_pg_worker_begin(SiftParWorker *parworker, shm_toc *in_shm_toc, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_par_worker_begin(parworker, in_shm_toc);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_worker_end(SiftParWorker *parworker, SiftErrBuf *err);

SiftStatus
sift_table_pg_worker_end(SiftParWorker *parworker, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_par_worker_end(parworker);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_err_segment(SiftErrCtx *in_errctx, uint64 in_amount);

void
sift_table_pg_err_segment(SiftErrCtx *in_errctx, uint64 in_amount)
{
	sift_errctx_segment(in_errctx, in_amount);
}

extern SiftStatus sift_table_pg_lane_extents(Relation in_relation, const SiftSegEntry *siftsegentry,
                                             SiftExtent **out_extents, int *out_count, SiftErrBuf *err);

SiftStatus
sift_table_pg_lane_extents(Relation in_relation, const SiftSegEntry *siftsegentry, SiftExtent **out_extents,
                           int *out_count, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		int next = 0;
		SiftExtent *ext = sift_lane_extents(in_relation, siftsegentry, &next);
		*out_count = next;
		*out_extents = ext;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_check_inspect(Oid in_oid, SiftErrBuf *err);

SiftStatus
sift_table_pg_check_inspect(Oid in_oid, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_check_inspect(in_oid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_tomb_rewrite(Relation in_relation, SiftTombLog *tomblog,
                                             SiftTombKeep tombkeep, void *in_arg, SiftErrBuf *err);

SiftStatus
sift_table_pg_tomb_rewrite(Relation in_relation, SiftTombLog *tomblog, SiftTombKeep tombkeep, void *in_arg,
                           SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		(void)sift_tomb_rewrite(in_relation, tomblog, tombkeep, in_arg);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_recycle(Relation in_relation, SiftRelocatePage relocatepage, bool in_bool,
                                        uint64 in_amount, int in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_recycle(Relation in_relation, SiftRelocatePage relocatepage, bool in_bool, uint64 in_amount,
                      int in_number, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		(void)sift_recycle(in_relation);
		(void)sift_maint_orphan_sweep(in_relation);
		if (in_bool)
			sift_maint_space_budget(in_relation, relocatepage, in_number, in_amount);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_filter_mask(uint64 *in_uint64, SiftTidTest tidtest, void *in_arg,
                                            BlockNumber in_block, int *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_filter_mask(uint64 *in_uint64, SiftTidTest tidtest, void *in_arg, BlockNumber in_block,
                          int *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_vis_filter_mask(in_block, in_uint64, tidtest, in_arg);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_load_vblock(Relation in_relation, SiftTblSeg *tblseg, Page in_page,
                                            BlockNumber in_block, int in_number, bool *out_ok,
                                            uint64 *out_generation, SiftErrBuf *err);

SiftStatus
sift_table_pg_load_vblock(Relation in_relation, SiftTblSeg *tblseg, Page in_page, BlockNumber in_block,
                          int in_number, bool *out_ok, uint64 *out_generation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		uint64 gen = 0;
		bool held = false,
		     ok = sift_tbl_load_vblock_in(in_relation, tblseg, in_number, in_block, in_page, &gen, &held);
		*out_generation = gen;
		*out_ok = ok;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_lock_segment(Relation in_relation, const SiftTblSeg *sifttblseg,
                                             uint32 in_number, Buffer *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_lock_segment(Relation in_relation, const SiftTblSeg *sifttblseg, uint32 in_number,
                           Buffer *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_tbl_lock_page(in_relation, sifttblseg, in_number);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_schema_create(MemoryContext in_parent, const SiftColDef *siftcoldef,
                                              int in_number, SiftColSchema **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_schema_create(MemoryContext in_parent, const SiftColDef *siftcoldef, int in_number,
                            SiftColSchema **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_cschema_create(in_parent, siftcoldef, in_number);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_batch_add(SiftColBatch *colbatch, const SiftColRow *siftcolrow,
                                          SiftErrBuf *err);

SiftStatus
sift_table_pg_batch_add(SiftColBatch *colbatch, const SiftColRow *siftcolrow, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_cbatch_add(colbatch, siftcolrow);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_batch_version(SiftColBatch *colbatch, const SiftColRow *siftcolrow,
                                              TransactionId in_xid, CommandId commandid, SiftErrBuf *err);

SiftStatus
sift_table_pg_batch_version(SiftColBatch *colbatch, const SiftColRow *siftcolrow, TransactionId in_xid,
                            CommandId commandid, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_cbatch_add_ver(colbatch, siftcolrow, in_xid, commandid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_write_begin(Relation in_relation, SiftWriteMode writemode,
                                            SiftWriteTarget **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_write_begin(Relation in_relation, SiftWriteMode writemode, SiftWriteTarget **out_value,
                          SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_wt_begin(in_relation, writemode);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_write_expect(SiftWriteTarget *writetarget, uint64 in_amount);

void
sift_table_pg_write_expect(SiftWriteTarget *writetarget, uint64 in_amount)
{
	sift_wt_expect(writetarget, in_amount);
}

extern SiftStatus sift_table_pg_write_finish(SiftWriteTarget *writetarget, SiftErrBuf *err);

SiftStatus
sift_table_pg_write_finish(SiftWriteTarget *writetarget, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_wt_finish(writetarget);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_segment_dirty(SiftColSegment *colsegment, uint32 in_number, bool *out_value,
                                              SiftErrBuf *err);

SiftStatus
sift_table_pg_segment_dirty(SiftColSegment *colsegment, uint32 in_number, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_cseg_dirty(colsegment, in_number);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_unit_sb(SiftColSegment *colsegment, uint32 in_number, uint32 *out_value);

void
sift_table_pg_unit_sb(SiftColSegment *colsegment, uint32 in_number, uint32 *out_value)
{
	*out_value = sift_cseg_unit_sb(colsegment, in_number);
}

extern SiftStatus sift_table_pg_merge_segments(Relation in_relation, const SiftColSchema *siftcolschema,
                                               const SiftCcPolicy *siftccpolicy,
                                               const SiftCPaggSpec *siftcpaggspec,
                                               const SiftSegEntry *siftsegentry, TableFinalFn tablefinalfn,
                                               void *in_arg, int in_number, int in_number2, SiftErrBuf *err);

SiftStatus
sift_table_pg_merge_segments(Relation in_relation, const SiftColSchema *siftcolschema,
                             const SiftCcPolicy *siftccpolicy, const SiftCPaggSpec *siftcpaggspec,
                             const SiftSegEntry *siftsegentry, TableFinalFn tablefinalfn, void *in_arg,
                             int in_number, int in_number2, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_col_merge_segments(in_relation, siftcolschema, siftccpolicy, siftcpaggspec, siftsegentry,
		                        in_number, in_number2, tablefinalfn, in_arg);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_shred_create(MemoryContext in_parent, TupleDesc in_descriptor,
                                             const char *in_str, int in_number,
                                             SiftColShredAdapter **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_shred_create(MemoryContext in_parent, TupleDesc in_descriptor, const char *in_str,
                           int in_number, SiftColShredAdapter **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_col_shred_create_for(in_parent, in_descriptor, in_number, in_str);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_cube_damage(const SiftColSchema *siftcolschema, const uint8 *in_uint8,
                                            MemoryContext in_parent, SiftTestDamage *testdamage,
                                            uint32 in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_cube_damage(const SiftColSchema *siftcolschema, const uint8 *in_uint8, MemoryContext in_parent,
                          SiftTestDamage *testdamage, uint32 in_number, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
#ifdef SIFT_TESTING
		sift_test_cube_damage(siftcolschema, NULL, in_uint8, in_number, NULL, 0, in_parent, testdamage);
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_batch_create(MemoryContext in_parent, const SiftColSchema *siftcolschema,
                                             SiftColBatch **out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_batch_create(MemoryContext in_parent, const SiftColSchema *siftcolschema,
                           SiftColBatch **out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_cbatch_create(in_parent, siftcolschema);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_zone_preds(SiftSrcZoneTests *srczonetests, MemoryContext in_parent,
                                           const int *in_int, const SiftSrcConst *siftsrcconst,
                                           const SiftSrcPrune *siftsrcprune, SiftColPred *colpred,
                                           int in_number, int *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_zone_preds(SiftSrcZoneTests *srczonetests, MemoryContext in_parent, const int *in_int,
                         const SiftSrcConst *siftsrcconst, const SiftSrcPrune *siftsrcprune,
                         SiftColPred *colpred, int in_number, int *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_srczone_preds(srczonetests, in_parent, in_int, siftsrcconst, siftsrcprune,
		                                in_number, colpred);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_shred_row(SiftColShredAdapter *colshredadapter, const Datum *in_datum,
                                          const bool *in_bool, SiftColRow *colrow, const int *in_int,
                                          SiftErrBuf *err);

SiftStatus
sift_table_pg_shred_row(SiftColShredAdapter *colshredadapter, const Datum *in_datum, const bool *in_bool,
                        SiftColRow *colrow, const int *in_int, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_col_shred_row(colshredadapter, in_datum, in_bool, colrow, in_int, CurrentMemoryContext);
	}
	SIFT_HOST_CATCH();
	return status;
}
