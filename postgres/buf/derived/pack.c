/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
/* check-memory: allow-allocs leaf allocations follow PG query/DDL/cache context lifetime */
#include "postgres.h"
#include "core/pg.h"
#include "core/cachebudget.h"
#include <ctype.h>
#include <math.h>
#include <stdlib.h>
#include "access/detoast.h"
#include "access/genam.h"
#include "access/nbtree.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/reloptions.h"
#include "access/sysattr.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/transam.h"
#include "access/xact.h"
#include "catalog/dependency.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_language_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_proc_d.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "common/hashfn.h"
#include "common/keywords.h"
#include "datatype/timestamp.h"
#include "miscadmin.h"
#include "mb/pg_wchar.h"
#include "storage/sinval.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/parsenodes.h"
#include "nodes/primnodes.h"
#include "optimizer/optimizer.h"
#include "parser/parse_clause.h"
#include "parser/parse_collate.h"
#include "parser/parse_relation.h"
#include "parser/parser.h"
#include "parser/scanner.h"
#include "pgstat.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/varlena.h"
#include "agg/expr/pg.h"
#include "agg/engine.h"
#include "agg/ffi.h"
#include "col/ffi.h"
#include "col/col.h"
#include "col/pg.h"
#include "col/granule/filter.h"
#include "col/f2/f2.h"
#include "col/f2/del/pend.h"
#include "col/f2/journal.h"
#include "col/f2/ffi.h"
#include "col/f2/part/ffi.h"
#include "col/f2/preagg/ffi.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/sift.h"
#include "postgres/ffi.h"
#include "table/f2/ffi.h"
#include "postgres/pg_storage.h"
#include "access/attmap.h"
#include "access/htup_details.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/objectaccess.h"
#include "catalog/partition.h"
#include "catalog/pg_class.h"
#include "catalog/pg_inherits.h"
#include "commands/vacuum.h"
#include "executor/instrument.h"
#include "executor/spi.h"
#include "optimizer/cost.h"
#include "postmaster/autovacuum.h"
#include "utils/rel.h"
#include "col/f2/meta.h"
#include "core/f2/meta.h"
#include "core/limits.h"
#include "core/maint/ffi.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "access/skey.h"
#include "catalog/pg_operator_d.h"
#include "executor/executor.h"
#include "utils/tuplesort.h"
#include "utils/wait_event.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/cube/int.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/tier/ffi.h"
#include "col/skip/skip.h"
#include "commands/progress.h"
#include "fmgr.h"
#include "nodes/value.h"
#include "storage/buffile.h"
#include "storage/condition_variable.h"
#include "storage/fd.h"
#include "storage/proc.h"
#include "storage/sharedfileset.h"
#include "utils/inval.h"
#include "utils/resowner.h"
#include "col/granule/granule.h"
#include "core/store/ops.h"
#include "postgres/callbacks/buf.h"
static inline bool sift_f24_cost_synopsis_write_allowed(void) { return sift_f24_ext_write_allowed(); }
static inline bool sift_preagg_cd_equal(SiftPreaggCdDigest a, SiftPreaggCdDigest b) { return a.h0 == b.h0 && a.h1 == b.h1; }
typedef struct PdlWalkCtx {
	int32		kind;
	void	   *arg;
} PdlWalkCtx;
#define sift_rs_pdl_expr_walk_node ((bool (*)(int32 kind, Node *node, void *arg)) sift_vtbl_f2_scope_host_pg[102])
#define sift_rs_pdl_expr_mut_node ((Node *(*)(int32 kind, Node *node, void *arg)) sift_vtbl_f2_scope_host_pg[101])
#define sift_rs_pdl_is_bypass_suffix ((bool (*)(const char *p)) sift_vtbl_f2_scope_host_pg[103])
#define sift_rs_pdl_owner_cb ((void (*)(void *arg)) sift_vtbl_f2_scope_host_pg[105])
static bool pdl_expr_walk_cb(Node *node, void *ctx) { return sift_rs_pdl_expr_walk_node(((const PdlWalkCtx *) ctx)->kind, node, ((const PdlWalkCtx *) ctx)->arg); }
static Node *pdl_expr_mut_cb(Node *node, void *ctx) { return sift_rs_pdl_expr_mut_node(((const PdlWalkCtx *) ctx)->kind, node, ((const PdlWalkCtx *) ctx)->arg); }
static bool pdl_prior_cd_visible(void *ctx, TransactionId xmin, CommandId cid) { return sift_vis_inserted_cached((SiftXidCache *) ctx, xmin, cid); }
typedef struct PdlRawParse {
	MemoryContext context;
	uint64 generation;
	int encoding, quote;
	bool standard_strings, warn_escape;
	char *sql;
	List *tree;
} PdlRawParse;
static List *pdl_raw_parse(const char *sql) {
	static PdlRawParse cache[8];
	static unsigned next;
	int encoding = pg_get_client_encoding();
#if PG_VERSION_NUM < 190000
	bool standard_strings = standard_conforming_strings;
	bool warn_escape = escape_string_warning;
#else
	const char *scs = GetConfigOption("standard_conforming_strings", true, false);
	const char *esw = GetConfigOption("escape_string_warning", true, false);
	bool standard_strings = !scs || strcmp(scs, "on") == 0;
	bool warn_escape = !esw || strcmp(esw, "on") == 0;
#endif
	PdlRawParse *entry;
	MemoryContext old;
	List *raw;
	for (unsigned i = 0; i < lengthof(cache); i++) {
		entry = &cache[i];
		if (entry->sql && entry->generation == SharedInvalidMessageCounter &&
			entry->encoding == encoding && entry->quote == backslash_quote &&
			entry->standard_strings == standard_strings &&
			entry->warn_escape == warn_escape && strcmp(entry->sql, sql) == 0)
			return copyObject(entry->tree);
	}
	raw = raw_parser(sql, RAW_PARSE_DEFAULT);
	entry = &cache[next++ % lengthof(cache)];
	entry->sql = NULL;
	if (!entry->context)
		entry->context = AllocSetContextCreate(sift_pg_backend_context(), "Sift lookup syntax", ALLOCSET_SMALL_SIZES);
	else
		MemoryContextReset(entry->context);
	old = MemoryContextSwitchTo(entry->context);
	entry->tree = copyObject(raw);
	entry->generation = SharedInvalidMessageCounter;
	entry->encoding = encoding;
	entry->quote = backslash_quote;
	entry->standard_strings = standard_strings;
	entry->warn_escape = warn_escape;
	entry->sql = pstrdup(sql);
	MemoryContextSwitchTo(old);
	return raw;
}
PG_LEAF(
	SiftStatus sift_pdl_pg_parse_where(void *p0, void **out_p1, void **out_p2, uint64 *out_u0, SiftErrBuf *error),
	const char *p = p0, *end = p + strlen(p);
	core_yy_extra_type extra;
	core_yyscan_t sc = scanner_init(p, &extra, &ScanKeywords, ScanKeywordTokens);
	core_YYSTYPE tok;
	YYLTYPE loc;
	int kind, depth = 0;
	char *w;
	List * raw;
	while ((kind = core_yylex(&tok, &loc, sc)) != 0) {
		if (depth == 0 && loc > 0 && isspace((unsigned char) p[loc - 1]) && sift_rs_pdl_is_bypass_suffix(p + loc)) {
			end = p + loc;
			break;
		}
		depth += (kind == '(' || kind == '[') - (kind == ')' || kind == ']');
	} scanner_finish(sc);
	w = pnstrdup(p, end - p);
	raw = pdl_raw_parse(psprintf("CREATE INDEX ON t (x) WHERE (%s\n)", w));
	(*out_p1) = w;
	(*out_p2) = (void *) end;
	(*out_u0) = list_length(raw) == 1 && IsA(linitial_node(RawStmt, raw)->stmt, IndexStmt);)
static void pdl_transform_where(void *p0, void *p1, void *p2, uint64 u0, void **out_p3, void **out_p4) {
	Relation idx = p0, lk = p1;
	Oid uid;
	int sec, nest;
	List *cols = NIL, *qual = NIL;
	GetUserIdAndSecContext(&uid, &sec);
	SetUserIdAndSecContext(idx->rd_rel->relowner, sec | SECURITY_LOCAL_USERID_CHANGE | SECURITY_RESTRICTED_OPERATION);
	nest = NewGUCNestLevel();
	RestrictSearchPath();
	PG_TRY();
	{
		char *sql = psprintf("CREATE INDEX ON t (x) WHERE (%s\n)", (const char *)p2);
		List *raw = pdl_raw_parse(sql);
		ParseState *ps;
		Node *expr;
		if (list_length(raw) != 1 || !IsA(linitial_node(RawStmt, raw)->stmt, IndexStmt))
			ereport(ERROR,
					(errcode(ERRCODE_SYNTAX_ERROR), errmsg("invalid list_lookup declaration: expected a WHERE expression")));
		ps = make_parsestate(NULL);
		ps->p_sourcetext = sql;
		addNSItemToQuery(ps, addRangeTableEntryForRelation(ps, lk, AccessShareLock, NULL, false, true), false, true, true);
		expr = transformWhereClause(ps, castNode(IndexStmt, linitial_node(RawStmt, raw)->stmt)->whereClause,
									EXPR_KIND_INDEX_PREDICATE, "WHERE");
		assign_expr_collations(ps, expr);
		if (sift_rs_pdl_expr_walk_node(0, expr, NULL) || contain_mutable_functions(expr))
			ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION),
							errmsg("list_lookup WHERE must be immutable and reference only lookup columns")));
		if (agg_unplanned_node_may_raise(expr) || ((IsInParallelMode() || !IsTransactionState()) && sift_rs_pdl_expr_walk_node(2, expr, NULL)))
			ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("list_lookup WHERE must not raise errors")));
		if (u0 != 0)
			cols = pull_var_clause(expr, 0);
		expr = sift_list_lookup_simplify_notnull_coalesce(lk, eval_const_expressions(NULL, expr));
		free_parsestate(ps);
		qual = make_ands_implicit(canonicalize_qual((Expr *)expr, true));
	}
	PG_FINALLY();
	{
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
	}
	PG_END_TRY();
	(*out_p3) = qual;
	(*out_p4) = cols;
}
PG_LEAF(SiftStatus sift_pdl_pg_prepare_where(void *p0, void *p1, void *p2, uint64 u0, void **out_p3, void **out_p4, SiftErrBuf *error), pdl_transform_where(p0,p1,p2,u0,out_p3,out_p4);)
PG_LEAF(SiftStatus sift_pdl_pg_expression_tree_walker(int64 i1, void *p0, void *p1, uint64 *out_u0,
													  SiftErrBuf *error),
		PdlWalkCtx w = {.kind = (int32) i1, .arg = p1};
		(*out_u0) = expression_tree_walker(p0, pdl_expr_walk_cb, &w);)
PG_LEAF(SiftStatus sift_pdl_pg_expression_tree_mutator(int64 i1, void *p0, void *p1, void **out_p2,
													   SiftErrBuf *error),
		PdlWalkCtx w = {.kind = (int32) i1, .arg = p1};
		(*out_p2) = expression_tree_mutator(p0, pdl_expr_mut_cb, &w);)
PG_LEAF(SiftStatus sift_pdl_pg_raw_expression_tree_walker(int64 i1, void *p0, void *p1, uint64 *out_u0,
														  SiftErrBuf *error),
		PdlWalkCtx w = {.kind = (int32) i1, .arg = p1};
		(*out_u0) = raw_expression_tree_walker(p0, pdl_expr_walk_cb, &w);)
PG_LEAF(SiftStatus sift_pdl_pg_set_opfuncid(void *p0, SiftErrBuf *error), set_opfuncid(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_make_coalesce(void *p0, void *p1, void **out_p2, SiftErrBuf *error),
		const CoalesceExpr *c = p0;
		CoalesceExpr *nc = makeNode(CoalesceExpr);
		nc->coalescetype = c->coalescetype;
		nc->coalescecollid = c->coalescecollid;
		nc->args = p1;
		nc->location = c->location;
		(*out_p2) = nc;)
PG_LEAF(SiftStatus sift_pdl_pg_make_var(int64 i2, void *p0, void **out_p1, SiftErrBuf *error), Form_pg_attribute fa = TupleDescAttr(RelationGetDescr((Relation) p0), (int) i2 - 1);
	(*out_p1) = makeVar(1, (AttrNumber) i2, fa->atttypid, fa->atttypmod, fa->attcollation, 0);)
PG_LEAF(SiftStatus sift_pdl_pg_make_range_table(uint64 u0, void **out_p0, SiftErrBuf *error),
		RangeTblEntry *rte = makeNode(RangeTblEntry);
		rte->rtekind = RTE_RELATION;
		rte->relid = (Oid) u0;
		(*out_p0) = list_make1(rte);)
PG_LEAF(SiftStatus sift_pdl_pg_fix_opfuncids(void *p0, SiftErrBuf *error), fix_opfuncids(p0);)
SiftStatus
sift_pdl_pg_equal(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error)
{

	if (p0 == p1)
	{
		*out_u0 = 1;
		return SIFT_STATUS_OK;
	}
	if (p0 == NULL || p1 == NULL || nodeTag(p0) != nodeTag(p1))
	{
		*out_u0 = 0;
		return SIFT_STATUS_OK;
	}
	if (IsA(p0, Var))
	{
		const Var  *a = (const Var *) p0;
		const Var  *b = (const Var *) p1;

		*out_u0 = (a->varno == b->varno && a->varattno == b->varattno && a->vartype == b->vartype &&
				   a->vartypmod == b->vartypmod && a->varcollid == b->varcollid &&
				   a->varlevelsup == b->varlevelsup && bms_equal(a->varnullingrels, b->varnullingrels));
		return SIFT_STATUS_OK;
	}
	SIFT_LEAF_TRY_ERR(error, *out_u0 = equal(p0, p1));
}
uint64 sift_pdl_pg_is_notclause(void *p0) { return is_notclause(p0); }
uint64 sift_pdl_pg_get_notclausearg(void *p0) { return (uintptr_t) get_notclausearg(p0); }
PG_LEAF(SiftStatus sift_pdl_pg_sys_cache_get_attr(int64 i1, void *p0, void **out_p1, SiftErrBuf *error),
		bool isnull = false;
		Datum expr = SysCacheGetAttr(INDEXRELID, ((Relation) p0)->rd_indextuple, (AttrNumber) i1, &isnull);
		char *raw = isnull ? NULL : TextDatumGetCString(expr);
		(*out_p1) = raw ? stringToNode(raw) : NULL;
		if (raw) pfree(raw);)
PG_LEAF(SiftStatus sift_pdl_pg_pg_class_aclcheck(uint64 u0, uint64 u1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (pg_class_aclcheck((Oid) u0, (Oid) u1, ACL_SELECT) == ACLCHECK_OK);)
PG_LEAF(SiftStatus sift_pdl_pg_get_typlenbyvalalign(uint64 u0, int64 *out_i2, uint64 *out_u1, uint64 *out_u2,
													SiftErrBuf *error),
		int16 tl = 0;
		bool bv = false;
		char al = 0;
		get_typlenbyvalalign((Oid) u0, &tl, &bv, &al);
		(*out_i2) = tl;
		(*out_u1) = bv;
		(*out_u2) = (unsigned char) al;)
PG_LEAF(SiftStatus sift_pdl_pg_get_opfamily_member(int64 i2, uint64 u0, uint64 u1, uint64 u2, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_opfamily_member((Oid) u0, (Oid) u1, (Oid) u2, (int16) i2);)
PG_LEAF(
	SiftStatus sift_pdl_pg_builtin_internal(uint64 u0, uint64 *out_u0, SiftErrBuf *error), *out_u0 = u0;
	Oid fid = (Oid) (*out_u0);
	HeapTuple tp = OidIsValid(fid) && fid < FirstNormalObjectId ? SearchSysCache1(PROCOID, ObjectIdGetDatum(fid))
																: NULL;
	bool ok = false; if (HeapTupleIsValid(tp)) {
		Form_pg_proc pr = (Form_pg_proc) GETSTRUCT(tp);
		ok = pr->prolang == INTERNALlanguageId && !pr->prosecdef && pr->provolatile == PROVOLATILE_IMMUTABLE;
		ReleaseSysCache(tp);
	}(*out_u0) = ok;)
static bool pdl_try_prepare_where(Relation index, Relation lookup, void *predicate, void **qual) {
	volatile bool ok = true;
	SIFT_PG_TRY_QUIET();
	{
		void *columns;
		pdl_transform_where(index, lookup, predicate, 0, qual, &columns);
	}
	SIFT_PG_CATCH_QUIET();
	{
		if (!sift_list_lookup_prepare_error(geterrcode()))
			PG_RE_THROW();
		FlushErrorState();
		*qual = NIL;
		ok = false;
	}
	SIFT_PG_END_TRY_QUIET();
	return ok;
}
PG_LEAF(SiftStatus sift_pdl_pg_try_prepare_where(Relation index, Relation lookup, void *predicate, void **qual,
												uint64 *ok, SiftErrBuf *error),
	*ok = pdl_try_prepare_where(index, lookup, predicate, qual);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_key(void *p0, void *p1, int64 *out_i2, uint64 *out_u0, SiftErrBuf *error),
		AttrNumber ka = InvalidAttrNumber;
		(*out_u0) = sift_f2_journal_key(p0, p1, &ka);
		(*out_i2) = ka;)
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_resolve(int64 i2, void *p0, void *p1, void *p2, uint64 u0, SiftErrBuf *error), *(SiftJournalIdentity *) p2 = sift_f2_journal_resolve(p0, p1, (AttrNumber) i2, u0 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_bind_lock(int64 i2, void *p0, void *p1, void *p2, void *p3, SiftErrBuf *error), *(SiftJournalIdentity *) p3 = sift_f2_journal_bind_lock(p0, p1, (AttrNumber) i2, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_conn_relation_oid(void *p0, void *p1, uint64 u0, uint64 u1, uint64 u2, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_conn_relation_oid((Oid) u0, p0, p1, (LOCKMODE) u1, u2 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_conn_depend(void *p0, void *p1, SiftErrBuf *error), sift_conn_depend(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_col_row_key_unique(int64 i2, void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_col_row_key_unique(p0, (AttrNumber) i2);)
PG_LEAF(SiftStatus sift_pdl_pg_col_track_on(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_col_track_on(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_options_row_key(void *p0, const char **out, SiftErrBuf *error), *out = sift_col_options_row_key(p0);)
uint64 sift_pdl_pg_index_ready(void *p0) { return sift_index_ready(p0); }
PG_LEAF(SiftStatus sift_pdl_pg_meta_resolve_major(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_meta_resolve_major(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_def_top_key(void *p0, uint64 *out_u0, SiftErrBuf *error), const char *k = NULL;
		int kl = 0;
		(*out_u0) = sift_f2_def_top_key(p0, &k, &kl);)
PG_LEAF(SiftStatus sift_pdl_pg_ident_take(void *p0, void *p2, void **out_p0, void **out_p1, SiftErrBuf *error),
		*out_p0 = p0;
		const char *p = (*out_p0);
		(*out_p1) = (void *) sift_ident_take(&p, p2);
		(*out_p0) = (void *) p;)
PG_LEAF(SiftStatus sift_pdl_pg_col_schema(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (uintptr_t) sift_col_rel(p0)->schema;)
PG_LEAF(SiftStatus sift_pdl_pg_col_options(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (uintptr_t) sift_col_options(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_depend_scan_begin(void *p0, uint64 u0, uint64 u1, SiftErrBuf *error), sift_depend_scan_begin(p0, RelationRelationId, (Oid) u0, u1 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_depend_scan_next(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_depend_scan_next(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_depend_scan_end(void *p0, SiftErrBuf *error), sift_depend_scan_end(p0);)
PG_LEAF(
	SiftStatus sift_pdl_pg_dependencies(void *p0, void *p1, SiftErrBuf *error), Relation idx = p0,
	cat = table_open(DependRelationId, RowExclusiveLock);
	ScanKeyData keys[2];
	SysScanDesc sc;
	HeapTuple tup;
	ScanKeyInit(&keys[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ,
				ObjectIdGetDatum(RelationRelationId));
	ScanKeyInit(&keys[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ,
				ObjectIdGetDatum(RelationGetRelid(idx)));
	sc = systable_beginscan(cat, DependDependerIndexId, true, NULL, 2, keys);
	while (HeapTupleIsValid(tup = systable_getnext(sc))) {
		Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);
		if (d->refclassid == RelationRelationId && d->deptype == DEPENDENCY_NORMAL && d->objsubid == 0 &&
			d->refobjid != idx->rd_index->indrelid &&
			(d->refobjsubid > 0 || (p1 && sift_rs_pdl_expr_walk_node(99, (Node *) (uintptr_t) d->refobjid, p1))))
			sift_cat_delete(cat, &tup->t_self);
	} systable_endscan(sc);
	table_close(cat, RowExclusiveLock);)
PG_LEAF(
	SiftStatus sift_pdl_pg_object_address_set(int64 i2, void *p0, void *p1, uint64 u0, uint64 u1, uint64 u2, SiftErrBuf *error),
	ObjectAddress from, to;
	ObjectAddressSet(from, RelationRelationId, (Oid) u0); if (u2 == 0) {
		if (i2 > 0)
			ObjectAddressSubSet(to, RelationRelationId, (Oid) u1, (AttrNumber) i2);
		else
			ObjectAddressSet(to, RelationRelationId, (Oid) u1);
		sift_depend(&from, &to, DEPENDENCY_NORMAL);
} else sift_depend_expr(&from, p0, p1, DEPENDENCY_NORMAL);) SiftStatus sift_pdl_pg_find_options(uint64 u0, void **out_p0, void **out_p1, SiftErrBuf *error) { SIFT_LEAF_TRY_ERR(error,
		List *options = untransformRelOptions((Datum) u0);
		SIFT_LINEAR_WALK(walk, list_length(options));
		*out_p0 = *out_p1 = NULL;
		foreach_ptr(DefElem, opt, options) {
			SIFT_WALK_STEP(walk);
			if (strcmp(opt->defname, "list_lookup") == 0)
				*out_p0 = defGetString(opt);
			else if (strcmp(opt->defname, "unnest") == 0)
				*out_p1 = defGetString(opt);
		}
	); }
PG_LEAF(SiftStatus sift_pdl_pg_am_col_amoptions(uint64 u0, void **out_p0, SiftErrBuf *error), const SiftColOptions *old = (const SiftColOptions *) am_col_amoptions((Datum) u0, false);
	(*out_p0) = (void *) (old && old->track_changes ? GET_STRING_RELOPTION(old, track_changes) : "auto");)
PG_LEAF(SiftStatus sift_pdl_pg_get_latest_snapshot(void **out, SiftErrBuf *error), *out = GetLatestSnapshot();)
PG_LEAF(SiftStatus sift_pdl_pg_active_snapshot_set(void **out, SiftErrBuf *error), *out = (ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot());)
#ifdef SIFT_TESTING
#endif
uint64 sift_pdl_pg_isolation_is_serializable(void) { return IsolationIsSerializable(); }
PG_LEAF(SiftStatus sift_pdl_pg_table_beginscan(void *p0, void *p1, void **out, SiftErrBuf *error), *out = sift_table_beginscan(p0, p1, 0, NULL);)
PG_LEAF(SiftStatus sift_pdl_pg_table_scan_getnextslot(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = table_scan_getnextslot(p0, ForwardScanDirection, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_table_endscan(void *p0, SiftErrBuf *error), table_endscan(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_exec_clear_tuple(void *p0, SiftErrBuf *error), ExecClearTuple(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_slot_getattr(int64 i2, void *p0, uint64 *out_u0, uint64 *out_u1, SiftErrBuf *error),
		bool isnull = false;
		(*out_u0) = slot_getattr(p0, (AttrNumber) i2, &isnull);
		(*out_u1) = isnull;)
PG_LEAF(SiftStatus sift_pdl_pg_datum_get_text_pp(uint64 u0, void **out_p0, void **out_p1, uint64 *out_u1,
												 uint64 *out_u2, SiftErrBuf *error),
		text *t = DatumGetTextPP((Datum) u0);
		(*out_p0) = t;
		(*out_p1) = VARDATA_ANY(t);
		(*out_u1) = VARSIZE_ANY_EXHDR(t);
		(*out_u2) = (Pointer) t != DatumGetPointer((Datum) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_construct_array(int64 i2, int64 i3, void *p0, uint64 u0, uint64 u1, uint64 u2, void **out, SiftErrBuf *error), *out = construct_array(p0, (int) i2, (Oid) u0, (int) i3, u1 != 0, (char) u2);)
PG_LEAF(SiftStatus sift_pdl_pg_ixscan_next(void *p0, uint64 *out_u0, uint64 *out_u1, uint64 *out_u2, uint64 *out_u3,
										   uint64 *out_u4, SiftErrBuf *error),
		Datum v0 = 0, v1 = 0;
		bool n0 = false, n1 = false;
		(*out_u0) = sift_ixscan_next(p0, &v0, &n0, &v1, &n1);
		(*out_u1) = v0;
		(*out_u2) = n0;
		(*out_u3) = v1;
		(*out_u4) = n1;)
PG_LEAF(SiftStatus sift_pdl_pg_index_beginscan(int64 i2, void *p0, void *p1, void *p2, void **out_p3, SiftErrBuf *error), (*out_p3) = sift_index_beginscan(p0, p1, p2, (int) i2);)
PG_LEAF(SiftStatus sift_pdl_pg_index_getnext_slot(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = index_getnext_slot(p0, ForwardScanDirection, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_scan_key_entry_initialize(int64 i2, int64 i3, void *p0, uint64 u0, uint64 u1,
														 uint64 u2, uint64 u3, SiftErrBuf *error),
		ScanKeyEntryInitialize(p0, (int) i2, (AttrNumber) i3, BTEqualStrategyNumber, (Oid) u0, (Oid) u1,
							   (RegProcedure) u2, (Datum) u3);)
PG_LEAF(SiftStatus sift_pdl_pg_hash_create(int64 i2, void *p0, void *p1, uint64 u0, uint64 u1, void **out_p2, SiftErrBuf *error), HASHCTL		ctl = {.keysize = (Size) u0, .entrysize = (Size) u1, .hcxt = p1};
	(*out_p2) = hash_create(p0, (long) i2, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);)
PG_LEAF(SiftStatus sift_pdl_pg_hash_search(int64 i2, void *p0, void *p1, void **out_p2, uint64 *out_u0,
										   SiftErrBuf *error),
		bool found = false;
		(*out_p2) = hash_search(p0, p1, (HASHACTION) i2, &found);
		(*out_u0) = found;)
uint64 sift_pdl_pg_hash_get_num_entries(void *p0) { return hash_get_num_entries(p0); }
PG_LEAF(SiftStatus sift_pdl_pg_get_per_tuple_expr_context(void *p0, void *p1, void *p2, uint64 *out_u0,
														  SiftErrBuf *error),
		ExprContext *ec = GetPerTupleExprContext((EState *) p0);
		ResetExprContext(ec);
		ec->ecxt_scantuple = p1;
		(*out_u0) = ExecQual(p2, ec);)
PG_LEAF(SiftStatus sift_pdl_pg_exec_reset_tuple_table(void *p0, SiftErrBuf *error),
		ExecResetTupleTable(((EState *) p0)->es_tupleTable, false);
		FreeExecutorState(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_relation_get_index_attr_bitmap(void *p0, const void **out, SiftErrBuf *error), *out = RelationGetIndexAttrBitmap(p0, INDEX_ATTR_BITMAP_PRIMARY_KEY);)
PG_LEAF(
	SiftStatus sift_pdl_pg_eval_qual(void *p0, void *p1, uint64 u0, SiftErrBuf *error), Oid uid;
	int sec, nest;
	bool pushed = !ActiveSnapshotSet();
	GetUserIdAndSecContext(&uid, &sec);
	SetUserIdAndSecContext((Oid) u0, sec | SECURITY_LOCAL_USERID_CHANGE | SECURITY_RESTRICTED_OPERATION);
	nest = NewGUCNestLevel();
	RestrictSearchPath();
	if (pushed)
		PushActiveSnapshot(p0);
	PG_TRY();
	{
		sift_rs_pdl_owner_cb(p1);
	} PG_FINALLY(); {
		if (pushed)
			PopActiveSnapshot();
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
	} PG_END_TRY();)
PG_LEAF(SiftStatus sift_pdl_pg_mem_generation_create(void *p0, void *p1, void **out, SiftErrBuf *error), *out = sift_mem_generation_create(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_commit_memory(void *p0, uint64 u0, SiftErrBuf *error),
		SiftMemGrant *g = palloc0(sizeof(*g));
		sift_mem_commit(g, p0, u0);)
PG_LEAF(
	SiftStatus sift_pdl_pg_parse_select(void *p0, void **out_p1, SiftErrBuf *error),
	List *raw = pdl_raw_parse(psprintf("SELECT %s", (const char *) p0));
	(*out_p1) = NULL; if (list_length(raw) == 1 && IsA(linitial_node(RawStmt, raw)->stmt, SelectStmt)) {
		SelectStmt *sel = castNode(SelectStmt, linitial_node(RawStmt, raw)->stmt);
		if (sel->targetList != NIL && sel->op == SETOP_NONE && sel->fromClause == NIL && !sel->whereClause &&
			!sel->limitCount && !sel->limitOffset && sel->groupClause == NIL && !sel->havingClause &&
			sel->sortClause == NIL && !sel->intoClause && !sel->withClause && sel->lockingClause == NIL &&
			sel->distinctClause == NIL && sel->windowClause == NIL)
			(*out_p1) = sel->targetList;
	})
PG_LEAF(SiftStatus sift_pdl_pg_agg_date_trunc_source(void *p0, int64 *out_i1, void **out_p1, SiftErrBuf *error),
		int64 stride = 0;
		(*out_p1) = (void *) sift_agg_date_trunc_source(p0, &stride);
		(*out_i1) = stride;)
PG_LEAF(
	SiftStatus sift_pdl_pg_const_literal(void *p0, void *p1, SiftErrBuf *error), const Const *c = p0;
	SiftCondLiteral lit = {0}; if (!c->constisnull) {
		if (c->consttype == BOOLOID)
			lit = (SiftCondLiteral){.kind = SIFT_LIT_BOOL, .i = DatumGetBool(c->constvalue)};
		else if (c->consttype == INT2OID || c->consttype == INT4OID || c->consttype == INT8OID)
			lit = (SiftCondLiteral){.kind = SIFT_LIT_INT,
									.i = c->consttype == INT8OID   ? DatumGetInt64(c->constvalue)
										 : c->consttype == INT4OID ? DatumGetInt32(c->constvalue)
																   : DatumGetInt16(c->constvalue)};
		else if (c->consttype == DATEOID || c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID)
			lit = (SiftCondLiteral){.kind = SIFT_LIT_TEMPORAL,
									.i = c->consttype == DATEOID ? DatumGetInt32(c->constvalue)
																 : DatumGetInt64(c->constvalue)};
		else if (c->consttype == FLOAT4OID || c->consttype == FLOAT8OID)
			lit = (SiftCondLiteral){.kind = SIFT_LIT_FLOAT,
									.f = c->consttype == FLOAT4OID ? sift_f4_datum_wide(c->constvalue)
																   : DatumGetFloat8(c->constvalue)};
		else if (c->consttype == TEXTOID || c->consttype == VARCHAROID || c->consttype == BPCHAROID) {
			const text *txt = DatumGetTextPP(c->constvalue);
			lit = (SiftCondLiteral){.kind = SIFT_LIT_TEXT, .s = VARDATA_ANY(txt), .len = VARSIZE_ANY_EXHDR(txt)};
		}
	} * (SiftCondLiteral *) p1 = lit;)
PG_LEAF(
	SiftStatus sift_pdl_pg_cdi_gran_remaps(void *p0, void *p1, uint64 u0, uint64 *out_u1, SiftErrBuf *error),
	const SiftF2GranOffer *o = p0;
	uint16 *buf = p1, cap = (uint16) u0; {
		const SiftColDeltaGranMap *gm = o->vis == SIFT_GVIS_HEAP ? o->patch : NULL;
		uint16 n = 0;
		if (o->px && (o->pend_hit || sift_cdi_gran_remaps(gm))) {
			uint64 *tids = sift_cdi_read_tids(o->rel, o->part, o->gd - o->g, o->g, gm);
			for (uint16 r = 0; r < o->gd->nrows && n <= cap; r++)
				if (sift_pdel_idx_has(o->px, tids[r])) {
					if (n < cap)
						buf[n] = r;
					n++;
				}
			pfree(tids);
		}
		(*out_u1) = n;
	})
PG_LEAF(
	SiftStatus sift_pdl_pg_vis_inserted(void *p0, void *p1, uint64 u0, int64 *out_i2, SiftErrBuf *error),
	const SiftF2GranOffer *o = p0;
	uint16 *buf = p1, cap = (uint16) u0; {
		int n = 0;
		if ((o->gd->flags & SIFT_GDESC_ALL_FROZEN) != 0)
			n = 0;
		else if ((o->gd->flags & SIFT_GDESC_SINGLE_XACT) != 0)
			n = sift_vis_inserted(XidFromFullTransactionId(o->gd->min_xid), o->gd->single_cmin, o->snap) ? 0 : -1;
		else {
			SiftRowVer *vers = sift_part_read_vers(o->rel, o->part, o->gd - o->g, o->g);
			if (vers) {
				SiftXidCache xc;
				sift_xid_cache_init(&xc, o->snap);
				for (uint16 r = 0; r < o->gd->nrows; r++)
					if (!sift_vis_inserted_cached(&xc, vers[r].xmin, vers[r].cmin)) {
						if (n >= cap) {
							n = -1;
							break;
						}
						buf[n++] = r;
					}
				pfree(vers);
			}
		}
		(*out_i2) = n;
	})
PG_LEAF(SiftStatus sift_pdl_pg_tbl_f2_vis_begin(void *p0, void *p1, void *p2, void *p3, uint64 u0, uint64 u1,
												uint64 u2, uint64 u3, void **out_p4, SiftErrBuf *error),
		SiftTblVis vis;
		SiftColDeltaPrune pr = {.part_gen = u0, .attnum_bloom = u1};
		sift_tbl_f2_vis_begin(&vis, p0, p3);
		(*out_p4) = sift_col_delta_load_map_pruned(p0, p1, p2, &pr, (uint32) u2, &vis, u3, NULL);)
PG_LEAF(
	SiftStatus sift_pdl_pg_col_delta_read_captured_chain(void *p0, void *p1, void *p2, void *p3, void *p4, void *p5, void *p6, uint64 u0, uint64 u1, uint64 u2, uint64 u3, uint64 u4, void **out_p7, SiftErrBuf *error),
	SiftColDeltaPrune pr = {.part_gen = u0, .attnum_bloom = u1};
	SiftColDeltaChain chain;
	SiftXidCache xc;
	SiftColDeltaOps ops;
	SiftColDeltaPartMap *map = NULL;
	const char *why = NULL;
	SiftPreaggCdDigest app = *(const SiftPreaggCdDigest *) p6;
	if (sift_col_delta_read_captured_chain(p0, p1, p2, u2, &pr, &chain)) {
		sift_xid_cache_init(&xc, p3);
		sift_col_delta_ops_make(&ops, &xc, pdl_prior_cd_visible);
		map = sift_col_delta_build_gran_map_at_cut(&chain, u0, (uint32) u3, (uint32) u4, app.delta_cut, &ops, &why);
		if (why || !map || !sift_preagg_cd_equal( sift_preagg_cd_granule_digest(sift_col_delta_gran_map(map, (uint32) u4), u1, p4, p5), app)) {
			sift_col_delta_part_map_free(map);
			map = NULL;
		}
	}(*out_p7) = map;)
PG_LEAF(SiftStatus sift_pdl_pg_decode_dv(void *p0, void *p1, uint64 u0, uint64 u1, uint64 u2, void **out_p3,
										 void **out_p4, SiftErrBuf *error),
		SiftDvHorizon hz;
		const char *why = NULL;
		sift_dvd_horizon_open(&hz);
		(*out_p4) = sift_dvd_deserialize_packed(p0, u0, u1, (uint32) u2, p1, &hz.ops, &why);
		(*out_p3) = (void *) why;)
PG_LEAF(SiftStatus sift_pdl_pg_serialize_dv(void *p0, void **out_p1, uint64 *out_u0, SiftErrBuf *error),
		SiftDvHorizon hz;
		uint32 len = 0;
		sift_dvd_horizon_open(&hz);
		(*out_p1) = sift_dvd_serialize(p0, &hz.ops, &len);
		(*out_u0) = len;)
PG_LEAF(SiftStatus sift_pdl_pg_serialize_dv_chain(void *p0, void *p1, void **out_p2, uint64 *out_u0,
												  SiftErrBuf *error),
		SiftDvHorizon hz;
		uint64 len = 0;
		sift_dvd_horizon_open(&hz);
		(*out_p2) = sift_dvd_serialize_packed(p0, p1, &hz.ops, &len);
		(*out_u0) = len;)
PG_LEAF(SiftStatus sift_pdl_pg_read_dv(void *p0, void *p1, uint64 u0, uint64 u1, uint64 u2, void **out_p2,
									   SiftErrBuf *error),
		SiftDvHorizon hz;
		const char *why = NULL;
		sift_dvd_horizon_open(&hz);
		(*out_p2) = (void *) sift_dvd_deserialize(p0, (uint32) u0, u1, u2, p1, &hz.ops, &why);)
PG_LEAF(SiftStatus sift_pdl_pg_pgstat_count_index_scan(void *p0, SiftErrBuf *error), pgstat_count_index_scan((Relation) p0);)
uint64 sift_pdl_pg_f24_cost_synopsis_write_allowed(void) { return sift_f24_cost_synopsis_write_allowed(); }
uint64 sift_pdl_pg_f25_write_allowed(void) { return sift_f25_write_allowed(); }
uint64 sift_pdl_pg_f2_granule_rows(void) { return sift_f2_granule_rows(); }
uint64 sift_pdl_pg_preagg_decl_disabled(const char *p0) { return sift_preagg_decl_disabled(p0); }
uint64 sift_pdl_node_tag(const void *p0) {
	const Node *n = p0;
	if (!n)
		return 0;
	return IsA(n, Var)																	 ? 1
		   : IsA(n, Const)																 ? 2
		   : IsA(n, Param)																 ? 3
		   : IsA(n, SubLink)															 ? 4
		   : IsA(n, RelabelType)														 ? 5
		   : IsA(n, NullTest)															 ? 6
		   : IsA(n, BooleanTest)														 ? 7
		   : IsA(n, BoolExpr)															 ? 8
		   : IsA(n, CoalesceExpr)														 ? 9
		   : (IsA(n, CaseExpr) || IsA(n, CaseWhen) || IsA(n, ArrayExpr) || IsA(n, List)) ? 10
		   : IsA(n, FuncExpr)															 ? 11
		   : (IsA(n, OpExpr) || IsA(n, DistinctExpr) || IsA(n, NullIfExpr))				 ? 12
		   : IsA(n, ScalarArrayOpExpr)													 ? 13
		   : IsA(n, ColumnRef)															 ? 14
		   : IsA(n, FuncCall)															 ? 15
		   : IsA(n, A_Const)															 ? 16
		   : IsA(n, A_Expr)																 ? 17
		   : IsA(n, ResTarget)															 ? 18
		   : IsA(n, String)																 ? 19
																						 : 99;
}
uint64 sift_pdl_var(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	memcpy(o,
		   (uint64[4]){((const Var *) n)->varno, ((const Var *) n)->varlevelsup,
					   (uint64) (int64) ((const Var *) n)->varattno, ((const Var *) n)->vartype},
		   32);
	return 1;
}
uint64 sift_pdl_constant(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	memcpy(o,
		   (uint64[5]){((const Const *) n)->consttype, ((const Const *) n)->constisnull,
					   ((const Const *) n)->constvalue, (uint64) (int64) ((const Const *) n)->constlen,
					   ((const Const *) n)->constbyval},
		   40);
	return 1;
}
void * sift_pdl_relabel(const void *p0) {
	const Node *n = p0;
	if (!n)
		return 0;
	return ((const RelabelType *) n)->arg;
}
uint64 sift_pdl_null_test(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	memcpy(o,
		   (uint64[3]){(uintptr_t) ((const NullTest *) n)->arg, ((const NullTest *) n)->argisrow,
					   ((const NullTest *) n)->nulltesttype == IS_NULL ? 0 : 1},
		   24);
	return 1;
}
uint64 sift_pdl_bool_test(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	memcpy(o,
		   (uint64[2]){(uintptr_t) ((const BooleanTest *) n)->arg,
					   ((const BooleanTest *) n)->booltesttype == IS_TRUE	 ? 1
					   : ((const BooleanTest *) n)->booltesttype == IS_FALSE ? 2
																			 : 0},
		   16);
	return 1;
}
uint64 sift_pdl_bool_expr(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	memcpy(o, (uint64[2]){((const BoolExpr *) n)->boolop == AND_EXPR, (uintptr_t) ((const BoolExpr *) n)->args},
		   16);
	return 1;
}
uint64 sift_pdl_coalesce(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	memcpy(o,
		   (uint64[3]){(uintptr_t) ((const CoalesceExpr *) n)->args, ((const CoalesceExpr *) n)->coalescetype,
					   ((const CoalesceExpr *) n)->coalescecollid},
		   24);
	return 1;
}
uint64 sift_pdl_function(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	memcpy(o, (uint64[2]){((const FuncExpr *) n)->funcid, (uintptr_t) ((const FuncExpr *) n)->args}, 16);
	return 1;
}
uint64 sift_pdl_operator(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	memcpy(o,
		   (uint64[4]){((const OpExpr *) n)->opno, ((const OpExpr *) n)->opfuncid,
					   ((const OpExpr *) n)->inputcollid, (uintptr_t) ((const OpExpr *) n)->args},
		   32);
	return 1;
}
uint64 sift_pdl_scalar_array_expr(const void *p0, const void *p1) {
	const ScalarArrayOpExpr *op = p0;
	uint64 *out = (uint64 *) p1;
	if (!op)
		return 0;
	out[0] = op->opfuncid;
	out[1] = (uintptr_t) op->args;
	return 1;
}
const void * sift_pdl_column_fields(const void *p0) {
	const Node *n = p0;
	if (!n)
		return 0;
	return ((const ColumnRef *) n)->fields;
}
uint64 sift_pdl_func_call(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	const FuncCall *f = (const FuncCall *) n;
	memcpy(o,
		   (uint64[4]){(uintptr_t) f->funcname, (uintptr_t) f->args, (uintptr_t) f->agg_filter,
					   (f->over != NULL ? 1U : 0U) | (f->agg_order != NIL ? 2U : 0U) |
						   (f->func_variadic ? 4U : 0U) | (f->agg_within_group ? 8U : 0U) |
						   (f->agg_star ? 16U : 0U) | (f->agg_distinct ? 32U : 0U)},
		   32);
	return 1;
}
uint64 sift_pdl_literal(const void *p0, const void *p1) {
	const Node *n = p0;
	if (!n)
		return 0;
	const A_Const *c = (const A_Const *) n;
	SiftCondLiteral *lit = (SiftCondLiteral *) p1;
	memset(lit, 0, sizeof(*lit));
	if (!c->isnull) {
		union ValUnion v = c->val;
		if (IsA(&v, Integer))
			*lit = (SiftCondLiteral){.kind = SIFT_LIT_INT, .i = intVal(&v)};
		else if (IsA(&v, Boolean))
			*lit = (SiftCondLiteral){.kind = SIFT_LIT_BOOL, .i = boolVal(&v)};
		else if (IsA(&v, Float))
			*lit = (SiftCondLiteral){
				.kind = SIFT_LIT_NUMERAL, .f = floatVal(&v), .s = v.fval.fval, .len = strlen(v.fval.fval)};
		else if (IsA(&v, String))
			*lit = (SiftCondLiteral){.kind = SIFT_LIT_TEXT, .s = strVal(&v), .len = strlen(strVal(&v))};
	}
	return 1;
}
uint64 sift_pdl_raw_expr(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	memcpy(o,
		   (uint64[4]){((const A_Expr *) n)->kind == AEXPR_OP, (uintptr_t) ((const A_Expr *) n)->name,
					   (uintptr_t) ((const A_Expr *) n)->lexpr, (uintptr_t) ((const A_Expr *) n)->rexpr},
		   32);
	return 1;
}
uint64 sift_pdl_target(const void *p0, const void *p1) {
	const Node *n = p0;
	uint64 *o = (uint64 *) p1;
	if (!n)
		return 0;
	memcpy(o, (uint64[2]){(uintptr_t)((const ResTarget *)n)->name, (uintptr_t)((const ResTarget *)n)->val}, 16);
	return 1;
}
SiftStatus f2e_pack_begin(Relation rel, SiftUncommittedGuard **guard, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		*guard = palloc(sizeof(**guard));
		sift_uncommitted_guard_init(*guard, rel);
	              sift_phase_visit(sift_resource_id(col_pack_publish, swap_to_slots_visits, count));
	);
}
SiftStatus f2e_pack_track(SiftUncommittedGuard *guard, BlockNumber block, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		sift_phase_visit(sift_resource_id(col_pack_publish, write_bins_visits, count));
	              sift_uncommitted_guard_track_blocks(guard, &block, 1);
	);
}
void f2e_pack_end(SiftUncommittedGuard *guard, bool committed) {
	if (committed)
		sift_uncommitted_guard_disarm(guard);
	else
		sift_uncommitted_guard_abort_quiet(guard);
	pfree(guard);
}
SiftStatus f2e_pack_publish(Relation rel, uint64 updated, uint64 retired, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		sift_derived_request_for_base(rel);
		SIFT_COMPACT_NOTE_PACK(updated, retired);
	);
}
SiftStatus sift_f2s3_pack_stage_pace_try(int first, int nbins, bool after_bins, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		if (after_bins)
		sift_f2_pace_pay();
		else
		sift_maint_stage(SIFT_PHASE_PACK_TAILS, first, nbins);
	);
}
void sift_f2s3_pack_visit(int tag) {
	sift_phase_visit(tag == 0 ? sift_resource_id(col_pack_publish, pack_batch_visits, count)
	                          : sift_resource_id(col_pack_publish, pack_bins_visits, count));
}
static SiftCatMemo pdl_derived_deps_ring = SIFT_CATMEMO_SYSCACHES(RELOID, INDEXRELID);
static MemoryContextCallback pdl_demand_cleanup;
static bool pdl_demand_subxact_reg = false;
extern IndexBulkDeleteResult *sift_rs_pdl_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
extern IndexBulkDeleteResult *sift_rs_pdl_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);
extern IndexBuildResult *sift_rs_pdl_ambuild(Relation heap, Relation index, IndexInfo *info);
extern void sift_rs_pdl_ambuildempty(Relation index);
#define sift_rs_pdl_validate_base ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[106])
extern void sift_rs_pdl_validate_list_lookup(const char *value);
#define sift_rs_pdl_derived_build_worker ((void (*)(dsm_segment * seg, shm_toc * toc)) sift_vtbl_f2_scope_host_pg[100])
extern void sift_rs_pdl_preagg_span_worker(dsm_segment *seg, shm_toc *toc);
#define sift_rs_pdl_owed_refresh ((void (*)(Oid indexoid)) sift_vtbl_f2_scope_host_pg[104])
#define sift_rs_pdl_demand_reset ((void (*)(void)) sift_vtbl_f2_scope_host_pg[99])
#define sift_rs_pdl_demand_end_sub ((void (*)(bool is_abort, SubTransactionId my_sub, SubTransactionId parent_sub)) sift_vtbl_f2_scope_host_pg[98])
static bool pdl_aminsert(Relation i pg_attribute_unused(), Datum *v pg_attribute_unused(),
                         bool *n pg_attribute_unused(), ItemPointer t pg_attribute_unused(),
                         Relation h pg_attribute_unused(), IndexUniqueCheck c pg_attribute_unused(),
                         bool u pg_attribute_unused(), IndexInfo *ii pg_attribute_unused()) {
	return false;
}
static IndexBulkDeleteResult *pdl_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats,
                                               IndexBulkDeleteCallback cb pg_attribute_unused(),
                                               void *st pg_attribute_unused()) {
	return sift_rs_pdl_ambulkdelete(info, stats);
}
static IndexBulkDeleteResult *pdl_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats) {
	return sift_rs_pdl_amvacuumcleanup(info, stats);
}
static IndexBuildResult *pdl_ambuild(Relation heap, Relation index, IndexInfo *info) {
	return sift_rs_pdl_ambuild(heap, index, info);
}
static void pdl_ambuildempty(Relation index) {
	sift_rs_pdl_ambuildempty(index);
}
static bool pdl_amvalidate(Oid opclassoid pg_attribute_unused()) {
	return true;
}
static void pdl_costestimate(PlannerInfo *r pg_attribute_unused(), IndexPath *p pg_attribute_unused(),
                             double lc pg_attribute_unused(), Cost *sc, Cost *tc, Selectivity *sel, double *corr,
                             double *pages) {
	*sc = *tc = 1.0e10;
	*sel = 1.0;
	*corr = 0.0;
	*pages = 1.0;
}
static IndexScanDesc pdl_ambeginscan(Relation i pg_attribute_unused(), int nk pg_attribute_unused(),
                                     int no pg_attribute_unused()) {
	ereport(ERROR,
	        (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("derived indexes are scanned by Sift custom plan nodes"),
	         errhint("Query the base table directly so the Sift planner can select this index.")));
	pg_unreachable();
}
static void pdl_amrescan(IndexScanDesc s pg_attribute_unused(), ScanKey k pg_attribute_unused(),
                         int nk pg_attribute_unused(), ScanKey o pg_attribute_unused(),
                         int no pg_attribute_unused()) {
}
static void pdl_amendscan(IndexScanDesc s pg_attribute_unused()) {
}
IndexAmRoutine *sift_derived_routine(const SiftDerivedOps *ops) {
	IndexAmRoutine *am = makeNode(IndexAmRoutine);
	am->amcanorder = ops->ordered;
	am->amcanmulticol = am->amusemaintenanceworkmem = true;
	am->amcaninclude = ops->include;
	am->amsummarizing = !ops->include;
	am->amcanbuildparallel = ops->parallel;
	am->ambuild = pdl_ambuild;
	am->ambuildempty = pdl_ambuildempty;
	am->ambuildphasename = sift_f2_ambuildphasename;
	am->aminsert = pdl_aminsert;
	am->ambulkdelete = pdl_ambulkdelete;
	am->amvacuumcleanup = pdl_amvacuumcleanup;
	am->amcostestimate = pdl_costestimate;
	am->amoptions = ops->options;
	am->amvalidate = pdl_amvalidate;
	am->ambeginscan = pdl_ambeginscan;
	am->amrescan = pdl_amrescan;
	am->amendscan = pdl_amendscan;
	return am;
}
static const relopt_parse_elt pdl_preagg_relopt_tab[] = {
    SIFT_DERIVED_RELOPTS(SiftPreaggIndexOptions, common),
    {"measures", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, measures)},
    {"sketches", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, sketches)},
    {"unnest", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, unnest)},
    {"dims", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, dims)},
    {"list_lookup", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, list_lookup)},
    {"element_enum", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, element_enum)},
    {"grouping_sets", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, grouping_sets)},
    {"granularity", RELOPT_TYPE_ENUM, offsetof(SiftPreaggIndexOptions, granularity)}};
bytea *pdl_preagg_reloptions(Datum opts, bool validate) {
	static relopt_kind kind;
	static relopt_enum_elt_def gran[] = {
	    {"part", SIFT_PREAGG_PART}, {"granule", SIFT_PREAGG_GRANULE}, {"global", SIFT_PREAGG_GLOBAL}, {NULL, 0}};
	if (kind == 0) {
		kind = sift_derived_register_options();
		add_string_reloption(kind, "measures", "Aggregate measures", NULL, sift_preagg_validate_measures,
		                     ShareUpdateExclusiveLock);
		add_string_reloption(kind, "sketches", "Aggregate sketches", NULL, sift_preagg_validate_sketches,
		                     ShareUpdateExclusiveLock);
		add_string_reloption(kind, "unnest", "Shredded path to aggregate", NULL, sift_preagg_validate_unnest,
		                     ShareUpdateExclusiveLock);
		add_string_reloption(kind, "dims", "Additional dimensions", NULL, sift_preagg_validate_dims,
		                     ShareUpdateExclusiveLock);
		add_string_reloption(kind, "list_lookup", "List dimension lookup", NULL, sift_rs_pdl_validate_list_lookup,
		                     ShareUpdateExclusiveLock);
		add_string_reloption(kind, "element_enum", "Text element for filtered counts", NULL, NULL,
		                     ShareUpdateExclusiveLock);
		add_string_reloption(kind, "grouping_sets", "Grouping sets for multi-cube rollups", NULL,
		                     sift_preagg_validate_grouping_sets, ShareUpdateExclusiveLock);
		add_enum_reloption(kind, "granularity", "Rollup granularity", gran, SIFT_PREAGG_PART, NULL,
		                   ShareUpdateExclusiveLock);
	}
	return sift_derived_parse_options(opts, validate, kind, sizeof(SiftPreaggIndexOptions), pdl_preagg_relopt_tab,
	                                  lengthof(pdl_preagg_relopt_tab));
}
#ifdef SIFT_TESTING
const void *sift_preagg_test_reloptions(const relopt_parse_elt **tab, int *n) {
	*tab = pdl_preagg_relopt_tab;
	*n = lengthof(pdl_preagg_relopt_tab);
	return pdl_preagg_reloptions((Datum)0, false);
}
#endif
PG_FUNCTION_INFO_V1(sift_preagg_handler);
PGDLLEXPORT Datum sift_preagg_handler(PG_FUNCTION_ARGS) {
	PG_RETURN_POINTER(sift_derived_routine(&sift_preagg_derived_ops));
}
PGDLLEXPORT void sift_derived_build_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_preagg_span_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_derived_build_worker(dsm_segment *seg, shm_toc *toc) {
	sift_rs_pdl_derived_build_worker(seg, toc);
}
PGDLLEXPORT void sift_preagg_span_worker(dsm_segment *seg, shm_toc *toc) {
	sift_rs_pdl_preagg_span_worker(seg, toc);
}
static void pdl_owed_refresh_cb(Relation index, const void *arg pg_attribute_unused(),
                                int lvl pg_attribute_unused()) {
	sift_rs_pdl_owed_refresh(RelationGetRelid(index));
}
static void pdl_reset_demand_cb(void *arg pg_attribute_unused()) {
	sift_rs_pdl_demand_reset();
}
static void pdl_end_demand_sub_cb(SubXactEvent ev, SubTransactionId my_sub, SubTransactionId par_sub,
                                  void *arg pg_attribute_unused()) {
	sift_phase_visit(sift_resource_id(col_derived_demand, aborted_rows_visits, count));
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_rs_pdl_demand_end_sub(ev == SUBXACT_EVENT_ABORT_SUB, my_sub, par_sub);
}
PG_LEAF(SiftStatus sift_pdl_pg_add_reloption_kind(uint64 *out_u0, SiftErrBuf *error),
        static relopt_enum_elt_def pop[] = {{"sync", 0}, {"async", 1}, {NULL, 0}};
        static relopt_enum_elt_def ref[] = {{"async", SIFT_DERIVED_ASYNC},
                                            {"vacuum", SIFT_DERIVED_VACUUM},
                                            {"manual", SIFT_DERIVED_MANUAL},
                                            {NULL, 0}};
        relopt_kind k = add_reloption_kind();
		sift_maint_register_options(k);
        add_int_reloption(k, "refresh_delay", "Refresh delay in ms", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
        add_int_reloption(k, "refresh_threshold", "Minimum dirty rows", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
        add_real_reloption(k, "refresh_scale_factor", "Live row fraction", -1, -1, 1, ShareUpdateExclusiveLock);
        add_string_reloption(k, "base", "Covering columnar base index", "auto", sift_rs_pdl_validate_base,
                             ShareUpdateExclusiveLock);
        add_enum_reloption(k, "populate", "Initial population policy", pop, 0, NULL, ShareUpdateExclusiveLock);
        add_enum_reloption(k, "refresh", "Refresh policy", ref, SIFT_DERIVED_ASYNC, NULL, ShareUpdateExclusiveLock);
        (*out_u0) = (uint64)k;)
PG_LEAF(SiftStatus sift_pdl_pg_ereport(int64 i1, void *p0, void *p1, void *p2, uint64 u0, SiftErrBuf *error),
        ereport((int)i1, (errcode((int)u0), errmsg("%s", (const char *)p0),
                          p1 ? errdetail("%s", (const char *)p1) : 0, p2 ? errhint("%s", (const char *)p2) : 0));)
PG_LEAF(SiftStatus sift_pdl_pg_corrupt(void *p0, void *p1, SiftErrBuf *error),
        SIFT_CORRUPT((Relation)p0, "%s", (const char *)p1);)
PG_LEAF(SiftStatus sift_pdl_pg_seg_corrupt(void *p0, void *p1, uint64 u0, SiftErrBuf *error),
        SIFT_SEG_CORRUPT((Relation)p0, u0, "%s", (const char *)p1);)
PG_LEAF(SiftStatus sift_pdl_pg_table_open(uint64 u0, uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error),
        Oid oid = u2 ? sift_rel_must_exist((Oid)u0) : (Oid)u0;
        LOCKMODE lk = (LOCKMODE)u1;
		(*out_p0) = (void *)table_open(oid, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_index_open(uint64 u0, uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error),
        Oid oid = u2 ? sift_rel_must_exist((Oid)u0) : (Oid)u0;
        LOCKMODE lk = (LOCKMODE)u1;
		(*out_p0) = (void *)index_open(oid, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_relation_open(uint64 u0, uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error),
        Oid oid = u2 ? sift_rel_must_exist((Oid)u0) : (Oid)u0;
        LOCKMODE lk = (LOCKMODE)u1;
		(*out_p0) = (void *)relation_open(oid, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_relid_relam(uint64 u0, uint64 *out_u0, SiftErrBuf *error),
        (*out_u0) = sift_relid_relam((Oid)u0);)
PG_LEAF(SiftStatus sift_pdl_pg_rel_name(uint64 u0, void **out, SiftErrBuf *error), *out = sift_rel_name((Oid)u0);)
PG_LEAF(SiftStatus sift_pdl_pg_namespace_name(uint64 u0, void **out, SiftErrBuf *error),
        *out = sift_namespace_name((Oid)u0);)
PG_LEAF(SiftStatus sift_pdl_pg_range_var_get_relid(void *p0, uint64 u1, uint64 u2, uint64 *out_u0, SiftErrBuf *error),
        (*out_u0) = RangeVarGetRelid(p0, (LOCKMODE)u1, u2 != 0);)
PG_LEAF(
    SiftStatus sift_pdl_pg_find_base(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error), Relation heap = p0,
    deps = table_open(DependRelationId, AccessShareLock);
    Oid indexoid = (Oid)u0, col_am = sift_catalog()->col_am, base = InvalidOid;
    List *hidx = RelationGetIndexList(heap);
		ScanKeyData key[2];
		SysScanDesc sc;
		HeapTuple tup;
    ScanKeyInit(&key[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ,
	            ObjectIdGetDatum(RelationRelationId));
    ScanKeyInit(&key[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(indexoid));
    sc = systable_beginscan(deps, DependDependerIndexId, true, NULL, 2, key);
    while (HeapTupleIsValid(tup = systable_getnext(sc))) {
	    const Form_pg_depend d = (Form_pg_depend)GETSTRUCT(tup);
	    if (d->deptype == DEPENDENCY_NORMAL && d->objsubid == 0 && d->refclassid == RelationRelationId &&
		    d->refobjsubid == 0 && d->refobjid != indexoid && list_member_oid(hidx, d->refobjid) &&
		    sift_relid_relam(d->refobjid) == col_am) {
		    base = d->refobjid;
		    break;
	    }
    } systable_endscan(sc);
    table_close(deps, AccessShareLock);
		list_free(hidx);
		(*out_u0) = base;)
PG_LEAF(SiftStatus sift_pdl_pg_base_dependencies(uint64 u0, uint64 u1, uint64 u2, SiftErrBuf *error),
        ObjectAddress from, to;
        if (OidIsValid((Oid)u1))
            sift_undepend(RelationRelationId, (Oid)u0, DEPENDENCY_NORMAL, RelationRelationId, (Oid)u1);
        ObjectAddressSet(from, RelationRelationId, (Oid)u0);
		ObjectAddressSet(to, RelationRelationId, (Oid)u2);
        sift_depend(&from, &to, DEPENDENCY_NORMAL);)
PG_LEAF(SiftStatus sift_pdl_pg_update_options(void *p0, void *p1, SiftErrBuf *error), Relation index = p0,
        cat = table_open(RelationRelationId, RowExclusiveLock);
        Oid oid = RelationGetRelid(index);
		HeapTuple old = SearchSysCacheLocked1(RELOID, ObjectIdGetDatum(oid)), tup;
        bool isnull = false, nulls[Natts_pg_class] = {0}, repl[Natts_pg_class] = {0};
        Datum opts, vals[Natts_pg_class] = {0};
		if (!HeapTupleIsValid(old))
		sift_rel_missing(oid);
        opts = SysCacheGetAttr(RELOID, old, Anum_pg_class_reloptions, &isnull);
		opts = isnull ? (Datum)0 : opts;
        foreach_node(AlterTableCmd, cmd, (const List *)p1)
            opts = transformRelOptions(opts, (List *)cmd->def, NULL, NULL, false, cmd->subtype == AT_ResetRelOptions);
        (void)index_reloptions(index->rd_indam->amoptions, opts, true);
		vals[Anum_pg_class_reloptions - 1] = opts;
        nulls[Anum_pg_class_reloptions - 1] = opts == (Datum)0;
		repl[Anum_pg_class_reloptions - 1] = true;
        tup = heap_modify_tuple(old, RelationGetDescr(cat), vals, nulls, repl);
		sift_cat_update(cat, tup);
        UnlockTuple(cat, &old->t_self, InplaceUpdateTupleLock);
		InvokeObjectPostAlterHook(RelationRelationId, oid, 0);
        heap_freetuple(tup);
		ReleaseSysCache(old);
		table_close(cat, RowExclusiveLock);
		CommandCounterIncrement();)
PG_LEAF(SiftStatus sift_pdl_pg_attach_partition(void *p0, SiftErrBuf *error),
        SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "connect for base index attachment");
        SIFT_INVARIANT(SPI_execute(p0, false, 0) == SPI_OK_UTILITY, "attach the partition of the base index");
        SIFT_INVARIANT(SPI_finish() == SPI_OK_FINISH, "finish base index attachment");)
PG_LEAF(SiftStatus sift_pdl_pg_compare_index_info(void *p0, void *p1, void *p2, void *p3, uint64 *out_u0,
                                                  SiftErrBuf *error),
        (*out_u0) = (!((Relation)p0)->rd_rel->relispartition &&
                     CompareIndexInfo(BuildIndexInfo(p0), p2, ((Relation)p0)->rd_indcollation,
                                      ((Relation)p1)->rd_indcollation, ((Relation)p0)->rd_opfamily,
                                      ((Relation)p1)->rd_opfamily, p3));)
PG_LEAF(SiftStatus sift_pdl_pg_make_options(void *p0, void *p1, void *p2, void **out_p0, SiftErrBuf *error),
        AlterTableCmd *cmd = makeNode(AlterTableCmd);
        cmd->subtype = AT_SetRelOptions;
        cmd->def = (Node *)list_make1(makeDefElem(pstrdup(p1), (Node *)makeString(pstrdup(p2)), -1));
        (*out_p0) = lappend(p0, cmd);)
PG_LEAF(SiftStatus sift_pdl_pg_meta_peek_format(void *p0, void *p1, SiftErrBuf *error),
        *(SiftMetaPeek *)p1 = sift_meta_peek_format(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_rel(void *p0, uint64 u1, uint64 u2, uint64 u3, uint64 u4, void **out_p1,
                                       uint64 *out_u0, uint64 *out_u1, SiftErrBuf *error),
        Relation rel = p0;
        (*out_u0) = u2 ? sift_col_rel(rel)->stale : 0;
		(*out_p1) = u3 ? sift_quarantine_reason(rel) : NULL;
        (*out_u1) = u4 ? sift_index_out(rel, (uint32)u1) : 0;)
PG_LEAF(SiftStatus sift_pdl_pg_describe_columns(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error),
        Relation index = p0;
        StringInfoData sp;
		initStringInfo(&sp);
        appendStringInfoString(&sp, nodeToString(RelationGetIndexPredicate(index)));
        appendStringInfoString(&sp, nodeToString(RelationGetIndexExpressions(index)));
        ((const SiftDerivedOps *)p1)->hash_options(index, &sp);
        for (int i = 0; i < IndexRelationGetNumberOfAttributes(index); i++)
            appendStringInfo(&sp, " %d", index->rd_index->indkey.values[i]);
        for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
            appendStringInfo(&sp, " %d %u", index->rd_indoption[i], index->rd_indcollation[i]);
        (*out_u0) = DatumGetUInt32(hash_any((const unsigned char *)sp.data, sp.len));)
PG_LEAF(SiftStatus sift_pdl_pg_describe_keys(void *p0, void *p1, void *p2, void *p3, uint64 *out_u0,
                                             SiftErrBuf *error),
        StringInfoData ps, cs;
        initStringInfo(&ps);
		initStringInfo(&cs);
		((const SiftDerivedOps *)p2)->hash_options(p0, &ps);
        ((const SiftDerivedOps *)p3)->hash_options(p1, &cs);
        (*out_u0) = ps.len == cs.len && memcmp(ps.data, cs.data, ps.len) == 0;
		pfree(ps.data);
		pfree(cs.data);)
PG_LEAF(SiftStatus sift_pdl_pg_scope_journal_managed(uint64 u0, uint64 *out_u0, SiftErrBuf *error),
        (*out_u0) = sift_scope_journal_managed((Oid)u0);)
PG_LEAF(SiftStatus sift_pdl_pg_validate(void *p0, void *p2, void *p3, uint64 u0, uint64 *out_u0, SiftErrBuf *error),
        (*out_u0) = ((const SiftDerivedOps *)p0)->validate(p2, p3, u0 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_prepare(void *p0, void *p1, void *p2, void *p3, uint64 u0, void **out_p4,
                                       SiftErrBuf *error),
        (*out_p4) = ((const SiftDerivedOps *)p0)->prepare(p1, p2, p3, u0 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_base_error(void *p0, void *p1, void *p2, void *p3, void **out_p4, SiftErrBuf *error),
        (*out_p4) = (void *)((const SiftDerivedOps *)p0)->base_error(p1, p2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_covers(void *p0, void *p2, void *p3, uint64 *out_u0, SiftErrBuf *error),
        (*out_u0) = ((const SiftDerivedOps *)p0)->covers(p2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_prepare_build(void *p0, void *p1, void *p2, void *p3, SiftErrBuf *error),
        ((const SiftDerivedOps *)p0)->prepare_build(p1, p2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_prepare_concurrent_scan(void *p0, void *p1, void *p2, SiftErrBuf *error),
        ((const SiftDerivedOps *)p0)->prepare_concurrent_scan(p1, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_progress_phase(uint64 u0, SiftErrBuf *error), sift_f2_progress_phase((int)u0);
        SIFT_TEST_GATE(sift_test_build_gate, 8);)
PG_LEAF(SiftStatus sift_pdl_pg_vacuum_defer(void *p0, uint64 *out_u0, SiftErrBuf *error),
        (*out_u0) = sift_vacuum_defer(p0, pdl_owed_refresh_cb, NULL);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_queue_refresh(void *p0, void *p1, uint64 u0, SiftErrBuf *error),
        sift_f2_queue_refresh(p0, (Oid)u0, *(const SiftRefreshPolicy *)p1);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_queue_refresh_wake(void *p0, void *p1, uint64 u0, SiftErrBuf *error),
        sift_f2_queue_refresh_wake(p0, (Oid)u0, *(const SiftRefreshPolicy *)p1);)
PG_LEAF(SiftStatus sift_pdl_pg_catmemo_begin(uint64 *out_u0, SiftErrBuf *error),
        (*out_u0) = sift_catmemo_begin(&pdl_derived_deps_ring);)
uint64 sift_pdl_pg_catmemo_valid(uint64 u0) {
	return sift_catmemo_valid(&pdl_derived_deps_ring, u0);
}
PG_LEAF(
    SiftStatus sift_pdl_pg_register_demand_cleanup(SiftErrBuf *error), pdl_demand_cleanup.func = pdl_reset_demand_cb;
    MemoryContextRegisterResetCallback(TopTransactionContext, &pdl_demand_cleanup);
		if (!pdl_demand_subxact_reg) {
	    sift_subxact_callback(pdl_end_demand_sub_cb, NULL);
	    pdl_demand_subxact_reg = true;
    })
int32 sift_pdl_parallel_workers(const void *p0) {
	return RelationGetParallelWorkers((Relation)p0, -1);
}
uint32 sift_pdl_proj_am(void) {
	return sift_catalog()->proj_am;
}
uint32 sift_pdl_preagg_am(void) {
	return sift_catalog()->preagg_am;
}
uint32 sift_pdl_scope_am(void) {
	return sift_catalog()->scope_am;
}
uint32 sift_pdl_col_am(void) {
	return sift_catalog()->col_am;
}
uint32 sift_pdl_tbl_am(void) {
	return sift_catalog()->tbl_am;
}
int32 sift_pdl_refresh_threshold(void) {
	return sift_derived_refresh_threshold;
}
uint64 sift_pdl_refresh_scale(void) {
	uint64 bits;
	memcpy(&bits, &sift_derived_refresh_scale_factor, 8);
	return bits;
}
int32 sift_pdl_refresh_delay(void) {
	return sift_derived_refresh_delay;
}
uint64 sift_pdl_async_maintenance(void) {
	return sift_async_maintenance;
}
uint64 sift_pdl_maintenance_flags(void) {
	return ((AmAutoVacuumWorkerProcess() ? 1U : 0U) | (!IsUnderPostmaster ? 2U : 0U) |
	        (RecoveryInProgress() ? 4U : 0U) | (IsSubTransaction() ? 8U : 0U) | (sift_worker_paced() ? 16U : 0U) |
	        (sift_maint_async_enabled() ? 32U : 0U) | (sift_worker_in_queue() ? 64U : 0U) |
	        (IsTransactionState() ? 128U : 0U));
}
int32 sift_pdl_max_maintenance_workers(void) {
	return max_parallel_maintenance_workers;
}
uint64 sift_pdl_btree_usable(const void *p0, const void *p1) {
	Relation idx = (Relation)p0;
	Snapshot snap = (Snapshot)p1;
	return idx && snap && idx->rd_rel->relam == BTREE_AM_OID && idx->rd_index->indisvalid &&
	       (!idx->rd_index->indcheckxmin ||
	        TransactionIdPrecedes(HeapTupleHeaderGetXmin(idx->rd_indextuple->t_data), snap->xmin));
}
uint64 sift_pdl_xmin_pending(const void *p0, const void *p1) {
	Relation idx = (Relation)p0;
	Snapshot snap = (Snapshot)p1;
	return idx && snap && idx->rd_rel->relam == BTREE_AM_OID && idx->rd_index->indisvalid &&
	       idx->rd_index->indcheckxmin &&
	       !TransactionIdPrecedes(HeapTupleHeaderGetXmin(idx->rd_indextuple->t_data), snap->xmin);
}
uint64 sift_pdl_validation_room(const void *p0, uintptr_t p1) {
	const SiftDerivedListCache *c = p0;
	return !c->validation || !sift_mem_would_exceed(c->validation, (Size)p1);
}
uint64 sift_pdl_cache_fields(const void *p0, const void *p1) {
	const SiftDerivedListCache *c = p0;
	memcpy((void **)p1,
	       (void *[11]){(void *)&c->rs_cb, (void *)&c->entity_pk_type, (void *)&c->entity_scan,
	                    (void *)&c->entity_full, (void *)&c->last_fk, (void *)&c->btree, (void *)&c->probe_dyn[0],
	                    (void *)&c->probe_sk[0], (void *)&c->lookup_scan, (void *)&c->estate, (void *)&c->owner},
	       88);
	return 1;
}
void *sift_pdl_tuple_table(const void *p0) {
	return &((const SiftDerivedListCache *)p0)->estate->es_tupleTable;
}
size_t sift_pdl_cache_size(void) {
	return sizeof(SiftDerivedListCache);
}
uint64 sift_pdl_integer_type(uintptr_t p0) {
	return sift_conn_integer_type((Oid)p0);
}
int sift_pdl_list_lookup(const void *p0) {
	return ((const SiftColOptions *)p0)->list_lookup;
}
extern const struct {
	void (*sift_conn_probe_codec)(SiftConnProbe *p, SiftKeyMap *km);
	void (*sift_conn_probe_keys)(SiftConnProbe *p, SiftConnProbeScan *s, const int64 *keys, uint32 n,
	                             SiftConnProbeFn each, void *arg);
} sift_fn_tbl_21_pg_fill;
#define sift_conn_probe_codec (sift_fn_tbl_21_pg_fill.sift_conn_probe_codec)
#define sift_conn_probe_keys (sift_fn_tbl_21_pg_fill.sift_conn_probe_keys)
static inline bool sift_col_def_datum_ok(const SiftColDef *d, int nleaves) {
	if (d->lane != 0 || d->kind != SIFT_COLK_SCALAR || (d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_NOIMAGE)) ||
	    d->path[0] != '\0' || nleaves < sift_col_def_value_lanes(d))
		return false;
	switch (d->type) {
	case SIFT_COLT_MONEY:
	case SIFT_COLT_TIME:
	case SIFT_COLT_ENUM:
	case SIFT_COLT_NUMERIC:
	case SIFT_COLT_INTERVAL:
		return true;
	case SIFT_COLT_TEXT:
	case SIFT_COLT_UUID:
	case SIFT_COLT_BYTEA:
	case SIFT_COLT_VARLENA:
	case SIFT_COLT_MACADDR:
	case SIFT_COLT_MACADDR8:
	case SIFT_COLT_TIMETZ:
	case SIFT_COLT_OTHER:
		return d->store == SIFT_COLS_STR;
	default:
		return false;
	}
}
extern bool sift_f2_index_datum(const SiftColDef *d, Oid typid, int16 attlen, bool byval, const ColView *cv, int row,
                                MemoryContext cx, Datum *value);
extern bool sift_f2_view_datum(const SiftColDef *d, const ColView *cv, int row, Datum *val, Form_pg_attribute att);
#define sift_rs_f2b_journal_row_cb ((bool (*)(void *arg, TupleTableSlot *slot)) sift_vtbl_f2_scope_host_pg[93])
#define sift_rs_f2b_lin_visit_cb ((void (*)(void *arg)) sift_vtbl_f2_scope_host_pg[94])
#define sift_rs_f2b_preagg_floor_cb ((void (*)(void *arg)) sift_vtbl_f2_scope_host_pg[96])
static void pg_pred_free(void *a) {
	EState *es = (EState *)a;
	ExecResetTupleTable(es->es_tupleTable, false);
	FreeExecutorState(es);
}
static bool w5b_journal_row(void *arg, TupleTableSlot *slot) {
	return sift_rs_f2b_journal_row_cb(arg, slot);
}
static bool f2s_lock_heap_nowait(Relation index, Oid *heap_oid_out, Relation *heap_out, bool *locked_out) {
	const Oid heap_oid = index->rd_index->indrelid;
	bool locked = false;
	Relation heap = NULL;
	*heap_oid_out = heap_oid;
	*heap_out = NULL;
	*locked_out = false;
	if (!CheckRelationOidLockedByMe(heap_oid, AccessShareLock, true)) {
		if (!ConditionalLockRelationOid(heap_oid, AccessShareLock))
			return false;
		locked = true;
	}
	heap = try_relation_open(heap_oid, NoLock);
	if (heap == NULL && locked) {
		UnlockRelationOid(heap_oid, AccessShareLock);
		locked = false;
	}
	*heap_out = heap;
	*locked_out = locked;
	return true;
}
static List *f2s_add_nonnull(List *pred, Relation rel, AttrNumber att) {
	if (att <= 0)
		return pred;
	Form_pg_attribute f = TupleDescAttr(rel->rd_att, att - 1);
	NullTest *nt = makeNode(NullTest);
	nt->arg = (Expr *)makeVar(1, att, f->atttypid, f->atttypmod, f->attcollation, 0);
	nt->nulltesttype = IS_NOT_NULL;
	nt->location = -1;
	return lappend(pred, nt);
}
static List *f2s_pred_with_nonnull(Relation rel, Relation ix, AttrNumber key, AttrNumber cover) {
	return f2s_add_nonnull(f2s_add_nonnull(RelationGetIndexPredicate(ix), rel, key), rel, cover);
}
PG_LEAF(SiftStatus sift_f2s_pg_f2s_lock_heap_nowait(void *p0, void **out_p1, uint64 *out_u1, uint64 *out_u2,
                                                    SiftErrBuf *error),
        Oid hoid = InvalidOid;
        Relation heap = NULL;
		bool locked = false;
		(void)f2s_lock_heap_nowait((Relation)p0, &hoid, &heap, &locked);
        (*out_u1) = hoid;
		(*out_p1) = heap;
		(*out_u2) = locked;)
PG_LEAF(SiftStatus sift_f2s_pg_table_open_collect_derived_vec(uint64 u1, void **out_p0, SiftErrBuf *error),
        (*out_p0) = table_open(sift_rel_must_exist((Oid)u1), AccessShareLock);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_fact_oid(void *p0, uint64 *out_u1, SiftErrBuf *error),
        (*out_u1) = sift_scope_fact_oid((Relation)p0);)
PG_LEAF(SiftStatus sift_f2s_pg_conn_relation_oid(void *p0, void *p1, uint64 u1, uint64 *out_u2, SiftErrBuf *error),
        (*out_u2) = (uint64)sift_conn_relation_oid((Oid)u1, (const char *)p0, (const char *)p1, NoLock, true);)
PG_LEAF(SiftStatus sift_f2s_pg_relid_relam(uint64 u1, uint64 *out_u2, SiftErrBuf *error),
        (*out_u2) = (uint64)sift_relid_relam((Oid)u1);)
PG_LEAF(SiftStatus sift_f2s_pg_derived_base_oid(void *p0, uint64 u1, uint64 *out_u2, SiftErrBuf *error),
        (*out_u2) = (uint64)sift_derived_base_oid((Relation)p0, (Oid)u1);)
PG_LEAF(SiftStatus sift_f2s_pg_am_oid_is_derived(uint64 u1, uint64 *out_u2, SiftErrBuf *error),
        (*out_u2) = (uint64)sift_am_oid_is_derived(get_rel_relam((Oid)u1));)
PG_LEAF(SiftStatus sift_f2s_pg_list_lookup_option(void *p0, void **out_p1, SiftErrBuf *error),
        const char *opt = sift_list_lookup_option((Relation)p0);
        (*out_p1) = opt != NULL ? (void *)sift_list_lookup_parse(opt, "") : NULL;)
PG_LEAF(SiftStatus sift_f2s_pg_catalog_ams(uint64 *out_u1, uint64 *out_u2, uint64 *out_u3, uint64 *out_u4,
                                           SiftErrBuf *error),
        const SiftCatalog *cat = sift_catalog();
        (*out_u1) = cat->scope_am;
		(*out_u2) = cat->preagg_am;
		(*out_u3) = cat->col_am;
		(*out_u4) = cat->tbl_am;)
PG_LEAF(SiftStatus sift_f2s_pg_predicate_implied_by(void *p0, void *p1, uint64 *out_u1, SiftErrBuf *error),
        (*out_u1) = predicate_implied_by((List *)p0, (List *)p1, false);)
PG_LEAF(SiftStatus sift_f2s_pg_derived_predicate_ok(void *p0, uint64 *out_u1, SiftErrBuf *error),
        (*out_u1) = sift_derived_predicate_ok((List *)p0, false);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_resolve(void *p0, void *p1, uint64 u1, SiftErrBuf *error),
        sift_scope_resolve((Relation)p0, (Relation)p1, false, u1 != 0 ? SIFT_JOURNAL_EMPTY : SIFT_JOURNAL_PLAIN);
        sift_scope_start((Relation)p0, (Relation)p1, true);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_journals_validate(SiftErrBuf *error), sift_scope_journals_validate();)
PG_LEAF(SiftStatus sift_f2s_pg_scope_keystores(void *p0, void *p1, SiftErrBuf *error),
        sift_scope_keystores((Relation)p0, (Relation)p1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_take(int64 i0, void *p0, void *p1, void *p2, int64 *out_i1, SiftErrBuf *error),
        (*out_i1) = (int32)sift_scope_take((Relation)p0, (int)i0, (Snapshot)p1, (SiftConnStamp *)p2);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_vouch(int64 i0, void *p0, void *p1, void *p2, int64 *out_i1, SiftErrBuf *error),
        (*out_i1) = (int32)sift_scope_vouch((Relation)p0, (int)i0, (const SiftConnStamp *)p1, (Snapshot)p2);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_changed(int64 i0, void *p0, void *p1, void *p2, void *p3, void *p4, void *p5,
                                             uint64 u1, uint64 u2, int64 *out_i1, SiftErrBuf *error),
        (*out_i1) = (int32)sift_scope_changed((Relation)p0, (int)i0, (const SiftConnStamp *)p1, (Snapshot)p2,
                                              (uint32)u1, (const int64 *)p3, (uint32)u2, (SiftKeyMap *)p4,
                                              (SiftConnKeys *)p5);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_has_journal(int64 i0, void *p0, uint64 *out_u1, SiftErrBuf *error),
        (*out_u1) = sift_scope_has_journal((Relation)p0, (int)i0);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_relation(void *p0, void *p1, void *p2, int64 *out_i1, int64 *out_i2,
                                              void **out_p3, SiftErrBuf *error),
        Relation rel = NULL;
        AttrNumber ca = 0, cb = 0;
        sift_scope_relation((Relation)p0, (Relation)p1, (const SiftScopeSpec *)p2, &rel, &ca, &cb);
		(*out_p3) = rel;
        (*out_i1) = ca;
		(*out_i2) = cb;)
PG_LEAF(SiftStatus sift_f2s_pg_scope_relation_index(void *p0, void *p1, void *p2, int64 *out_i1, int64 *out_i2,
                                                    void **out_p3, uint64 *out_u1, SiftErrBuf *error),
        Relation rel = NULL;
        AttrNumber ca = 0, cb = 0;
        (*out_u1) = sift_scope_relation_index((Relation)p0, (Relation)p1, (const SiftScopeSpec *)p2, &rel, &ca, &cb);
        (*out_p3) = rel;
		(*out_i1) = ca;
		(*out_i2) = cb;)
PG_LEAF(SiftStatus sift_f2s_pg_split_identifier_string(void *p0, void **out_p1, uint64 *out_u1, SiftErrBuf *error),
        List *out = NIL;
        (*out_u1) = SplitIdentifierString(pstrdup((const char *)p0), ',', &out);
		(*out_p1) = out;)
PG_LEAF(
    SiftStatus sift_f2s_pg_stage_has_pending(void *p0, void *p1, int64 *out_i0, SiftErrBuf *error),
    Relation base = (Relation)p0;
    Snapshot snap = (Snapshot)p1;
    if (base->rd_index == NULL)
		(*out_i0) = sift_stage_has_pending(base) ? SIFT_SCOPE_STAGED : SIFT_SCOPE_READY;
    else if (sift_col_rel(base)->stale)
		(*out_i0) = SIFT_SCOPE_STALE;
		else {
	    Relation h = table_open(sift_rel_must_exist(base->rd_index->indrelid), AccessShareLock);
	    SiftScopeReadiness st = sift_f2_track_readiness(base, h, snap);
	    table_close(h, AccessShareLock);
	    if (st != SIFT_SCOPE_READY)
		    (*out_i0) = st;
	    else if (sift_stage_rows(base) > 0)
		    (*out_i0) = SIFT_SCOPE_STAGED;
	    else {
		    int ns = 0;
		    (void)sift_stage_dead(base, snap, &ns);
		    (*out_i0) = ns != 0 ? SIFT_SCOPE_STAGED : SIFT_SCOPE_READY;
	    }
    })
PG_LEAF(SiftStatus sift_f2s_pg_tbl_f2_fold_col_deltas(void *p0, uint64 u1, SiftErrBuf *error),
        u1 != 0 ? sift_tbl_f2_fold_col_deltas((Relation)p0, "build a scope index on")
                : sift_tbl_f2_flush_all_slabs((Relation)p0);)
PG_LEAF(SiftStatus sift_f2s_pg_build_col_map(void *p0, void *p1, void *p2, void **out_p3, SiftErrBuf *error),
        (*out_p3) = ((const SiftF2Store *)p0)->host->build_col_map != NULL
                        ? ((const SiftF2Store *)p0)
                              ->host->build_col_map((const SiftF2Store *)p0, (Relation)p1, (SiftPart *)p2,
                                                    CurrentMemoryContext)
                        : NULL;)
PG_LEAF(SiftStatus sift_f2s_pg_pag_group(int64 i0, void *p0, void *p1, uint64 u1, int64 *out_i1, void **out_p2,
                                         uint64 *out_u2, uint64 *out_u3, SiftErrBuf *error),
        const SiftPreaggPart *pp = (const SiftPreaggPart *)p0;
        const SiftPreaggGroupHdr *grp = sift_pag_group(&pp->cube[(int)i0], (const char *)p1, (uint32)u1);
        (*out_p2) = (void *)grp;
		(*out_u2) = grp->row_count;
		(*out_u3) = grp->dim_null_mask;
        (*out_i1) = grp->keys[0];)
PG_LEAF(SiftStatus sift_f2s_pg_pag_measure(int64 i0, int64 i1, void *p0, void *p1, uint64 *out_u1, SiftErrBuf *error),
        (*out_u1) = sift_pag_measure(&((const SiftPreaggPart *)p0)->cube[(int)i0], (const SiftPreaggGroupHdr *)p1,
                                     (int)i1)
                        ->flags;)
PG_LEAF(SiftStatus sift_f2s_pg_col_delta_data_head(void *p0, void *p1, uint64 u1, uint64 u2, uint64 *out_u3,
                                                   SiftErrBuf *error),
        SiftColDeltaDiskReader disk = {.rel = (Relation)p0, .part_id = (uint32)u1, .snap_manifest_ver = u2};
        (*out_u3) = sift_col_delta_data_head(&disk, (const SiftPartTailView *)p1);)
PG_LEAF(SiftStatus sift_f2s_pg_col_delta_disk_reader(void *p0, uint64 u1, uint64 u2, uint64 u3, uint64 *out_u4,
                                                     uint64 *out_u5, uint64 *out_u6, uint64 *out_u7,
                                                     SiftErrBuf *error),
        SiftColDeltaDiskReader disk = {.rel = (Relation)p0, .part_id = (uint32)u1, .snap_manifest_ver = u2};
        SiftColDeltaPageReader rdr = sift_col_delta_disk_reader(&disk);
		PGAlignedBlock page;
        BlockNumber blk = (BlockNumber)u3;
		const char *why = rdr.read(rdr.ctx, blk, page.data);
        const SiftColDeltaPageData *h = sift_col_delta_page_hdr(page.data);
        if (why == NULL)
		why = sift_col_delta_page_check(page.data);
        if (why != NULL)
		SIFT_CORRUPT((Relation)p0, "%s (block %u).", why, blk);
        (*out_u4) = U64FromFullTransactionId(h->min_xid);
		(*out_u5) = U64FromFullTransactionId(h->max_xid);
        (*out_u6) = h->attnum_bloom;
		(*out_u7) = h->prev_blk;)
PG_LEAF(SiftStatus sift_f2s_pg_rowbuf_cell(int64 i0, int64 i1, void *p0, void *p1, SiftErrBuf *error),
        const SiftCell c = sift_rowbuf_cell((const SiftRowBuf *)p0, (int)i0, (int)i1);
        char *cp = c.s != NULL && !c.isnull ? memcpy(palloc(c.slen + 1), c.s, c.slen) : NULL;
        if (cp != NULL)
		cp[c.slen] = '\0';
        *(SiftF2ScopeCell *)p1 = (SiftF2ScopeCell){
            .i = c.i, .f = c.f, .s = cp, .len = c.slen, .isnull = c.isnull, .tag = c.tag};)
PG_LEAF(SiftStatus sift_f2s_pg_keymap_bytes(int64 i0, void *p0, void *p1, void **out_p2, uint64 *out_u1,
                                            SiftErrBuf *error),
        uint32 len = 0;
        (*out_p2) = (void *)(i0 < 0 ? sift_keymap_bytes((SiftKeyMap *)p0, i0, &len)
                                    : sift_keystore_string((SiftKeyStore *)p1, (uint32)i0, &len));
        (*out_u1) = len;)
PG_LEAF(SiftStatus sift_f2s_pg_keystore_find_code(void *p0, void *p1, void *p2, uint64 u1, int64 *out_i0,
                                                  uint64 *out_u2, SiftErrBuf *error),
        int64 code = 0;
        (*out_u2) = (code = sift_keystore_find_code((SiftKeyStore *)p1, (const char *)p2, (uint32)u1)) >= 0 ||
                    sift_keymap_find_bytes((SiftKeyMap *)p0, (const char *)p2, (uint32)u1, &code);
        (*out_i0) = code;)
PG_LEAF(SiftStatus sift_f2s_pg_cdict_intern(void *p0, void *p1, uint64 u1, uint64 *out_u2, SiftErrBuf *error),
        (*out_u2) = sift_cdict_intern((SiftCDict *)p0, (const char *)p1, (uint32)u1);)
PG_LEAF(SiftStatus sift_f2s_pg_derived_identity(void *p0, void *p1, void *p2, void *p3, SiftErrBuf *error),
        SiftDerivedBase base = {.rel = (Relation)p0, .store = (SiftF2Store *)p1};
        *(SiftDerivedLinkHeader *)p3 = sift_derived_identity(&base, (Relation)p2);)
PG_LEAF(SiftStatus sift_f2s_pg_col_meta_read_transform_find_lineage_ref(void *p0, void *p1, uint64 *out_u1,
                                                                        SiftErrBuf *error),
        SiftColMetaPageData m = sift_col_meta_read((Relation)p0);
        (*out_u1) = sift_transform_find_lineage_ref((Relation)p0, &m, (SiftManifestScopeRef *)p1);)
PG_LEAF(SiftStatus sift_f2s_pg_run_in_subxact(void *p0, void *p1, uint64 u1, uint64 u2, uint64 *out_u3,
                                              SiftErrBuf *error),
        ErrorData *e = sift_run_in_subxact(u1 != 0 ? sift_rs_f2b_preagg_floor_cb : sift_rs_f2b_lin_visit_cb, p0, NULL,
                                           NULL, 0);
        if (e != NULL)
		sift_subxact_warn_free(e,
                                              u1 != 0 ? "derived index %s failed to report synced version during "
                                                        "lineage prune of \"%s\"; holding retention floor"
                                                      : "derived scope index %s failed to report references during "
                                                        "cleanup of \"%s\"; retaining bridge and lineage",
                                              sift_rel_label((Oid)u2), RelationGetRelationName((Relation)p1));
        (*out_u3) = e != NULL;)
PG_LEAF(
    SiftStatus sift_f2s_pg_par_pool_start(int64 i0, void *p0, void *p1, void *p2, SiftErrBuf *error),
    void (*loop_fn)(int, void *);
    void (*stop_fn)(void *);
		memcpy(&loop_fn, &p0, sizeof(loop_fn));
		memcpy(&stop_fn, &p1, sizeof(stop_fn));
		PG_TRY();
    {
	    sift_par_pool_start((int)i0, loop_fn, stop_fn, p2);
	    loop_fn(0, p2);
    } PG_FINALLY();
    {
	    stop_fn(p2);
	    sift_par_pool_drain();
    } PG_END_TRY();)
PG_LEAF(SiftStatus sift_f2s_pg_dsa_allocate(void *p0, void *p1, uint64 u1, uint64 *out_u2, SiftErrBuf *error),
        dsa_pointer dp = dsa_allocate((dsa_area *)p0, (Size)u1);
        if (u1 > 0 && p1 != NULL)
		memcpy(dsa_get_address((dsa_area *)p0, dp), p1, (Size)u1);
		(*out_u2) = dp;)
PG_LEAF(SiftStatus sift_f2s_pg_par_barrier_await(int64 i0, int64 i1, void *p0, void *p1, uint64 *out_u1,
                                                 SiftErrBuf *error),
        SiftParMember *mem = (SiftParMember *)p0;
        int sub = (int)i0;
		(*out_u1) = 1;
        if (sub == 1)
		sift_par_barrier_await(mem, (int)i1, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
        else if (sub == 2)
		sift_par_barrier_lead(mem, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
        else if (sub == 3)
		sift_par_barrier_finish(mem);
        else if (sub == 4)
		(ConditionVariableCancelSleep(), sift_par_barrier_leave(mem));
        else if (sub == 5)
		sift_par_barrier_join(mem, (SiftParBarrier *)p1, NULL);
        else if (sub == 6)
		(*out_u1) = sift_par_barrier_arrive(mem, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);)
PG_LEAF(SiftStatus sift_f2s_pg_par_enter(void **out_p0, SiftErrBuf *error), (*out_p0) = sift_par_enter(false);)
PG_LEAF(SiftStatus sift_f2s_pg_register_snapshot_w6b_par_setup(int64 i0, void *p0, void *p1, uint64 u1, uint64 u2,
                                                               uint64 *out_u3, SiftErrBuf *error),
        SiftParLeader *ldr = (SiftParLeader *)p0;
        ldr->snapshot = RegisterSnapshot((Snapshot)p1);
        (*out_u3) = sift_par_setup(ldr, "sift_f2_scope_par_worker", (int)i0, (Size)u1, (Size)u2, ldr->snapshot);
        if (*out_u3)
		elog(DEBUG1, "scope launch layout=%zu lengths=%zu dsm=%zu", (Size)u1, (Size)u2,
                          dsm_segment_map_length(ldr->pcxt->seg));)
PG_LEAF(SiftStatus sift_f2s_pg_par_launch(int64 i0, void *p0, void *p1, void *p2, void *p3, int64 *out_i1,
                                          uint64 *out_u1, SiftErrBuf *error),
        SiftParLeader *ldr = (SiftParLeader *)p0;
        bool ok = sift_par_launch(ldr, (const char *)p1, (Relation)p2, (int)i0, (SiftParMember *)p3);
		(*out_u1) = ok;
        (*out_i1) = ok ? ldr->pcxt->nworkers_launched : 0;)
PG_LEAF(SiftStatus sift_f2s_pg_scope_am_options(void *p0, void *p1, SiftErrBuf *error),
        sift_scope_am_options((Relation)p0, (SiftScopeOptions *)p1);)
PG_LEAF(SiftStatus sift_f2s_pg_create_executor_state(void *p0, void *p1, void **out_p2, void **out_p3, void **out_p4,
                                                     void **out_p5, SiftErrBuf *error),
        EState *es = CreateExecutorState();
        sift_on_reset(CurrentMemoryContext, pg_pred_free, es);
		MemoryContextSetParent(es->es_query_cxt, NULL);
        (*out_p2) = es;
		(*out_p3) = ExecPrepareQual((List *)p0, es);
		(*out_p4) = GetPerTupleExprContext(es);
        (*out_p5) = ExecInitExtraTupleSlot(es, CreateTupleDescCopy((TupleDesc)p1), &TTSOpsVirtual);
        ((ExprContext *)(*out_p4))->ecxt_scantuple = (TupleTableSlot *)(*out_p5);)
PG_LEAF(SiftStatus sift_f2s_pg_exec_clear_tuple(void *p0, void *p1, void **out_p2, SiftErrBuf *error),
        ExecClearTuple((TupleTableSlot *)p0);
        ResetExprContext((ExprContext *)p1);
        (*out_p2) = MemoryContextSwitchTo(((ExprContext *)p1)->ecxt_per_tuple_memory);)
PG_LEAF(
    SiftStatus sift_f2s_pg_pred_match(int64 i0, int64 i1, int64 i2, int64 i3, Relation rel, SiftF2Store *store,
	                                  void *p1, void *p2, void *p3, SiftErrBuf *error),
    TupleTableSlot *sl = (TupleTableSlot *)p1;
    const SiftGranuleView *v = (const SiftGranuleView *)p2;
		const ColView *cv = (const ColView *)p3;
    int att = (int)i0, lf = (int)i1, ph = (int)i2, row = (int)i3;
    Form_pg_attribute fa = TupleDescAttr(sl->tts_tupleDescriptor, att - 1);
    const SiftColDef *d = &store->schema->cols[lf];
		uint8 tag = cv->tag ? cv->tag[row] : 0;
    bool tbl = sift_f2s_is_table(store), ok;
		if (tbl && tag == SIFT_COLTAG_WIDE_BLOB) {
	    uint32 ln = 0;
	    const char *rf = v != NULL ? sift_granule_exc_payload(v, ph, row, &ln) : (ln = cv->xplen[row], cv->xpay[row]);
	    sl->tts_values[att - 1] =
	        store->host->read_wide_blob(rel, rf, ln, fa->atttypid, fa->attlen, CurrentMemoryContext);
	    ok = true;
    } else {
	    if (tag != 0 && d->type != SIFT_COLT_NUMERIC)
		    ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
			                errmsg("invalid scope WHERE value in column: \"%s\"", NameStr(fa->attname))));
	    ok = tbl ? sift_f2_table_datum(d, fa->atttypid, fa->attlen, store->headerless, cv, row, CurrentMemoryContext,
		                               &sl->tts_values[att - 1])
		     : sift_col_def_datum_ok(d, sift_col_def_value_lanes(d))
		         ? sift_f2_index_datum(d, fa->atttypid, fa->attlen, fa->attbyval, cv, row, CurrentMemoryContext,
		                               &sl->tts_values[att - 1])
		         : sift_f2_view_datum(d, cv, row, &sl->tts_values[att - 1], fa);
    } sl->tts_isnull[att - 1] = !ok;)
SiftStatus sift_f2s_pg_exec_store_virtual_tuple(void *p0, void *p1, void *p2, void *p3, uint64 *out_u1,
                                                SiftErrBuf *error) {
	SiftStatus status;
	SIFT_HOST_TRY(error, status) {
		ExecStoreVirtualTuple((TupleTableSlot *)p0);
#ifdef SIFT_TESTING
		sift_f2_scope_note_qual();
#endif
		(*out_u1) = ExecQual((ExprState *)p1, (ExprContext *)p2);
		MemoryContextSwitchTo((MemoryContext)p3);
	}
	SIFT_HOST_CATCH();
	return status;
}
PG_LEAF(SiftStatus sift_f2s_pg_tuplesort_begin_datum(int64 i0, void **out_p0, SiftErrBuf *error),
        (*out_p0) = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int)i0, NULL,
                                          TUPLESORT_NONE);)
PG_LEAF(
    SiftStatus sift_f2s_pg_scope_note_map_sort_put(void *p0, void *p1, uint64 u1, SiftErrBuf *error),
    union {
	    int32 align;
	    char b[VARHDRSZ + sizeof(SiftScopeMapMeasure) + sizeof(uint64)];
    } r;
    SIFT_SCOPE_NOTE_MAP_SORT_PUT();
		SET_VARSIZE(r.b, sizeof(r.b));
    memcpy(VARDATA(r.b), p1, sizeof(SiftScopeMapMeasure));
    memcpy(VARDATA(r.b) + sizeof(SiftScopeMapMeasure), &u1, sizeof(uint64));
    tuplesort_putdatum((Tuplesortstate *)p0, PointerGetDatum(r.b), false);)
PG_LEAF(
    SiftStatus sift_f2s_pg_tuplesort_getdatum(void *p0, void *p1, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *error),
    bool nl = false;
    Datum d = 0;
		(*out_u1) = tuplesort_getdatum((Tuplesortstate *)p0, true, false, &d, &nl, NULL);
    if ((*out_u1) != 0) {
	    const char *b = VARDATA_ANY(DatumGetPointer(d));
	    memcpy(p1, b, sizeof(SiftScopeMapMeasure));
	    memcpy(&(*out_u2), b + sizeof(SiftScopeMapMeasure), sizeof(uint64));
    })
PG_LEAF(SiftStatus sift_f2s_pg_scope_key_eq_init(int64 i0, void *p0, uint64 u1, uint64 u2, uint64 u3,
                                                 SiftErrBuf *error),
        sift_scope_key_eq_init((ScanKey)p0, (AttrNumber)i0, (Oid)u1, (Oid)u2, (Datum)u3);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_key_datum(int64 i0, void *p0, uint64 u1, uint64 *out_u2, SiftErrBuf *error),
        (*out_u2) = (uint64)sift_scope_key_datum((Oid)u1, (SiftKeyMap *)p0, i0);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_key_code(void *p0, uint64 u1, uint64 u2, int64 *out_i0, SiftErrBuf *error),
        (*out_i0) = sift_scope_key_code((Oid)u1, (SiftKeyMap *)p0, (Datum)u2);)
PG_LEAF(SiftStatus sift_f2s_pg_transaction_id_precedes(int64 i0, void *p0, uint64 u1, uint64 u2, uint64 *out_u4,
                                                       SiftErrBuf *error),
        Relation ix = (Relation)p0;
        const FormData_pg_index *i = ix->rd_index;
        (*out_u4) = ix->rd_rel->relam == BTREE_AM_OID && i->indisvalid && i->indisready &&
                    i->indkey.values[0] == (AttrNumber)i0 && ix->rd_indcollation[0] == (Oid)u1 &&
                    (!i->indcheckxmin ||
                     TransactionIdPrecedes(HeapTupleHeaderGetXmin(ix->rd_indextuple->t_data), TransactionXmin)) &&
                    get_opcode(get_opfamily_member(ix->rd_opfamily[0], ix->rd_opcintype[0], ix->rd_opcintype[0],
                                                   BTEqualStrategyNumber)) == (Oid)u2;)
PG_LEAF(SiftStatus sift_f2s_pg_f2s_pred_with_nonnull(int64 i0, int64 i1, void *p0, void *p1, void *p2, uint64 *out_u1,
                                                     SiftErrBuf *error),
        List *ap = f2s_pred_with_nonnull((Relation)p0, (Relation)p1, (AttrNumber)i0, (AttrNumber)i1),
        *bp = f2s_pred_with_nonnull((Relation)p0, (Relation)p2, (AttrNumber)i0, (AttrNumber)i1);
        (*out_u1) = predicate_implied_by(ap, bp, false) && predicate_implied_by(bp, ap, false);
		list_free_deep(ap);
        list_free_deep(bp);)
static void conn_pred_begin(SiftConnPred *pred, Oid btree) {
	*pred = (SiftConnPred){0};
	if (!OidIsValid(btree))
		return;
	Relation idx = index_open(btree, AccessShareLock);
	IndexInfo *ii = BuildIndexInfo(idx);
	if (ii->ii_Predicate != NIL) {
		pred->estate = CreateExecutorState();
		pred->qual = ExecPrepareQual(ii->ii_Predicate, pred->estate);
	}
	index_close(idx, NoLock);
}
PG_LEAF(SiftStatus sift_f2s_pg_conn_probe_begin_on(int64 i0, void *p0, void *p1, void *p2, void *p3, void *p4,
                                                   void *p5, uint64 u1, uint64 u2, uint64 u3, SiftErrBuf *error),
        SiftConnProbe *pr = sift_conn_probe_begin_on(CurrentMemoryContext, (Relation)p0, (Oid)u1, (AttrNumber)i0,
                                                     (Snapshot)p1);
        SiftConnProbeScan sc;
		if (p2 != NULL)
		sift_conn_probe_codec(pr, (SiftKeyMap *)p2);
		SiftConnPred *pred = p3;
        conn_pred_begin(pred, (Oid)u2);
		sift_conn_probe_open(pr, &sc);
        sift_conn_probe_keys(pr, &sc, (const int64 *)p4, (uint32)u3, w5b_journal_row, p5);
		sift_conn_probe_close(&sc);
        if (pred->estate != NULL)
		FreeExecutorState(pred->estate);
		*pred = (SiftConnPred){0};)
PG_LEAF(
    SiftStatus sift_f2s_pg_conn_pred_test(void *p0, void *p1, uint64 *out_u1, SiftErrBuf *error),
    SiftConnPred *pred = p0;
    if (pred->qual == NULL)
		*out_u1 = 1;
		else {
	    ExprContext *ctx = GetPerTupleExprContext(pred->estate);
	    ctx->ecxt_scantuple = p1;
	    *out_u1 = ExecQual(pred->qual, ctx);
    })
PG_LEAF(SiftStatus sift_f2s_pg_slot_getattr(int64 i0, int64 i1, void *p0, uint64 *out_u1, uint64 *out_u2,
                                            uint64 *out_u3, uint64 *out_u4, uint64 *out_u5, SiftErrBuf *error),
        TupleTableSlot *sl = (TupleTableSlot *)p0;
        bool na = false, nb = false;
		(*out_u1) = (uint64)slot_getattr(sl, (int)i0, &na);
        (*out_u2) = (uint64)slot_getattr(sl, (int)i1, &nb);
		(*out_u3) = (na ? 1U : 0U) | (nb ? 2U : 0U);
        (*out_u4) = TupleDescAttr(sl->tts_tupleDescriptor, (int)i0 - 1)->atttypid;
        (*out_u5) = TupleDescAttr(sl->tts_tupleDescriptor, (int)i1 - 1)->atttypid;)
PG_LEAF(SiftStatus sift_f2s_pg_xlog_start(void *p0, void *p1, SiftErrBuf *error),
        *(SiftXlog *)p1 = sift_xlog_start((Relation)p0);)
PG_LEAF(SiftStatus sift_f2s_pg_xlog_register(void *p0, void *p1, uint64 u1, void **out_p2, void **out_p3,
                                             SiftErrBuf *error),
        SiftXlog *x = (SiftXlog *)p0;
        (*out_p2) = sift_xlog_register(x, sift_blk_read((Relation)p1, (BlockNumber)u1, SIFT_BUF_LOCK_EXCLUSIVE), 0);
        (*out_p3) = BufferGetPage(x->buf[x->n - 1]);)
PG_LEAF(SiftStatus sift_f2s_pg_page_expect(void *p0, void *p1, void *p2, uint64 u1, uint64 u2, SiftErrBuf *error),
        const SiftPart *pt = (const SiftPart *)p2;
        sift_page_expect((Relation)p0, (Page)p1, (BlockNumber)u1, (uint16)u2, pt->hdr.part_gen, pt->hdr.part_id);)
PG_LEAF(SiftStatus sift_f2s_pg_xlog_done(void *p0, SiftErrBuf *error), sift_xlog_done(p0);)
PG_LEAF(SiftStatus sift_f2s_pg_xlog_catch_release(void *p0, uint64 u1, SiftErrBuf *error),
        sift_xlog_catch_release(p0, (uint32)u1, InvalidBuffer);)
SiftStatus sift_f2s_pg_mem_allocset_create(void *p0, uint64 u1, uint64 u2, uint64 u3, SiftErrBuf *error) {
	SiftStatus status;
	SIFT_HOST_TRY(error, status) {
#ifdef SIFT_TESTING
		MemoryContext vcx = sift_mem_allocset_create(CurrentMemoryContext, "sift fast_flip crc verify"),
		              ocx = MemoryContextSwitchTo(vcx);
		uint64 vl = 0;
		void *vb = sift_part_read_section((Relation)p0, sift_part_open((Relation)p0, (BlockNumber)u1, u2, 0),
		                                  SEC_SCOPE_HDR, &vl);
		SIFT_INVARIANT(vb != NULL && vl == u3, "in-place fast_flip: full-section CRC32C verification failed");
		MemoryContextSwitchTo(ocx);
		MemoryContextDelete(vcx);
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}
uint64 sift_pdl_ddl_stmt(const void *p0, const void *p1) {
	uint64 *o = (uint64 *)p1;
	const Node *n = p0;
	if (IsA(n, CreateStmt) && ((const CreateStmt *)n)->partbound != NULL) {
		o[0] = (uintptr_t)((const CreateStmt *)n)->relation;
		return 1;
	}
	if (IsA(n, AlterTableStmt)) {
		const AlterTableStmt *al = (const AlterTableStmt *)n;
		memcpy(o, (uint64[3]){(uintptr_t)al->cmds, (uintptr_t)al->relation, al->objtype == OBJECT_INDEX}, 24);
		return 2;
	}
	return 0;
}
uint64 sift_pdl_partition_cmd(const void *p0, const void *p1) {
	uint64 *o = (uint64 *)p1;
	const AlterTableCmd *c = p0;
	if (c->subtype == AT_AttachPartition || c->subtype == AT_DetachPartition ||
	    c->subtype == AT_DetachPartitionFinalize) {
		o[0] = (uintptr_t)castNode(PartitionCmd, c->def)->name;
		return c->subtype == AT_AttachPartition ? 1 : 2;
	}
	return 0;
}
uint64 sift_pdl_check_lag(const void *p0) {
	return ((const StatusRow *)p0)->check_derived_lag;
}
uint64 sift_pdl_leader(const void *p0, const void *p1) {
	const SiftParLeader *l = p0;
	memcpy((uint64 *)p1,
	       (uint64[5]){(uintptr_t)l->shared, (uintptr_t)l->parts, (uintptr_t)l->pcxt,
	                   (uintptr_t)(l->pcxt ? l->pcxt->seg : NULL), l->pcxt ? (uint64)l->pcxt->nworkers_launched : 0},
	       40);
	return 0;
}
uint64 sift_pdl_worker(const void *p0, const void *p1) {
	const SiftParWorker *w = p0;
	memcpy((uint64 *)p1,
	       (uint64[6]){(uintptr_t)w->shared, (uintptr_t)w->parts, (uintptr_t)w->heap, (uintptr_t)w->index,
	                   (uintptr_t)w->snapshot, w->restored},
	       48);
	return 0;
}
uint64 sift_pdl_worker_heap(const void *p0, const void *p1) {
	((SiftParWorker *)p0)->heaplock = AccessShareLock;
	((SiftParWorker *)p0)->heap = (Relation)p1;
	return 0;
}
size_t sift_pdl_worker_size(void) {
	return sizeof(SiftParWorker);
}
static inline uint16 sift_scope_list_meas_slots(const SiftScopeListMeasures *lists) {
	uint16 t = 0;
	if (!lists)
		return 0;
	for (int i = 0; i < lists->n; i++)
		t += (uint16)(2 + lists->entry[i].nenums);
	return t;
}
static inline uint32 sift_derived_payload_slot(const SiftDerivedRecord *record, uint32 g) {
	return sift_derived_slice_offset(record) + (g - record->granule);
}
#define SIFT_BRIDGE_DSM_NAME "sift_scope_bridge_7"
#define SIFT_BRIDGE_NSTRIPES 8
typedef struct ScopeReloptions {
	SiftDerivedOptions common;
	int pairs, dims, measures, topk, ring_cols, list_lookup;
} ScopeReloptions;
typedef struct BridgeShmHdr {
	int tranche;
	LWLock lock[SIFT_BRIDGE_NSTRIPES];
	ConditionVariable cv[SIFT_BRIDGE_NSTRIPES];
} BridgeShmHdr;
static BridgeShmHdr *w6a_bridge_shm = NULL;
static Size w6a_bridge_total = 0;
static bool w6a_exit_registered = false, w6a_xact_registered = false, w6b_par_exit_reg = false;
extern void sift_rs_f2b_am_prepare(Relation heap, Relation index, const IndexInfo *info);
extern void sift_rs_f2b_bridge_exit_cb(void);
extern void sift_rs_f2b_bridge_xact_cb(bool is_end);
extern void sift_rs_f2b_bridge_subxact_cb(bool is_abort, uint32 my_subid, uint32 parent_subid);
extern void sift_rs_f2b_par_worker_entry(dsm_segment *seg, shm_toc *toc);
extern void sift_rs_f2b_par_worker_exit_cb(void);
extern void sift_rs_f2b_par_pool_detach_cb(void *pool);
#define sift_rs_f2b_abs_find_cb ((bool (*)(Relation base, const SiftPartitionEntry *entry, void *arg)) sift_vtbl_f2_scope_host_pg[90])
#define sift_rs_f2b_delta_overlap_cb ((bool (*)(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, void *arg)) sift_vtbl_f2_scope_host_pg[92])
PG_FUNCTION_INFO_V1(sift_scope_handler);
static const relopt_parse_elt scope_relopt_tab[] = {
    SIFT_DERIVED_RELOPTS(ScopeReloptions, common),
    {"pairs", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, pairs)},
    {"dims", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, dims)},
    {"measures", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, measures)},
    {"topk", RELOPT_TYPE_INT, offsetof(ScopeReloptions, topk)},
    {"ring_cols", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, ring_cols)},
    {"list_lookup", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, list_lookup)}};
static void validate_pairs(const char *value) {
	const char *error = NULL;
	const SiftScopeSpecs *specs =
	    value != NULL ? sift_scope_parse(psprintf("_scope: member -> %s", value), &error) : NULL;
	if (value != NULL &&
	    (specs == NULL || specs->n != 1 || specs->s[0]->cols != NIL || specs->s[0]->max_multiplicity != 0))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope pairs: \"%s\"", value),
		                errdetail("%s", error != NULL ? error : "Specify one pairs declaration.")));
}
bytea *scope_options(Datum opts, bool validate) {
	static relopt_kind kind;
	if (kind == 0) {
		kind = sift_derived_register_options();
		add_string_reloption(kind, "pairs", "Relations that define the scope", NULL, validate_pairs,
		                     ShareUpdateExclusiveLock);
		add_string_reloption(kind, "dims", "Scope dimensions", "auto", sift_scope_validate_dims,
		                     ShareUpdateExclusiveLock);
		add_string_reloption(kind, "measures", "Scope measures", "auto", sift_scope_validate_measures,
		                     ShareUpdateExclusiveLock);
		add_int_reloption(kind, "topk", "Rows to keep in each scope ring", SIFT_SCOPE_TOPK_CAP, 1,
		                  SIFT_SCOPE_TOPK_CAP, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "ring_cols", "Scope ring columns", "auto", sift_scope_validate_ring_cols,
		                     ShareUpdateExclusiveLock);
		add_string_reloption(kind, "list_lookup", "List dimension lookup", NULL, sift_list_lookup_validate,
		                     ShareUpdateExclusiveLock);
	}
	return sift_derived_parse_options(opts, validate, kind, sizeof(ScopeReloptions), scope_relopt_tab,
	                                  lengthof(scope_relopt_tab));
}
#ifdef SIFT_TESTING
const void *sift_scope_test_reloptions(const relopt_parse_elt **tab, int *n) {
	*tab = scope_relopt_tab;
	*n = lengthof(scope_relopt_tab);
	return scope_options((Datum)0, false);
}
#endif
Relation sift_scope_am_owner(const SiftScopeStorage *storage) {
	return storage->summaries->rd_rel->relam == sift_catalog()->scope_am ? storage->summaries : storage->base;
}
const char *sift_scope_am_pairs(Relation index) {
	const ScopeReloptions *opts = (const ScopeReloptions *)index->rd_options;
	return opts != NULL ? GET_STRING_RELOPTION(opts, pairs) : NULL;
}
void sift_scope_am_options(Relation index, SiftScopeOptions *options) {
	static const ScopeReloptions defaults = {.topk = SIFT_SCOPE_TOPK_CAP};
	const ScopeReloptions *opts = index->rd_options != NULL ? (const ScopeReloptions *)index->rd_options : &defaults;
	const SiftScopeSpecs *specs = sift_scope_specs(index);
	*options = (SiftScopeOptions){
	    .member = index->rd_index->indkey.values[0],
	    .time = IndexRelationGetNumberOfKeyAttributes(index) == 2 ? index->rd_index->indkey.values[1] : 0,
	    .dims = GET_STRING_RELOPTION(opts, dims),
	    .measures = GET_STRING_RELOPTION(opts, measures),
	    .topk = opts->topk,
	    .ring_cols = GET_STRING_RELOPTION(opts, ring_cols),
	    .predicate = RelationGetIndexPredicate(index),
	    .spec = specs != NULL ? specs->s[0] : NULL};
}
Datum sift_scope_handler(PG_FUNCTION_ARGS) {
	PG_RETURN_POINTER(sift_derived_routine(&sift_scope_derived_ops));
}
void sift_scope_xs_count(SiftScopeExecStats *into, void (*read)(void *), void *arg) {
	const bool was_on = sift_scope_xs_on;
	const SiftScopeExecStats was = sift_scope_xs;
	memset(&sift_scope_xs, 0, sizeof(sift_scope_xs));
	sift_scope_xs_on = into != NULL;
	PG_TRY();
	{
		read(arg);
		if (into != NULL)
			sift_rs_f2b_xs_add(into, &sift_scope_xs);
	}
	PG_FINALLY();
	{
		sift_scope_xs_on = was_on;
		sift_scope_xs = was;
	}
	PG_END_TRY();
}
PGDLLEXPORT void sift_f2_scope_par_worker(dsm_segment *seg, shm_toc *toc);
void sift_f2_scope_par_worker(dsm_segment *seg, shm_toc *toc) {
	sift_rs_f2b_par_worker_entry(seg, toc);
}
static void w6a_bridge_init(SIFT_DSM_INIT_ARGS) {
	BridgeShmHdr *s = ptr;
	memset(s, 0, w6a_bridge_total);
	s->tranche = sift_tranche_new("sift_scope_bridge");
	for (int i = 0; i < SIFT_BRIDGE_NSTRIPES; i++) {
		LWLockInitialize(&s->lock[i], s->tranche);
		ConditionVariableInit(&s->cv[i]);
	}
}
static void *w6a_bridge_payload(BridgeShmHdr *s) {
	return s != NULL ? (char *)s + MAXALIGN(sizeof(BridgeShmHdr)) : NULL;
}
static void w6a_bridge_exit_cb(int c pg_attribute_unused(), Datum a pg_attribute_unused()) {
	sift_rs_f2b_bridge_exit_cb();
}
static void w6a_bridge_xact_cb(XactEvent ev, void *a pg_attribute_unused()) {
	sift_rs_f2b_bridge_xact_cb(sift_xact_is_end(ev));
}
static void w6a_bridge_subxact_cb(SubXactEvent ev, SubTransactionId my, SubTransactionId par,
                                  void *a pg_attribute_unused()) {
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_rs_f2b_bridge_subxact_cb(ev == SUBXACT_EVENT_ABORT_SUB, (uint32)my, (uint32)par);
}
static void w6b_par_exit_cb(int c pg_attribute_unused(), Datum a pg_attribute_unused()) {
	sift_rs_f2b_par_worker_exit_cb();
}
static void w6b_par_detach_cb(dsm_segment *seg pg_attribute_unused(), Datum a) {
	sift_rs_f2b_par_pool_detach_cb(DatumGetPointer(a));
}
static void f2b_un_xact_cb(XactEvent ev, void *a pg_attribute_unused()) {
	sift_rs_f2b_unnamed_xact_end(ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PARALLEL_ABORT);
}
static void f2b_un_subxact_cb(SubXactEvent ev, SubTransactionId my, SubTransactionId par,
                              void *a pg_attribute_unused()) {
	sift_rs_f2b_unnamed_subxact_end(ev == SUBXACT_EVENT_ABORT_SUB, ev == SUBXACT_EVENT_COMMIT_SUB, my, par);
}
static void f2b_br_xact_cb(XactEvent ev, void *a pg_attribute_unused()) {
	if (sift_xact_is_end(ev))
		sift_rs_f2b_bridge_xact_end();
}
static void f2b_br_subxact_cb(SubXactEvent ev, SubTransactionId my, SubTransactionId par,
                              void *a pg_attribute_unused()) {
	sift_rs_f2b_bridge_subxact_end(ev == SUBXACT_EVENT_ABORT_SUB, ev == SUBXACT_EVENT_COMMIT_SUB, my, par);
}
static void f2b_br_mcxt_cb(void *a) {
	sift_rs_f2b_bridge_unlink(a);
}
static void f2b_probe_inval_cb(Datum a pg_attribute_unused(), int cid pg_attribute_unused(), uint32 hash) {
	sift_rs_f2b_probe_cache_inval(hash);
}
static void pg_store_fs_cleanup(void *a) {
	sift_phase_visit(sift_resource_id(scope_build_scan, input_cleanup_visits, count));
	FileSetDeleteAll(a);
}
static void pg_pair_drop_cb(void *a) {
	sift_phase_visit(sift_resource_id(scope_pair_probe, drop_files_visits, count));
	FileSetDeleteAll(a);
}
static bool pg_abs_find_cb(Relation base, const SiftPartitionEntry *e, void *a) {
	return sift_rs_f2b_abs_find_cb(base, e, a);
}
static bool w5b_delta_overlaps_cb(Relation r, const SiftPartitionEntry *e, const SiftPartTailView *t, uint64 v,
                                  void *a) {
	return sift_rs_f2b_delta_overlap_cb(r, e, t, v, a);
}
static void f2s_bridge_lock_acquire(int32 stripe, bool exclusive, bool raw_lwlock) {
	LWLock *lk = &w6a_bridge_shm->lock[stripe];
	if (raw_lwlock)
		LWLockAcquire(lk, exclusive ? LW_EXCLUSIVE : LW_SHARED);
	else if (exclusive)
		sift_shm_lock(lk);
	else
		sift_shm_lock_shared(lk);
}
#define PG_READ(signature, ...) extern signature; signature { __VA_ARGS__ }
uint64 sift_f2s_pg_debug1(void *p0) {
#ifdef SIFT_TESTING
	elog(DEBUG1, "%s", (const char *)p0);
#endif
	return 0;
}
uint64 sift_f2s_pg_debug2(void *p0) {
#ifdef SIFT_TESTING
	elog(DEBUG2, "%s", (const char *)p0);
#endif
	return 0;
}
uint64 sift_f2s_pg_debug2_enabled(void) {
#ifdef SIFT_TESTING
	return client_min_messages <= DEBUG2 ? 1 : 0;
#else
	return 0;
#endif
}
PG_READ(uint64 sift_f2s_pg_f24_ext_write_allowed_f24_ext_write_allowed(void),
        return (uint64)sift_f24_ext_write_allowed();)
PG_READ(uint64 sift_f2s_pg_f25_write_allowed(void),
        return (uint64)(sift_f25_write_allowed() || sift_f24_ext_write_allowed());)
PG_READ(uint64 sift_f2s_pg_w6b_max_par_maint_workers(void), return (uint64)(int64)max_parallel_maintenance_workers;)
PG_READ(uint64 sift_f2s_pg_am_auto_vacuum_worker_process(void), return (uint64)AmAutoVacuumWorkerProcess();)
PG_READ(uint64 sift_f2s_pg_frozen_fxid(void), return U64FromFullTransactionId(sift_xid_to_fxid(FrozenTransactionId));)
void sift_f2s_pg_note_dir_load(void) {
#ifdef SIFT_TESTING
	sift_test_granule_dir_loads++;
#endif
}
uint64 sift_f2s_pg_test_dsm_fail(void *p0) {
#ifdef SIFT_TESTING
	return sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, (const char *)p0) != NULL;
#endif
	return 0;
}
uint64 sift_f2s_pg_f2s_note_window(void *p0) {
#ifdef SIFT_TESTING
	sift_f2s_note_window((SiftScopeCursor *)p0);
#endif
	return 0;
}
uint64 sift_f2s_pg_f2s_pair_fold(void *p0, uint64 u1) {
#ifdef SIFT_TESTING
	sift_f2s_pair_fold((const SiftScopePairMap *)p0, u1 != 0);
#endif
	return 0;
}
PG_READ(uint64 sift_f2s_pg_par_pool_usable(uint64 u0),
        return (!sift_par_pool_usable() || sift_par_pool_busy() || u0 < 2 || sift_worker_paced() ||
                AmAutoVacuumWorkerProcess())
                   ? 1
				   : (uint64)Max(1, Min(Min(max_parallel_maintenance_workers + 1, SIFT_PAR_MAX_THREADS), (int)u0));)
PG_READ(uint64 sift_f2s_pg_get_pgproc_by_number(int64 i0, int64 i1),
        return (uint64)((int32)i0 == MyProcPid ||
                        ((int32)i1 != INVALID_PROC_NUMBER && GetPGProcByNumber((ProcNumber)i1)->pid == (int32)i0));)
PG_READ(uint64 sift_f2s_pg_w6b_log_refresh_fallback(void *p0, void *p1),
        ereport(LOG, (errmsg("sift: %s: scope incremental refresh fallback rebuild (reason=%s)",
                             RelationGetRelationName((Relation)p0), p1 != NULL ? (const char *)p1 : "unknown")));
        return 0;)
PG_READ(uint64 sift_f2s_pg_mem_used_w5a_batch_room(SiftMemTracker *mem, uint64 room),
        const Size held = mem != NULL ? sift_mem_used(mem) : 0;
        return mem == NULL ? room
               : sift_mem_shared_pressure(mem) == SIFT_MEM_HARD
                   ? 0
                   : Min((Size)room, mem->hard_limit - Min(held, mem->hard_limit));)
PG_READ(void sift_f2s_pg_memory_context_set_parent_w5a_rowbuf_reparent(void *p0, void *p1),
        MemoryContextSetParent(((SiftRowBuf *)p0)->cx, (MemoryContext)p1);)
PG_READ(uint64 sift_f2s_pg_w5b_rel_is_scope_am(void *p0),
        return (uint64)(((Relation)p0)->rd_rel->relam == sift_catalog()->scope_am);)
PG_READ(uint64 sift_f2s_pg_w6a_rel_is_tbl_am(void *p0),
        return (uint64)(((Relation)p0)->rd_rel->relam == sift_catalog()->tbl_am);)
PG_READ(uint64 sift_f2s_pg_w6a_bridge_rel_flags(void *p0), Oid am = ((Relation)p0)->rd_rel->relam;
        return (uint64)(am == sift_catalog()->col_am || am == sift_catalog()->tbl_am);)
PG_READ(uint64 sift_f2s_pg_index_ready_index_ready_ok(void *p0),
        return (uint64)(sift_index_ready((Relation)p0) && !sift_index_quarantined((Relation)p0));)
PG_READ(uint64 sift_f2s_pg_bulk_run_eligible(void *p0), return (uint64)sift_bulk_run_eligible((Relation)p0);)
PG_READ(uint64 sift_f2s_pg_readable(void *p0), return (uint64)sift_f2_scope_ops.readable((Relation)p0);)
PG_READ(uint64 sift_f2s_pg_scope_stamp_key_of(int64 i0, void *p0),
        return (uint64)(((Relation)p0)->rd_index != NULL && sift_scope_stamp_key_of((Relation)p0, (int)i0));)
PG_READ(uint64 sift_f2s_pg_scope_specs_scope_spec_at(int64 i0, void *p0, void **out_p1),
        return (uint64)(uintptr_t)((*out_p1) = (void *)(sift_scope_specs((Relation)p0)->s[(int)i0]));)
PG_READ(uint64 sift_f2s_pg_w5b_f2_rel_time_info(void *p0, int64 *out_i0, int64 *out_i1),
        const SiftF2Rel *f = sift_f2_rel((Relation)p0);
        return f->spec.time_cols[0] == f->spec.time_col   ? (((*out_i0) = 0), ((*out_i1) = f->time_unit[0]), 1ULL)
               : f->spec.time_cols[1] == f->spec.time_col ? (((*out_i0) = 1), ((*out_i1) = f->time_unit[1]), 1ULL)
                                                          : 0ULL;)
PG_READ(uint64 sift_f2s_pg_f2_scoped(void *p0), return (uint64)sift_f2_scoped((Relation)p0);)
PG_READ(uint64 sift_f2s_pg_scope_specs_w6a_validate_index_shape(void *p0, void **out_p1),
        return (uint64)(uintptr_t)((*out_p1) = (void *)sift_scope_specs((Relation)p0));)
PG_READ(uint64 sift_f2s_pg_index_quarantined(void *p0), return (uint64)sift_index_quarantined((Relation)p0);)
PG_READ(uint64 sift_f2s_pg_index_ready_sift_rs_f2b_preagg_floor_cb(void *p0),
        return (uint64)sift_index_ready((Relation)p0);)
#ifdef SIFT_TESTING
PG_READ(uint64 sift_f2s_pg_meta_is_f2(void *p0), return (uint64)sift_meta_is_f2((Relation)p0);)
#endif
PG_READ(void sift_f2s_pg_meta_resolve_minor(Relation rel, bool *scope, uint16 *minor, bool *ext, bool *f25),
        *scope = rel && rel->rd_rel->relam == sift_catalog()->scope_am;
        *minor = rel ? (uint16)sift_meta_resolve_minor(rel) : 0;
		*ext = sift_f24_ext_write_allowed();
        *f25 = sift_f25_write_allowed();)
PG_READ(uint64 sift_f2s_pg_f24_ext_write_allowed_syn_page_meta_ok(void *p0),
        return (uint64)(sift_f24_ext_write_allowed() &&
                        SIFT_COL_META((const Page)p0)->common.format_minor >= SIFT_F2_FMT_2_4);)
PG_READ(uint64 sift_f2s_pg_col_meta(void *p0, void **out_p1),
        return (uint64)(uintptr_t)((*out_p1) = (void *)SIFT_COL_META((const Page)p0));)
PG_READ(void sift_f2s_pg_f2_store_rel(void *p0, void *p1),
        *(SiftF2Rel *)p1 = sift_f2_store_rel((const SiftF2Store *)p0);)
PG_READ(uint64 sift_f2s_pg_part_set_read_page_part_set_read_page_if_unset(void *p0, void *p1, uint64 u1,
                                                                          void **out_p2, uint64 *out_u2),
        SiftPart *part = (SiftPart *)p0;
        (*out_p2) = part->read_page;
		(*out_u2) = part->read_page_mask;
        if (part->read_page == NULL)
		sift_part_set_read_page(part, (SiftPartReadPage *)p1, (uint8)u1);
		return 0;)
PG_READ(uint64 sift_f2s_pg_part_set_read_page_part_swap_read_page(void *p0, void *p1, uint64 u1, void **out_p2,
                                                                  uint64 *out_u2),
        SiftPart *part = (SiftPart *)p0;
        (*out_p2) = part->read_page;
		(*out_u2) = part->read_page_mask;
        sift_part_set_read_page(part, (SiftPartReadPage *)p1, (uint8)u1);
		return 0;)
PG_READ(uint64 sift_f2s_pg_part_granule_hdrlen(void *p0),
        return (uint64)sift_part_granule_hdrlen((const SiftPart *)p0);)
PG_READ(uint64 sift_f2s_pg_preagg_ngranules(void *p0), return (uint64)((const SiftPreaggPart *)p0)->hdr.ngranules;)
PG_READ(uint64 sift_f2s_pg_partentry_has_l1_count(void *p0),
        return (uint64)(((const SiftPartitionEntry *)p0)->l0_count == 0 &&
                        sift_partentry_has_l1_count((const SiftPartitionEntry *)p0) &&
                        sift_partentry_l1_count((const SiftPartitionEntry *)p0) == 0);)
PG_READ(uint64 sift_f2s_pg_scope_list_meas_slots(void *p0),
        return (uint64)sift_scope_list_meas_slots((const SiftScopeListMeasures *)p0);)
PG_READ(uint64 sift_f2s_pg_f2_delta_attnum(int64 i0, void *p0),
        return (uint64)(int64)sift_f2_delta_attnum((const SiftF2Store *)p0, (int)i0);)
PG_READ(uint64 sift_f2s_pg_col_def_value_lanes(void *p0),
        return (uint64)(int64)sift_col_def_value_lanes((const SiftColDef *)p0);)
PG_READ(uint64 sift_f2s_pg_rowbuf_is_group(int64 i0, void *p0),
        return (uint64)sift_rowbuf_is_group((const SiftRowBuf *)p0, (int)i0);)
PG_READ(uint64 sift_f2s_pg_col_def_is_present(void *p0),
        return (uint64)sift_col_def_is_present((const SiftColDef *)p0);)
PG_READ(uint64 sift_f2s_pg_scope_njournals(void *p0),
        return (uint64)(int64)sift_scope_njournals((const SiftScopeSpec *)p0);)
PG_READ(uint64 sift_f2s_pg_f2s_int_type(uint64 u1, uint64 u2),
        return (uint64)((sift_f2s_int_type((Oid)u1) || sift_keymap_type((Oid)u1)) &&
                        (sift_scope_word_type((Oid)u2) || sift_keymap_type((Oid)u2)));)
PG_READ(uint64 sift_f2s_pg_preagg_dv_current(void *p0, void *p1),
        return (uint64)sift_preagg_dv_current((const SiftDerivedRecord *)p0, (const SiftPartDesc *)p1);)
PG_READ(uint64 sift_f2s_pg_derived_is_slice(void *p0),
        return (uint64)sift_derived_is_slice((const SiftDerivedRecord *)p0);)
PG_READ(uint64 sift_f2s_pg_derived_granule_span(void *p0),
        return (uint64)sift_derived_granule_span((const SiftDerivedRecord *)p0);)
PG_READ(uint64 sift_f2s_pg_derived_payload_slot(void *p0, uint64 u1),
        return (uint64)sift_derived_payload_slot((const SiftDerivedRecord *)p0, (uint32)u1);)
PG_READ(uint64 sift_f2s_pg_pag_cell_size(void *p0),
        return (uint64)sift_pag_cell_size((const SiftPreaggCubeDesc *)p0);)
PG_READ(uint64 sift_f2s_pg_pdel_idx_has(void *p0, uint64 u1),
        return (uint64)sift_pdel_idx_has((const SiftPendDelIndex *)p0, u1);)
PG_READ(uint64 sift_f2s_pg_part_tid_excludes(void *p0, void *p1),
        return (uint64)(p0 != NULL && ((const SiftPendDelIndex *)p0)->n > 0 &&
                        !sift_part_tid_excludes((const SiftPartDesc *)p1, ((const SiftPendDelIndex *)p0)->tid_min,
                                                ((const SiftPendDelIndex *)p0)->tid_max));)
PG_READ(uint64 sift_f2s_pg_f2_l0_bounds_wanted(void *p0, void *p1, void *p2),
        return (uint64)sift_f2_l0_bounds_wanted((const SiftPartTailView *)p1, (const SiftF2KeySet *)p2, NULL,
                                                sift_f2_spec_key_sig(&((const SiftF2Store *)p0)->spec));)
PG_READ(uint64 sift_f2s_pg_scope_reconcile_should_rebuild(void *p0),
        return (uint64)sift_scope_reconcile_should_rebuild((const SiftScopeReconcileCost *)p0);)
PG_READ(uint64 sift_f2s_pg_tail_blocks_from(void *p0, uint64 u1, uint64 u2),
        return sift_tail_blocks_from((const SiftExtent *)p0, (uint32)u1, (BlockNumber)u2);)
PG_READ(void sift_f2s_pg_f2_spans_release(void *p0), sift_f2_spans_release((SiftF2Spans *)p0);)
PG_READ(void sift_f2s_pg_delta_stats_merge(void *p0, void *p1),
        sift_delta_stats_merge((SiftDeltaStats *)p0, (const SiftDeltaStats *)p1);)
PG_READ(uint64 sift_f2s_pg_f2_rel_hash(void *p0, void *p1, void *p2, void *p3), Relation rel = (Relation)p0,
        ix = (Relation)p1;
        Snapshot snap = (Snapshot)p2;
		*(CProbeEnv *)p3 = (CProbeEnv){.relid = RelationGetRelid(rel),
                                                                     .ix_oid = RelationGetRelid(ix),
                                                                     .rel_loc = rel->rd_locator,
                                                                     .ix_loc = ix->rd_locator,
                                                                     .rel_hash = sift_f2_rel_hash(rel),
                                                                     .ix_hash = sift_f2_rel_hash(ix),
                                                                     .curcid = snap->curcid,
                                                                     .cmd_id = GetCurrentCommandId(false),
                                                                     .nest_level = GetCurrentTransactionNestLevel(),
                                                                     .sub_xid = GetCurrentSubTransactionId(),
                                                                     .top_xid = GetTopTransactionIdIfAny(),
                                                                     .is_mvcc = snap->snapshot_type == SNAPSHOT_MVCC,
                                                                     .is_serializable = IsolationIsSerializable()};
        return 0;)
PG_READ(
    uint64 sift_f2s_pg_worker_paced(void *p0, void *p1, void *p2),
    const SiftScopeStorage *st = (const SiftScopeStorage *)p0;
    Relation heap = (Relation)p1;
		CParBgPolicyEnv *out = (CParBgPolicyEnv *)p2;
    *out = (CParBgPolicyEnv){.standalone = st->base != st->summaries,
	                         .paced = sift_worker_paced(),
	                         .max_parallel_maint = max_parallel_maintenance_workers,
	                         .max_parallel = max_parallel_workers,
	                         .rel_pw = RelationGetParallelWorkers(heap, -1),
	                         .blocked = AmAutoVacuumWorkerProcess() || !IsUnderPostmaster || RecoveryInProgress() ||
	                                    IsInParallelMode() || IsParallelWorker() || IsSubTransaction() ||
	                                    RelationUsesLocalBuffers(heap) || RelationUsesLocalBuffers(st->base) ||
	                                    RelationUsesLocalBuffers(st->summaries) || max_parallel_workers <= 0 ||
	                                    max_parallel_maintenance_workers <= 0 || sift_maint_step_lock_waiter() ||
	                                    !CheckRelationLockedByMe(heap, AccessShareLock, true) ||
	                                    !CheckRelationLockedByMe(st->base, AccessShareLock, true) ||
	                                    !CheckRelationLockedByMe(st->summaries, AccessShareLock, true) ||
	                                    (MyBackendType == B_BG_WORKER &&
	                                     (MyBgworkerEntry == NULL ||
	                                      (MyBgworkerEntry->bgw_flags & BGWORKER_BACKEND_DATABASE_CONNECTION) == 0))};
    if (out->paced && (out->maint_async_enabled = sift_maint_async_enabled())) {
	    SiftMaintDiag diag = sift_maint_diag();
	    out->diag_configured_max = diag.configured_max;
	    out->diag_effective_max = diag.effective_max;
    } return 0;)
PG_READ(uint64 sift_f2s_pg_col_plan_memo_readiness_env(void *p0, void *p1, void *p2, uint64 *out_u1, uint64 *out_u2,
                                                       uint64 *out_u3, uint64 *out_u4, uint64 *out_u5, uint64 *out_u6,
                                                       uint64 *out_u7),
        uint64 p = 0;
        MemoryContext cx = sift_col_plan_memo(&p);
		Snapshot sn = (Snapshot)p2;
        bool active_snap = (sn == NULL || (ActiveSnapshotSet() && sn == GetActiveSnapshot()));
        uint64 epoch = TransamVariables->xactCompletionCount;
        if (sn != NULL)
		epoch ^= ((uint64)sn->xmin << 1) ^ ((uint64)sn->xmax << 21) ^ ((uint64)sn->xcnt << 41);
        (*out_u1) = (IsolationIsSerializable() ? 1U : 0U) |
                    ((sn != NULL && sn->snapshot_type == SNAPSHOT_MVCC) ? 2U : 0U) | (cx != NULL ? 4U : 0U) |
                    (active_snap ? 8U : 0U);
        (*out_u2) = epoch;
		(*out_u3) = RelationGetRelid((Relation)p0);
        (*out_u4) = p1 != NULL ? RelationGetRelid((Relation)p1) : InvalidOid;
		(*out_u5) = SharedInvalidMessageCounter;
        (*out_u6) = GetCurrentCommandId(false);
		(*out_u7) = sn != NULL ? sn->curcid : 0;
		return 0;)
PG_READ(uint64 sift_f2s_pg_col_plan_memo_w6a_plan_memo_ctx(uint64 *out_u1, uint64 *out_u2, uint64 *out_u3),
        uint64 p = 0;
        return sift_col_plan_memo(&p) == NULL ? 0
                                              : (((*out_u1) = p), ((*out_u2) = SharedInvalidMessageCounter),
                                                 ((*out_u3) = (uint32)GetCurrentCommandId(false)), 1ULL);)
PG_READ(uint64 sift_f2s_pg_explain_wanted(void *p0), return sift_explain_wanted((ExplainState *)p0);)
PG_READ(void sift_f2s_pg_syscache_register(void), sift_syscache_register(RELOID, f2b_probe_inval_cb, (Datum)0);)
PG_READ(void sift_f2s_pg_xact_callback_unnamed_register(void),
        (sift_xact_callback(f2b_un_xact_cb, NULL), sift_subxact_callback(f2b_un_subxact_cb, NULL));)
PG_READ(void sift_f2s_pg_xact_touch_unnamed_xact_touch(void), sift_xact_touch();)
PG_READ(void sift_f2s_pg_xact_callback_bridge_register_cbs(void),
        (sift_xact_callback(f2b_br_xact_cb, NULL), sift_subxact_callback(f2b_br_subxact_cb, NULL));)
PG_READ(void sift_f2s_pg_horizon_vacuum_read_end_lockrel(uint64 u1), LockRelId lr;
		memcpy(&lr, &u1, sizeof(lr));
        sift_horizon_vacuum_read_end_lockrel(lr);)
PG_READ(void sift_f2s_pg_shm_register_before_exit_w6a_bridge_register_exit(void),
        if (!w6a_exit_registered)
		(sift_shm_register_before_exit(w6a_bridge_exit_cb, 0),
                                  (w6a_exit_registered = true));)
PG_READ(uint64 sift_f2s_pg_xact_touch_w6a_bridge_register_xact(void), sift_xact_touch();
        if (!w6a_xact_registered)
		(sift_xact_callback(w6a_bridge_xact_cb, NULL),
                                  sift_subxact_callback(w6a_bridge_subxact_cb, NULL), (w6a_xact_registered = true));
        return 0;)
PG_READ(void sift_f2s_pg_shm_register_before_exit_w6b_par_worker_reg_exit(void),
        if (!w6b_par_exit_reg)
		(sift_shm_register_before_exit(w6b_par_exit_cb, 0), (w6b_par_exit_reg = true));)
PG_READ(void sift_f2s_pg_cancel_on_dsm_detach(void *p0, void *p1, uint64 u1),
        u1 != 0 ? cancel_on_dsm_detach(((SiftParLeader *)p0)->pcxt->seg, w6b_par_detach_cb, PointerGetDatum(p1))
                : on_dsm_detach(((SiftParLeader *)p0)->pcxt->seg, w6b_par_detach_cb, PointerGetDatum(p1));)
PG_READ(void sift_f2s_pg_shared_file_set_init(void *p0, void *p1),
        SharedFileSetInit((SharedFileSet *)p0, ((SiftParLeader *)p1)->pcxt->seg);)
PG_READ(void sift_f2s_pg_w6a_bridge_payload(void **out_p0), (*out_p0) = w6a_bridge_payload(w6a_bridge_shm);)
PG_READ(void sift_f2s_pg_f2s_bridge_lock_acquire(int64 i0, uint64 u1, uint64 u2),
        f2s_bridge_lock_acquire((int32)i0, u1 != 0, u2 != 0);)
PG_READ(void sift_f2s_pg_lwlock_release(int64 i0, uint64 u1),
        u1 != 0 ? LWLockRelease(&w6a_bridge_shm->lock[(int32)i0])
                : sift_shm_unlock(&w6a_bridge_shm->lock[(int32)i0]);)
PG_READ(void sift_f2s_pg_condition_variable_prepare_to_sleep(int64 i0),
        ConditionVariablePrepareToSleep(&w6a_bridge_shm->cv[(int32)i0]);)
PG_READ(void sift_f2s_pg_condition_variable_timed_sleep(int64 i0, int64 i1),
        ConditionVariableTimedSleep(&w6a_bridge_shm->cv[(int32)i0], (int32)i1, PG_WAIT_EXTENSION);)
PG_READ(void sift_f2s_pg_condition_variable_broadcast(int64 i0),
        ConditionVariableBroadcast(&w6a_bridge_shm->cv[(int32)i0]);)
PG_READ(
    uint64 sift_f2s_pg_progress_build_rows(uint64 u1, uint64 u2, uint64 u3), sift_progress_build_rows((uint32)u1);
    if (u3 != 0) {
	    pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, (uint32)u1);
	    if (u2 > 0)
		    pgstat_progress_parallel_incr_param(PROGRESS_SCAN_BLOCKS_DONE, u2);
    } return 0;)
PG_READ(void sift_f2s_pg_unregister_snapshot_from_owner(void *p0, void *p1),
        UnregisterSnapshotFromOwner((Snapshot)p0, (ResourceOwner)p1);)
PG_READ(void sift_f2s_pg_fsm_note_orphans(void *p0), sift_fsm_note_orphans(&((Relation)p0)->rd_locator);)
PG_READ(void sift_f2s_pg_pgstat_progress_incr_param(void *p0),
        if (!((Relation)p0)->rd_rel->relispartition)
            pgstat_progress_incr_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, 1);)
PG_READ(uint64 sift_f2s_pg_w6b_scan_progress(uint64 u1, uint64 u2),
        const int idx[5] = {PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_TUPLES_TOTAL, PROGRESS_CREATEIDX_TUPLES_DONE,
                            PROGRESS_SCAN_BLOCKS_TOTAL, PROGRESS_SCAN_BLOCKS_DONE};
        const int64 vals[5] = {PROGRESS_CREATEIDX_PHASE_BUILD, (int64)u2, 0, (int64)u1, 0};
        pgstat_progress_update_multi_param(5, idx, vals);
		return 0;)
PG_LEAF(SiftStatus sift_f2s_pg_error_seg_corrupt(void *p0, void *p1, uint64 u1, SiftErrBuf *error),
        SIFT_SEG_CORRUPT((Relation)p0, u1, "%s", (const char *)p1);)
PG_LEAF(SiftStatus sift_f2s_pg_error_corrupt(void *p0, void *p1, SiftErrBuf *error),
        SIFT_CORRUPT((Relation)p0, "%s", (const char *)p1);)
PG_LEAF(SiftStatus sift_f2s_pg_error_invariant_fail(void *p0, SiftErrBuf *error),
        SIFT_INVARIANT(false, "%s", (const char *)p0);)
PG_LEAF(SiftStatus sift_f2s_pg_error_bad_opt_err(void *p0, void *p1, SiftErrBuf *error),
        ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
                        errmsg("invalid scope %s: \"%s\"", (const char *)p0, (const char *)p1)));)
PG_LEAF(
    SiftStatus sift_f2s_pg_error_unsupported_member_err(void *p0, void *p1, uint64 u1, SiftErrBuf *error),
    ereport(
        ERROR,
        (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
		 errmsg("scope \"%s\" of %s \"%s\" has a member key that is not an integer, text, varchar or uuid column",
		        (const char *)p0, u1 != 0 ? "table" : "index", RelationGetRelationName((Relation)p1)),
		 errhint("Declare the scope over an integer member column, or a text, varchar or uuid one of an index.")));)
PG_LEAF(SiftStatus sift_f2s_pg_error_limit_exceeded_err(void *p0, void *p1, SiftErrBuf *error),
        ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("%s", (const char *)p0),
                        errdetail("%s", (const char *)p1)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w4_unsupported_dims_err(SiftErrBuf *error),
        ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
                        errmsg("scope dims exceed the cube capacity or include an unsupported column"),
                        errhint("Choose fewer low-cardinality dimensions or use dims = 'auto'.")));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w5b_open_stale_err(int64 i0, void *p0, uint64 u1, uint64 u2, SiftErrBuf *error),
        const char *name = RelationGetRelationName((Relation)p0),
        *hint = "Run VACUUM on the table: it builds the summary again.";
        if (u1 == 3)
            ereport(ERROR,
                    (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
                     errmsg("the summary of scope %d of \"%s\" is of the columns the table had before it was altered",
                            (int)i0, name),
                     errhint("%s", hint)));
        if (u1 == 4)
            ereport(ERROR,
                    (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
                     errmsg("the summary of scope %d of \"%s\" describes part %llu, which a compaction has replaced",
                            (int)i0, name, (unsigned long long)u2),
                     errhint("%s", hint)));
        ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
                        errmsg("the summary of scope %d of \"%s\" does not serve that NULL filter", (int)i0, name),
                        errhint("%s", hint)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w6a_err_budget_small(uint64 u1, uint64 u2, SiftErrBuf *error),
        ereport(ERROR,
                (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("scope refresh step budget is too small to publish"),
                 errdetail("step budget " UINT64_FORMAT " bytes cannot cover publication cost " UINT64_FORMAT
                           " bytes",
                           u1, u2)));)
PG_LEAF(
    SiftStatus sift_f2s_pg_error_w5b_check_pair_types(void *p0, SiftErrBuf *error),
    ereport(ERROR,
	        (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
	         errmsg("the pairs of scope \"%s\" are not integers or strings", (const char *)p0),
	         errhint("Format major 2 summarizes scopes whose member is an integer, text, varchar or uuid column and "
	                 "whose key is an integer, date, timestamp, timestamptz, text, varchar or uuid column.")));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w6a_validate_index_shape(void *p0, SiftErrBuf *error),
        ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("unsupported sift_scope index definition"),
                        errdetail("%s", (const char *)p0)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_fileset_open_files(void *p0, SiftErrBuf *error),
        ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("%s: %m", (const char *)p0)));)
PG_LEAF(SiftStatus sift_f2s_pg_error_w5a_batch_alloc(uint64 u1, SiftErrBuf *error),
        ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
                        errmsg("scope build needs %zu bytes for projected granule data", (Size)u1),
                        errhint("Raise maintenance_work_mem.")));)
PG_LEAF(
    SiftStatus sift_f2s_pg_error_flip_page(SiftErrBuf *error),
    ereport(ERROR,
	        (errcode(ERRCODE_DISK_FULL),
	         errmsg("sift test: the in-place flip of a prebuilt summary fails with a page locked (scope_flip)")));)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_alloc_zero(void *p0, void *p1, void *p2, uint64 u1, SiftErrBuf *error),
        sift_on_reset((MemoryContext)p0, u1 != 0 ? f2b_br_mcxt_cb : (MemoryContextCallbackFunction)p1, p2);)
PG_LEAF(SiftStatus sift_f2s_pg_file_set_init(void *p0, void *p2, uint64 u1, SiftErrBuf *error),
        FileSet *fs = (FileSet *)p0;
        FileSetInit(fs);
		sift_on_reset(p2 != NULL ? (MemoryContext)p2 : CurrentMemoryContext,
                                       u1 != 0 ? pg_pair_drop_cb : pg_store_fs_cleanup, fs);)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_any_partition(void *p0, void *p1, SiftErrBuf *error),
        (void)sift_manifest_any_partition((Relation)p0, pg_abs_find_cb, p1);)
PG_LEAF(
    SiftStatus sift_f2s_pg_struct_read_begin(void *p0, void *p1, void *p2, uint64 u1, uint64 u3, uint64 *out_u2,
	                                         uint64 *out_u4, SiftErrBuf *error),
    Relation rel = (Relation)p0;
    SiftStructRead rd;
		bool (*cb)(Relation, const SiftPartitionEntry *, const SiftPartTailView *, uint64, void *);
    bool volatile any = false;
		if (u1 != 0)
		cb = w5b_delta_overlaps_cb;
		else
		memcpy(&cb, &p1, sizeof(cb));
    sift_struct_read_begin(rel, &rd);
		PG_TRY();
		{
	    SiftManifestWalk w = sift_manifest_walk_open(&rd);
	    (*out_u2) = w.version;
	    any = (u1 == 0 || u3 == 0 || u3 == w.version) ? sift_manifest_walk_partitions(&w, cb, p2) : true;
	    sift_manifest_walk_close(&w);
    } PG_FINALLY();
    { sift_struct_read_end(&rd);
		} PG_END_TRY();
		(*out_u4) = any;)
PG_LEAF(
    SiftStatus sift_f2s_pg_maxalign(uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error),
    if (w6a_bridge_shm == NULL) {
	    const Size total = MAXALIGN(sizeof(BridgeShmHdr)) + (Size)u2;
	    w6a_bridge_total = total;
	    w6a_bridge_shm = u1 != 0 ? sift_dsm_try(SIFT_BRIDGE_DSM_NAME, total, w6a_bridge_init)
		                         : sift_dsm_find(SIFT_BRIDGE_DSM_NAME, NULL);
	    if (w6a_bridge_shm != NULL)
		    sift_tranche_register(w6a_bridge_shm->tranche, "sift_scope_bridge");
    }(*out_p0) = w6a_bridge_payload(w6a_bridge_shm);)
