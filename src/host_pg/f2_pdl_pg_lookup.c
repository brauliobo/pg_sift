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
#include "utils/hsearch.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/varlena.h"

#include "agg/plan/rewrite.h"
#include "agg/safety.h"
#include "agg/stats.h"
#include "col/am/conn_route.h"
#include "col/am/int.h"
#include "col/api/ident.h"
#include "col/api/journal.h"
#include "col/api/rel.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/delvec_v2.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/lookup/impact.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "col/f2/part/vis.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/cond_stream.h"
#include "col/f2/preagg/cost_synopsis.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/elem.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/overlay_rs.h"
#include "col/f2/preagg/path.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/store/schema.h"
#include "col/kll.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/depend.h"
#include "core/errctx.h"
#include "core/f2/meta.h"
#include "core/float4.h"
#include "core/granule_rows.h"
#include "core/hash.h"
#include "core/inspect.h"
#include "core/limits.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"
#include "core/restrict.h"
#include "core/sift.h"
#include "core/steps.h"
#include "core/subxact.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/io.h"

typedef struct SiftPdlArgs {
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} SiftPdlArgs;

typedef struct PdlWalkCtx {
	int32		kind;
	void	   *arg;
} PdlWalkCtx;

extern SiftStatus sift_pdl_leaf_b_op(uint32 op, SiftPdlArgs *a, SiftErrBuf *err);
extern uint64 sift_pdl_leaf_b_query(uint32 op, const void *p0, const void *p1, int64 i0);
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

/* ---- 1. Lookup parser/AST/SecContext/catalog leaves (op 1..2) ---- */
static void leaf_b_lookup_ddl(uint32 op, SiftPdlArgs *a) {
	int64		s = a->i[0], m = a->i[1];

	if (op == 1) {
		if (s == 0) {
			const char *p = a->p[0], *end = p + strlen(p);
			core_yy_extra_type extra;
			core_yyscan_t sc = scanner_init(p, &extra, &ScanKeywords, ScanKeywordTokens);
			core_YYSTYPE tok;
			YYLTYPE		loc;
			int			kind, depth = 0;
			char	   *w;
			List	   *raw;

			while ((kind = core_yylex(&tok, &loc, sc)) != 0) {
				if (depth == 0 && loc > 0 && isspace((unsigned char) p[loc - 1]) && sift_rs_pdl_is_bypass_suffix(p + loc)) {
					end = p + loc;
					break;
				}
				depth += (kind == '(' || kind == '[') - (kind == ')' || kind == ']');
			}
			scanner_finish(sc);
			w = pnstrdup(p, end - p);
			raw = raw_parser(psprintf("CREATE INDEX ON t (x) WHERE (%s\n)", w), RAW_PARSE_DEFAULT);
			a->p[1] = w;
			a->p[2] = (void *) end;
			a->u[0] = list_length(raw) == 1 && IsA(linitial_node(RawStmt, raw)->stmt, IndexStmt);
		} else if (s == 1) {
			Relation	idx = a->p[0], lk = a->p[1];
			Oid			uid;
			int			sec, nest;
			List	   *cols = NIL, *qual = NIL;

			GetUserIdAndSecContext(&uid, &sec);
			SetUserIdAndSecContext(idx->rd_rel->relowner, sec | SECURITY_LOCAL_USERID_CHANGE | SECURITY_RESTRICTED_OPERATION);
			nest = NewGUCNestLevel();
			RestrictSearchPath();
			PG_TRY(); {
				char	   *sql = psprintf("CREATE INDEX ON t (x) WHERE (%s\n)", (const char *) a->p[2]);
				List	   *raw = raw_parser(sql, RAW_PARSE_DEFAULT);
				ParseState *ps;
				Node	   *expr;

				if (list_length(raw) != 1 || !IsA(linitial_node(RawStmt, raw)->stmt, IndexStmt))
					ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("invalid list_lookup declaration: expected a WHERE expression")));
				ps = make_parsestate(NULL);
				ps->p_sourcetext = sql;
				addNSItemToQuery(ps, addRangeTableEntryForRelation(ps, lk, AccessShareLock, NULL, false, true), false, true, true);
				expr = transformWhereClause(ps, castNode(IndexStmt, linitial_node(RawStmt, raw)->stmt)->whereClause, EXPR_KIND_INDEX_PREDICATE, "WHERE");
				assign_expr_collations(ps, expr);
				if (sift_rs_pdl_expr_walk_node(0, expr, NULL) || contain_mutable_functions(expr))
					ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("list_lookup WHERE must be immutable and reference only lookup columns")));
				if (agg_unplanned_node_may_raise(expr) || ((IsInParallelMode() || !IsTransactionState()) && sift_rs_pdl_expr_walk_node(2, expr, NULL)))
					ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("list_lookup WHERE must not raise errors")));
				if (a->u[0] != 0)
					cols = pull_var_clause(expr, 0);
				expr = sift_list_lookup_simplify_notnull_coalesce(lk, eval_const_expressions(NULL, expr));
				free_parsestate(ps);
				qual = make_ands_implicit(canonicalize_qual((Expr *) expr, true));
			} PG_FINALLY(); {
				AtEOXact_GUC(false, nest);
				SetUserIdAndSecContext(uid, sec);
			} PG_END_TRY();
			a->p[3] = qual;
			a->p[4] = cols;
		} else if (s == 2) {
			PdlWalkCtx	w = {.kind = (int32) m, .arg = a->p[1]};

			if (a->u[0] == 1)
				a->p[2] = expression_tree_mutator(a->p[0], pdl_expr_mut_cb, &w);
			else
				a->u[0] = a->u[0] == 0 ? expression_tree_walker(a->p[0], pdl_expr_walk_cb, &w) : raw_expression_tree_walker(a->p[0], pdl_expr_walk_cb, &w);
		} else if (s == 3) {
			if (m == 0)
				set_opfuncid(a->p[0]);
			else if (m == 1)
				set_sa_opfuncid(a->p[0]);
			else if (m == 6) {
				const CoalesceExpr *c = a->p[0];
				CoalesceExpr *nc = makeNode(CoalesceExpr);

				nc->coalescetype = c->coalescetype;
				nc->coalescecollid = c->coalescecollid;
				nc->args = a->p[1];
				nc->location = c->location;
				a->p[2] = nc;
			} else if (m == 7) {
				Form_pg_attribute fa = TupleDescAttr(RelationGetDescr((Relation) a->p[0]), (int) a->i[2] - 1);

				a->p[1] = makeVar(1, (AttrNumber) a->i[2], fa->atttypid, fa->atttypmod, fa->attcollation, 0);
			} else if (m == 8) {
				RangeTblEntry *rte = makeNode(RangeTblEntry);

				rte->rtekind = RTE_RELATION;
				rte->relid = (Oid) a->u[0];
				a->p[0] = list_make1(rte);
			} else if (m == 10)
				fix_opfuncids(a->p[0]);
			else
				a->u[0] = m == 2 ? exprType(a->p[0]) : m == 3 ? exprCollation(a->p[0]) : m == 4 ? (uint64) (int64) exprTypmod(a->p[0]) : m == 5 ? (uintptr_t) makeRelabelType(a->p[0], (Oid) a->u[0], (int32) a->i[2], (Oid) a->u[1], COERCE_IMPLICIT_CAST) : m == 9 ? (uintptr_t) eval_const_expressions(NULL, a->p[0]) : m == 11 ? equal(a->p[0], a->p[1]) : m == 12 ? (uintptr_t) sift_strip_relabel(a->p[0]) : m == 13 ? (uintptr_t) sift_strip_relabel_const(a->p[0]) : m == 14 ? is_notclause(a->p[0]) : (uintptr_t) get_notclausearg(a->p[0]);
		} else if (s == 4) {
			bool		isnull = false;
			Datum		expr = SysCacheGetAttr(INDEXRELID, ((Relation) a->p[0])->rd_indextuple, (AttrNumber) m, &isnull);
			char	   *raw = isnull ? NULL : TextDatumGetCString(expr);

			a->p[1] = raw ? stringToNode(raw) : NULL;
			if (raw)
				pfree(raw);
		} else if (s == 5) {
			if (m == 5) {
				int16		tl = 0;
				bool		bv = false;
				char		al = 0;

				get_typlenbyvalalign((Oid) a->u[0], &tl, &bv, &al);
				a->i[2] = tl;
				a->u[1] = bv;
				a->u[2] = (unsigned char) al;
			} else if (m == 13) {
				Oid			lt = InvalidOid, rt = InvalidOid;

				op_input_types((Oid) a->u[0], &lt, &rt);
				a->u[1] = lt;
				a->u[2] = rt;
			} else if (m == 18) {
				Oid			fid = (Oid) a->u[0];
				HeapTuple	tp = OidIsValid(fid) && fid < FirstNormalObjectId ? SearchSysCache1(PROCOID, ObjectIdGetDatum(fid)) : NULL;
				bool		ok = false;

				if (HeapTupleIsValid(tp)) {
					Form_pg_proc pr = (Form_pg_proc) GETSTRUCT(tp);

					ok = pr->prolang == INTERNALlanguageId && !pr->prosecdef && pr->provolatile == PROVOLATILE_IMMUTABLE;
					ReleaseSysCache(tp);
				}
				a->u[0] = ok;
			} else
				a->u[0] = m == 0 ? (pg_class_aclcheck((Oid) a->u[0], (Oid) a->u[1], ACL_SELECT) == ACLCHECK_OK) : m == 1 ? (uint64) (int64) attnameAttNum(a->p[0], a->p[1], false) : m == 2 ? getBaseType((Oid) a->u[0]) : m == 3 ? get_atttype((Oid) a->u[0], (AttrNumber) a->i[2]) : m == 4 ? (uint64) (int64) get_typlen((Oid) a->u[0]) : m == 6 ? get_collation_isdeterministic((Oid) a->u[0]) : m == 7 ? (uintptr_t) get_attname((Oid) a->u[0], (AttrNumber) a->i[2], false) : m == 8 ? (uint64) (int64) get_attnum((Oid) a->u[0], a->p[0]) : m == 9 ? get_opfamily_member((Oid) a->u[0], (Oid) a->u[1], (Oid) a->u[2], (int16) a->i[2]) : m == 10 ? get_opcode((Oid) a->u[0]) : m == 11 ? get_commutator((Oid) a->u[0]) : m == 12 ? (uint64) (int64) get_op_opfamily_strategy((Oid) a->u[0], (Oid) a->u[1]) : m == 14 ? get_opfamily_proc((Oid) a->u[0], (Oid) a->u[1], (Oid) a->u[2], (int16) a->i[2]) : m == 15 ? (uintptr_t) get_opname((Oid) a->u[0]) : m == 16 ? get_func_namespace((Oid) a->u[0]) : m == 17 ? (uintptr_t) get_func_name((Oid) a->u[0]) : TupleDescAttr(RelationGetDescr((Relation) a->p[0]), (int) a->i[2] - 1)->attcollation;
		} else if (s == 6) {
			volatile bool ok = true;
			List	   *qual = NIL;

			SIFT_PG_TRY_QUIET(); {
				SiftPdlArgs sub = {.p = {a->p[0], a->p[1], a->p[2]}, .i = {1}};

				leaf_b_lookup_ddl(1, &sub);
				qual = sub.p[3];
			} SIFT_PG_CATCH_QUIET(); {
				if (!sift_list_lookup_prepare_error(geterrcode()))
					PG_RE_THROW();
				FlushErrorState();
				ok = false;
			} SIFT_PG_END_TRY_QUIET();
			a->u[0] = ok;
			a->p[3] = qual;
		}
	} else if (op == 2) {
		if (s == 0) {
			if (m == 3) {
				AttrNumber	ka = InvalidAttrNumber;

				a->u[0] = sift_f2_journal_key(a->p[0], a->p[1], &ka);
				a->i[2] = ka;
			} else if (m == 5)
				*(SiftJournalIdentity *) a->p[2] = sift_f2_journal_resolve(a->p[0], a->p[1], (AttrNumber) a->i[2], a->u[0] != 0);
			else if (m == 7)
				*(SiftJournalIdentity *) a->p[3] = sift_f2_journal_bind_lock(a->p[0], a->p[1], (AttrNumber) a->i[2], a->p[2]);
			else if (m == 8)
				sift_f2_journal_enable(a->p[0], a->p[1], (AttrNumber) a->i[2]);
			else if (m == 9)
				sift_f2_track_install(a->p[0], a->p[1], a->u[0] != 0);
			else if (m == 10)
				sift_col_drain_writers((Oid) a->u[0], (LOCKMODE) a->u[1]);
			else if (m == 13)
				sift_conn_keys_free(a->p[0]);
			else if (m == 14)
				sift_conn_depend(a->p[0], a->p[1]);
			else if (m == 24) {
				const char *k = NULL;
				int			kl = 0;

				a->u[0] = sift_f2_def_top_key(a->p[0], &k, &kl);
			} else if (m == 25) {
				const char *p = a->p[0];

				a->p[1] = (void *) sift_ident_take(&p, a->p[2]);
				a->p[0] = (void *) p;
			} else
				a->u[0] = m == 0 ? sift_f2_journal_take(a->p[0], a->p[1], a->p[2], a->u[0] != 0, a->p[3]) : m == 1 ? sift_jrnl_unchanged(a->p[0], a->p[1], a->p[2], a->p[3]) : m == 2 ? sift_f2_journal_unaffected(a->p[0], a->p[1], a->p[2], a->p[3], a->u[0]) : m == 4 ? sift_f2_journal_dirty(a->p[0], a->p[1], a->p[2], a->p[3], a->u[0], (uint32) a->u[1], a->u[2], a->p[4]) : m == 6 ? sift_f2_journal_ready(a->p[0], a->p[1]) : m == 11 ? sift_jrnl_on(a->p[0]) : m == 12 ? sift_conn_relation_oid((Oid) a->u[0], a->p[0], a->p[1], (LOCKMODE) a->u[1], a->u[2] != 0) : m == 15 ? sift_col_row_key_unique(a->p[0], (AttrNumber) a->i[2]) : m == 16 ? agg_relid_has_rls((Oid) a->u[0]) : m == 17 ? sift_col_is_index(a->p[0]) : m == 18 ? sift_col_is_index_oid((Oid) a->u[0]) : m == 19 ? sift_col_track_on(a->p[0]) : m == 20 ? (uintptr_t) sift_col_options_row_key(a->p[0]) : m == 21 ? (uintptr_t) sift_col_options_preagg(a->p[0]) : m == 22 ? sift_index_ready(a->p[0]) : m == 23 ? sift_meta_resolve_major(a->p[0]) : m == 26 ? (uintptr_t) sift_col_rel(a->p[0])->schema : (uintptr_t) sift_col_options(a->p[0]);
		} else if (s == 1) {
			if (m == 0)
				sift_depend_scan_begin(a->p[0], RelationRelationId, (Oid) a->u[0], a->u[1] != 0);
			else if (m == 1)
				a->u[0] = sift_depend_scan_next(a->p[0], a->p[1]);
			else if (m == 2)
				sift_depend_scan_end(a->p[0]);
			else if (m == 3) {
				Relation	idx = a->p[0], cat = table_open(DependRelationId, RowExclusiveLock);
				ScanKeyData keys[2];
				SysScanDesc sc;
				HeapTuple	tup;

				ScanKeyInit(&keys[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
				ScanKeyInit(&keys[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(idx)));
				sc = systable_beginscan(cat, DependDependerIndexId, true, NULL, 2, keys);
				while (HeapTupleIsValid(tup = systable_getnext(sc))) {
					Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);

					if (d->refclassid == RelationRelationId && d->deptype == DEPENDENCY_NORMAL && d->objsubid == 0 && d->refobjid != idx->rd_index->indrelid && (d->refobjsubid > 0 || (a->p[1] && sift_rs_pdl_expr_walk_node(99, (Node *) (uintptr_t) d->refobjid, a->p[1]))))
						sift_cat_delete(cat, &tup->t_self);
				}
				systable_endscan(sc);
				table_close(cat, RowExclusiveLock);
			} else if (m == 4) {
				ObjectAddress from, to;

				ObjectAddressSet(from, RelationRelationId, (Oid) a->u[0]);
				if (a->u[2] == 0) {
					if (a->i[2] > 0)
						ObjectAddressSubSet(to, RelationRelationId, (Oid) a->u[1], (AttrNumber) a->i[2]);
					else
						ObjectAddressSet(to, RelationRelationId, (Oid) a->u[1]);
					sift_depend(&from, &to, DEPENDENCY_NORMAL);
				} else
					sift_depend_expr(&from, a->p[0], a->p[1], DEPENDENCY_NORMAL);
			} else if (m == 5) {
				const char *lk = NULL, *un = NULL;

				foreach_ptr(DefElem, opt, untransformRelOptions((Datum) a->u[0])) {
					if (strcmp(opt->defname, "list_lookup") == 0)
						lk = defGetString(opt);
					else if (strcmp(opt->defname, "unnest") == 0)
						un = defGetString(opt);
				}
				a->p[0] = (void *) lk;
				a->p[1] = (void *) un;
			} else {
				const SiftColOptions *old = (const SiftColOptions *) am_col_amoptions((Datum) a->u[0], false);

				a->p[0] = (void *) (old && old->track_changes ? GET_STRING_RELOPTION(old, track_changes) : "auto");
			}
		} else if (s == 2)
			a->u[0] = m == 0 ? (uintptr_t) RegisterSnapshot(a->p[0]) : m == 1 ? (uintptr_t) GetLatestSnapshot() : m == 2 ? (uintptr_t) (ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot()) : m == 3 ? (uintptr_t) GetActiveSnapshot() : IsolationIsSerializable();
		else if (s == 3) {
			if (m == 2)
				table_endscan(a->p[0]);
			else if (m == 4)
				ExecDropSingleTupleTableSlot(a->p[0]);
			else if (m == 5)
				ExecClearTuple(a->p[0]);
			else if (m == 6) {
				bool		isnull = false;

				a->u[0] = slot_getattr(a->p[0], (AttrNumber) a->i[2], &isnull);
				a->u[1] = isnull;
			} else if (m == 8) {
				text	   *t = DatumGetTextPP((Datum) a->u[0]);

				a->p[0] = t;
				a->p[1] = VARDATA_ANY(t);
				a->u[1] = VARSIZE_ANY_EXHDR(t);
				a->u[2] = (Pointer) t != DatumGetPointer((Datum) a->u[0]);
			} else
				a->u[0] = m == 0 ? (uintptr_t) sift_table_beginscan(a->p[0], a->p[1], 0, NULL) : m == 1 ? table_scan_getnextslot(a->p[0], ForwardScanDirection, a->p[1]) : m == 3 ? (uintptr_t) table_slot_create(a->p[0], a->p[1]) : m == 7 ? toast_raw_datum_size((Datum) a->u[0]) : m == 9 ? PointerGetDatum(cstring_to_text_with_len(a->p[0], (int) a->u[0])) : (uintptr_t) construct_array(a->p[0], (int) a->i[2], (Oid) a->u[0], (int) a->i[3], a->u[1] != 0, (char) a->u[2]);
		} else if (s == 4) {
			if (m == 0)
				sift_ixscan_init2(a->p[0], a->p[1], a->p[2], a->p[3], 1, (AttrNumber) a->i[2], (AttrNumber) a->i[3]);
			else if (m == 1)
				sift_ixscan_rescan(a->p[0], a->p[1]);
			else if (m == 2) {
				Datum		v0 = 0, v1 = 0;
				bool		n0 = false, n1 = false;

				a->u[0] = sift_ixscan_next(a->p[0], &v0, &n0, &v1, &n1);
				a->u[1] = v0;
				a->u[2] = n0;
				a->u[3] = v1;
				a->u[4] = n1;
			} else if (m == 3)
				a->p[3] = sift_index_beginscan(a->p[0], a->p[1], a->p[2], (int) a->i[2]);
			else if (m == 4)
				index_rescan(a->p[0], a->p[1], (int) a->i[2], NULL, 0);
			else if (m == 5)
				a->u[0] = index_getnext_slot(a->p[0], ForwardScanDirection, a->p[1]);
			else if (m == 6)
				index_endscan(a->p[0]);
			else
				ScanKeyEntryInitialize(a->p[0], (int) a->i[2], (AttrNumber) a->i[3], BTEqualStrategyNumber, (Oid) a->u[0], (Oid) a->u[1], (RegProcedure) a->u[2], (Datum) a->u[3]);
		} else if (s == 5) {
			if (m == 0) {
				HASHCTL		ctl = {.keysize = (Size) a->u[0], .entrysize = (Size) a->u[1], .hcxt = a->p[1]};

				a->p[2] = hash_create(a->p[0], (long) a->i[2], &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
			} else if (m == 1) {
				bool		found = false;

				a->p[2] = hash_search(a->p[0], a->p[1], (HASHACTION) a->i[2], &found);
				a->u[0] = found;
			} else
				a->u[0] = hash_get_num_entries(a->p[0]);
		} else if (s == 6) {
			if (m == 2) {
				ExprContext *ec = GetPerTupleExprContext((EState *) a->p[0]);

				ResetExprContext(ec);
				ec->ecxt_scantuple = a->p[1];
				a->u[0] = ExecQual(a->p[2], ec);
			} else if (m == 3) {
				ExecResetTupleTable(((EState *) a->p[0])->es_tupleTable, false);
				FreeExecutorState(a->p[0]);
			} else if (m == 5) {
				Oid			uid;
				int			sec, nest;
				bool		pushed = !ActiveSnapshotSet();

				GetUserIdAndSecContext(&uid, &sec);
				SetUserIdAndSecContext((Oid) a->u[0], sec | SECURITY_LOCAL_USERID_CHANGE | SECURITY_RESTRICTED_OPERATION);
				nest = NewGUCNestLevel();
				RestrictSearchPath();
				if (pushed)
					PushActiveSnapshot(a->p[0]);
				PG_TRY(); {
					sift_rs_pdl_owner_cb(a->p[1]);
				} PG_FINALLY(); {
					if (pushed)
						PopActiveSnapshot();
					AtEOXact_GUC(false, nest);
					SetUserIdAndSecContext(uid, sec);
				} PG_END_TRY();
			} else if (m == 7) {
				char	   *ptr = a->p[0];

				datumSerialize((Datum) a->u[0], false, a->u[1] != 0, (int) a->i[2], &ptr);
				a->p[0] = ptr;
			} else if (m == 8) {
				char	   *ptr = a->p[0];
				bool		isnull = false;

				a->u[0] = datumRestore(&ptr, &isnull);
				a->p[0] = ptr;
			} else if (m == 9)
				sift_mem_init(a->p[0], a->p[1], a->p[2], a->u[0] != 0, (int) a->u[1], (int) a->i[2], (int) a->i[3]);
			else if (m == 11) {
				SiftMemGrant *g = palloc0(sizeof(*g));

				sift_mem_commit(g, a->p[0], a->u[0]);
			} else
				a->u[0] = m == 0 ? (uintptr_t) CreateExecutorState() : m == 1 ? (uintptr_t) ExecInitQual(a->p[0], NULL) : m == 4 ? (uintptr_t) RelationGetIndexAttrBitmap(a->p[0], INDEX_ATTR_BITMAP_PRIMARY_KEY) : m == 6 ? datumEstimateSpace((Datum) a->u[0], false, a->u[2] != 0, (int) a->i[2]) : m == 10 ? (uintptr_t) sift_mem_generation_create(a->p[0], a->p[1]) : sift_pag_sample_distinct(a->p[0], (int) a->i[2], (int) a->i[3]);
		}
	}
}

/* ---- 2. Preagg parser/cond/CD/DV/KLL leaves (op 3) ---- */
static void leaf_b_preagg(SiftPdlArgs *a) {
	int64		s = a->i[0], m = a->i[1];

	if (s == 0) {
		List	   *raw = raw_parser(psprintf("SELECT %s", (const char *) a->p[0]), RAW_PARSE_DEFAULT);

		a->p[1] = NULL;
		if (list_length(raw) == 1 && IsA(linitial_node(RawStmt, raw)->stmt, SelectStmt)) {
			SelectStmt *sel = castNode(SelectStmt, linitial_node(RawStmt, raw)->stmt);

			if (sel->targetList != NIL && sel->op == SETOP_NONE && sel->fromClause == NIL && !sel->whereClause && !sel->limitCount && !sel->limitOffset && sel->groupClause == NIL && !sel->havingClause && sel->sortClause == NIL && !sel->intoClause && !sel->withClause && sel->lockingClause == NIL && sel->distinctClause == NIL && sel->windowClause == NIL)
				a->p[1] = sel->targetList;
		}
	} else if (s == 1) {
		int64		stride = 0;

		a->p[1] = (void *) sift_agg_date_trunc_source(a->p[0], &stride);
		a->i[1] = stride;
	} else if (s == 2) {
		const Const *c = a->p[0];
		SiftCondLiteral lit = {0};

		if (!c->constisnull) {
			if (c->consttype == BOOLOID)
				lit = (SiftCondLiteral) {.kind = SIFT_LIT_BOOL, .i = DatumGetBool(c->constvalue)};
			else if (c->consttype == INT2OID || c->consttype == INT4OID || c->consttype == INT8OID)
				lit = (SiftCondLiteral) {.kind = SIFT_LIT_INT, .i = c->consttype == INT8OID ? DatumGetInt64(c->constvalue) : c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt16(c->constvalue)};
			else if (c->consttype == DATEOID || c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID)
				lit = (SiftCondLiteral) {.kind = SIFT_LIT_TEMPORAL, .i = c->consttype == DATEOID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue)};
			else if (c->consttype == FLOAT4OID || c->consttype == FLOAT8OID)
				lit = (SiftCondLiteral) {.kind = SIFT_LIT_FLOAT, .f = c->consttype == FLOAT4OID ? sift_f4_datum_wide(c->constvalue) : DatumGetFloat8(c->constvalue)};
			else if (c->consttype == TEXTOID || c->consttype == VARCHAROID || c->consttype == BPCHAROID) {
				const text *txt = DatumGetTextPP(c->constvalue);

				lit = (SiftCondLiteral) {.kind = SIFT_LIT_TEXT, .s = VARDATA_ANY(txt), .len = VARSIZE_ANY_EXHDR(txt)};
			}
		}
		*(SiftCondLiteral *) a->p[1] = lit;
	} else if (s == 3) {
		const SiftF2GranOffer *o = a->p[0];
		uint16	   *buf = a->p[1], cap = (uint16) a->u[0];

		if (m == 0) {
			const SiftColDeltaGranMap *gm = o->vis == SIFT_GVIS_HEAP ? o->patch : NULL;
			uint16		n = 0;

			if (o->px && (o->pend_hit || sift_cdi_gran_remaps(gm))) {
				uint64	   *tids = sift_cdi_read_tids(o->rel, o->part, o->gd - o->g, o->g, gm);

				for (uint16 r = 0; r < o->gd->nrows && n <= cap; r++)
					if (sift_pdel_idx_has(o->px, tids[r])) {
						if (n < cap)
							buf[n] = r;
						n++;
					}
				pfree(tids);
			}
			a->u[1] = n;
		} else {
			int			n = 0;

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
			a->i[2] = n;
		}
	} else if (s == 4) {
		if (m == 0) {
			SiftTblVis	vis;
			SiftColDeltaPrune pr = {.part_gen = a->u[0], .attnum_bloom = a->u[1]};

			sift_tbl_f2_vis_begin(&vis, a->p[0], a->p[3]);
			a->p[4] = sift_col_delta_load_map_pruned(a->p[0], a->p[1], a->p[2], &pr, (uint32) a->u[2], &vis, a->u[3], NULL);
		} else if (m == 1) {
			SiftColDeltaPrune pr = {.part_gen = a->u[0], .attnum_bloom = a->u[1]};
			SiftColDeltaChain chain;
			SiftXidCache xc;
			SiftColDeltaOps ops;
			SiftColDeltaPartMap *map = NULL;
			const char *why = NULL;
			SiftPreaggCdDigest app = *(const SiftPreaggCdDigest *) a->p[6];

			if (sift_col_delta_read_captured_chain(a->p[0], a->p[1], a->p[2], a->u[2], &pr, &chain)) {
				sift_xid_cache_init(&xc, a->p[3]);
				sift_col_delta_ops_make(&ops, &xc, pdl_prior_cd_visible);
				map = sift_col_delta_build_gran_map_at_cut(&chain, a->u[0], (uint32) a->u[3], (uint32) a->u[4], app.delta_cut, &ops, &why);
				if (why || !map || !sift_preagg_cd_equal(sift_preagg_cd_granule_digest(sift_col_delta_gran_map(map, (uint32) a->u[4]), a->u[1], a->p[4], a->p[5]), app)) {
					sift_col_delta_part_map_free(map);
					map = NULL;
				}
			}
			a->p[7] = map;
		} else if (m == 2) {
			SiftDvHorizon hz;
			const char *why = NULL;

			sift_dvd_horizon_open(&hz);
			a->p[4] = sift_dvd_deserialize_packed(a->p[0], a->u[0], a->u[1], (uint32) a->u[2], a->p[1], &hz.ops, &why);
			a->p[3] = (void *) why;
		} else if (m == 3) {
			SiftDvHorizon hz;
			uint32		len = 0;

			sift_dvd_horizon_open(&hz);
			a->p[1] = sift_dvd_serialize(a->p[0], &hz.ops, &len);
			a->u[0] = len;
		} else if (m == 4) {
			SiftDvHorizon hz;
			uint64		len = 0;

			sift_dvd_horizon_open(&hz);
			a->p[2] = sift_dvd_serialize_packed(a->p[0], a->p[1], &hz.ops, &len);
			a->u[0] = len;
		} else {
			SiftDvHorizon hz;
			const char *why = NULL;

			sift_dvd_horizon_open(&hz);
			a->p[2] = (void *) sift_dvd_deserialize(a->p[0], (uint32) a->u[0], a->u[1], a->u[2], a->p[1], &hz.ops, &why);
		}
	} else if (s == 5) {
		if (m == 0)
			pgstat_count_index_scan((Relation) a->p[0]);
		else if (m == 1)
			sift_stat_add((SiftStat) a->i[2], a->i[3]);
		else
			a->u[0] = m == 2 ? sift_f24_cost_synopsis_write_allowed() : m == 3 ? sift_f25_write_allowed() : m == 4 ? sift_f2_granule_rows() : sift_preagg_decl_disabled(a->p[0]);
	}
}

SiftStatus sift_pdl_leaf_b_op(uint32 op, SiftPdlArgs *a, SiftErrBuf *err) {
	SiftStatus	st;

	SIFT_HOST_TRY(err, st) {
		if (op <= 2)
			leaf_b_lookup_ddl(op, a);
		else
			leaf_b_preagg(a);
	} SIFT_HOST_CATCH();
	return st;
}

/* ---- 3. Non-throwing PG AST/struct/cache queries for Lookup & Preagg ---- */
uint64 sift_pdl_leaf_b_query(uint32 op, const void *p0, const void *p1, int64 i0) {
	if (op == 0) {
		const Node *n = p0;
		uint64	   *o = (uint64 *) p1;

		if (n == NULL)
			return 0;
		if (i0 == 0)
			return IsA(n, Var) ? 1 : IsA(n, Const) ? 2 : IsA(n, Param) ? 3 : IsA(n, SubLink) ? 4 : IsA(n, RelabelType) ? 5 : IsA(n, NullTest) ? 6 : IsA(n, BooleanTest) ? 7 : IsA(n, BoolExpr) ? 8 : IsA(n, CoalesceExpr) ? 9 : (IsA(n, CaseExpr) || IsA(n, CaseWhen) || IsA(n, ArrayExpr) || IsA(n, List)) ? 10 : IsA(n, FuncExpr) ? 11 : (IsA(n, OpExpr) || IsA(n, DistinctExpr) || IsA(n, NullIfExpr)) ? 12 : IsA(n, ScalarArrayOpExpr) ? 13 : IsA(n, ColumnRef) ? 14 : IsA(n, FuncCall) ? 15 : IsA(n, A_Const) ? 16 : IsA(n, A_Expr) ? 17 : IsA(n, ResTarget) ? 18 : IsA(n, String) ? 19 : 99;
		if (i0 == 1)
			memcpy(o, (uint64[4]) {((const Var *) n)->varno, ((const Var *) n)->varlevelsup, (uint64) (int64) ((const Var *) n)->varattno, ((const Var *) n)->vartype}, 32);
		else if (i0 == 2)
			memcpy(o, (uint64[5]) {((const Const *) n)->consttype, ((const Const *) n)->constisnull, ((const Const *) n)->constvalue, (uint64) (int64) ((const Const *) n)->constlen, ((const Const *) n)->constbyval}, 40);
		else if (i0 == 4)
			memcpy(o, (uint64[3]) {(uintptr_t) ((const NullTest *) n)->arg, ((const NullTest *) n)->argisrow, ((const NullTest *) n)->nulltesttype == IS_NULL ? 0 : 1}, 24);
		else if (i0 == 5)
			memcpy(o, (uint64[2]) {(uintptr_t) ((const BooleanTest *) n)->arg, ((const BooleanTest *) n)->booltesttype == IS_TRUE ? 1 : ((const BooleanTest *) n)->booltesttype == IS_FALSE ? 2 : 0}, 16);
		else if (i0 == 6)
			memcpy(o, (uint64[2]) {((const BoolExpr *) n)->boolop == AND_EXPR, (uintptr_t) ((const BoolExpr *) n)->args}, 16);
		else if (i0 == 7)
			memcpy(o, (uint64[3]) {(uintptr_t) ((const CoalesceExpr *) n)->args, ((const CoalesceExpr *) n)->coalescetype, ((const CoalesceExpr *) n)->coalescecollid}, 24);
		else if (i0 == 8)
			memcpy(o, (uint64[2]) {((const FuncExpr *) n)->funcid, (uintptr_t) ((const FuncExpr *) n)->args}, 16);
		else if (i0 == 9)
			memcpy(o, (uint64[4]) {((const OpExpr *) n)->opno, ((const OpExpr *) n)->opfuncid, ((const OpExpr *) n)->inputcollid, (uintptr_t) ((const OpExpr *) n)->args}, 32);
		else if (i0 == 10)
			memcpy(o, (uint64[2]) {((const ScalarArrayOpExpr *) n)->opfuncid, (uintptr_t) ((const ScalarArrayOpExpr *) n)->args}, 16);
		else if (i0 == 12) {
			const FuncCall *f = (const FuncCall *) n;

			memcpy(o, (uint64[4]) {(uintptr_t) f->funcname, (uintptr_t) f->args, (uintptr_t) f->agg_filter, (f->over != NULL ? 1U : 0U) | (f->agg_order != NIL ? 2U : 0U) | (f->func_variadic ? 4U : 0U) | (f->agg_within_group ? 8U : 0U) | (f->agg_star ? 16U : 0U) | (f->agg_distinct ? 32U : 0U)}, 32);
		} else if (i0 == 13) {
			const A_Const *c = (const A_Const *) n;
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
			}
		} else if (i0 == 14)
			memcpy(o, (uint64[4]) {((const A_Expr *) n)->kind == AEXPR_OP, (uintptr_t) ((const A_Expr *) n)->name, (uintptr_t) ((const A_Expr *) n)->lexpr, (uintptr_t) ((const A_Expr *) n)->rexpr}, 32);
		else if (i0 == 15)
			memcpy(o, (uint64[2]) {(uintptr_t) ((const ResTarget *) n)->name, (uintptr_t) ((const ResTarget *) n)->val}, 16);
		else
			return i0 == 3 ? (uintptr_t) ((const RelabelType *) n)->arg : i0 == 11 ? (uintptr_t) ((const ColumnRef *) n)->fields : (uintptr_t) strVal(unconstify(Node *, n));
		return 1;
	}
	if (op == 1) {
		if (i0 == 0)
			memcpy((uint64 *) p1, (uint64[4]) {((const Snapshot) p0)->snapshot_type == SNAPSHOT_MVCC, ((const Snapshot) p0)->snapXactCompletionCount, ((const Snapshot) p0)->curcid, ((const Snapshot) p0)->xmin}, 32);
		else if (i0 == 10) {
			const Interval *iv = DatumGetIntervalP((Datum) (uintptr_t) p0);

			memcpy((int64 *) p1, (int64[3]) {iv->month, iv->day, iv->time}, 24);
		} else if (i0 == 11) {
			const SiftDerivedListCache *c = p0;

			memcpy((void **) p1, (void *[11]) {(void *) &c->rs_cb, (void *) &c->entity_pk_type, (void *) &c->entity_scan, (void *) &c->entity_full, (void *) &c->last_fk, (void *) &c->btree, (void *) &c->probe_dyn[0], (void *) &c->probe_sk[0], (void *) &c->lookup_scan, (void *) &c->estate, (void *) &c->owner}, 88);
		} else if (i0 == 12) {
			const ScanKeyData *sk = p0;

			memcpy((uint64 *) p1, (uint64[5]) {(uint64) (int64) sk->sk_attno, sk->sk_subtype, sk->sk_collation, sk->sk_func.fn_oid, sk->sk_argument}, 40);
		} else if (i0 == 13)
			((ScanKeyData *) p0)->sk_argument = (Datum) (uintptr_t) p1;
		else
			return i0 == 1 ? sift_derived_btree_usable((Relation) p0, (Snapshot) p1) : i0 == 2 ? sift_derived_btree_xmin_pending((Relation) p0, (Snapshot) p1) : i0 == 3 ? sift_derived_has_index_predicate((Relation) p0) : i0 == 4 ? heap_attisnull(((const Relation) p0)->rd_indextuple, Anum_pg_index_indexprs, NULL) : i0 == 5 ? sift_validation_room((SiftDerivedListCache *) p0, (Size) (uintptr_t) p1) : i0 == 6 ? sift_derived_cache_room((MemoryContext) p0, (Size) (uintptr_t) p1, DERIVED_DICT_BYTES + (UINT64CONST(4) << 20)) : i0 == 7 ? (uintptr_t) GetMemoryChunkContext(unconstify(void *, p0)) : i0 == 8 ? hash_bytes((const unsigned char *) p0, (int) (uintptr_t) p1) : i0 == 9 ? pg_popcount((const char *) p0, (int) (uintptr_t) p1) : i0 == 14 ? (uintptr_t) &((const SiftDerivedListCache *) p0)->estate->es_tupleTable : i0 == 15 ? sizeof(ScanKeyData) : i0 == 16 ? sizeof(SiftDerivedListCache) : i0 == 17 ? sift_conn_integer_type((Oid) (uintptr_t) p0) : ((const SiftColOptions *) p0)->list_lookup;
		return 1;
	}
	return 0;
}
