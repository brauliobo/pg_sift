#ifndef SIFT_COMPAT_H
#define SIFT_COMPAT_H
#include <math.h>
#include "access/genam.h"
#include "access/tableam.h"
#include "nodes/miscnodes.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"
#include "nodes/tidbitmap.h"
#include "optimizer/cost.h"
#include "core/pg.h"
#include "pgtime.h"
#include "storage/read_stream.h"
#include "storage/spin.h"
#include "utils/date.h"
#include "utils/guc.h"
#include "utils/injection_point.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/pg_locale.h"
#include "utils/rel.h"
#include "utils/timestamp.h"
#include "utils/tuplestore.h"
#if PG_VERSION_NUM >= 180000
#include "catalog/pg_constraint.h"
#include "commands/explain_format.h"
#include "commands/explain_state.h"
#endif
static inline bool
sift_index_ready(Relation index)
{
	return index->rd_index->indisready;
}
#if PG_VERSION_NUM >= 180000
#define sift_smgrtruncate(reln, forks, n, old, nblocks)	smgrtruncate(reln, forks, n, old, nblocks)
#else
#define sift_smgrtruncate(reln, forks, n, old, nblocks)	smgrtruncate2(reln, forks, n, old, nblocks)
#endif
/* A named point of the code where a test of an injection-points build stops a backend (test/t/maint/lock_order.sh); nothing in a server built without them */
#if PG_VERSION_NUM >= 180000
#define SIFT_POINT(name)	INJECTION_POINT(name, NULL)
#else
#define SIFT_POINT(name)	INJECTION_POINT(name)
#endif
#if PG_VERSION_NUM >= 180000
#define sift_check_enforced(c)	((c)->ccenforced)
static inline bool
sift_att_notnull_validated(Oid relid, AttrNumber att)
{
	HeapTuple	tup = findNotNullConstraintAttnum(relid, att);
	bool		valid;
	if (!HeapTupleIsValid(tup))
		return false;
	valid = ((Form_pg_constraint) GETSTRUCT(tup))->convalidated;
	heap_freetuple(tup);
	return valid;
}
#else
#define sift_check_enforced(c)	true
#define sift_att_notnull_validated(relid, att)	true
#endif
static inline bool
sift_index_nulls_not_distinct(const IndexOptInfo *ix)
{
#if PG_VERSION_NUM >= 180000
	return ix->nullsnotdistinct;
#else
	return false;
#endif
}
#if PG_VERSION_NUM >= 180000
#define sift_path_disabled(p)						((p)->disabled_nodes > 0)
#define sift_path_copy_disabled(dst, src)			((dst)->disabled_nodes = (src)->disabled_nodes)
#define sift_path_adjust_disabled(dst, add, sub)	((dst)->disabled_nodes += (add)->disabled_nodes - (sub)->disabled_nodes)
#define sift_strip_disable_cost(cost)				(cost)
#define sift_merge_outer_presorted(m)				((m)->outer_presorted_keys)
#define sift_phv_outer_nulling(root, phv)			bms_del_member(bms_copy((phv)->phnullingrels), (root)->group_rtindex)
#else
#define sift_path_disabled(p)						((p)->startup_cost >= disable_cost)
#define sift_path_copy_disabled(dst, src)			((void) 0)
#define sift_path_adjust_disabled(dst, add, sub)	((void) 0)
#define sift_merge_outer_presorted(m)				0
#define sift_phv_outer_nulling(root, phv)			((phv)->phnullingrels)
static inline Cost
sift_strip_disable_cost(Cost cost)
{
	return cost >= disable_cost ? cost - floor(cost / disable_cost) * disable_cost : cost;
}
#endif
#if PG_VERSION_NUM >= 180000
#define sift_sort_disabled_cost()	0.0
#else
#define sift_sort_disabled_cost()	(enable_sort ? 0.0 : disable_cost)
#endif
#if PG_VERSION_NUM >= 180000
#define sift_form_minimal_tuple(desc, values, isnull)	heap_form_minimal_tuple(desc, values, isnull, 0)
#else
#define sift_form_minimal_tuple(desc, values, isnull)	heap_form_minimal_tuple(desc, values, isnull)
#endif
/* A deliberate case fall-through: 19 builds with -Wimplicit-fallthrough=5, which ignores the comment form (its own is pg_fallthrough, absent in 17 and 18) */
#if PG_VERSION_NUM >= 190000
typedef JsonbInState SiftJsonbBuild;
static inline JsonbValue *
sift_jsonb_push(SiftJsonbBuild *st, JsonbIteratorToken seq, JsonbValue *v)
{
	pushJsonbValue(st, seq, v);
	return st->result;
}
#else
typedef JsonbParseState *SiftJsonbBuild;
#define sift_jsonb_push(st, seq, v)	pushJsonbValue(st, seq, v)
#endif
#if PG_VERSION_NUM >= 190000
#define sift_domain_has_constraints(typid)	DomainHasConstraints(typid, NULL)
#else
#define sift_domain_has_constraints(typid)	DomainHasConstraints(typid)
#endif
#if PG_VERSION_NUM >= 190000
#define sift_define_index(relid, stmt)	DefineIndex(make_parsestate(NULL), relid, stmt, InvalidOid, InvalidOid, InvalidOid, -1, false, true, false, false, true)
#else
#define sift_define_index(relid, stmt)	DefineIndex(relid, stmt, InvalidOid, InvalidOid, InvalidOid, -1, false, true, false, false, true)
#endif
#if PG_VERSION_NUM >= 190000
#define sift_rel_unique_bound(root, rel)	relation_has_unique_index_for(root, rel, NIL, NULL)
#else
#define sift_rel_unique_bound(root, rel)	relation_has_unique_index_for(root, rel, NIL, NIL, NIL)
#endif
#if PG_VERSION_NUM >= 190000
#define sift_domain_has_constraints(typid)	DomainHasConstraints(typid, NULL)
#else
#define sift_domain_has_constraints(typid)	DomainHasConstraints(typid)
#endif
#if PG_VERSION_NUM >= 190000
#define sift_page_set_checksum	PageSetChecksum
#else
#define sift_page_set_checksum	PageSetChecksumInplace
#endif
#if PG_VERSION_NUM >= 180000
#define sift_vacuum_delay_point()	vacuum_delay_point(false)
#else
#define sift_vacuum_delay_point()	vacuum_delay_point()
#endif
#if PG_VERSION_NUM >= 190000
#define sift_table_beginscan(rel, snapshot, nkeys, key)	table_beginscan(rel, snapshot, nkeys, key, SO_NONE)
#define sift_table_beginscan_parallel(rel, pscan)	table_beginscan_parallel(rel, pscan, SO_NONE)
#define sift_table_index_fetch_begin(rel)			table_index_fetch_begin(rel, SO_NONE)
#define sift_table_beginscan_tidrange(rel, snapshot, lo, hi)	table_beginscan_tidrange(rel, snapshot, lo, hi, SO_NONE)
#else
#define sift_table_beginscan(rel, snapshot, nkeys, key)	table_beginscan(rel, snapshot, nkeys, key)
#define sift_table_beginscan_parallel(rel, pscan)	table_beginscan_parallel(rel, pscan)
#define sift_table_index_fetch_begin(rel)			table_index_fetch_begin(rel)
#define sift_table_beginscan_tidrange(rel, snapshot, lo, hi)	table_beginscan_tidrange(rel, snapshot, lo, hi)
#endif
#if PG_VERSION_NUM >= 190000
#define sift_index_beginscan(heap, index, snapshot, nkeys)	index_beginscan(heap, index, snapshot, NULL, nkeys, 0, SO_NONE)
#elif PG_VERSION_NUM >= 180000
#define sift_index_beginscan(heap, index, snapshot, nkeys)	index_beginscan(heap, index, snapshot, NULL, nkeys, 0)
#else
#define sift_index_beginscan(heap, index, snapshot, nkeys)	index_beginscan(heap, index, snapshot, nkeys, 0)
#endif
#if PG_VERSION_NUM >= 190000
#define sift_index_scan_set_instrument(iscan, ps) \
	do { \
		if ((ps) != NULL && (ps)->instrument != NULL) \
		{ \
			if (IsA((ps), IndexScanState)) \
				(iscan)->instrument = ((IndexScanState *) (ps))->iss_Instrument; \
			else if (IsA((ps), IndexOnlyScanState)) \
				(iscan)->instrument = ((IndexOnlyScanState *) (ps))->ioss_Instrument; \
		} \
	} while (0)
#elif PG_VERSION_NUM >= 180000
#define sift_index_scan_set_instrument(iscan, ps) \
	do { \
		if ((ps) != NULL && (ps)->instrument != NULL) \
		{ \
			if (IsA((ps), IndexScanState)) \
				(iscan)->instrument = &((IndexScanState *) (ps))->iss_Instrument; \
			else if (IsA((ps), IndexOnlyScanState)) \
				(iscan)->instrument = &((IndexOnlyScanState *) (ps))->ioss_Instrument; \
		} \
	} while (0)
#else
#define sift_index_scan_set_instrument(iscan, ps) ((void) 0)
#endif
#if PG_VERSION_NUM >= 190000
typedef uint32 SiftTamOptions;
#define SIFT_TAM_FLAGS_PARAM			, uint32 flags
#define SIFT_TAM_FLAGS_ARG				, flags
#define SIFT_TAM_CLUSTER_SNAPSHOT_ARG	cluster_snapshot,
#define SIFT_TAM_ANALYZE_XMIN_ARG		/* none */
#define SIFT_TAM_CLUSTER_SNAPSHOT		Snapshot cluster_snapshot,
#define SIFT_TAM_ANALYZE_XMIN			/* none */
#define SIFT_TAM_VACUUM_PARAMS			const struct VacuumParams *params
#define SIFT_TAM_DELETE_ADAPTER(fn) \
	static TM_Result fn##_tam(Relation rel, ItemPointer tid, CommandId cid, uint32 options, Snapshot snapshot, Snapshot crosscheck, \
							  bool wait, TM_FailureData *tmfd) \
	{ return fn(rel, tid, cid, snapshot, crosscheck, wait, tmfd, (options & TABLE_DELETE_CHANGING_PARTITION) != 0); }
#define SIFT_TAM_UPDATE_ADAPTER(fn) \
	static TM_Result fn##_tam(Relation rel, ItemPointer otid, TupleTableSlot *slot, CommandId cid, uint32 options, Snapshot snapshot, \
							  Snapshot crosscheck, bool wait, TM_FailureData *tmfd, LockTupleMode *lockmode, \
							  TU_UpdateIndexes *update_indexes) \
	{ return fn(rel, otid, slot, cid, snapshot, crosscheck, wait, tmfd, lockmode, update_indexes); }
#define SIFT_TAM(fn)	fn##_tam
#else
typedef int SiftTamOptions;
#define SIFT_TAM_FLAGS_PARAM			/* none */
#define SIFT_TAM_FLAGS_ARG				/* none */
#define SIFT_TAM_CLUSTER_SNAPSHOT_ARG	/* none */
#define SIFT_TAM_ANALYZE_XMIN_ARG		OldestXmin,
#define SIFT_TAM_CLUSTER_SNAPSHOT		/* none */
#define SIFT_TAM_ANALYZE_XMIN			TransactionId OldestXmin,
#define SIFT_TAM_VACUUM_PARAMS			struct VacuumParams *params
#define SIFT_TAM_DELETE_ADAPTER(fn)
#define SIFT_TAM_UPDATE_ADAPTER(fn)
#define SIFT_TAM(fn)	fn
#endif
#if PG_VERSION_NUM >= 190000
typedef UniquePath SiftSortedUniquePath;
#define sift_is_sorted_unique_path(p)	IsA(p, UniquePath)
#define sift_create_sorted_unique_path(root, rel, subpath, ncols, ngroups)	create_unique_path((root), (rel), (subpath), (ncols), (ngroups))
#else
typedef UpperUniquePath SiftSortedUniquePath;
#define sift_is_sorted_unique_path(p)	IsA(p, UpperUniquePath)
#define sift_create_sorted_unique_path(root, rel, subpath, ncols, ngroups)	create_upper_unique_path((root), (rel), (subpath), (ncols), (ngroups))
#endif
#if PG_VERSION_NUM >= 180000
#define sift_attr_is_virtual(att)	((att)->attgenerated == ATTRIBUTE_GENERATED_VIRTUAL)
#else
#define sift_attr_is_virtual(att)	false
#endif
#if PG_VERSION_NUM >= 190000
#define sift_tupdesc_finalize(desc)	TupleDescFinalize(desc)
#else
#define sift_tupdesc_finalize(desc)	((void) (desc))
#endif
#if PG_VERSION_NUM >= 180000
#define SIFT_RUN_PARAMS			QueryDesc *qd, ScanDirection dir, uint64 count
#define SIFT_RUN_ARGS			qd, dir, count
#else
#define SIFT_RUN_PARAMS			QueryDesc *qd, ScanDirection dir, uint64 count, bool once
#define SIFT_RUN_ARGS			qd, dir, count, once
#endif
#if PG_VERSION_NUM >= 190000
#define SIFT_PLANNER_PARAMS		Query *parse, const char *query_string, int cursorOptions, ParamListInfo boundParams, ExplainState *es
#define SIFT_PLANNER_ARGS(q)	(q), query_string, cursorOptions, boundParams, es
#define SIFT_PLANNER_SAVED		const char *query_string; int cursorOptions; ParamListInfo boundParams; ExplainState *es
#define SIFT_PLANNER_SAVE		.query_string = query_string, .cursorOptions = cursorOptions, .boundParams = boundParams, .es = es
#define SIFT_PLANNER_REPLAY(s, q)	(q), (s)->query_string, (s)->cursorOptions, (s)->boundParams, (s)->es
#else
#define SIFT_PLANNER_PARAMS		Query *parse, const char *query_string, int cursorOptions, ParamListInfo boundParams
#define SIFT_PLANNER_ARGS(q)	(q), query_string, cursorOptions, boundParams
#define SIFT_PLANNER_SAVED		const char *query_string; int cursorOptions; ParamListInfo boundParams
#define SIFT_PLANNER_SAVE		.query_string = query_string, .cursorOptions = cursorOptions, .boundParams = boundParams
#define SIFT_PLANNER_REPLAY(s, q)	(q), (s)->query_string, (s)->cursorOptions, (s)->boundParams
#endif
static inline void
sift_cost_internal_sort(Path *path, PlannerInfo *root, Cost cost, double rows, int width, Cost cmp, int mem, double limit)
{
#if PG_VERSION_NUM >= 180000
	cost_sort(path, root, NIL, 0, cost, rows, width, cmp, mem, limit);
#else
	cost_sort(path, root, NIL, cost, rows, width, cmp, mem, limit);
	path->startup_cost -= sift_sort_disabled_cost();
	path->total_cost -= sift_sort_disabled_cost();
#endif
}
#if PG_VERSION_NUM >= 190000
#define sift_subquery_planner(glob, query, parent, name) \
	subquery_planner((glob), (query), choose_plan_name((glob), (name), false), (parent), NULL, false, 0.0, NULL)
#else
#define sift_subquery_planner(glob, query, parent, name)	subquery_planner((glob), (query), (parent), false, 0.0, NULL)
#endif
#if PG_VERSION_NUM >= 190000
#define sift_vis_removable_xid(state, xid)	GlobalVisTestIsRemovableXid((state), (xid), true)
#else
#define sift_vis_removable_xid(state, xid)	GlobalVisTestIsRemovableXid((state), (xid))
#endif
#if PG_VERSION_NUM >= 190000
#define SIFT_HEAP_SWAP_REINDEX_ARG	true,
#else
#define SIFT_HEAP_SWAP_REINDEX_ARG
#endif
#if PG_VERSION_NUM >= 190000
#define SIFT_VACPARAM_LOG_MIN_DURATION	log_vacuum_min_duration
#else
#define SIFT_VACPARAM_LOG_MIN_DURATION	log_min_duration
#endif
#if PG_VERSION_NUM >= 190000
static inline int64
sift_numeric_int8(Numeric num, bool *err)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	int64		v = numeric_int8_safe(num, (Node *) &esc);
	*err = esc.error_occurred;
	return v;
}
static inline Numeric
sift_numeric_mul(Numeric a, Numeric b, bool *err)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	Numeric		v = numeric_mul_safe(a, b, (Node *) &esc);
	*err = esc.error_occurred;
	return v;
}
#else
#define sift_numeric_int8(num, err)	numeric_int8_opt_error((num), (err))
#define sift_numeric_mul(a, b, err)	numeric_mul_opt_error((a), (b), (err))
#endif
#if PG_VERSION_NUM >= 190000
#define sift_pgstat_report_vacuum(rel, live, dead, start)	pgstat_report_vacuum((rel), (live), (dead), (start))
#elif PG_VERSION_NUM >= 180000
#define sift_pgstat_report_vacuum(rel, live, dead, start) \
	pgstat_report_vacuum(RelationGetRelid(rel), (rel)->rd_rel->relisshared, (live), (dead), (start))
#else
#define sift_pgstat_report_vacuum(rel, live, dead, start) \
	((void) (start), pgstat_report_vacuum(RelationGetRelid(rel), (rel)->rd_rel->relisshared, (live), (dead)))
#endif
#if PG_VERSION_NUM >= 190000
static inline uint64
sift_plain_index_scans_off(RelOptInfo *rel)
{
	uint64		saved = rel->pgs_mask;
	rel->pgs_mask &= ~(PGS_INDEXSCAN | PGS_INDEXONLYSCAN);
	return saved;
}
static inline void
sift_plain_index_scans_restore(RelOptInfo *rel, uint64 saved)
{
	rel->pgs_mask = saved;
}
#else
static inline uint64
sift_plain_index_scans_off(RelOptInfo *rel pg_attribute_unused())
{
	int			nest = NewGUCNestLevel();
	set_config_option("enable_indexscan", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
	set_config_option("enable_indexonlyscan", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
	return nest;
}
static inline void
sift_plain_index_scans_restore(RelOptInfo *rel pg_attribute_unused(), uint64 saved)
{
	AtEOXact_GUC(true, (int) saved);
}
#endif
#if PG_VERSION_NUM >= 190000
#define sift_nestloop_allowed(joinrel)	(((joinrel)->pgs_mask & PGS_NESTLOOP_PLAIN) != 0)
#define sift_initial_cost_nestloop(root, ws, joinrel, outer, inner, extra) \
	((extra)->pgs_mask = (joinrel)->pgs_mask, initial_cost_nestloop((root), (ws), JOIN_INNER, PGS_NESTLOOP_PLAIN | PGS_CONSIDER_NONPARTIAL, (outer), (inner), (extra)))
#define SIFT_NESTLOOP_MATERIALIZE_MASK	(PGS_NESTLOOP_MATERIALIZE | PGS_CONSIDER_NONPARTIAL)
#define sift_nestloop_materialize_allowed(extra)	(((extra)->pgs_mask & SIFT_NESTLOOP_MATERIALIZE_MASK) == SIFT_NESTLOOP_MATERIALIZE_MASK)
#define sift_create_material_path(rel, subpath)	create_material_path((rel), (subpath), true)
#define sift_initial_cost_materialized_nestloop(root, ws, jointype, outer, inner, extra) \
	initial_cost_nestloop((root), (ws), (jointype), SIFT_NESTLOOP_MATERIALIZE_MASK, (outer), (inner), (extra))
#else
#define sift_nestloop_allowed(joinrel)	enable_nestloop
#define sift_initial_cost_nestloop(root, ws, joinrel, outer, inner, extra)	initial_cost_nestloop((root), (ws), JOIN_INNER, (outer), (inner), (extra))
#define sift_nestloop_materialize_allowed(extra)	enable_material
#define sift_create_material_path(rel, subpath)	create_material_path((rel), (subpath))
#define sift_initial_cost_materialized_nestloop(root, ws, jointype, outer, inner, extra)	initial_cost_nestloop((root), (ws), (jointype), (outer), (inner), (extra))
#endif
#if PG_VERSION_NUM >= 180000
#define sift_count_search(scan)	do { if ((scan)->instrument) (scan)->instrument->nsearches++; } while (0)
#define sift_pathkey_descending(pk)	((pk)->pk_cmptype == COMPARE_GT)
#define sift_pathkey_sortop(pk, typ)	get_opfamily_member_for_cmptype((pk)->pk_opfamily, (typ), (typ), (pk)->pk_cmptype)
typedef CompareType SiftCmpStrategy;
#define SIFT_CMP_GT		COMPARE_GT
#define sift_expand_rte_dropped(rte, rti, names, vars) \
	expandRTE((rte), (rti), 0, VAR_RETURNING_DEFAULT, -1, true, (names), (vars))
/* One page of a TIDBitmap: block, lossy, and the offsets of an exact page */
typedef TBMPrivateIterator SiftTbmIter;
#define sift_tbm_begin	tbm_begin_private_iterate
#define sift_tbm_end	tbm_end_private_iterate
static inline bool
sift_tbm_next(SiftTbmIter *it, BlockNumber *blockno, bool *lossy, OffsetNumber *offs, int *n)
{
	TBMIterateResult res;
	if (!tbm_private_iterate(it, &res))
		return false;
	*blockno = res.blockno;
	*lossy = res.lossy;
	*n = res.lossy ? 0 : tbm_extract_page_tuple(&res, offs, MaxHeapTuplesPerPage);
	return true;
}
#else							/* PostgreSQL 17 */
#define PG_MODULE_MAGIC_EXT(...)	PG_MODULE_MAGIC
#define sift_count_search(scan)		((void) 0)
#define sift_pathkey_descending(pk)	((pk)->pk_strategy == BTGreaterStrategyNumber)
#define sift_pathkey_sortop(pk, typ)	get_opfamily_member((pk)->pk_opfamily, (typ), (typ), (pk)->pk_strategy)
typedef int16 SiftCmpStrategy;
#define SIFT_CMP_GT		BTGreaterStrategyNumber
#define sift_expand_rte_dropped(rte, rti, names, vars) \
	expandRTE((rte), (rti), 0, -1, true, (names), (vars))
typedef TBMIterator SiftTbmIter;
#define sift_tbm_begin	tbm_begin_iterate
#define sift_tbm_end	tbm_end_iterate
static inline bool
sift_tbm_next(SiftTbmIter *it, BlockNumber *blockno, bool *lossy, OffsetNumber *offs, int *n)
{
	TBMIterateResult *res = tbm_iterate(it);
	if (res == NULL)
		return false;
	*blockno = res->blockno;
	*lossy = res->ntuples < 0;
	*n = Max(res->ntuples, 0);
	if (*n > 0)
		memcpy(offs, res->offsets, (Size) *n * sizeof(OffsetNumber));
	return true;
}
typedef struct EquivalenceMemberIterator
{
	List	   *members;
	int			next;
	Relids		relids;
} EquivalenceMemberIterator;
static inline void
setup_eclass_member_iterator(EquivalenceMemberIterator *it, EquivalenceClass *ec, Relids relids)
{
	*it = (EquivalenceMemberIterator) {ec->ec_members, 0, relids};
}
static inline EquivalenceMember *
eclass_member_iterator_next(EquivalenceMemberIterator *it)
{
	while (it->next < list_length(it->members))
	{
		EquivalenceMember *em = list_nth_node(EquivalenceMember, it->members, it->next++);
		if (!em->em_is_child || bms_is_subset(em->em_relids, it->relids))
			return em;
	}
	return NULL;
}
#endif
#if PG_VERSION_NUM >= 180000
#define sift_ec_parent_members(ec)	((ec)->ec_members)
#else
static inline List *
sift_ec_parent_members(const EquivalenceClass *ec)
{
	List	   *res = NIL;
	foreach_node(EquivalenceMember, em, ec->ec_members)
		if (!em->em_is_child)
			res = lappend(res, em);
	return res;
}
#endif
#if PG_VERSION_NUM >= 180000
StaticAssertDecl((int) COMPARE_LT == BTLessStrategyNumber && (int) COMPARE_GT == BTGreaterStrategyNumber, "the comparison types of an operator are the strategies of a btree");
#endif
static inline List *
sift_op_strategies(Oid opno)
{
	List	   *res = NIL;
#if PG_VERSION_NUM >= 180000
	foreach_ptr(OpIndexInterpretation, oi, get_op_index_interpretation(opno))
		res = lappend_int(res, oi->cmptype);
#else
	foreach_ptr(OpBtreeInterpretation, oi, get_op_btree_interpretation(opno))
		res = lappend_int(res, oi->strategy);
#endif
	return res;
}
#if PG_VERSION_NUM >= 180000
#define sift_collate_is_c(collid) (pg_newlocale_from_collation(collid)->collate_is_c)
#else
#define sift_collate_is_c(collid) lc_collate_is_c(collid)
#endif
#if PG_VERSION_NUM >= 180000
#define sift_ctype_is_c(collid) (pg_newlocale_from_collation(collid)->ctype_is_c)
#else
#define sift_ctype_is_c(collid) lc_ctype_is_c(collid)
#endif
static inline bool
sift_collation_deterministic(Oid collid)
{
	if (!OidIsValid(collid))
		return true;
	pg_locale_t loc = pg_newlocale_from_collation(collid);
	return loc == NULL || loc->deterministic;
}
#if PG_VERSION_NUM >= 190000
#define sift_result_rel_count(ps)		bms_num_members((ps)->resultRelationRelids)
#define sift_result_rel_collect(ps, rels, n) \
	do { \
		for (int _rti = -1; (_rti = bms_next_member((ps)->resultRelationRelids, _rti)) >= 0;) \
			(rels)[(n)++] = rt_fetch(_rti, (ps)->rtable)->relid; \
	} while (0)
#else
#define sift_result_rel_count(ps)		list_length((ps)->resultRelations)
#define sift_result_rel_collect(ps, rels, n) \
	do { \
		foreach_int(_rti, (ps)->resultRelations) \
			(rels)[(n)++] = rt_fetch(_rti, (ps)->rtable)->relid; \
	} while (0)
#endif
#if PG_VERSION_NUM >= 180000
#define sift_read_parallel_messages()	ProcessParallelMessages()
#else
#define sift_read_parallel_messages()	HandleParallelMessages()
#endif
#if PG_VERSION_NUM >= 180000
#define ROWCMP_KIND(rc)	((rc)->cmptype)
#define ROWCMP_EQ	COMPARE_EQ
#else
#define ROWCMP_KIND(rc)	((rc)->rctype)
#define ROWCMP_EQ	ROWCOMPARE_EQ
#endif
#if PG_VERSION_NUM >= 180000
static inline PartitionPruneInfo *
sift_pruneinfo_at(PlannerInfo *root, int at)
{
	return at < 0 ? NULL : list_nth_node(PartitionPruneInfo, root->partPruneInfos, at);
}
#define sift_make_partition_pruneinfo(root, parent, subpaths, quals)	sift_pruneinfo_at(root, make_partition_pruneinfo(root, parent, subpaths, quals))
#define SIFT_APPEND_HAS_PART_PRUNE(node)		((node)->part_prune_index >= 0)
#define SIFT_MERGEAPPEND_HAS_PART_PRUNE(node)	((node)->part_prune_index >= 0)
#else
#define sift_make_partition_pruneinfo(root, parent, subpaths, quals)	make_partition_pruneinfo(root, parent, subpaths, quals)
#define SIFT_APPEND_HAS_PART_PRUNE(node)		((node)->part_prune_info != NULL)
#define SIFT_MERGEAPPEND_HAS_PART_PRUNE(node)	((node)->part_prune_info != NULL)
#endif
#define SIFT_JSON_NULL_CAST_RAISES	(PG_VERSION_NUM < 180000)
#if PG_VERSION_NUM >= 180000
#define SIFT_READ_STREAM_BATCHING	READ_STREAM_USE_BATCHING
static inline BlockNumber
sift_read_stream_next_block(ReadStream *stream)
{
	BufferAccessStrategy strategy = NULL;
	return read_stream_next_block(stream, &strategy);
}
#else
#define SIFT_READ_STREAM_BATCHING	0
static inline BlockNumber
sift_read_stream_next_block(ReadStream *stream)
{
	Buffer		buf = read_stream_next_buffer(stream, NULL);
	BlockNumber blk;
	if (!BufferIsValid(buf))
		return InvalidBlockNumber;
	blk = BufferGetBlockNumber(buf);
	ReleaseBuffer(buf);
	return blk;
}
#endif
#define SIFT_ROWCOMPARE_INDEX_QUALS	(PG_VERSION_NUM >= 180000)
#if PG_VERSION_NUM >= 180000
#define sift_construct_float8_array(elems, n)	construct_array_builtin((elems), (n), FLOAT8OID)
#define sift_deconstruct_float8_array(a, elems, n)	deconstruct_array_builtin((a), FLOAT8OID, (elems), NULL, (n))
#else
#define sift_construct_float8_array(elems, n)	construct_array((elems), (n), FLOAT8OID, sizeof(float8), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE)
#define sift_deconstruct_float8_array(a, elems, n)	deconstruct_array((a), FLOAT8OID, sizeof(float8), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE, (elems), NULL, (n))
#endif
#if PG_VERSION_NUM >= 190000
#define sift_exec_insert_index_tuples(rri, slot, estate, update, no_dup_err, spec_conflict, arbiter_indexes, only_summarizing) \
	ExecInsertIndexTuples((rri), (estate), \
						  ((update) ? EIIT_IS_UPDATE : 0U) | ((no_dup_err) ? EIIT_NO_DUPE_ERROR : 0U) | ((only_summarizing) ? EIIT_ONLY_SUMMARIZING : 0U), \
						  (slot), (arbiter_indexes), (spec_conflict))
#else
#define sift_exec_insert_index_tuples(rri, slot, estate, update, no_dup_err, spec_conflict, arbiter_indexes, only_summarizing) \
	ExecInsertIndexTuples((rri), (slot), (estate), (update), (no_dup_err), (spec_conflict), (arbiter_indexes), (only_summarizing))
#endif
static inline void
sift_set_phs_rel(ParallelTableScanDesc pscan, Relation rel)
{
#if PG_VERSION_NUM >= 180000
	pscan->phs_locator = rel->rd_locator;
#else
	pscan->phs_relid = RelationGetRelid(rel);
#endif
}
static inline void
sift_end_bitmap_scan(TableScanDesc scan)
{
#if PG_VERSION_NUM >= 180000
	if ((scan->rs_flags & SO_TYPE_BITMAPSCAN) != 0 && !tbm_exhausted(&scan->st.rs_tbmiterator))
		tbm_end_iterate(&scan->st.rs_tbmiterator);
#endif
}
#if PG_VERSION_NUM >= 180000
#define sift_class_relallfrozen(fm)	((fm)->relallfrozen)
#define sift_vac_update_relstats(rel, num_pages, num_tuples, num_all_visible, num_all_frozen, hasindex, frozenxid, minmulti, frozenxid_updated, minmulti_updated, in_outer_xact) \
	vac_update_relstats((rel), (num_pages), (num_tuples), (num_all_visible), (num_all_frozen), (hasindex), (frozenxid), (minmulti), (frozenxid_updated), (minmulti_updated), (in_outer_xact))
#else
#define sift_class_relallfrozen(fm)	0
#define sift_vac_update_relstats(rel, num_pages, num_tuples, num_all_visible, num_all_frozen, hasindex, frozenxid, minmulti, frozenxid_updated, minmulti_updated, in_outer_xact) \
	vac_update_relstats((rel), (num_pages), (num_tuples), (num_all_visible), (hasindex), (frozenxid), (minmulti), (frozenxid_updated), (minmulti_updated), (in_outer_xact))
#endif
#if PG_VERSION_NUM < 190000
#define SIFT_REL_INFO_HOOK(name, cb) \
	static get_relation_info_hook_type name##_prev_hook; \
	static void name##_hook(PlannerInfo *root, Oid relid, bool inhparent, RelOptInfo *rel) \
	{ \
		if (name##_prev_hook) \
			name##_prev_hook(root, relid, inhparent, rel); \
		(cb)(root, relid, rel); \
	} \
	static void name##_install(void) \
	{ \
		name##_prev_hook = get_relation_info_hook; \
		get_relation_info_hook = name##_hook; \
	}
#else
#define SIFT_REL_INFO_HOOK(name, cb) \
	static build_simple_rel_hook_type name##_prev_hook; \
	static void name##_hook(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte) \
	{ \
		if (name##_prev_hook) \
			name##_prev_hook(root, rel, rte); \
		if (rte->rtekind == RTE_RELATION) \
			(cb)(root, rte->relid, rel); \
	} \
	static void name##_install(void) \
	{ \
		name##_prev_hook = build_simple_rel_hook; \
		build_simple_rel_hook = name##_hook; \
	}
#endif
#if PG_VERSION_NUM >= 190000
static inline int64
sift_date_to_ts(DateADT d, int *ovf)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	Timestamp	t = date2timestamp_safe(d, (Node *) &esc);
	*ovf = esc.error_occurred ? (d < 0 ? -1 : 1) : 0;
	return t;
}
static inline int64
sift_date_to_tz(DateADT d, int *ovf)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	TimestampTz t = date2timestamptz_safe(d, (Node *) &esc);
	*ovf = esc.error_occurred ? (d < 0 ? -1 : 1) : 0;
	return t;
}
static inline int64
sift_ts_to_tz(Timestamp ts, int *ovf)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	TimestampTz t = timestamp2timestamptz_safe(ts, (Node *) &esc);
	*ovf = esc.error_occurred ? (ts < 0 ? -1 : 1) : 0;
	return t;
}
#else
#define sift_date_to_ts(d, ovf)	date2timestamp_opt_overflow((d), (ovf))
#define sift_date_to_tz(d, ovf)	date2timestamptz_opt_overflow((d), (ovf))
#define sift_ts_to_tz(ts, ovf)	timestamp2timestamptz_opt_overflow((ts), (ovf))
#endif
#if PG_VERSION_NUM >= 190000
#define sift_get_named_dsm_segment(name, size, init, found)	GetNamedDSMSegment((name), (size), (init), (found), NULL)
#define SIFT_DSM_INIT_ARGS									void *ptr, void *arg
#define SIFT_DSM_INIT_CALL(init, ptr)						(init) ((ptr), NULL)
#define sift_tranche_new(name)								LWLockNewTrancheId(name)
#define sift_tranche_register(tranche, name)				((void) 0)
#else
#define sift_get_named_dsm_segment(name, size, init, found)	GetNamedDSMSegment((name), (size), (init), (found))
#define SIFT_DSM_INIT_ARGS									void *ptr
#define SIFT_DSM_INIT_CALL(init, ptr)						(init) (ptr)
#define sift_tranche_new(name)								LWLockNewTrancheId()
#define sift_tranche_register(tranche, name)				LWLockRegisterTranche((tranche), (name))
#endif
#if PG_VERSION_NUM >= 180000
#define SIFT_TAM_BITMAP_TUPLE(fn)	.scan_bitmap_next_tuple = (fn),
#define SIFT_SLOT_COPY_EXTRA_PARAM	, Size extra
#define SIFT_SLOT_COPY_EXTRA_ARG	, extra
#else
#define SIFT_TAM_BITMAP_TUPLE(fn)
#define SIFT_SLOT_COPY_EXTRA_PARAM
#define SIFT_SLOT_COPY_EXTRA_ARG
#endif
#if PG_VERSION_NUM >= 180000
#define SIFT_SETOP_COL_IDX(so)		((so)->cmpColIdx)
#define SIFT_SETOP_OPERATORS(so)	((so)->cmpOperators)
#else
#define SIFT_SETOP_COL_IDX(so)		((so)->dupColIdx)
#define SIFT_SETOP_OPERATORS(so)	((so)->dupOperators)
#endif
#if PG_VERSION_NUM < 180000
#define ReorderBufferAllocChange(rb)		ReorderBufferGetChange(rb)
#define ReorderBufferAllocTupleBuf(rb, len)	ReorderBufferGetTupleBuf(rb, len)
#endif
static inline const Node *
sift_strip_relabel_const(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}
static inline Node *
sift_strip_relabel(Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (Node *) ((RelabelType *) n)->arg;
	return n;
}
#endif							/* SIFT_COMPAT_H */
