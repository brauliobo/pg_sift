#include "postgres.h"

#include "access/amapi.h"
#include "access/genam.h"
#include "access/relscan.h"
#include "access/skey.h"
#include "access/tupdesc.h"
#include "access/visibilitymapdefs.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_class.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_index.h"
#include "catalog/pg_trigger.h"
#include "catalog/pg_type_d.h"
#include "commands/prepare.h"
#include "commands/trigger.h"
#include "common/relpath.h"
#include "executor/tuptable.h"
#include "fmgr.h"
#include "nodes/execnodes.h"
#include "nodes/extensible.h"
#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"
#include "nodes/plannodes.h"
#include "nodes/primnodes.h"
#include "optimizer/optimizer.h"
#include "storage/buf.h"
#include "storage/bufmgr.h"
#include "storage/bufpage.h"
#include "storage/lock.h"
#include "storage/lwlock.h"
#include "storage/proc.h"
#include "storage/sinval.h"
#include "replication/slot.h"
#include "replication/walsender_private.h"
#if PG_VERSION_NUM >= 180000
#include "storage/aio_internal.h"
#define SIFT_AIO_HANDED_OUT_IO offsetof(PgAioBackend, handed_out_io)
#define SIFT_CC_ENFORCED offsetof(ConstrCheck, ccenforced)
#else
#define SIFT_AIO_HANDED_OUT_IO 0
#define SIFT_CC_ENFORCED 0
#endif
#include "pgstat.h"
#include "tcop/pquery.h"
#include "utils/backend_status.h"
#include "commands/progress.h"
#include "utils/rel.h"
#include "utils/acl.h"
#include "tcop/cmdtag.h"
#include "utils/portal.h"
#include "utils/memutils.h"
#include "utils/rls.h"
#include "utils/snapshot.h"
#include "utils/syscache.h"
#include "agg/expr/pg.h"
#include "agg/star/ffi.h"
#include "col/granule/filter.h"
#include "col/ffi.h"
#include "core/pg.h"
#include "core/scan_types.h"
#include "table/f1/ffi.h"
_Static_assert(sizeof(bitmapword) == sizeof(uintptr_t), "bitmap word size");
typedef struct SiftScanShell {
	SiftTblScanHeader hdr;
	void *rs;
} SiftScanShell;
typedef struct SiftSlotShell {
	VirtualTupleTableSlot base;
	void *rs;
} SiftSlotShell;
#define SIFT_JOIN_LEFT JOIN_LEFT
#define SIFT_JOIN_RIGHT JOIN_RIGHT
#define SIFT_SYSCACHE_AMOID AMOID
#define SIFT_SIZE_CONSTR_CHECK sizeof(ConstrCheck)
#if PG_VERSION_NUM >= 190000
typedef const IndexAmRoutine *SiftIndexAmRoutinePtr;
#else
typedef IndexAmRoutine *SiftIndexAmRoutinePtr;
#endif
#if PG_VERSION_NUM >= 180000
#define SIFT_RTE_GROUP RTE_GROUP
typedef CompactAttribute SiftAttribute;
#define COMPACT_ATTR_STRIDE sizeof(CompactAttribute)
#define ATTRS_OFFSET offsetof(TupleDescData, compact_attrs)
#else
#define SIFT_RTE_GROUP (-1)
typedef FormData_pg_attribute SiftAttribute;
#define COMPACT_ATTR_STRIDE 0
#define ATTRS_OFFSET offsetof(TupleDescData, attrs)
#endif
#define PG_OFFSET(name, t, field) size_t name;
#define PG_SIZE(t) size_t size_##t;
#define PG_FIELD(name, t, field, ctype, rust) \
	_Static_assert(_Generic(((t *) 0)->field, ctype: 1, default: 0), #t "." #field); \
	size_t name;
#define PG_RW_FIELD(name, t, field, ctype, rust) \
	_Static_assert(_Generic(((t *) 0)->field, ctype: 1, default: 0), #t "." #field); \
	size_t name;
#define PG_VALUE(v, t) t value_##v;
typedef struct SiftPgLayout {
#include "postgres/pg_sys_layout.inc"
} SiftPgLayout;
#undef PG_OFFSET
#undef PG_SIZE
#undef PG_FIELD
#undef PG_RW_FIELD
#undef PG_VALUE
#define PG_OFFSET(name, t, field) offsetof(t, field),
#define PG_SIZE(t) sizeof(t),
#define PG_FIELD(name, t, field, ctype, rust) offsetof(t, field),
#define PG_RW_FIELD(name, t, field, ctype, rust) offsetof(t, field),
#define PG_VALUE(v, t) v,
extern const SiftPgLayout sift_pg_layout;
const SiftPgLayout sift_pg_layout = {
#include "postgres/pg_sys_layout.inc"
};
extern const uint8 sift_pg_tag_codes[1024];
const uint8 sift_pg_tag_codes[1024] = {
	[T_Var] = 1, [T_Const] = 2, [T_Param] = 3, [T_OpExpr] = 4,
	[T_FuncExpr] = 5, [T_BoolExpr] = 6, [T_NullTest] = 7, [T_BooleanTest] = 8,
	[T_ScalarArrayOpExpr] = 9, [T_CaseExpr] = 10, [T_CoalesceExpr] = 11, [T_Aggref] = 12,
	[T_WindowFunc] = 13, [T_SubLink] = 14, [T_RangeTblRef] = 15, [T_JoinExpr] = 16,
	[T_Query] = 17, [T_RowExpr] = 18, [T_TargetEntry] = 19, [T_RestrictInfo] = 20,
	[T_SubPlan] = 21, [T_AlternativeSubPlan] = 22, [T_GroupingFunc] = 23, [T_PlaceHolderVar] = 24,
	[T_RangeTblEntry] = 25, [T_RowCompareExpr] = 26, [T_MinMaxExpr] = 27, [T_DistinctExpr] = 28,
	[T_NullIfExpr] = 29, [T_CoerceViaIO] = 30, [T_JsonExpr] = 31, [T_CoerceToDomain] = 32,
	[T_CurrentOfExpr] = 33, [T_NextValueExpr] = 34, [T_IntList] = 35, [T_OidList] = 36,
	[T_XidList] = 37, [T_List] = 38, [T_SQLValueFunction] = 39, [T_String] = 40,
	[T_SetOperationStmt] = 41, [T_RelabelType] = 42, [T_PartitionPruneInfo] = 43, [T_PartitionedRelPruneInfo] = 44,
	[T_PartitionPruneStepOp] = 45, [T_PartitionPruneStepCombine] = 46, [T_Bitmapset] = 47, [T_Integer] = 48,
	[T_Float] = 49, [T_Boolean] = 50, [T_BitString] = 51, [T_FieldSelect] = 52,
	[T_ArrayExpr] = 53, [T_SubscriptingRef] = 54, [T_JsonConstructorExpr] = 55, [T_JsonIsPredicate] = 56,
	[T_XmlExpr] = 57, [T_TableFunc] = 58, [T_FromExpr] = 59, [T_CaseTestExpr] = 60,
	[T_IndexPath] = 61, [T_BitmapHeapPath] = 62, [T_SubqueryScanPath] = 63, [T_ProjectionPath] = 64,
	[T_SortPath] = 65, [T_IncrementalSortPath] = 66, [T_GroupPath] = 67, [T_AggPath] = 68,
	[T_UniquePath] = 69, [T_LimitPath] = 70, [T_MaterialPath] = 71, [T_MemoizePath] = 72,
	[T_NestPath] = 73, [T_HashPath] = 74, [T_MergePath] = 75, [T_CustomPath] = 76,
	[T_SeqScan] = 77, [T_IndexScan] = 78, [T_IndexOnlyScan] = 79, [T_BitmapHeapScan] = 80,
	[T_SubqueryScan] = 81, [T_Agg] = 82, [T_Unique] = 83, [T_Sort] = 84,
	[T_Material] = 85, [T_Limit] = 86, [T_Hash] = 87, [T_Append] = 88,
	[T_HashJoin] = 89, [T_MergeJoin] = 90, [T_NestLoop] = 91, [T_CaseWhen] = 92,
};
extern const uint8 sift_pg_rewrite_codes[1024];
const uint8 sift_pg_rewrite_codes[1024] = {
	[T_Query] = 1, [T_RangeTblEntry] = 2, [T_RangeTblRef] = 3, [T_FromExpr] = 4,
	[T_JoinExpr] = 5, [T_SetOperationStmt] = 6, [T_CommonTableExpr] = 7, [T_TargetEntry] = 8,
	[T_SortGroupClause] = 9, [T_Var] = 10, [T_Const] = 11, [T_Param] = 12,
	[T_RelabelType] = 13, [T_OpExpr] = 14, [T_FuncExpr] = 15, [T_BoolExpr] = 16,
	[T_BooleanTest] = 17, [T_NullTest] = 18, [T_CaseExpr] = 19, [T_CaseWhen] = 20,
	[T_CoalesceExpr] = 21, [T_NullIfExpr] = 22, [T_DistinctExpr] = 23, [T_RowCompareExpr] = 24,
	[T_ScalarArrayOpExpr] = 25, [T_SubLink] = 26, [T_SubPlan] = 27, [T_Aggref] = 28,
	[T_WindowFunc] = 29, [T_WindowClause] = 30, [T_PlaceHolderVar] = 31, [T_List] = 32,
	[T_ArrayExpr] = 33, [T_CollateExpr] = 34, [T_GroupingFunc] = 35, [T_JsonExpr] = 36,
	[T_CustomScan] = 37, [T_Append] = 38, [T_MergeAppend] = 39, [T_SubqueryScan] = 40,
	[T_NestLoop] = 41, [T_Material] = 42, [T_Memoize] = 43, [T_Result] = 44,
	[T_Sort] = 45, [T_Unique] = 46, [T_Agg] = 47, [T_Hash] = 48,
	[T_Limit] = 49, [T_CteScan] = 50, [T_CustomPath] = 51, [T_ProjectionPath] = 52,
	[T_WindowAggPath] = 53, [T_SubqueryScanPath] = 54, [T_SortPath] = 55, [T_IncrementalSortPath] = 56,
	[T_GatherPath] = 57, [T_GatherMergePath] = 58, [T_AggPath] = 59, [T_GroupPath] = 60,
	[T_GroupingSetsPath] = 61, [T_NestPath] = 62, [T_MergePath] = 63, [T_HashPath] = 64,
	[T_AppendPath] = 65, [T_MergeAppendPath] = 66, [T_MaterialPath] = 67, [T_MemoizePath] = 68,
	[T_UniquePath] = 69, [T_LimitPath] = 70, [T_LockRowsPath] = 71, [T_RowExpr] = 72,
	[T_MinMaxExpr] = 73, [T_CoerceViaIO] = 74, [T_AlternativeSubPlan] = 75, [T_SeqScan] = 81,
	[T_SampleScan] = 82, [T_IndexScan] = 83, [T_IndexOnlyScan] = 84, [T_BitmapHeapScan] = 85,
	[T_TidScan] = 86, [T_TidRangeScan] = 87, [T_ForeignScan] = 88,
};
int sift_pg_node_tag_code(const Node *n) {
	unsigned int tag;
	if (n == NULL)
		return 0;
	tag = nodeTag(n);
	return tag < lengthof(sift_pg_tag_codes) && sift_pg_tag_codes[tag] ? sift_pg_tag_codes[tag] : 99;
}
