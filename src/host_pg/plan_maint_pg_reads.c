/* check-memory: allow-allocs planner/keymap/cohort leaf allocations follow query/plan lifetime */
#include "postgres.h"
#include "utils/sortsupport.h"
#include "utils/typcache.h"
#include <math.h>
#include "access/table.h"
#include "catalog/pg_proc_d.h"
#include "parser/scansup.h"
#include "utils/datetime.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/rangetypes.h"
#include "utils/ruleutils.h"
#include "utils/uuid.h"
#include "agg/cost/ffi.h"
#include "agg/ffi.h"
#include "agg/distinct/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/join/ffi.h"
#include "agg/plan/cte/int.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/ffi.h"
#include "col/am/ffi.h"
#include "col/ffi.h"
#include "core/ffi.h"
#include "core/shm/budget.h"
#include "host_pg/agg_exec_pg_group.h"
#include "host_pg/ffi_pg.h"
uint64 sift_pg_plan_read_datum_get_bool(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const Const *c = p0;
	uint64 v = c->constisnull			 ? 0
			   : c->consttype == BOOLOID ? (uint64) DatumGetBool(c->constvalue)
			   : c->consttype == INT2OID ? (uint64) (int64) DatumGetInt16(c->constvalue)
			   : (c->consttype == INT4OID || c->consttype == DATEOID)
				   ? (uint64) (int64) DatumGetInt32(c->constvalue)
			   : (c->consttype == INT8OID || c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID)
				   ? (uint64) DatumGetInt64(c->constvalue)
			   : c->consttype == FLOAT8OID ? (uint64) c->constvalue
										   : 0;
	memcpy(o, (uint64[4]) {c->constisnull, c->consttype, (uint64) c->constvalue, v}, 32);
	return 1;
}
uint64 sift_pg_plan_read_funcid(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[5]) {((const FuncExpr *) p0)->funcid, ((const FuncExpr *) p0)->funcresulttype, ((const FuncExpr *) p0)->funcretset, ((const FuncExpr *) p0)->inputcollid, (uintptr_t) ((const FuncExpr *) p0)->args}, 40);
	return 1;
}
uint64 sift_pg_plan_read_opno(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[4]) {((const OpExpr *) p0)->opno, ((const OpExpr *) p0)->opfuncid, ((const OpExpr *) p0)->opresulttype, (uintptr_t) ((const OpExpr *) p0)->args}, 32);
	return 1;
}
uint64 sift_pg_plan_read_varno(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o,
		   (uint64[6]){((const Var *) p0)->varno, (uint64) (int64) ((const Var *) p0)->varattno,
					   ((const Var *) p0)->varlevelsup, ((const Var *) p0)->vartype,
					   (uint64) (int64) ((const Var *) p0)->vartypmod, ((const Var *) p0)->varcollid},
		   48);
	return 1;
}
uint64 sift_pg_plan_read_paramtype(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[3]) {((const Param *) p0)->paramtype, ((const Param *) p0)->paramkind, ((const Param *) p0)->paramid}, 24);
	return 1;
}
uint64 sift_pg_plan_read_arg_2_5(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[2]) {(uintptr_t) ((const NullTest *) p0)->arg, ((const NullTest *) p0)->nulltesttype == IS_NULL}, 16);
	return 1;
}
uint64 sift_pg_plan_read_boolop(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[2]) {((const BoolExpr *) p0)->boolop, (uintptr_t) ((const BoolExpr *) p0)->args}, 16);
	return 1;
}
uint64 sift_pg_plan_read_aggdistinct(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[5]) {((const Aggref *) p0)->aggdistinct != NIL, (uintptr_t) ((const Aggref *) p0)->args, ((const Aggref *) p0)->aggtype, ((const Aggref *) p0)->aggstar, ((const Aggref *) p0)->aggfnoid}, 40);
	return 1;
}
uint64 sift_pg_plan_read_args(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[4]) {(uintptr_t) ((const ScalarArrayOpExpr *) p0)->args, ((const ScalarArrayOpExpr *) p0)->opno, ((const ScalarArrayOpExpr *) p0)->useOr, ((const ScalarArrayOpExpr *) p0)->inputcollid}, 32);
	return 1;
}
uint64 sift_pg_plan_read_sub_link_type(const void *p0) {
	return ((const SubLink *) p0)->subLinkType == ANY_SUBLINK || ((const SubLink *) p0)->subLinkType == EXISTS_SUBLINK;
}
uint64 sift_pg_plan_read_maxalign_3_0(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	memset(dsm, 0, MAXALIGN(sizeof(SiftJoinParDsm)));
	dsm->magic = SIFT_JPAR_MAGIC;
	BarrierInit(&dsm->build_barrier, 0);
	dsm->buf_cap = o[0];
	dsm->nparticipants = (uint32) o[1];
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_pg_atomic_compare_exchange_u32(const void *p0) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	uint32		exp = 0;
	return pg_atomic_compare_exchange_u32(&dsm->build_claimed, &exp, 1);
}
uint64 sift_pg_plan_read_pg_write_barrier(const void *p0, const void *p1) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	pg_write_barrier();
	pg_atomic_write_u32(&dsm->error_flag, 1);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_pg_atomic_read_u32(const void *p0) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	return pg_atomic_read_u32(&dsm->error_flag) != 0;
}
uint64 sift_pg_plan_read_pg_write_barrier_3_4(const void *p0, const void *p1) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	pg_write_barrier();
	pg_atomic_write_u32(&dsm->shared_ready, (p1 != NULL) ? 1 : 0);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_pg_read_barrier(const void *p0) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	pg_read_barrier();
	return pg_atomic_read_u32(&dsm->shared_ready) != 0;
}
uint64 sift_pg_plan_read_maxalign_3_6(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	memcpy(o,
		   (uint64[10]){dsm->nparticipants, dsm->buf_cap, dsm->buf_used, dsm->rec_count, (uintptr_t) &dsm->buf_used,
						(uintptr_t) &dsm->rec_count, (uintptr_t) &dsm->build_rows.value,
						(uintptr_t) &dsm->peak_bytes.value, (uintptr_t) &dsm->partitions.value,
						MAXALIGN(sizeof(SiftJoinParDsm))},
		   80);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_pg_atomic_fetch_add_u32(const void *p0, const void *p1) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	pg_atomic_fetch_add_u32(&dsm->participants, 1);
	pg_atomic_fetch_add_u64(&dsm->probe_rows, ((const SiftGraceStats *) p1)->probe_rows);
	pg_atomic_fetch_add_u64(&dsm->spilled_bytes, ((const SiftGraceStats *) p1)->spilled_bytes);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_pg_atomic_read_u64(const void *p0, const void *p1) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	*(SiftGraceStats *) p1 = (SiftGraceStats){.build_rows = pg_atomic_read_u64(&dsm->build_rows),
											  .probe_rows = pg_atomic_read_u64(&dsm->probe_rows),
											  .spilled_bytes = pg_atomic_read_u64(&dsm->spilled_bytes),
											  .peak_bytes = pg_atomic_read_u64(&dsm->peak_bytes),
											  .partitions = pg_atomic_read_u32(&dsm->partitions)};
	return pg_atomic_read_u32(&dsm->workers);
}
uint64 sift_pg_plan_read_pg_atomic_fetch_add_u32_3_9(const void *p0) {
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) p0;
	pg_atomic_fetch_add_u32(&dsm->workers, 1);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_is_parallel_worker(void) { return IsParallelWorker(); }
uint64 sift_pg_plan_read_stat_add(const void *p0, const void *p1) {
	sift_stat_add((SiftStat) (uintptr_t) p0, (int64) (uintptr_t) p1);
	return IsParallelWorker();
}
uint64 sift_pg_plan_read_is_parallel_worker_3_12(void) { return IsParallelWorker(); }
