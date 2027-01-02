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
#include "postgres/callbacks/buf.h"
static inline bool sift_f24_cost_synopsis_write_allowed(void) { return sift_f24_ext_write_allowed(); }
static inline bool sift_preagg_cd_equal(SiftPreaggCdDigest a, SiftPreaggCdDigest b) { return a.h0 == b.h0 && a.h1 == b.h1; }
typedef struct PdlWalkCtx {
	int32		kind;
	void	   *arg;
} PdlWalkCtx;
#define sift_rs_pdl_expr_walk_node ((bool (*)(int32 kind, Node *node, void *arg)) sift_vtbl_f2_scope_host_pg[103])
#define sift_rs_pdl_expr_mut_node ((Node *(*)(int32 kind, Node *node, void *arg)) sift_vtbl_f2_scope_host_pg[102])
#define sift_rs_pdl_is_bypass_suffix ((bool (*)(const char *p)) sift_vtbl_f2_scope_host_pg[104])
#define sift_rs_pdl_owner_cb ((void (*)(void *arg)) sift_vtbl_f2_scope_host_pg[106])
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
	memcpy(o, (uint64[2]){(uintptr_t) ((const ResTarget *) n)->name, (uintptr_t) ((const ResTarget *) n)->val}, 16);
	return 1;
}
SiftStatus f2e_pack_begin(Relation rel, SiftUncommittedGuard **guard, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		*guard = palloc(sizeof(**guard));
		sift_uncommitted_guard_init(*guard, rel);
		sift_phase_visit(sift_resource_id(col_pack_publish, swap_to_slots_visits, count));
	); }
SiftStatus f2e_pack_track(SiftUncommittedGuard *guard, BlockNumber block, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		sift_phase_visit(sift_resource_id(col_pack_publish, write_bins_visits, count));
		sift_uncommitted_guard_track_blocks(guard, &block, 1);
	); }
void f2e_pack_end(SiftUncommittedGuard *guard, bool committed) {
	if (committed)
		sift_uncommitted_guard_disarm(guard);
	else
		sift_uncommitted_guard_abort_quiet(guard);
	pfree(guard);
}
SiftStatus f2e_pack_publish(Relation rel, uint64 updated, uint64 retired, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_derived_request_for_base(rel);
		SIFT_COMPACT_NOTE_PACK(updated, retired);
	); }
SiftStatus sift_f2s3_pack_stage_pace_try(int first, int nbins, bool after_bins, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (after_bins)
			sift_f2_pace_pay();
		else
			sift_maint_stage(SIFT_PHASE_PACK_TAILS, first, nbins);
	); }
void sift_f2s3_pack_visit(int tag)
{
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
#define sift_rs_pdl_validate_base ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[107])
extern void sift_rs_pdl_validate_list_lookup(const char *value);
#define sift_rs_pdl_derived_build_worker ((void (*)(dsm_segment *seg, shm_toc *toc)) sift_vtbl_f2_scope_host_pg[101])
extern void sift_rs_pdl_preagg_span_worker(dsm_segment *seg, shm_toc *toc);
#define sift_rs_pdl_owed_refresh ((void (*)(Oid indexoid)) sift_vtbl_f2_scope_host_pg[105])
#define sift_rs_pdl_demand_reset ((void (*)(void)) sift_vtbl_f2_scope_host_pg[100])
#define sift_rs_pdl_demand_end_sub ((void (*)(bool is_abort, SubTransactionId my_sub, SubTransactionId parent_sub)) sift_vtbl_f2_scope_host_pg[99])
static bool pdl_aminsert(Relation i pg_attribute_unused(), Datum *v pg_attribute_unused(), bool *n pg_attribute_unused(), ItemPointer t pg_attribute_unused(), Relation h pg_attribute_unused(), IndexUniqueCheck c pg_attribute_unused(), bool u pg_attribute_unused(), IndexInfo *ii pg_attribute_unused()) { return false; }
static IndexBulkDeleteResult *pdl_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback cb pg_attribute_unused(), void *st pg_attribute_unused()) { return sift_rs_pdl_ambulkdelete(info, stats); }
static IndexBulkDeleteResult *pdl_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats) { return sift_rs_pdl_amvacuumcleanup(info, stats); }
static IndexBuildResult *pdl_ambuild(Relation heap, Relation index, IndexInfo *info) { return sift_rs_pdl_ambuild(heap, index, info); }
static void pdl_ambuildempty(Relation index) { sift_rs_pdl_ambuildempty(index); }
static bool pdl_amvalidate(Oid opclassoid pg_attribute_unused()) { return true; }
static void pdl_costestimate(PlannerInfo *r pg_attribute_unused(), IndexPath *p pg_attribute_unused(), double lc pg_attribute_unused(), Cost *sc, Cost *tc, Selectivity *sel, double *corr, double *pages) { *sc = *tc = 1.0e10; *sel = 1.0; *corr = 0.0; *pages = 1.0; }
static IndexScanDesc pdl_ambeginscan(Relation i pg_attribute_unused(), int nk pg_attribute_unused(), int no pg_attribute_unused()) {
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("derived indexes are scanned by Sift custom plan nodes"), errhint("Query the base table directly so the Sift planner can select this index.")));
	pg_unreachable();
}
static void pdl_amrescan(IndexScanDesc s pg_attribute_unused(), ScanKey k pg_attribute_unused(), int nk pg_attribute_unused(), ScanKey o pg_attribute_unused(), int no pg_attribute_unused()) {}
static void pdl_amendscan(IndexScanDesc s pg_attribute_unused()) {}
IndexAmRoutine *sift_derived_routine(const SiftDerivedOps *ops) {
	IndexAmRoutine *am = makeNode(IndexAmRoutine);
	am->amcanorder = ops->ordered; am->amcanmulticol = am->amusemaintenanceworkmem = true; am->amcaninclude = ops->include; am->amsummarizing = !ops->include; am->amcanbuildparallel = ops->parallel;
	am->ambuild = pdl_ambuild; am->ambuildempty = pdl_ambuildempty; am->ambuildphasename = sift_f2_ambuildphasename; am->aminsert = pdl_aminsert; am->ambulkdelete = pdl_ambulkdelete; am->amvacuumcleanup = pdl_amvacuumcleanup; am->amcostestimate = pdl_costestimate; am->amoptions = ops->options; am->amvalidate = pdl_amvalidate; am->ambeginscan = pdl_ambeginscan; am->amrescan = pdl_amrescan; am->amendscan = pdl_amendscan;
	return am;
}
static const relopt_parse_elt pdl_preagg_relopt_tab[] = {
	SIFT_DERIVED_RELOPTS(SiftPreaggIndexOptions, common),
	{"measures", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, measures)}, {"sketches", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, sketches)},
	{"unnest", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, unnest)}, {"dims", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, dims)},
	{"list_lookup", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, list_lookup)}, {"element_enum", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, element_enum)},
	{"grouping_sets", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, grouping_sets)}, {"granularity", RELOPT_TYPE_ENUM, offsetof(SiftPreaggIndexOptions, granularity)}
};
bytea *pdl_preagg_reloptions(Datum opts, bool validate) {
	static relopt_kind kind;
	static relopt_enum_elt_def gran[] = {{"part", SIFT_PREAGG_PART}, {"granule", SIFT_PREAGG_GRANULE}, {"global", SIFT_PREAGG_GLOBAL}, {NULL, 0}};
	if (kind == 0) {
		kind = sift_derived_register_options();
		add_string_reloption(kind, "measures", "Aggregate measures", NULL, sift_preagg_validate_measures, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "sketches", "Aggregate sketches", NULL, sift_preagg_validate_sketches, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "unnest", "Shredded path to aggregate", NULL, sift_preagg_validate_unnest, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "dims", "Additional dimensions", NULL, sift_preagg_validate_dims, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "list_lookup", "List dimension lookup", NULL, sift_rs_pdl_validate_list_lookup, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "element_enum", "Text element for filtered counts", NULL, NULL, ShareUpdateExclusiveLock);
		add_string_reloption(kind, "grouping_sets", "Grouping sets for multi-cube rollups", NULL, sift_preagg_validate_grouping_sets, ShareUpdateExclusiveLock);
		add_enum_reloption(kind, "granularity", "Rollup granularity", gran, SIFT_PREAGG_PART, NULL, ShareUpdateExclusiveLock);
	}
	return sift_derived_parse_options(opts, validate, kind, sizeof(SiftPreaggIndexOptions), pdl_preagg_relopt_tab, lengthof(pdl_preagg_relopt_tab));
}
#ifdef SIFT_TESTING
const void *sift_preagg_test_reloptions(const relopt_parse_elt **tab, int *n) { *tab = pdl_preagg_relopt_tab; *n = lengthof(pdl_preagg_relopt_tab); return pdl_preagg_reloptions((Datum) 0, false); }
#endif
PG_FUNCTION_INFO_V1(sift_preagg_handler);
PGDLLEXPORT Datum sift_preagg_handler(PG_FUNCTION_ARGS) { PG_RETURN_POINTER(sift_derived_routine(&sift_preagg_derived_ops)); }
PGDLLEXPORT void sift_derived_build_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_preagg_span_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_derived_build_worker(dsm_segment *seg, shm_toc *toc) { sift_rs_pdl_derived_build_worker(seg, toc); }
PGDLLEXPORT void sift_preagg_span_worker(dsm_segment *seg, shm_toc *toc) { sift_rs_pdl_preagg_span_worker(seg, toc); }
static void pdl_owed_refresh_cb(Relation index, const void *arg pg_attribute_unused(), int lvl pg_attribute_unused()) { sift_rs_pdl_owed_refresh(RelationGetRelid(index)); }
static void pdl_reset_demand_cb(void *arg pg_attribute_unused()) { sift_rs_pdl_demand_reset(); }
static void pdl_end_demand_sub_cb(SubXactEvent ev, SubTransactionId my_sub, SubTransactionId par_sub, void *arg pg_attribute_unused()) {
	sift_phase_visit(sift_resource_id(col_derived_demand, aborted_rows_visits, count));
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB) sift_rs_pdl_demand_end_sub(ev == SUBXACT_EVENT_ABORT_SUB, my_sub, par_sub);
}
PG_LEAF(SiftStatus sift_pdl_pg_add_reloption_kind(uint64 *out_u0, SiftErrBuf *error),
		static relopt_enum_elt_def pop[] = {{"sync", 0}, {"async", 1}, {NULL, 0}};
		static relopt_enum_elt_def ref[] = {{"async", SIFT_DERIVED_ASYNC}, {"vacuum", SIFT_DERIVED_VACUUM}, {"manual", SIFT_DERIVED_MANUAL}, {NULL, 0}};
		relopt_kind k = add_reloption_kind();
		sift_maint_register_options(k);
		add_int_reloption(k, "refresh_delay", "Refresh delay in ms", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
		add_int_reloption(k, "refresh_threshold", "Minimum dirty rows", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
		add_real_reloption(k, "refresh_scale_factor", "Live row fraction", -1, -1, 1, ShareUpdateExclusiveLock);
		add_string_reloption(k, "base", "Covering columnar base index", "auto", sift_rs_pdl_validate_base, ShareUpdateExclusiveLock);
		add_enum_reloption(k, "populate", "Initial population policy", pop, 0, NULL, ShareUpdateExclusiveLock);
		add_enum_reloption(k, "refresh", "Refresh policy", ref, SIFT_DERIVED_ASYNC, NULL, ShareUpdateExclusiveLock);
		(*out_u0) = (uint64) k;)
PG_LEAF(SiftStatus sift_pdl_pg_ereport(int64 i1, void *p0, void *p1, void *p2, uint64 u0, SiftErrBuf *error),
		ereport((int) i1, (errcode((int) u0), errmsg("%s", (const char *) p0), p1 ? errdetail("%s", (const char *) p1) : 0, p2 ? errhint("%s", (const char *) p2) : 0));)
PG_LEAF(SiftStatus sift_pdl_pg_corrupt(void *p0, void *p1, SiftErrBuf *error), SIFT_CORRUPT((Relation) p0, "%s", (const char *) p1);)
PG_LEAF(SiftStatus sift_pdl_pg_seg_corrupt(void *p0, void *p1, uint64 u0, SiftErrBuf *error), SIFT_SEG_CORRUPT((Relation) p0, u0, "%s", (const char *) p1);)
PG_LEAF(SiftStatus sift_pdl_pg_table_open(uint64 u0, uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error),
		Oid oid = u2 ? sift_rel_must_exist((Oid) u0) : (Oid) u0; LOCKMODE lk = (LOCKMODE) u1; (*out_p0) = (void *) table_open(oid, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_index_open(uint64 u0, uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error),
		Oid oid = u2 ? sift_rel_must_exist((Oid) u0) : (Oid) u0; LOCKMODE lk = (LOCKMODE) u1; (*out_p0) = (void *) index_open(oid, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_relation_open(uint64 u0, uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error),
		Oid oid = u2 ? sift_rel_must_exist((Oid) u0) : (Oid) u0; LOCKMODE lk = (LOCKMODE) u1; (*out_p0) = (void *) relation_open(oid, lk);)
PG_LEAF(SiftStatus sift_pdl_pg_relid_relam(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_relid_relam((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_rel_name(uint64 u0, void **out, SiftErrBuf *error), *out = sift_rel_name((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_namespace_name(uint64 u0, void **out, SiftErrBuf *error), *out = sift_namespace_name((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_range_var_get_relid(void *p0, uint64 u1, uint64 u2, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = RangeVarGetRelid(p0, (LOCKMODE) u1, u2 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_find_base(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error),
	Relation heap = p0, deps = table_open(DependRelationId, AccessShareLock);
	Oid indexoid = (Oid) u0, col_am = sift_catalog()->col_am, base = InvalidOid;
	List *hidx = RelationGetIndexList(heap); ScanKeyData key[2]; SysScanDesc sc; HeapTuple tup;
	ScanKeyInit(&key[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
	ScanKeyInit(&key[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(indexoid));
	sc = systable_beginscan(deps, DependDependerIndexId, true, NULL, 2, key);
	while (HeapTupleIsValid(tup = systable_getnext(sc))) {
		const Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);
		if (d->deptype == DEPENDENCY_NORMAL && d->objsubid == 0 && d->refclassid == RelationRelationId && d->refobjsubid == 0 && d->refobjid != indexoid && list_member_oid(hidx, d->refobjid) && sift_relid_relam(d->refobjid) == col_am) { base = d->refobjid; break; }
	} systable_endscan(sc); table_close(deps, AccessShareLock); list_free(hidx); (*out_u0) = base;)
PG_LEAF(SiftStatus sift_pdl_pg_base_dependencies(uint64 u0, uint64 u1, uint64 u2, SiftErrBuf *error),
		ObjectAddress from, to;
		if (OidIsValid((Oid) u1)) sift_undepend(RelationRelationId, (Oid) u0, DEPENDENCY_NORMAL, RelationRelationId, (Oid) u1);
		ObjectAddressSet(from, RelationRelationId, (Oid) u0); ObjectAddressSet(to, RelationRelationId, (Oid) u2); sift_depend(&from, &to, DEPENDENCY_NORMAL);)
PG_LEAF(SiftStatus sift_pdl_pg_update_options(void *p0, void *p1, SiftErrBuf *error),
	Relation index = p0, cat = table_open(RelationRelationId, RowExclusiveLock); Oid oid = RelationGetRelid(index);
	HeapTuple old = SearchSysCacheLocked1(RELOID, ObjectIdGetDatum(oid)), tup;
	bool isnull = false, nulls[Natts_pg_class] = {0}, repl[Natts_pg_class] = {0}; Datum opts, vals[Natts_pg_class] = {0};
	if (!HeapTupleIsValid(old)) sift_rel_missing(oid);
	opts = SysCacheGetAttr(RELOID, old, Anum_pg_class_reloptions, &isnull); opts = isnull ? (Datum) 0 : opts;
	foreach_node(AlterTableCmd, cmd, (const List *) p1) opts = transformRelOptions(opts, (List *) cmd->def, NULL, NULL, false, cmd->subtype == AT_ResetRelOptions);
	(void) index_reloptions(index->rd_indam->amoptions, opts, true);
	vals[Anum_pg_class_reloptions - 1] = opts; nulls[Anum_pg_class_reloptions - 1] = opts == (Datum) 0; repl[Anum_pg_class_reloptions - 1] = true;
	tup = heap_modify_tuple(old, RelationGetDescr(cat), vals, nulls, repl); sift_cat_update(cat, tup);
	UnlockTuple(cat, &old->t_self, InplaceUpdateTupleLock); InvokeObjectPostAlterHook(RelationRelationId, oid, 0);
	heap_freetuple(tup); ReleaseSysCache(old); table_close(cat, RowExclusiveLock); CommandCounterIncrement();)
PG_LEAF(SiftStatus sift_pdl_pg_attach_partition(void *p0, SiftErrBuf *error),
	SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "connect for base index attachment");
	SIFT_INVARIANT(SPI_execute(p0, false, 0) == SPI_OK_UTILITY, "attach the partition of the base index");
	SIFT_INVARIANT(SPI_finish() == SPI_OK_FINISH, "finish base index attachment");)
PG_LEAF(SiftStatus sift_pdl_pg_compare_index_info(void *p0, void *p1, void *p2, void *p3, uint64 *out_u0, SiftErrBuf *error),
		(*out_u0) = (!((Relation) p0)->rd_rel->relispartition && CompareIndexInfo(BuildIndexInfo(p0), p2, ((Relation) p0)->rd_indcollation, ((Relation) p1)->rd_indcollation, ((Relation) p0)->rd_opfamily, ((Relation) p1)->rd_opfamily, p3));)
PG_LEAF(SiftStatus sift_pdl_pg_make_options(void *p0, void *p1, void *p2, void **out_p0, SiftErrBuf *error),
		AlterTableCmd *cmd = makeNode(AlterTableCmd); cmd->subtype = AT_SetRelOptions;
		cmd->def = (Node *) list_make1(makeDefElem(pstrdup(p1), (Node *) makeString(pstrdup(p2)), -1)); (*out_p0) = lappend(p0, cmd);)
PG_LEAF(SiftStatus sift_pdl_pg_meta_peek_format(void *p0, void *p1, SiftErrBuf *error), *(SiftMetaPeek *) p1 = sift_meta_peek_format(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_rel(void *p0, uint64 u1, uint64 u2, uint64 u3, uint64 u4, void **out_p1, uint64 *out_u0, uint64 *out_u1, SiftErrBuf *error),
		Relation rel = p0; (*out_u0) = u2 ? sift_col_rel(rel)->stale : 0; (*out_p1) = u3 ? sift_quarantine_reason(rel) : NULL; (*out_u1) = u4 ? sift_index_out(rel, (uint32) u1) : 0;)
PG_LEAF(SiftStatus sift_pdl_pg_describe_columns(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error),
		Relation index = p0; StringInfoData sp; initStringInfo(&sp);
		appendStringInfoString(&sp, nodeToString(RelationGetIndexPredicate(index))); appendStringInfoString(&sp, nodeToString(RelationGetIndexExpressions(index)));
		((const SiftDerivedOps *) p1)->hash_options(index, &sp);
		for (int i = 0; i < IndexRelationGetNumberOfAttributes(index); i++) appendStringInfo(&sp, " %d", index->rd_index->indkey.values[i]);
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++) appendStringInfo(&sp, " %d %u", index->rd_indoption[i], index->rd_indcollation[i]);
		(*out_u0) = DatumGetUInt32(hash_any((const unsigned char *) sp.data, sp.len));)
PG_LEAF(SiftStatus sift_pdl_pg_describe_keys(void *p0, void *p1, void *p2, void *p3, uint64 *out_u0, SiftErrBuf *error),
		StringInfoData ps, cs; initStringInfo(&ps); initStringInfo(&cs);
		((const SiftDerivedOps *) p2)->hash_options(p0, &ps); ((const SiftDerivedOps *) p3)->hash_options(p1, &cs);
		(*out_u0) = ps.len == cs.len && memcmp(ps.data, cs.data, ps.len) == 0; pfree(ps.data); pfree(cs.data);)
PG_LEAF(SiftStatus sift_pdl_pg_scope_journal_managed(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_scope_journal_managed((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_validate(void *p0, void *p2, void *p3, uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = ((const SiftDerivedOps *) p0)->validate(p2, p3, u0 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_prepare(void *p0, void *p1, void *p2, void *p3, uint64 u0, void **out_p4, SiftErrBuf *error), (*out_p4) = ((const SiftDerivedOps *) p0)->prepare(p1, p2, p3, u0 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_base_error(void *p0, void *p1, void *p2, void *p3, void **out_p4, SiftErrBuf *error), (*out_p4) = (void *) ((const SiftDerivedOps *) p0)->base_error(p1, p2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_covers(void *p0, void *p2, void *p3, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = ((const SiftDerivedOps *) p0)->covers(p2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_prepare_build(void *p0, void *p1, void *p2, void *p3, SiftErrBuf *error), ((const SiftDerivedOps *) p0)->prepare_build(p1, p2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_prepare_concurrent_scan(void *p0, void *p1, void *p2, SiftErrBuf *error), ((const SiftDerivedOps *) p0)->prepare_concurrent_scan(p1, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_progress_phase(uint64 u0, SiftErrBuf *error), sift_f2_progress_phase((int) u0); SIFT_TEST_GATE(sift_test_build_gate, 8);)
PG_LEAF(SiftStatus sift_pdl_pg_vacuum_defer(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_vacuum_defer(p0, pdl_owed_refresh_cb, NULL);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_queue_refresh(void *p0, void *p1, uint64 u0, SiftErrBuf *error), sift_f2_queue_refresh(p0, (Oid) u0, *(const SiftRefreshPolicy *) p1);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_queue_refresh_wake(void *p0, void *p1, uint64 u0, SiftErrBuf *error), sift_f2_queue_refresh_wake(p0, (Oid) u0, *(const SiftRefreshPolicy *) p1);)
PG_LEAF(SiftStatus sift_pdl_pg_catmemo_begin(uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_catmemo_begin(&pdl_derived_deps_ring);)
uint64 sift_pdl_pg_catmemo_valid(uint64 u0) { return sift_catmemo_valid(&pdl_derived_deps_ring, u0); }
PG_LEAF(SiftStatus sift_pdl_pg_register_demand_cleanup(SiftErrBuf *error),
	pdl_demand_cleanup.func = pdl_reset_demand_cb; MemoryContextRegisterResetCallback(TopTransactionContext, &pdl_demand_cleanup);
	if (!pdl_demand_subxact_reg) { sift_subxact_callback(pdl_end_demand_sub_cb, NULL); pdl_demand_subxact_reg = true; })
int32 sift_pdl_parallel_workers(const void *p0) { return RelationGetParallelWorkers((Relation) p0, -1); }
uint32 sift_pdl_proj_am(void) { return sift_catalog()->proj_am; }
uint32 sift_pdl_preagg_am(void) { return sift_catalog()->preagg_am; }
uint32 sift_pdl_scope_am(void) { return sift_catalog()->scope_am; }
uint32 sift_pdl_col_am(void) { return sift_catalog()->col_am; }
uint32 sift_pdl_tbl_am(void) { return sift_catalog()->tbl_am; }
int32 sift_pdl_refresh_threshold(void) { return sift_derived_refresh_threshold; }
uint64 sift_pdl_refresh_scale(void) { uint64 bits; memcpy(&bits, &sift_derived_refresh_scale_factor, 8); return bits; }
int32 sift_pdl_refresh_delay(void) { return sift_derived_refresh_delay; }
uint64 sift_pdl_async_maintenance(void) { return sift_async_maintenance; }
uint64 sift_pdl_maintenance_flags(void) {
	return ((AmAutoVacuumWorkerProcess() ? 1U : 0U) | (!IsUnderPostmaster ? 2U : 0U) | (RecoveryInProgress() ? 4U : 0U) | (IsSubTransaction() ? 8U : 0U) | (sift_worker_paced() ? 16U : 0U) | (sift_maint_async_enabled() ? 32U : 0U) | (sift_worker_in_queue() ? 64U : 0U) | (IsTransactionState() ? 128U : 0U));
}
int32 sift_pdl_max_maintenance_workers(void) { return max_parallel_maintenance_workers; }
uint64 sift_pdl_btree_usable(const void *p0, const void *p1) {
	Relation idx = (Relation) p0; Snapshot snap = (Snapshot) p1;
	return idx && snap && idx->rd_rel->relam == BTREE_AM_OID && idx->rd_index->indisvalid && (!idx->rd_index->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(idx->rd_indextuple->t_data), snap->xmin));
}
uint64 sift_pdl_xmin_pending(const void *p0, const void *p1) {
	Relation idx = (Relation) p0; Snapshot snap = (Snapshot) p1;
	return idx && snap && idx->rd_rel->relam == BTREE_AM_OID && idx->rd_index->indisvalid && idx->rd_index->indcheckxmin && !TransactionIdPrecedes(HeapTupleHeaderGetXmin(idx->rd_indextuple->t_data), snap->xmin);
}
uint64 sift_pdl_validation_room(const void *p0, uintptr_t p1) { const SiftDerivedListCache *c = p0; return !c->validation || !sift_mem_would_exceed(c->validation, (Size) p1); }
uint64 sift_pdl_cache_fields(const void *p0, const void *p1) {
	const SiftDerivedListCache *c = p0;
	memcpy((void **) p1, (void *[11]){(void *) &c->rs_cb, (void *) &c->entity_pk_type, (void *) &c->entity_scan, (void *) &c->entity_full, (void *) &c->last_fk, (void *) &c->btree, (void *) &c->probe_dyn[0], (void *) &c->probe_sk[0], (void *) &c->lookup_scan, (void *) &c->estate, (void *) &c->owner}, 88);
	return 1;
}
void *sift_pdl_tuple_table(const void *p0) { return &((const SiftDerivedListCache *) p0)->estate->es_tupleTable; }
size_t sift_pdl_cache_size(void) { return sizeof(SiftDerivedListCache); }
uint64 sift_pdl_integer_type(uintptr_t p0) { return sift_conn_integer_type((Oid) p0); }
int sift_pdl_list_lookup(const void *p0) { return ((const SiftColOptions *) p0)->list_lookup; }
