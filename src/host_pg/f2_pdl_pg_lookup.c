/*
 * host_pg/f2_pdl_pg_lookup.c - Thin PG C-API leaf primitives for Format 2
 * Lookup and Preagg Rust modules (`pdl_pg`).
 */
/* check-memory: allow-allocs leaf allocations follow PG query/DDL/cache context lifetime */
#include "postgres.h"
#include "core/bounds.h"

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

#include "agg/plan/rewrite.h"
#include "agg/safety.h"
#include "agg/stats.h"
#include "col/am/ffi.h"
#include "col/am/int.h"
#include "col/api/ident.h"
#include "col/api/journal.h"
#include "col/api/rel.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/lookup/ffi.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/part/vis.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/cost_synopsis.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/preagg/overlay_rs.h"
#include "col/f2/preagg/v2_int.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/float4.h"
#include "core/granule_rows.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "core/sift.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/col_delta/ffi.h"


typedef struct PdlWalkCtx {
	int32		kind;
	void	   *arg;
} PdlWalkCtx;

extern bool sift_rs_pdl_expr_walk_node(int32 kind, Node *node, void *arg);
extern Node *sift_rs_pdl_expr_mut_node(int32 kind, Node *node, void *arg);
extern bool sift_rs_pdl_is_bypass_suffix(const char *p);
extern void sift_rs_pdl_owner_cb(void *arg);

static bool pdl_expr_walk_cb(Node *node, void *ctx) {
	return sift_rs_pdl_expr_walk_node(((const PdlWalkCtx *) ctx)->kind, node, ((const PdlWalkCtx *) ctx)->arg);
}
static Node *pdl_expr_mut_cb(Node *node, void *ctx) {
	return sift_rs_pdl_expr_mut_node(((const PdlWalkCtx *) ctx)->kind, node, ((const PdlWalkCtx *) ctx)->arg);
}
static bool pdl_prior_cd_visible(void *ctx, TransactionId xmin, CommandId cid) {
	return sift_vis_inserted_cached((SiftXidCache *) ctx, xmin, cid);
}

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
		entry->context = AllocSetContextCreate(TopMemoryContext, "Sift lookup syntax", ALLOCSET_SMALL_SIZES);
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

#define PG_LEAF(signature, ...) \
    extern signature; signature { SiftStatus status; SIFT_HOST_TRY(error, status) { __VA_ARGS__ } SIFT_HOST_CATCH(); return status; }
PG_LEAF(SiftStatus sift_pdl_pg_parse_where(void *p0, void **out_p1, void **out_p2, uint64 *out_u0, SiftErrBuf *error), const char *p = p0, *end = p + strlen(p); core_yy_extra_type extra; core_yyscan_t sc = scanner_init(p, &extra, &ScanKeywords, ScanKeywordTokens);
	core_YYSTYPE tok; YYLTYPE		loc; int			kind, depth = 0; char	   *w; List	   *raw; while ((kind = core_yylex(&tok, &loc, sc)) != 0) {
	if (depth == 0 && loc > 0 && isspace((unsigned char) p[loc - 1]) && sift_rs_pdl_is_bypass_suffix(p + loc)) { end = p + loc; break; }
	depth += (kind == '(' || kind == '[') - (kind == ')' || kind == ']'); } scanner_finish(sc); w = pnstrdup(p, end - p);
	raw = pdl_raw_parse(psprintf("CREATE INDEX ON t (x) WHERE (%s\n)", w)); (*out_p1) = w; (*out_p2) = (void *) end;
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
		if (agg_unplanned_node_may_raise(expr) ||
			((IsInParallelMode() || !IsTransactionState()) && sift_rs_pdl_expr_walk_node(2, expr, NULL)))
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
PG_LEAF(SiftStatus sift_pdl_pg_expression_tree_walker(int64 i1, void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), PdlWalkCtx w = {.kind = (int32) i1, .arg = p1}; (*out_u0) = expression_tree_walker(p0, pdl_expr_walk_cb, &w);)
PG_LEAF(SiftStatus sift_pdl_pg_expression_tree_mutator(int64 i1, void *p0, void *p1, void **out_p2, SiftErrBuf *error), PdlWalkCtx w = {.kind = (int32) i1, .arg = p1}; (*out_p2) = expression_tree_mutator(p0, pdl_expr_mut_cb, &w);)
PG_LEAF(SiftStatus sift_pdl_pg_raw_expression_tree_walker(int64 i1, void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), PdlWalkCtx w = {.kind = (int32) i1, .arg = p1}; (*out_u0) = raw_expression_tree_walker(p0, pdl_expr_walk_cb, &w);)
PG_LEAF(SiftStatus sift_pdl_pg_set_opfuncid(void *p0, SiftErrBuf *error), set_opfuncid(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_set_sa_opfuncid(void *p0, SiftErrBuf *error), set_sa_opfuncid(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_expr_type(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = exprType(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_expr_collation(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = exprCollation(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_expr_typmod(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (uint64) (int64) exprTypmod(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_make_relabel_type(int64 i2, void *p0, uint64 u0, uint64 u1, void **out, SiftErrBuf *error), *out = makeRelabelType(p0, (Oid) u0, (int32) i2, (Oid) u1, COERCE_IMPLICIT_CAST);)
PG_LEAF(SiftStatus sift_pdl_pg_make_coalesce(void *p0, void *p1, void **out_p2, SiftErrBuf *error), const CoalesceExpr *c = p0; CoalesceExpr *nc = makeNode(CoalesceExpr); nc->coalescetype = c->coalescetype; nc->coalescecollid = c->coalescecollid;
	nc->args = p1; nc->location = c->location; (*out_p2) = nc;)
PG_LEAF(SiftStatus sift_pdl_pg_make_var(int64 i2, void *p0, void **out_p1, SiftErrBuf *error), Form_pg_attribute fa = TupleDescAttr(RelationGetDescr((Relation) p0), (int) i2 - 1);
	(*out_p1) = makeVar(1, (AttrNumber) i2, fa->atttypid, fa->atttypmod, fa->attcollation, 0);)
PG_LEAF(SiftStatus sift_pdl_pg_make_range_table(uint64 u0, void **out_p0, SiftErrBuf *error), RangeTblEntry *rte = makeNode(RangeTblEntry); rte->rtekind = RTE_RELATION; rte->relid = (Oid) u0; (*out_p0) = list_make1(rte);)
PG_LEAF(SiftStatus sift_pdl_pg_eval_const_expressions(void *p0, void **out, SiftErrBuf *error), *out = eval_const_expressions(NULL, p0);)
PG_LEAF(SiftStatus sift_pdl_pg_fix_opfuncids(void *p0, SiftErrBuf *error), fix_opfuncids(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_equal(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = equal(p0, p1);)
extern uint64 sift_pdl_pg_strip_relabel(void *p0);
uint64 sift_pdl_pg_strip_relabel(void *p0) { return (uintptr_t) sift_strip_relabel(p0); }
extern uint64 sift_pdl_pg_strip_relabel_const(void *p0);
uint64 sift_pdl_pg_strip_relabel_const(void *p0) { return (uintptr_t) sift_strip_relabel_const(p0); }
extern uint64 sift_pdl_pg_is_notclause(void *p0);
uint64 sift_pdl_pg_is_notclause(void *p0) { return is_notclause(p0); }
extern uint64 sift_pdl_pg_get_notclausearg(void *p0);
uint64 sift_pdl_pg_get_notclausearg(void *p0) { return (uintptr_t) get_notclausearg(p0); }
PG_LEAF(SiftStatus sift_pdl_pg_sys_cache_get_attr(int64 i1, void *p0, void **out_p1, SiftErrBuf *error), bool		isnull = false; Datum		expr = SysCacheGetAttr(INDEXRELID, ((Relation) p0)->rd_indextuple, (AttrNumber) i1, &isnull);
	char	   *raw = isnull ? NULL : TextDatumGetCString(expr); (*out_p1) = raw ? stringToNode(raw) : NULL; if (raw) pfree(raw);)
PG_LEAF(SiftStatus sift_pdl_pg_pg_class_aclcheck(uint64 u0, uint64 u1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (pg_class_aclcheck((Oid) u0, (Oid) u1, ACL_SELECT) == ACLCHECK_OK);)
PG_LEAF(SiftStatus sift_pdl_pg_attname_att_num(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (uint64) (int64) attnameAttNum(p0, p1, false);)
PG_LEAF(SiftStatus sift_pdl_pg_get_base_type(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = getBaseType((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_atttype(int64 i2, uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_atttype((Oid) u0, (AttrNumber) i2);)
PG_LEAF(SiftStatus sift_pdl_pg_get_typlen(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (uint64) (int64) get_typlen((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_typlenbyvalalign(uint64 u0, int64 *out_i2, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *error), int16		tl = 0; bool		bv = false; char		al = 0; get_typlenbyvalalign((Oid) u0, &tl, &bv, &al); (*out_i2) = tl; (*out_u1) = bv;
	(*out_u2) = (unsigned char) al;)
PG_LEAF(SiftStatus sift_pdl_pg_get_collation_isdeterministic(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_collation_isdeterministic((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_attname(int64 i2, uint64 u0, const char **out, SiftErrBuf *error), *out = get_attname((Oid) u0, (AttrNumber) i2, false);)
PG_LEAF(SiftStatus sift_pdl_pg_get_attnum(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (uint64) (int64) get_attnum((Oid) u0, p0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_opfamily_member(int64 i2, uint64 u0, uint64 u1, uint64 u2, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_opfamily_member((Oid) u0, (Oid) u1, (Oid) u2, (int16) i2);)
PG_LEAF(SiftStatus sift_pdl_pg_get_opcode(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_opcode((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_commutator(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_commutator((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_op_opfamily_strategy(uint64 u0, uint64 u1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (uint64) (int64) get_op_opfamily_strategy((Oid) u0, (Oid) u1);)
PG_LEAF(SiftStatus sift_pdl_pg_op_input_types(uint64 u0, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *error), Oid			lt = InvalidOid, rt = InvalidOid; op_input_types((Oid) u0, &lt, &rt); (*out_u1) = lt; (*out_u2) = rt;)
PG_LEAF(SiftStatus sift_pdl_pg_get_opfamily_proc(int64 i2, uint64 u0, uint64 u1, uint64 u2, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_opfamily_proc((Oid) u0, (Oid) u1, (Oid) u2, (int16) i2);)
PG_LEAF(SiftStatus sift_pdl_pg_get_opname(uint64 u0, const char **out, SiftErrBuf *error), *out = get_opname((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_func_namespace(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = get_func_namespace((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_func_name(uint64 u0, const char **out, SiftErrBuf *error), *out = get_func_name((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_builtin_internal(uint64 u0, uint64 *out_u0, SiftErrBuf *error), *out_u0 = u0; Oid			fid = (Oid) (*out_u0);
	HeapTuple	tp = OidIsValid(fid) && fid < FirstNormalObjectId ? SearchSysCache1(PROCOID, ObjectIdGetDatum(fid)) : NULL; bool		ok = false;
	if (HeapTupleIsValid(tp)) { Form_pg_proc pr = (Form_pg_proc) GETSTRUCT(tp);
	ok = pr->prolang == INTERNALlanguageId && !pr->prosecdef && pr->provolatile == PROVOLATILE_IMMUTABLE; ReleaseSysCache(tp); } (*out_u0) = ok;)
PG_LEAF(SiftStatus sift_pdl_pg_attcollation(int64 i2, void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = TupleDescAttr(RelationGetDescr((Relation) p0), (int) i2 - 1)->attcollation;)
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
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_take(void *p0, void *p1, void *p2, void *p3, uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_f2_journal_take(p0, p1, p2, u0 != 0, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_jrnl_unchanged(void *p0, void *p1, void *p2, void *p3, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_jrnl_unchanged(p0, p1, p2, p3);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_unaffected(void *p0, void *p1, void *p2, void *p3, uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_f2_journal_unaffected(p0, p1, p2, p3, u0);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_key(void *p0, void *p1, int64 *out_i2, uint64 *out_u0, SiftErrBuf *error), AttrNumber	ka = InvalidAttrNumber; (*out_u0) = sift_f2_journal_key(p0, p1, &ka); (*out_i2) = ka;)
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_dirty(void *p0, void *p1, void *p2, void *p3, void *p4, uint64 u0, uint64 u1, uint64 u2, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_f2_journal_dirty(p0, p1, p2, p3, u0, (uint32) u1, u2, p4);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_resolve(int64 i2, void *p0, void *p1, void *p2, uint64 u0, SiftErrBuf *error), *(SiftJournalIdentity *) p2 = sift_f2_journal_resolve(p0, p1, (AttrNumber) i2, u0 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_ready(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_f2_journal_ready(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_bind_lock(int64 i2, void *p0, void *p1, void *p2, void *p3, SiftErrBuf *error), *(SiftJournalIdentity *) p3 = sift_f2_journal_bind_lock(p0, p1, (AttrNumber) i2, p2);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_journal_enable(int64 i2, void *p0, void *p1, SiftErrBuf *error), sift_f2_journal_enable(p0, p1, (AttrNumber) i2);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_track_install(void *p0, void *p1, uint64 u0, SiftErrBuf *error), sift_f2_track_install(p0, p1, u0 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_drain_writers(uint64 u0, uint64 u1, SiftErrBuf *error), sift_col_drain_writers((Oid) u0, (LOCKMODE) u1);)
PG_LEAF(SiftStatus sift_pdl_pg_jrnl_on(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_jrnl_on(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_conn_relation_oid(void *p0, void *p1, uint64 u0, uint64 u1, uint64 u2, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_conn_relation_oid((Oid) u0, p0, p1, (LOCKMODE) u1, u2 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_conn_keys_free(void *p0, SiftErrBuf *error), sift_conn_keys_free(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_conn_depend(void *p0, void *p1, SiftErrBuf *error), sift_conn_depend(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_col_row_key_unique(int64 i2, void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_col_row_key_unique(p0, (AttrNumber) i2);)
PG_LEAF(SiftStatus sift_pdl_pg_agg_relid_has_rls(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = agg_relid_has_rls((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_is_index(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_col_is_index(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_is_index_oid(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_col_is_index_oid((Oid) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_track_on(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_col_track_on(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_options_row_key(void *p0, const char **out, SiftErrBuf *error), *out = sift_col_options_row_key(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_col_options_preagg(void *p0, const char **out, SiftErrBuf *error), *out = sift_col_options_preagg(p0);)
extern uint64 sift_pdl_pg_index_ready(void *p0);
uint64 sift_pdl_pg_index_ready(void *p0) { return sift_index_ready(p0); }
PG_LEAF(SiftStatus sift_pdl_pg_meta_resolve_major(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_meta_resolve_major(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_f2_def_top_key(void *p0, uint64 *out_u0, SiftErrBuf *error), const char *k = NULL; int			kl = 0; (*out_u0) = sift_f2_def_top_key(p0, &k, &kl);)
PG_LEAF(SiftStatus sift_pdl_pg_ident_take(void *p0, void *p2, void **out_p0, void **out_p1, SiftErrBuf *error), *out_p0 = p0; const char *p = (*out_p0); (*out_p1) = (void *) sift_ident_take(&p, p2); (*out_p0) = (void *) p;)
PG_LEAF(SiftStatus sift_pdl_pg_col_schema(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (uintptr_t) sift_col_rel(p0)->schema;)
PG_LEAF(SiftStatus sift_pdl_pg_col_options(void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = (uintptr_t) sift_col_options(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_depend_scan_begin(void *p0, uint64 u0, uint64 u1, SiftErrBuf *error), sift_depend_scan_begin(p0, RelationRelationId, (Oid) u0, u1 != 0);)
PG_LEAF(SiftStatus sift_pdl_pg_depend_scan_next(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_depend_scan_next(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_depend_scan_end(void *p0, SiftErrBuf *error), sift_depend_scan_end(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_dependencies(void *p0, void *p1, SiftErrBuf *error), Relation	idx = p0, cat = table_open(DependRelationId, RowExclusiveLock); ScanKeyData keys[2]; SysScanDesc sc; HeapTuple	tup;
	ScanKeyInit(&keys[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
	ScanKeyInit(&keys[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(idx)));
	sc = systable_beginscan(cat, DependDependerIndexId, true, NULL, 2, keys); while (HeapTupleIsValid(tup = systable_getnext(sc))) {
	Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);
	if (d->refclassid == RelationRelationId && d->deptype == DEPENDENCY_NORMAL && d->objsubid == 0 && d->refobjid != idx->rd_index->indrelid && (d->refobjsubid > 0 || (p1 && sift_rs_pdl_expr_walk_node(99, (Node *) (uintptr_t) d->refobjid, p1))))
	sift_cat_delete(cat, &tup->t_self); } systable_endscan(sc); table_close(cat, RowExclusiveLock);)
PG_LEAF(SiftStatus sift_pdl_pg_object_address_set(int64 i2, void *p0, void *p1, uint64 u0, uint64 u1, uint64 u2, SiftErrBuf *error), ObjectAddress from, to; ObjectAddressSet(from, RelationRelationId, (Oid) u0); if (u2 == 0) { if (i2 > 0)
	ObjectAddressSubSet(to, RelationRelationId, (Oid) u1, (AttrNumber) i2); else ObjectAddressSet(to, RelationRelationId, (Oid) u1);
	sift_depend(&from, &to, DEPENDENCY_NORMAL); } else sift_depend_expr(&from, p0, p1, DEPENDENCY_NORMAL);)
PG_LEAF(SiftStatus sift_pdl_pg_find_options(uint64 u0, void **out_p0, void **out_p1, SiftErrBuf *error), const char *lk = NULL, *un = NULL; foreach_ptr(DefElem, opt, untransformRelOptions((Datum) u0)) { if (strcmp(opt->defname, "list_lookup") == 0)
	lk = defGetString(opt); else if (strcmp(opt->defname, "unnest") == 0) un = defGetString(opt); } (*out_p0) = (void *) lk; (*out_p1) = (void *) un;)
PG_LEAF(SiftStatus sift_pdl_pg_am_col_amoptions(uint64 u0, void **out_p0, SiftErrBuf *error), const SiftColOptions *old = (const SiftColOptions *) am_col_amoptions((Datum) u0, false);
	(*out_p0) = (void *) (old && old->track_changes ? GET_STRING_RELOPTION(old, track_changes) : "auto");)
PG_LEAF(SiftStatus sift_pdl_pg_register_snapshot(void *p0, void **out, SiftErrBuf *error), *out = RegisterSnapshot(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_get_latest_snapshot(void **out, SiftErrBuf *error), *out = GetLatestSnapshot();)
PG_LEAF(SiftStatus sift_pdl_pg_active_snapshot_set(void **out, SiftErrBuf *error), *out = (ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot());)
#ifdef SIFT_TESTING
PG_LEAF(SiftStatus sift_pdl_pg_get_active_snapshot(void **out, SiftErrBuf *error), *out = GetActiveSnapshot();)
#endif
extern uint64 sift_pdl_pg_isolation_is_serializable(void);
uint64 sift_pdl_pg_isolation_is_serializable(void) { return IsolationIsSerializable(); }
PG_LEAF(SiftStatus sift_pdl_pg_table_beginscan(void *p0, void *p1, void **out, SiftErrBuf *error), *out = sift_table_beginscan(p0, p1, 0, NULL);)
PG_LEAF(SiftStatus sift_pdl_pg_table_scan_getnextslot(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = table_scan_getnextslot(p0, ForwardScanDirection, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_table_endscan(void *p0, SiftErrBuf *error), table_endscan(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_table_slot_create(void *p0, void *p1, void **out, SiftErrBuf *error), *out = table_slot_create(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_exec_drop_single_tuple_table_slot(void *p0, SiftErrBuf *error), ExecDropSingleTupleTableSlot(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_exec_clear_tuple(void *p0, SiftErrBuf *error), ExecClearTuple(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_slot_getattr(int64 i2, void *p0, uint64 *out_u0, uint64 *out_u1, SiftErrBuf *error), bool		isnull = false; (*out_u0) = slot_getattr(p0, (AttrNumber) i2, &isnull); (*out_u1) = isnull;)
PG_LEAF(SiftStatus sift_pdl_pg_toast_raw_datum_size(uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = toast_raw_datum_size((Datum) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_datum_get_text_pp(uint64 u0, void **out_p0, void **out_p1, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *error), text	   *t = DatumGetTextPP((Datum) u0); (*out_p0) = t; (*out_p1) = VARDATA_ANY(t); (*out_u1) = VARSIZE_ANY_EXHDR(t);
	(*out_u2) = (Pointer) t != DatumGetPointer((Datum) u0);)
PG_LEAF(SiftStatus sift_pdl_pg_cstring_to_text_with_len(void *p0, uint64 u0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = PointerGetDatum(cstring_to_text_with_len(p0, (int) u0));)
PG_LEAF(SiftStatus sift_pdl_pg_construct_array(int64 i2, int64 i3, void *p0, uint64 u0, uint64 u1, uint64 u2, void **out, SiftErrBuf *error), *out = construct_array(p0, (int) i2, (Oid) u0, (int) i3, u1 != 0, (char) u2);)
PG_LEAF(SiftStatus sift_pdl_pg_ixscan_init2(int64 i2, int64 i3, void *p0, void *p1, void *p2, void *p3, SiftErrBuf *error), sift_ixscan_init2(p0, p1, p2, p3, 1, (AttrNumber) i2, (AttrNumber) i3);)
PG_LEAF(SiftStatus sift_pdl_pg_ixscan_rescan(void *p0, void *p1, SiftErrBuf *error), sift_ixscan_rescan(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_ixscan_next(void *p0, uint64 *out_u0, uint64 *out_u1, uint64 *out_u2, uint64 *out_u3, uint64 *out_u4, SiftErrBuf *error), Datum		v0 = 0, v1 = 0; bool		n0 = false, n1 = false; (*out_u0) = sift_ixscan_next(p0, &v0, &n0, &v1, &n1); (*out_u1) = v0; (*out_u2) = n0;
	(*out_u3) = v1; (*out_u4) = n1;)
PG_LEAF(SiftStatus sift_pdl_pg_index_beginscan(int64 i2, void *p0, void *p1, void *p2, void **out_p3, SiftErrBuf *error), (*out_p3) = sift_index_beginscan(p0, p1, p2, (int) i2);)
PG_LEAF(SiftStatus sift_pdl_pg_index_rescan(int64 i2, void *p0, void *p1, SiftErrBuf *error), index_rescan(p0, p1, (int) i2, NULL, 0);)
PG_LEAF(SiftStatus sift_pdl_pg_index_getnext_slot(void *p0, void *p1, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = index_getnext_slot(p0, ForwardScanDirection, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_index_endscan(void *p0, SiftErrBuf *error), index_endscan(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_scan_key_entry_initialize(int64 i2, int64 i3, void *p0, uint64 u0, uint64 u1, uint64 u2, uint64 u3, SiftErrBuf *error), ScanKeyEntryInitialize(p0, (int) i2, (AttrNumber) i3, BTEqualStrategyNumber, (Oid) u0, (Oid) u1, (RegProcedure) u2, (Datum) u3);)
PG_LEAF(SiftStatus sift_pdl_pg_hash_create(int64 i2, void *p0, void *p1, uint64 u0, uint64 u1, void **out_p2, SiftErrBuf *error), HASHCTL		ctl = {.keysize = (Size) u0, .entrysize = (Size) u1, .hcxt = p1};
	(*out_p2) = hash_create(p0, (long) i2, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);)
PG_LEAF(SiftStatus sift_pdl_pg_hash_search(int64 i2, void *p0, void *p1, void **out_p2, uint64 *out_u0, SiftErrBuf *error), bool		found = false; (*out_p2) = hash_search(p0, p1, (HASHACTION) i2, &found); (*out_u0) = found;)
extern uint64 sift_pdl_pg_hash_get_num_entries(void *p0);
uint64 sift_pdl_pg_hash_get_num_entries(void *p0) { return hash_get_num_entries(p0); }
PG_LEAF(SiftStatus sift_pdl_pg_create_executor_state(void **out, SiftErrBuf *error), *out = CreateExecutorState();)
PG_LEAF(SiftStatus sift_pdl_pg_exec_init_qual(void *p0, void **out, SiftErrBuf *error), *out = ExecInitQual(p0, NULL);)
PG_LEAF(SiftStatus sift_pdl_pg_get_per_tuple_expr_context(void *p0, void *p1, void *p2, uint64 *out_u0, SiftErrBuf *error), ExprContext *ec = GetPerTupleExprContext((EState *) p0); ResetExprContext(ec); ec->ecxt_scantuple = p1; (*out_u0) = ExecQual(p2, ec);)
PG_LEAF(SiftStatus sift_pdl_pg_exec_reset_tuple_table(void *p0, SiftErrBuf *error), ExecResetTupleTable(((EState *) p0)->es_tupleTable, false); FreeExecutorState(p0);)
PG_LEAF(SiftStatus sift_pdl_pg_relation_get_index_attr_bitmap(void *p0, const void **out, SiftErrBuf *error), *out = RelationGetIndexAttrBitmap(p0, INDEX_ATTR_BITMAP_PRIMARY_KEY);)
PG_LEAF(SiftStatus sift_pdl_pg_eval_qual(void *p0, void *p1, uint64 u0, SiftErrBuf *error), Oid			uid; int			sec, nest; bool		pushed = !ActiveSnapshotSet(); GetUserIdAndSecContext(&uid, &sec);
	SetUserIdAndSecContext((Oid) u0, sec | SECURITY_LOCAL_USERID_CHANGE | SECURITY_RESTRICTED_OPERATION); nest = NewGUCNestLevel(); RestrictSearchPath();
	if (pushed) PushActiveSnapshot(p0); PG_TRY(); { sift_rs_pdl_owner_cb(p1); } PG_FINALLY(); { if (pushed) PopActiveSnapshot(); AtEOXact_GUC(false, nest);
	SetUserIdAndSecContext(uid, sec); } PG_END_TRY();)
PG_LEAF(SiftStatus sift_pdl_pg_datum_estimate_space(int64 i2, uint64 u0, uint64 u2, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = datumEstimateSpace((Datum) u0, false, u2 != 0, (int) i2);)
PG_LEAF(SiftStatus sift_pdl_pg_datum_serialize(int64 i2, void *p0, uint64 u0, uint64 u1, void **out_p0, SiftErrBuf *error), *out_p0 = p0; char	   *ptr = (*out_p0); datumSerialize((Datum) u0, false, u1 != 0, (int) i2, &ptr); (*out_p0) = ptr;)
PG_LEAF(SiftStatus sift_pdl_pg_datum_restore(void *p0, void **out_p0, uint64 *out_u0, SiftErrBuf *error), *out_p0 = p0; char	   *ptr = (*out_p0); bool		isnull = false; (*out_u0) = datumRestore(&ptr, &isnull); (*out_p0) = ptr;)
PG_LEAF(SiftStatus sift_pdl_pg_mem_init(int64 i2, int64 i3, void *p0, void *p1, void *p2, uint64 u0, uint64 u1, SiftErrBuf *error), sift_mem_init(p0, p1, p2, u0 != 0, (int) u1, (int) i2, (int) i3);)
PG_LEAF(SiftStatus sift_pdl_pg_mem_generation_create(void *p0, void *p1, void **out, SiftErrBuf *error), *out = sift_mem_generation_create(p0, p1);)
PG_LEAF(SiftStatus sift_pdl_pg_commit_memory(void *p0, uint64 u0, SiftErrBuf *error), SiftMemGrant *g = palloc0(sizeof(*g)); sift_mem_commit(g, p0, u0);)
PG_LEAF(SiftStatus sift_pdl_pg_pag_sample_distinct(int64 i2, int64 i3, void *p0, uint64 *out_u0, SiftErrBuf *error), (*out_u0) = sift_pag_sample_distinct(p0, (int) i2, (int) i3);)
PG_LEAF(SiftStatus sift_pdl_pg_parse_select(void *p0, void **out_p1, SiftErrBuf *error), List	   *raw = pdl_raw_parse(psprintf("SELECT %s", (const char *) p0)); (*out_p1) = NULL;
	if (list_length(raw) == 1 && IsA(linitial_node(RawStmt, raw)->stmt, SelectStmt)) {
	SelectStmt *sel = castNode(SelectStmt, linitial_node(RawStmt, raw)->stmt);
	if (sel->targetList != NIL && sel->op == SETOP_NONE && sel->fromClause == NIL && !sel->whereClause && !sel->limitCount && !sel->limitOffset && sel->groupClause == NIL && !sel->havingClause && sel->sortClause == NIL && !sel->intoClause && !sel->withClause && sel->lockingClause == NIL && sel->distinctClause == NIL && sel->windowClause == NIL)
	(*out_p1) = sel->targetList; })
PG_LEAF(SiftStatus sift_pdl_pg_agg_date_trunc_source(void *p0, int64 *out_i1, void **out_p1, SiftErrBuf *error), int64		stride = 0; (*out_p1) = (void *) sift_agg_date_trunc_source(p0, &stride); (*out_i1) = stride;)
PG_LEAF(SiftStatus sift_pdl_pg_const_literal(void *p0, void *p1, SiftErrBuf *error), const Const *c = p0; SiftCondLiteral lit = {0}; if (!c->constisnull) { if (c->consttype == BOOLOID)
	lit = (SiftCondLiteral) {.kind = SIFT_LIT_BOOL, .i = DatumGetBool(c->constvalue)};
	else if (c->consttype == INT2OID || c->consttype == INT4OID || c->consttype == INT8OID)
	lit = (SiftCondLiteral) {.kind = SIFT_LIT_INT, .i = c->consttype == INT8OID ? DatumGetInt64(c->constvalue) : c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt16(c->constvalue)};
	else if (c->consttype == DATEOID || c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID)
	lit = (SiftCondLiteral) {.kind = SIFT_LIT_TEMPORAL, .i = c->consttype == DATEOID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue)};
	else if (c->consttype == FLOAT4OID || c->consttype == FLOAT8OID)
	lit = (SiftCondLiteral) {.kind = SIFT_LIT_FLOAT, .f = c->consttype == FLOAT4OID ? sift_f4_datum_wide(c->constvalue) : DatumGetFloat8(c->constvalue)};
	else if (c->consttype == TEXTOID || c->consttype == VARCHAROID || c->consttype == BPCHAROID) { const text *txt = DatumGetTextPP(c->constvalue);
	lit = (SiftCondLiteral) {.kind = SIFT_LIT_TEXT, .s = VARDATA_ANY(txt), .len = VARSIZE_ANY_EXHDR(txt)}; } } *(SiftCondLiteral *) p1 = lit;)
PG_LEAF(SiftStatus sift_pdl_pg_cdi_gran_remaps(void *p0, void *p1, uint64 u0, uint64 *out_u1, SiftErrBuf *error), const SiftF2GranOffer *o = p0; uint16	   *buf = p1, cap = (uint16) u0; { const SiftColDeltaGranMap *gm = o->vis == SIFT_GVIS_HEAP ? o->patch : NULL;
	uint16		n = 0; if (o->px && (o->pend_hit || sift_cdi_gran_remaps(gm))) { uint64	   *tids = sift_cdi_read_tids(o->rel, o->part, o->gd - o->g, o->g, gm);
	for (uint16 r = 0; r < o->gd->nrows && n <= cap; r++) if (sift_pdel_idx_has(o->px, tids[r])) { if (n < cap) buf[n] = r; n++; } pfree(tids); }
	(*out_u1) = n; })
PG_LEAF(SiftStatus sift_pdl_pg_vis_inserted(void *p0, void *p1, uint64 u0, int64 *out_i2, SiftErrBuf *error), const SiftF2GranOffer *o = p0; uint16	   *buf = p1, cap = (uint16) u0; { int			n = 0; if ((o->gd->flags & SIFT_GDESC_ALL_FROZEN) != 0) n = 0;
	else if ((o->gd->flags & SIFT_GDESC_SINGLE_XACT) != 0)
	n = sift_vis_inserted(XidFromFullTransactionId(o->gd->min_xid), o->gd->single_cmin, o->snap) ? 0 : -1; else {
	SiftRowVer *vers = sift_part_read_vers(o->rel, o->part, o->gd - o->g, o->g); if (vers) { SiftXidCache xc; sift_xid_cache_init(&xc, o->snap);
	for (uint16 r = 0; r < o->gd->nrows; r++) if (!sift_vis_inserted_cached(&xc, vers[r].xmin, vers[r].cmin)) { if (n >= cap) { n = -1; break; }
	buf[n++] = r; } pfree(vers); } } (*out_i2) = n; })
PG_LEAF(SiftStatus sift_pdl_pg_tbl_f2_vis_begin(void *p0, void *p1, void *p2, void *p3, uint64 u0, uint64 u1, uint64 u2, uint64 u3, void **out_p4, SiftErrBuf *error), SiftTblVis	vis; SiftColDeltaPrune pr = {.part_gen = u0, .attnum_bloom = u1}; sift_tbl_f2_vis_begin(&vis, p0, p3);
	(*out_p4) = sift_col_delta_load_map_pruned(p0, p1, p2, &pr, (uint32) u2, &vis, u3, NULL);)
PG_LEAF(SiftStatus sift_pdl_pg_col_delta_read_captured_chain(void *p0, void *p1, void *p2, void *p3, void *p4, void *p5, void *p6, uint64 u0, uint64 u1, uint64 u2, uint64 u3, uint64 u4, void **out_p7, SiftErrBuf *error), SiftColDeltaPrune pr = {.part_gen = u0, .attnum_bloom = u1}; SiftColDeltaChain chain; SiftXidCache xc; SiftColDeltaOps ops;
	SiftColDeltaPartMap *map = NULL; const char *why = NULL; SiftPreaggCdDigest app = *(const SiftPreaggCdDigest *) p6;
	if (sift_col_delta_read_captured_chain(p0, p1, p2, u2, &pr, &chain)) { sift_xid_cache_init(&xc, p3);
	sift_col_delta_ops_make(&ops, &xc, pdl_prior_cd_visible);
	map = sift_col_delta_build_gran_map_at_cut(&chain, u0, (uint32) u3, (uint32) u4, app.delta_cut, &ops, &why);
	if (why || !map || !sift_preagg_cd_equal(sift_preagg_cd_granule_digest(sift_col_delta_gran_map(map, (uint32) u4), u1, p4, p5), app)) {
	sift_col_delta_part_map_free(map); map = NULL; } } (*out_p7) = map;)
PG_LEAF(SiftStatus sift_pdl_pg_decode_dv(void *p0, void *p1, uint64 u0, uint64 u1, uint64 u2, void **out_p3, void **out_p4, SiftErrBuf *error), SiftDvHorizon hz; const char *why = NULL; sift_dvd_horizon_open(&hz);
	(*out_p4) = sift_dvd_deserialize_packed(p0, u0, u1, (uint32) u2, p1, &hz.ops, &why); (*out_p3) = (void *) why;)
PG_LEAF(SiftStatus sift_pdl_pg_serialize_dv(void *p0, void **out_p1, uint64 *out_u0, SiftErrBuf *error), SiftDvHorizon hz; uint32		len = 0; sift_dvd_horizon_open(&hz); (*out_p1) = sift_dvd_serialize(p0, &hz.ops, &len); (*out_u0) = len;)
PG_LEAF(SiftStatus sift_pdl_pg_serialize_dv_chain(void *p0, void *p1, void **out_p2, uint64 *out_u0, SiftErrBuf *error), SiftDvHorizon hz; uint64		len = 0; sift_dvd_horizon_open(&hz); (*out_p2) = sift_dvd_serialize_packed(p0, p1, &hz.ops, &len); (*out_u0) = len;)
PG_LEAF(SiftStatus sift_pdl_pg_read_dv(void *p0, void *p1, uint64 u0, uint64 u1, uint64 u2, void **out_p2, SiftErrBuf *error), SiftDvHorizon hz; const char *why = NULL; sift_dvd_horizon_open(&hz);
	(*out_p2) = (void *) sift_dvd_deserialize(p0, (uint32) u0, u1, u2, p1, &hz.ops, &why);)
PG_LEAF(SiftStatus sift_pdl_pg_pgstat_count_index_scan(void *p0, SiftErrBuf *error), pgstat_count_index_scan((Relation) p0);)
PG_LEAF(SiftStatus sift_pdl_pg_stat_add(int64 i2, int64 i3, SiftErrBuf *error), sift_stat_add((SiftStat) i2, i3);)
extern uint64 sift_pdl_pg_f24_cost_synopsis_write_allowed(void);
uint64 sift_pdl_pg_f24_cost_synopsis_write_allowed(void) { return sift_f24_cost_synopsis_write_allowed(); }
extern uint64 sift_pdl_pg_f25_write_allowed(void);
uint64 sift_pdl_pg_f25_write_allowed(void) { return sift_f25_write_allowed(); }
extern uint64 sift_pdl_pg_f2_granule_rows(void);
uint64 sift_pdl_pg_f2_granule_rows(void) { return sift_f2_granule_rows(); }
extern uint64 sift_pdl_pg_preagg_decl_disabled(const char *p0);
uint64 sift_pdl_pg_preagg_decl_disabled(const char *p0) { return sift_preagg_decl_disabled(p0); }

extern uint64 sift_pdl_node_tag(const void *p0);
uint64 sift_pdl_node_tag(const void *p0) { const Node *n = p0; if (!n) return 0; return IsA(n, Var) ? 1 : IsA(n, Const) ? 2 : IsA(n, Param) ? 3 : IsA(n, SubLink) ? 4 : IsA(n, RelabelType) ? 5 : IsA(n, NullTest) ? 6 : IsA(n, BooleanTest) ? 7 : IsA(n, BoolExpr) ? 8 : IsA(n, CoalesceExpr) ? 9 : (IsA(n, CaseExpr) || IsA(n, CaseWhen) || IsA(n, ArrayExpr) || IsA(n, List)) ? 10 : IsA(n, FuncExpr) ? 11 : (IsA(n, OpExpr) || IsA(n, DistinctExpr) || IsA(n, NullIfExpr)) ? 12 : IsA(n, ScalarArrayOpExpr) ? 13 : IsA(n, ColumnRef) ? 14 : IsA(n, FuncCall) ? 15 : IsA(n, A_Const) ? 16 : IsA(n, A_Expr) ? 17 : IsA(n, ResTarget) ? 18 : IsA(n, String) ? 19 : 99; }
extern uint64 sift_pdl_var(const void *p0, const void *p1);
uint64 sift_pdl_var(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[4]) {((const Var *) n)->varno, ((const Var *) n)->varlevelsup, (uint64) (int64) ((const Var *) n)->varattno, ((const Var *) n)->vartype}, 32); return 1; }
extern uint64 sift_pdl_constant(const void *p0, const void *p1);
uint64 sift_pdl_constant(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[5]) {((const Const *) n)->consttype, ((const Const *) n)->constisnull, ((const Const *) n)->constvalue, (uint64) (int64) ((const Const *) n)->constlen, ((const Const *) n)->constbyval}, 40); return 1; }
extern void * sift_pdl_relabel(const void *p0);
void * sift_pdl_relabel(const void *p0) { const Node *n = p0; if (!n) return 0; return ((const RelabelType *) n)->arg; }
extern uint64 sift_pdl_null_test(const void *p0, const void *p1);
uint64 sift_pdl_null_test(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[3]) {(uintptr_t) ((const NullTest *) n)->arg, ((const NullTest *) n)->argisrow, ((const NullTest *) n)->nulltesttype == IS_NULL ? 0 : 1}, 24); return 1; }
extern uint64 sift_pdl_bool_test(const void *p0, const void *p1);
uint64 sift_pdl_bool_test(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[2]) {(uintptr_t) ((const BooleanTest *) n)->arg, ((const BooleanTest *) n)->booltesttype == IS_TRUE ? 1 : ((const BooleanTest *) n)->booltesttype == IS_FALSE ? 2 : 0}, 16); return 1; }
extern uint64 sift_pdl_bool_expr(const void *p0, const void *p1);
uint64 sift_pdl_bool_expr(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[2]) {((const BoolExpr *) n)->boolop == AND_EXPR, (uintptr_t) ((const BoolExpr *) n)->args}, 16); return 1; }
extern uint64 sift_pdl_coalesce(const void *p0, const void *p1);
uint64 sift_pdl_coalesce(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[3]) {(uintptr_t) ((const CoalesceExpr *) n)->args, ((const CoalesceExpr *) n)->coalescetype, ((const CoalesceExpr *) n)->coalescecollid}, 24); return 1; }
extern uint64 sift_pdl_function(const void *p0, const void *p1);
uint64 sift_pdl_function(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[2]) {((const FuncExpr *) n)->funcid, (uintptr_t) ((const FuncExpr *) n)->args}, 16); return 1; }
extern uint64 sift_pdl_operator(const void *p0, const void *p1);
uint64 sift_pdl_operator(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[4]) {((const OpExpr *) n)->opno, ((const OpExpr *) n)->opfuncid, ((const OpExpr *) n)->inputcollid, (uintptr_t) ((const OpExpr *) n)->args}, 32); return 1; }
extern uint64 sift_pdl_scalar_op(const void *p0, const void *p1);
uint64 sift_pdl_scalar_op(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[2]) {((const ScalarArrayOpExpr *) n)->opfuncid, (uintptr_t) ((const ScalarArrayOpExpr *) n)->args}, 16); return 1; }
extern const void * sift_pdl_column_fields(const void *p0);
const void * sift_pdl_column_fields(const void *p0) { const Node *n = p0; if (!n) return 0; return ((const ColumnRef *) n)->fields; }
extern uint64 sift_pdl_func_call(const void *p0, const void *p1);
uint64 sift_pdl_func_call(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; const FuncCall *f = (const FuncCall *) n;

			memcpy(o, (uint64[4]) {(uintptr_t) f->funcname, (uintptr_t) f->args, (uintptr_t) f->agg_filter, (f->over != NULL ? 1U : 0U) | (f->agg_order != NIL ? 2U : 0U) | (f->func_variadic ? 4U : 0U) | (f->agg_within_group ? 8U : 0U) | (f->agg_star ? 16U : 0U) | (f->agg_distinct ? 32U : 0U)}, 32); return 1; }
extern uint64 sift_pdl_literal(const void *p0, const void *p1);
uint64 sift_pdl_literal(const void *p0, const void *p1) { const Node *n = p0; if (!n) return 0; const A_Const *c = (const A_Const *) n;
			SiftCondLiteral *lit = (SiftCondLiteral *) p1;

			memset(lit, 0, sizeof(*lit));
			if (!c->isnull) {
				union ValUnion v = c->val;

				if (IsA(&v, Integer))
					*lit = (SiftCondLiteral) {.kind = SIFT_LIT_INT, .i = intVal(&v)};
				else if (IsA(&v, Boolean))
					*lit = (SiftCondLiteral) {.kind = SIFT_LIT_BOOL, .i = boolVal(&v)};
				else if (IsA(&v, Float))
					*lit = (SiftCondLiteral) {.kind = SIFT_LIT_NUMERAL, .f = floatVal(&v), .s = v.fval.fval, .len = strlen(v.fval.fval)};
				else if (IsA(&v, String))
					*lit = (SiftCondLiteral) {.kind = SIFT_LIT_TEXT, .s = strVal(&v), .len = strlen(strVal(&v))};
			} return 1; }
extern uint64 sift_pdl_raw_expr(const void *p0, const void *p1);
uint64 sift_pdl_raw_expr(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[4]) {((const A_Expr *) n)->kind == AEXPR_OP, (uintptr_t) ((const A_Expr *) n)->name, (uintptr_t) ((const A_Expr *) n)->lexpr, (uintptr_t) ((const A_Expr *) n)->rexpr}, 32); return 1; }
extern uint64 sift_pdl_target(const void *p0, const void *p1);
uint64 sift_pdl_target(const void *p0, const void *p1) { const Node *n = p0; uint64 *o = (uint64 *) p1; if (!n) return 0; memcpy(o, (uint64[2]) {(uintptr_t) ((const ResTarget *) n)->name, (uintptr_t) ((const ResTarget *) n)->val}, 16); return 1; }
extern const char * sift_pdl_string(const void *p0);
const char * sift_pdl_string(const void *p0) { const Node *n = p0; if (!n) return 0; return strVal(unconstify(Node *, n)); }
extern uint64 sift_pdl_snapshot(const void *p0, const void *p1);
uint64 sift_pdl_snapshot(const void *p0, const void *p1) { memcpy((uint64 *) p1, (uint64[4]) {((const Snapshot) p0)->snapshot_type == SNAPSHOT_MVCC, ((const Snapshot) p0)->snapXactCompletionCount, ((const Snapshot) p0)->curcid, ((const Snapshot) p0)->xmin}, 32); return 1; }
extern uint64 sift_pdl_btree_usable(const void *p0, const void *p1);
uint64 sift_pdl_btree_usable(const void *p0, const void *p1) { return sift_derived_btree_usable((Relation) p0, (Snapshot) p1); }
extern uint64 sift_pdl_xmin_pending(const void *p0, const void *p1);
uint64 sift_pdl_xmin_pending(const void *p0, const void *p1) { return sift_derived_btree_xmin_pending((Relation) p0, (Snapshot) p1); }
extern uint64 sift_pdl_has_predicate(const void *p0);
uint64 sift_pdl_has_predicate(const void *p0) { return sift_derived_has_index_predicate((Relation) p0); }
extern uint64 sift_pdl_no_expr(const void *p0);
uint64 sift_pdl_no_expr(const void *p0) { return heap_attisnull(((const Relation) p0)->rd_indextuple, Anum_pg_index_indexprs, NULL); }
extern uint64 sift_pdl_validation_room(const void *p0, uintptr_t p1);
uint64 sift_pdl_validation_room(const void *p0, uintptr_t p1) { return sift_validation_room((SiftDerivedListCache *) p0, (Size) p1); }
extern uint64 sift_pdl_cache_room(const void *p0, uintptr_t p1);
uint64 sift_pdl_cache_room(const void *p0, uintptr_t p1) { return sift_derived_cache_room((MemoryContext) p0, (Size) p1, DERIVED_DICT_BYTES + (UINT64CONST(4) << 20)); }
extern void * sift_pdl_chunk_context(const void *p0);
void * sift_pdl_chunk_context(const void *p0) { return GetMemoryChunkContext(unconstify(void *, p0)); }
extern uint32 sift_pdl_hash_bytes(const void *p0, uintptr_t p1);
uint32 sift_pdl_hash_bytes(const void *p0, uintptr_t p1) { return hash_bytes((const unsigned char *) p0, (int) p1); }
extern uint64 sift_pdl_popcount(const void *p0, uintptr_t p1);
uint64 sift_pdl_popcount(const void *p0, uintptr_t p1) { return pg_popcount((const char *) p0, (int) p1); }
extern uint64 sift_pdl_interval(uintptr_t p0, const void *p1);
uint64 sift_pdl_interval(uintptr_t p0, const void *p1) { const Interval *iv = DatumGetIntervalP((Datum) p0);

			memcpy((int64 *) p1, (int64[3]) {iv->month, iv->day, iv->time}, 24); return 1; }
extern uint64 sift_pdl_cache_fields(const void *p0, const void *p1);
uint64 sift_pdl_cache_fields(const void *p0, const void *p1) { const SiftDerivedListCache *c = p0;

			memcpy((void **) p1, (void *[11]) {(void *) &c->rs_cb, (void *) &c->entity_pk_type, (void *) &c->entity_scan, (void *) &c->entity_full, (void *) &c->last_fk, (void *) &c->btree, (void *) &c->probe_dyn[0], (void *) &c->probe_sk[0], (void *) &c->lookup_scan, (void *) &c->estate, (void *) &c->owner}, 88); return 1; }
extern uint64 sift_pdl_scan_key(const void *p0, const void *p1);
uint64 sift_pdl_scan_key(const void *p0, const void *p1) { const ScanKeyData *sk = p0;

			memcpy((uint64 *) p1, (uint64[5]) {(uint64) (int64) sk->sk_attno, sk->sk_subtype, sk->sk_collation, sk->sk_func.fn_oid, sk->sk_argument}, 40); return 1; }
extern uint64 sift_pdl_scan_argument(const void *p0, uintptr_t p1);
uint64 sift_pdl_scan_argument(const void *p0, uintptr_t p1) { ((ScanKeyData *) p0)->sk_argument = (Datum) p1; return 1; }
extern void * sift_pdl_tuple_table(const void *p0);
void * sift_pdl_tuple_table(const void *p0) { return &((const SiftDerivedListCache *) p0)->estate->es_tupleTable; }
extern size_t sift_pdl_scan_key_size(void);
size_t sift_pdl_scan_key_size(void) { return sizeof(ScanKeyData); }
extern size_t sift_pdl_cache_size(void);
size_t sift_pdl_cache_size(void) { return sizeof(SiftDerivedListCache); }
extern uint64 sift_pdl_integer_type(uintptr_t p0);
uint64 sift_pdl_integer_type(uintptr_t p0) { return sift_conn_integer_type((Oid) p0); }
extern int sift_pdl_list_lookup(const void *p0);
int sift_pdl_list_lookup(const void *p0) { return ((const SiftColOptions *) p0)->list_lookup; }
