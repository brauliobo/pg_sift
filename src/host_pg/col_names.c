/*
 * src/host_pg/col_names.c - Thin PG EventTrigger/SPI/AST/SysCache leaf shims for col name tracking
 * (DDL rename orchestration lives in r3_col_ffi/col_names_driver.rs; option text rewriters in col_names_orch_ffi.rs).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/reloptions.h"
#include "catalog/indexing.h"
#include "catalog/pg_am.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_inherits.h"
#include "col/api/journal.h"
#include "col/api/lookup_decl.h"
#include "col/keystore/keystore.h"
#include "col/names.h"
#include "commands/event_trigger.h"
#include "commands/tablecmds.h"
#include "core/derived.h"
#include "core/f1/store/store.h"
#include "executor/spi.h"
#include "nodes/parsenodes.h"
#include "parser/parser.h"
#include <math.h>
#include <sys/socket.h>
#include "access/tupmacs.h"
#include "lib/ilist.h"
#include "storage/ipc.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/inet.h"
#include "utils/numeric.h"
#include "utils/rangetypes.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "col/api/predicate.h"
#include "col/cluster.h"
#include "core/damage.h"
#include "core/shm/budget.h"
#include "catalog/objectaddress.h"
#include "utils/acl.h"
#include "utils/rls.h"
#include "col/shred/shred.h"
extern char *sift_rs_names_rewrite_option_for_am(const char *option, const char *amname, const char *text, Oid host, const SiftNameChange *c);
typedef struct CConnItem {
	const char *fk, *parent_schema, *parent_table, *parent_key;
} CConnItem;
typedef struct CScopeRel {
	const char *schema, *name, *a, *b, *index_name;
} CScopeRel;
typedef struct CScopeItem {
	const char *key_name, *fk;
	CScopeRel rel;
	bool has_joined;
	CScopeRel joined, via;
	const char *const *cols;
	int ncols;
	double max_multiplicity;
} CScopeItem;
typedef struct CListLookupItem {
	const char *list_path, *fk, *schema0, *rel0, *entity_pk, *entity_attr, *schema1, *rel1, *lk_attr, *key0, *key1, *raw0, *raw1, *out0, *out1, *where_sql, *bypass;
} CListLookupItem;
extern char *sift_rs_names_rewrite_connect(void *mcxt, bool automatic, const CConnItem *items, int n, Oid host, const char *now_schema, const SiftNameChange *c, Oid (*resolve_cb)(Oid, const char *, const char *), const char *(*quote_cb)(const char *));
extern char *sift_rs_names_rewrite_scope(void *mcxt, const CScopeItem *items, int n, Oid host, const char *now_schema, const SiftNameChange *c, Oid (*resolve_cb)(Oid, const char *, const char *), const char *(*quote_cb)(const char *));
extern char *sift_rs_names_rewrite_pairs(void *mcxt, const CScopeRel *rel, bool has_joined, const CScopeRel *joined, const CScopeRel *via, Oid host, const char *now_schema, const SiftNameChange *c, Oid (*resolve_cb)(Oid, const char *, const char *), const char *(*quote_cb)(const char *));
extern char *sift_rs_names_rewrite_list_lookup(void *mcxt, const CListLookupItem *item, Oid host, const char *now_schema, const SiftNameChange *c, Oid (*resolve_cb)(Oid, const char *, const char *), const char *(*quote_cb)(const char *), const char *(*opt_cb)(const char *, const char *, const char *, const char *), const char *(*expr_cb)(const char *, const char *, const char *));
const char *sift_flip7_quote_identifier(const char *ident) {
	return quote_identifier(ident);
}
static const char *names_quote_quiet(const char *ident) {
	const char *volatile res = ident;
	CF_TRY_VOID(
		res = quote_identifier(ident);
	);
	return res;
}
static Oid names_resolve_quiet(Oid host, const char *schema, const char *name) {
	CF_TRY_VAL(Oid, InvalidOid, sift_conn_relation_oid(host, schema, name, NoLock, true));
}
static const char *names_opt_quiet(const char *opt, const char *text, const char *from, const char *to) {
	const char *volatile res = NULL;
	CF_TRY_VOID(
		res = sift_names_list_option(opt, text, from, to);
	);
	return res;
}
static const char *names_expr_quiet(const char *text, const char *from, const char *to) {
	const char *volatile res = text;
	CF_TRY_VOID(
		res = sift_names_rewrite_expr(text, from, to);
	);
	return res;
}
static CScopeRel c_scope_rel(const SiftScopeRel *r) {
	return (CScopeRel){r->schema, r->name, r->a, r->b, r->index_name};
}
static char *run_names_rewrite_quiet(char *(*fn)(const char *, Oid, const SiftNameChange *), const char *text, Oid host, const SiftNameChange *c) {
	char *volatile res = NULL;
	CF_TRY_VOID(
		res = fn(text, host, c);
	);
	return res;
}
static char *connect_text_inner(const char *text, Oid host, const SiftNameChange *c) {
	const char *err = NULL;
	SiftConnSpecs *all = sift_conn_parse(text, &err);
	CConnItem *items;
	if (all == NULL)
		return NULL;
	items = palloc(Max(all->n, 1) * sizeof(CConnItem));
	for (int i = 0; i < all->n; i++)
		items[i] = (CConnItem){all->c[i]->fk, all->c[i]->parent_schema, all->c[i]->parent_table, all->c[i]->parent_key};
	return sift_rs_names_rewrite_connect(CurrentMemoryContext, all->automatic, items, all->n, host, sift_namespace_name(get_rel_namespace(host)), c, names_resolve_quiet, names_quote_quiet);
}
static char *scope_text_inner(const char *text, Oid host, const SiftNameChange *c) {
	const char *err = NULL;
	SiftScopeSpecs *all = sift_scope_parse(text, &err);
	CScopeItem *items;
	if (all == NULL)
		return NULL;
	items = palloc0(Max(all->n, 1) * sizeof(CScopeItem));
	for (int i = 0; i < all->n; i++) {
		SiftScopeSpec *s = all->s[i];
		int nc = list_length(s->cols);
		const char **cs = nc > 0 ? palloc(nc * sizeof(char *)) : NULL;
		for (int k = 0; k < nc; k++)
			cs[k] = (const char *)list_nth(s->cols, k);
		items[i] = (CScopeItem){.key_name = s->key_name, .fk = s->fk, .rel = c_scope_rel(&s->rel), .has_joined = s->joined != NULL, .cols = cs, .ncols = nc, .max_multiplicity = s->max_multiplicity};
		if (s->joined != NULL) {
			items[i].joined = c_scope_rel(s->joined);
			items[i].via = c_scope_rel(s->via);
		}
	}
	return sift_rs_names_rewrite_scope(CurrentMemoryContext, items, all->n, host, sift_namespace_name(get_rel_namespace(host)), c, names_resolve_quiet, names_quote_quiet);
}
static char *pairs_text_inner(const char *text, Oid host, const SiftNameChange *c) {
	const char *err = NULL;
	SiftScopeSpecs *all = sift_scope_parse(psprintf("_scope: member -> %s", text), &err);
	SiftScopeSpec *s;
	CScopeRel r, j = {0}, v = {0};
	if (all == NULL || all->n != 1)
		return NULL;
	s = all->s[0];
	r = c_scope_rel(&s->rel);
	if (s->joined != NULL) {
		j = c_scope_rel(s->joined);
		v = c_scope_rel(s->via);
	}
	return sift_rs_names_rewrite_pairs(CurrentMemoryContext, &r, s->joined != NULL, &j, &v, host, sift_namespace_name(get_rel_namespace(host)), c, names_resolve_quiet, names_quote_quiet);
}
static char *list_lookup_text_inner(const char *text, Oid host, const SiftNameChange *c) {
	SiftListLookupDecl *d = sift_list_lookup_parse(text, "");
	CListLookupItem it = {d->list_path, d->fk, d->schema[0], d->relation[0], d->entity_pk, d->entity_attr, d->schema[1], d->relation[1], d->lk_attr, d->key[0], d->key[1], d->raw[0], d->raw[1], d->out[0], d->out[1], d->where, d->bypass};
	return sift_rs_names_rewrite_list_lookup(CurrentMemoryContext, &it, host, sift_namespace_name(get_rel_namespace(host)), c, names_resolve_quiet, names_quote_quiet, names_opt_quiet, names_expr_quiet);
}
char *sift_flip7_names_connect_text(const char *t, Oid h, const SiftNameChange *c) {
	return run_names_rewrite_quiet(connect_text_inner, t, h, c);
}
char *sift_flip7_names_scope_text(const char *t, Oid h, const SiftNameChange *c) {
	return run_names_rewrite_quiet(scope_text_inner, t, h, c);
}
char *sift_flip7_names_pairs_text(const char *t, Oid h, const SiftNameChange *c) {
	return run_names_rewrite_quiet(pairs_text_inner, t, h, c);
}
char *sift_flip7_names_list_lookup_text(const char *t, Oid h, const SiftNameChange *c) {
	return run_names_rewrite_quiet(list_lookup_text_inner, t, h, c);
}
List *sift_flip7_names_renamed_options_walk(Relation index, const SiftNameChange *c) {
	List *volatile out = NIL;
	CF_TRY_VOID(
		Oid host = index->rd_index->indrelid;
		char *amname = NULL;
		HeapTuple amtp = SearchSysCache1(AMOID, ObjectIdGetDatum(index->rd_rel->relam));
		HeapTuple tp = SearchSysCache1(RELOID, ObjectIdGetDatum(RelationGetRelid(index)));
		bool isnull;
		Datum d;
		if (HeapTupleIsValid(amtp)) {
			amname = pstrdup(NameStr(((Form_pg_am)GETSTRUCT(amtp))->amname));
			ReleaseSysCache(amtp);
		}
		if (!HeapTupleIsValid(tp))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_TABLE), errmsg("relation with OID %u does not exist", RelationGetRelid(index))));
		d = SysCacheGetAttr(RELOID, tp, Anum_pg_class_reloptions, &isnull);
		if (!isnull)
			foreach_node(DefElem, opt, untransformRelOptions(d)) {
				char *text;
				if (opt->arg == NULL)
					continue;
				text = sift_rs_names_rewrite_option_for_am(opt->defname, amname, defGetString(opt), host, c);
				if (text != NULL)
					out = lappend(out, makeDefElem(pstrdup(opt->defname), (Node *)makeString(text), -1));
			}
		ReleaseSysCache(tp);
	);
	return out;
}
static Oid *oids_from_list(List *lst, int *n_out) {
	int n = list_length(lst);
	Oid *arr = n > 0 ? palloc(n * sizeof(Oid)) : NULL;
	int i = 0;
	foreach_oid(o, lst)
		arr[i++] = o;
	*n_out = n;
	return arr;
}
SiftStatus sift_cpg_names_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
		case 5: {
			FunctionCallInfo fcinfo = c->p[0];
			Node *stmt;
			RangeVar *rv = NULL;
			Oid relid;
			if (!CALLED_AS_EVENT_TRIGGER(fcinfo))
				ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
			stmt = ((EventTriggerData *)fcinfo->context)->parsetree;
			if (IsA(stmt, AlterTableStmt) && castNode(AlterTableStmt, stmt)->objtype == OBJECT_TABLE) {
				AlterTableStmt *at = castNode(AlterTableStmt, stmt);
				sift_check_alter_table_deps(stmt, RangeVarGetRelid(at->relation, NoLock, true), AlterTableGetLockLevel(at->cmds));
			}
			if (IsA(stmt, AlterObjectSchemaStmt) && (((AlterObjectSchemaStmt *)stmt)->objectType == OBJECT_TABLE || ((AlterObjectSchemaStmt *)stmt)->objectType == OBJECT_MATVIEW))
				rv = ((AlterObjectSchemaStmt *)stmt)->relation;
			relid = rv != NULL ? RangeVarGetRelid(rv, NoLock, true) : InvalidOid;
			c->u[0] = relid;
			if (OidIsValid(relid)) {
				c->p[1] = sift_namespace_name(get_rel_namespace(relid));
				c->p[2] = sift_rel_name(relid);
			}
			break;
		}
		case 6: {
			Node *stmt = c->p[0];
			Oid relid = (Oid)c->u[0];
			RenameStmt *rs = IsA(stmt, RenameStmt) ? (RenameStmt *)stmt : NULL;
			AlterObjectSchemaStmt *as = IsA(stmt, AlterObjectSchemaStmt) ? (AlterObjectSchemaStmt *)stmt : NULL;
			c->i[0] = 0;
			if (OidIsValid(relid))
				c->p[1] = sift_namespace_name(get_rel_namespace(relid));
			if (rs != NULL && rs->renameType == OBJECT_SCHEMA) {
				c->i[0] = 1;
				c->p[2] = rs->subname;
				c->p[3] = rs->newname;
			} else if (rs != NULL && rs->renameType == OBJECT_COLUMN) {
				c->i[0] = 2;
				c->p[2] = rs->subname;
				c->p[3] = rs->newname;
			} else if (rs != NULL && (rs->renameType == OBJECT_TABLE || rs->renameType == OBJECT_MATVIEW)) {
				c->i[0] = 3;
				c->p[2] = rs->relation->relname;
				c->p[3] = rs->newname;
			} else if (rs != NULL && rs->renameType == OBJECT_INDEX) {
				c->i[0] = 4;
				c->u[1] = OidIsValid(relid) ? IndexGetRelation(relid, false) : InvalidOid;
				c->p[2] = rs->relation->relname;
				c->p[3] = rs->newname;
			} else if (as != NULL && (as->objectType == OBJECT_TABLE || as->objectType == OBJECT_MATVIEW)) {
				c->i[0] = 5;
				c->p[3] = as->newschema;
			}
			break;
		}
		case 8: {
			Oid *arr;
			SIFT_INVARIANT(SPI_execute(c->p[0], true, 0) == SPI_OK_SELECT, "%s", (const char *)c->p[1]);
			arr = SPI_processed > 0 ? palloc((Size)SPI_processed * sizeof(Oid)) : NULL;
			for (uint64 i = 0; i < SPI_processed; i++) {
				bool isnull;
				arr[i] = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &isnull));
			}
			c->p[2] = arr;
			c->i[0] = (int64)SPI_processed;
			break;
		}
		case 9: {
			Oid *rels;
			char **names, **vals;
			SIFT_INVARIANT(SPI_execute("SELECT rel::pg_catalog.oid, name, value FROM sift.table_option_values WHERE name IN ('connect', 'scope') ORDER BY 1, 2", true, 0) == SPI_OK_SELECT, "sift: table options failed");
			rels = SPI_processed > 0 ? palloc((Size)SPI_processed * sizeof(Oid)) : NULL;
			names = SPI_processed > 0 ? palloc((Size)SPI_processed * sizeof(char *)) : NULL;
			vals = SPI_processed > 0 ? palloc((Size)SPI_processed * sizeof(char *)) : NULL;
			for (uint64 i = 0; i < SPI_processed; i++) {
				HeapTuple row = SPI_tuptable->vals[i];
				bool isnull;
				rels[i] = DatumGetObjectId(SPI_getbinval(row, SPI_tuptable->tupdesc, 1, &isnull));
				names[i] = SPI_getvalue(row, SPI_tuptable->tupdesc, 2);
				vals[i] = SPI_getvalue(row, SPI_tuptable->tupdesc, 3);
			}
			c->p[0] = rels;
			c->p[1] = names;
			c->p[2] = vals;
			c->i[0] = (int64)SPI_processed;
			break;
		}
		case 10: {
			Oid schema = get_namespace_oid("sift", true);
			c->b[0] = OidIsValid(schema) && OidIsValid(get_relname_relid(c->p[0], schema));
			break;
		}
		case 11: {
			Oid argtypes[3];
			Datum vals[3];
			int nargs = c->i[0] == 2 ? 2 : 3;
			if (c->i[0] == 0) {
				argtypes[0] = TEXTOID;
				argtypes[1] = OIDOID;
				argtypes[2] = TEXTOID;
				vals[0] = CStringGetTextDatum(c->p[1]);
				vals[1] = ObjectIdGetDatum((Oid)c->u[0]);
				vals[2] = CStringGetTextDatum(c->p[2]);
			} else if (c->i[0] == 1) {
				argtypes[0] = OIDOID;
				argtypes[1] = TEXTOID;
				argtypes[2] = TEXTOID;
				vals[0] = ObjectIdGetDatum((Oid)c->u[0]);
				vals[1] = CStringGetTextDatum(c->p[1]);
				vals[2] = CStringGetTextDatum(c->p[2]);
			} else {
				argtypes[0] = TEXTOID;
				argtypes[1] = TEXTOID;
				vals[0] = CStringGetTextDatum(c->p[1]);
				vals[1] = CStringGetTextDatum(c->p[2]);
			}
			SIFT_INVARIANT(SPI_execute_with_args(c->p[0], nargs, argtypes, vals, NULL, false, 0) >= 0, "sift: the update of a name failed");
			break;
		}
		case 12:
			if (c->i[0] == 0) {
				int n = 0;
				c->p[0] = oids_from_list(find_all_inheritors((Oid)c->u[0], NoLock, NULL), &n);
				c->i[1] = n;
			} else if (c->i[0] == 1) {
				c->i[1] = get_attnum((Oid)c->u[0], c->p[0]);
			} else {
				c->p[4] = quote_qualified_identifier(c->p[0], c->p[1]);
				c->p[5] = quote_qualified_identifier(c->p[2], c->p[3]);
			}
			break;
		case 13:
			if (c->i[0] == 0)
				c->p[0] = table_open((Oid)c->u[0], (LOCKMODE)c->i[1]);
			else if (c->i[0] == 1)
				table_close(c->p[0], (LOCKMODE)c->i[1]);
			else if (c->i[0] == 2)
				c->p[0] = index_open((Oid)c->u[0], (LOCKMODE)c->i[1]);
			else if (c->i[0] == 3)
				index_close(c->p[0], (LOCKMODE)c->i[1]);
			else
				CommandCounterIncrement();
			break;
		case 14:
			if (c->i[0] == 0) {
				int n = 0;
				c->u[0] = sift_col_am_oid();
				c->p[1] = oids_from_list(RelationGetIndexList(c->p[0]), &n);
				c->i[1] = n;
			} else if (c->i[0] == 1) {
				Oid am = get_rel_relam((Oid)c->u[0]);
				c->u[1] = am;
				c->b[0] = sift_am_oid_is_derived(am);
			} else if (c->i[0] == 2) {
				c->b[0] = ((Relation)c->p[0])->rd_rel->relkind == RELKIND_INDEX;
			} else {
				Relation index = c->p[0];
				c->b[0] = sift_am_oid_is_derived(index->rd_rel->relam);
				c->u[0] = index->rd_index->indrelid;
			}
			break;
		case 15:
			if (c->i[0] == 0) {
				uint32 bh = 0, sh = 0;
				c->b[0] = sift_derived_capture_identity(c->p[0], c->p[1], &bh, &sh);
				c->u[0] = bh;
				c->u[1] = sh;
			} else if (c->i[0] == 1) {
				sift_derived_rekey(c->p[0], c->p[1], (uint32)c->u[0], (uint32)c->u[1]);
			} else if (c->i[0] == 2) {
				sift_col_set_options(c->p[0], c->p[1]);
			} else if (c->i[0] == 3) {
				Relation index = c->p[0];
				if (!sift_col_rekey(index, (AttrNumber)c->i[1], c->p[1], c->p[2]))
					ereport(NOTICE,
							(errmsg("sift_col index \"%s\": its segments cannot follow the rename of column \"%s\" to \"%s\"", sift_col_final_name(index), (const char *)c->p[1], (const char *)c->p[2]),
							 errdetail("They do not hold the leaves the index names now, so it stays stale: reads refuse it until it is built again."),
							 errhint("CREATE INDEX CONCURRENTLY a new index like this one, then DROP INDEX %s: no scan is lost.", quote_qualified_identifier(get_namespace_name(RelationGetNamespace(index)), RelationGetRelationName(index)))));
			} else {
				sift_keystore_follow_names((Oid)c->u[0]);
			}
			break;
		case 16: {
			Oid indexoid = (Oid)c->u[0];
			AttrNumber attno = (AttrNumber)c->i[0];
			const char *to = c->p[0];
			HeapTuple tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(indexoid));
			Form_pg_index ix;
			int *pos_arr;
			int np = 0;
			SIFT_INVARIANT(HeapTupleIsValid(tp), "sift: cache lookup failed for index %u", indexoid);
			ix = (Form_pg_index)GETSTRUCT(tp);
			pos_arr = palloc(Max(ix->indnatts, 1) * sizeof(int));
			for (int pos = 0; pos < ix->indnatts; pos++)
				if (ix->indkey.values[pos] == attno && strcmp(get_attname(indexoid, pos + 1, false), to) != 0)
					pos_arr[np++] = pos;
			ReleaseSysCache(tp);
			c->p[1] = pos_arr;
			c->i[1] = np;
			break;
		}
		case 17: {
			Oid indexoid = (Oid)c->u[0];
			int pos = (int)c->i[0];
			Relation attrel = table_open(AttributeRelationId, RowExclusiveLock);
			HeapTuple tp = SearchSysCacheCopy2(ATTNUM, ObjectIdGetDatum(indexoid), Int16GetDatum(pos + 1));
			if (!HeapTupleIsValid(tp))
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column %d of relation with OID %u does not exist", pos + 1, indexoid)));
			namestrcpy(&((Form_pg_attribute)GETSTRUCT(tp))->attname, c->p[0]);
			sift_cat_update(attrel, tp);
			heap_freetuple(tp);
			table_close(attrel, RowExclusiveLock);
			CommandCounterIncrement();
			break;
		}
		default:
			break;
		}
	);
}
PG_FUNCTION_INFO_V1(sift_col_names_before);
Datum sift_col_names_before(PG_FUNCTION_ARGS) {
	CF_CALL(NULL, sift_rs_col_names_before(fcinfo, &_sift_eb));
	PG_RETURN_NULL();
}
PG_FUNCTION_INFO_V1(sift_names_following);
Datum sift_names_following(PG_FUNCTION_ARGS) {
	PG_RETURN_BOOL(sift_rs_names_is_following());
}
PG_FUNCTION_INFO_V1(sift_col_names_follow);
Datum sift_col_names_follow(PG_FUNCTION_ARGS) {
	Node *stmt;
	if (!CALLED_AS_EVENT_TRIGGER(fcinfo))
		ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
	stmt = ((EventTriggerData *)fcinfo->context)->parsetree;
	if (!IsA(stmt, RenameStmt) && !IsA(stmt, AlterObjectSchemaStmt))
		PG_RETURN_NULL();
	SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "sift: SPI_connect failed");
	sift_rs_names_set_following(true);
	PG_TRY();
	{
		CF_CALL(NULL, sift_rs_col_names_follow_ddl(stmt, &_sift_eb));
	}
	PG_FINALLY();
	{
		sift_rs_names_set_following(false);
		sift_rs_names_before_clear();
	}
	PG_END_TRY();
	SPI_finish();
	PG_RETURN_NULL();
}
typedef struct Flip7ExprRefs {
	const char *from;
	int *locs, n, cap;
} Flip7ExprRefs;
static bool collect_expr_refs(Node *node, void *context) {
	Flip7ExprRefs *refs = context;
	if (node == NULL)
		return false;
	if (IsA(node, ColumnRef)) {
		Node *last = llast(((ColumnRef *)node)->fields);
		if (IsA(last, String) && strcmp(strVal(last), refs->from) == 0) {
			if (refs->n == refs->cap) {
				int ncap = refs->cap ? refs->cap * 2 : 16;
				refs->locs = refs->locs ? repalloc(refs->locs, ncap * sizeof(int)) : palloc(ncap * sizeof(int));
				refs->cap = ncap;
			}
			refs->locs[refs->n++] = ((ColumnRef *)node)->location;
		}
		return false;
	}
	return raw_expression_tree_walker(node, collect_expr_refs, refs);
}
char *sift_names_rewrite_expr(const char *text, const char *from, const char *to) {
	static const char prefix[] = "SELECT ";
	Flip7ExprRefs refs = {.from = from};
	char *sql = psprintf("%s%s", prefix, text);
	List *stmts = raw_parser(sql, RAW_PARSE_DEFAULT);
	if (list_length(stmts) != 1 || !IsA(linitial_node(RawStmt, stmts)->stmt, SelectStmt))
		ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("sift._names_expr: the argument is not one expression")));
	(void)raw_expression_tree_walker(linitial_node(RawStmt, stmts)->stmt, collect_expr_refs, &refs);
	return sift_rs_names_splice_expr(sql, sizeof(prefix) - 1, refs.locs, refs.n, to);
}
PG_FUNCTION_INFO_V1(sift_names_expr);
Datum sift_names_expr(PG_FUNCTION_ARGS) {
	if (PG_ARGISNULL(0))
		PG_RETURN_NULL();
	SIFT_ARG_REQUIRED(1, "sift._names_expr", "from_name");
	SIFT_ARG_REQUIRED(2, "sift._names_expr", "to_name");
	PG_RETURN_TEXT_P(cstring_to_text(sift_names_rewrite_expr(text_to_cstring(PG_GETARG_TEXT_PP(0)), text_to_cstring(PG_GETARG_TEXT_PP(1)), text_to_cstring(PG_GETARG_TEXT_PP(2)))));
}
PG_FUNCTION_INFO_V1(sift_names_exprs);
Datum sift_names_exprs(PG_FUNCTION_ARGS) {
	ArrayType *a;
	Datum *elems;
	bool *nulls;
	int n;
	char *from, *to;
	if (PG_ARGISNULL(0))
		PG_RETURN_NULL();
	SIFT_ARG_REQUIRED(1, "sift._names_exprs", "from_name");
	SIFT_ARG_REQUIRED(2, "sift._names_exprs", "to_name");
	a = PG_GETARG_ARRAYTYPE_P(0);
	from = text_to_cstring(PG_GETARG_TEXT_PP(1));
	to = text_to_cstring(PG_GETARG_TEXT_PP(2));
	deconstruct_array_builtin(a, TEXTOID, &elems, &nulls, &n);
	for (int i = 0; i < n; i++)
		if (!nulls[i])
			elems[i] = CStringGetTextDatum(sift_names_rewrite_expr(TextDatumGetCString(elems[i]), from, to));
	PG_RETURN_ARRAYTYPE_P(construct_md_array(elems, nulls, ARR_NDIM(a), ARR_DIMS(a), ARR_LBOUND(a), TEXTOID, -1, false, TYPALIGN_INT));
}
PG_FUNCTION_INFO_V1(sift_names_option);
Datum sift_names_option(PG_FUNCTION_ARGS) {
	char *value, *written;
	if (PG_ARGISNULL(1))
		PG_RETURN_NULL();
	SIFT_ARG_REQUIRED(0, "sift._names_option", "option");
	SIFT_ARG_REQUIRED(2, "sift._names_option", "from_name");
	SIFT_ARG_REQUIRED(3, "sift._names_option", "to_name");
	value = text_to_cstring(PG_GETARG_TEXT_PP(1));
	written = sift_names_list_option(text_to_cstring(PG_GETARG_TEXT_PP(0)), value, text_to_cstring(PG_GETARG_TEXT_PP(2)), text_to_cstring(PG_GETARG_TEXT_PP(3)));
	PG_RETURN_TEXT_P(cstring_to_text(written != NULL ? written : value));
}
typedef struct Flip7SpecColInfo {
	const char *name;
	int			shred_type;
	int			group;
} Flip7SpecColInfo;
typedef struct Flip7SpecGroupInfo {
	const char *name;
	int			kind;
	int			ncols;
	const int  *cols;
} Flip7SpecGroupInfo;
typedef struct Flip7SlotData {
	uint8		state;
	uint8		tag;
	int64		val_i;
	double		val_f;
	uint32		str_off;
	uint32		str_len;
} Flip7SlotData;
const char *
sift_flip7_jsonb_desc_attr_info(TupleDesc desc, int attno, bool *is_jsonb, bool *is_array) {
	Oid			typid = TupleDescAttr(desc, attno - 1)->atttypid;
	*is_jsonb = typid == JSONBOID;
	*is_array = sift_shred_array_elem_ok(get_element_type(typid));
	return NameStr(TupleDescAttr(desc, attno - 1)->attname);
}
SiftShredSpec *
sift_flip7_jsonb_spec_parse(MemoryContext mcxt, const char *cleaned, int *ncols_out, int *ngroups_out) {
	SiftShredSpec *volatile spec = NULL;
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftStatus	st;
	SIFT_HOST_TRY(NULL, st) {
		spec = sift_shred_spec_parse_one_level(cleaned);
		*ncols_out = spec->ncols;
		*ngroups_out = spec->ngroups;
	}
	SIFT_HOST_CATCH();
	if (st != SIFT_STATUS_OK)
		spec = NULL;
	MemoryContextSwitchTo(old);
	return spec;
}
void
sift_flip7_jsonb_spec_col(const SiftShredSpec *spec, int c, Flip7SpecColInfo *out) {
	out->name = spec->cols[c].name;
	out->shred_type = (int) spec->cols[c].type;
	out->group = spec->cols[c].group;
}
void
sift_flip7_jsonb_spec_group(const SiftShredSpec *spec, int g, Flip7SpecGroupInfo *out) {
	out->name = spec->groups[g].name;
	out->kind = (int) spec->groups[g].kind;
	out->ncols = spec->groups[g].ncols;
	out->cols = spec->groups[g].cols;
}
TupleDesc
sift_flip7_jsonb_index_desc(Relation index, int *natts_out) {
	*natts_out = IndexRelationGetNumberOfAttributes(index);
	return RelationGetDescr(index);
}
uint32
sift_flip7_jsonb_present_mask(Relation index, int which, bool no_present) {
	uint32		mask = 0;
	if (which == SIFT_COL_PRESENT_NONE)
		return 0;
	if (which == SIFT_COL_PRESENT_NULLABLE && no_present)
		return 0;
	for (int i = 0; i < IndexRelationGetNumberOfAttributes(index) && i < 31; i++) {
		AttrNumber	col = index->rd_index->indkey.values[i];
		bool		nullable = true;
		if (TupleDescAttr(RelationGetDescr(index), i)->atttypid != JSONBOID)
			continue;
		if (which == SIFT_COL_PRESENT_NULLABLE && col != 0) {
			HeapTuple	tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum(index->rd_index->indrelid), Int16GetDatum(col));
			if (HeapTupleIsValid(tp)) {
				nullable = !((Form_pg_attribute) GETSTRUCT(tp))->attnotnull;
				ReleaseSysCache(tp);
			}
		}
		if (nullable)
			mask |= 1U << (i + 1);
	}
	return mask;
}
typedef struct Flip7ShredKeysCleanup {
	dlist_node	link;
	MemoryContextCallback reset;
	SiftShred  *shred;
} Flip7ShredKeysCleanup;
static dlist_head flip7_live_shred_keys = DLIST_STATIC_INIT(flip7_live_shred_keys);
static void
flip7_shred_keys_unlink(void *arg) {
	dlist_delete(&((Flip7ShredKeysCleanup *) arg)->link);
}
static void
flip7_shred_keys_at_exit(int code, Datum arg) {
	dlist_iter	it;
	dlist_foreach(it, &flip7_live_shred_keys)
		sift_shred_reset_keys(dlist_container(Flip7ShredKeysCleanup, link, it.cur)->shred);
}
SiftShred *
sift_flip7_jsonb_shred_ensure(MemoryContext mcxt, const SiftShredSpec *spec, bool keep_payloads) {
	static bool hooked = false;
	SiftShred *volatile sh = NULL;
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftStatus	st;
	SIFT_HOST_TRY(NULL, st) {
		sh = sift_shred_create(spec, NULL, true);
		for (int g = 1; g < spec->ngroups; g++)
			if (spec->groups[g].kind == SIFT_SHRED_MAP) {
				Flip7ShredKeysCleanup *entry = MemoryContextAlloc(sh->mcxt, sizeof(*entry));
				if (!hooked) {
					sift_shm_register_before_exit(flip7_shred_keys_at_exit, 0);
					hooked = true;
				}
				entry->shred = sh;
				entry->reset = (MemoryContextCallback) {.func = flip7_shred_keys_unlink, .arg = entry};
				dlist_push_head(&flip7_live_shred_keys, &entry->link);
				MemoryContextRegisterResetCallback(sh->mcxt, &entry->reset);
				break;
			}
		if (keep_payloads)
			sh->pay_fn = sift_shred_pay_jsonb;
	}
	SIFT_HOST_CATCH();
	if (st != SIFT_STATUS_OK)
		sh = NULL;
	MemoryContextSwitchTo(old);
	return sh;
}
void
sift_flip7_jsonb_shred_set_pay_fn(SiftShred *sh) {
	sh->pay_fn = sift_shred_pay_jsonb;
}
bool
sift_flip7_jsonb_shred_row_fill(SiftShred *sh, MemoryContext mcxt, int natts,
								const char *const *names, const bool *has_leaves, const bool *is_array,
								const Datum *values, const bool *isnull, SiftShredRecheck *rc,
								const char **text_out) {
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftShredLimits limits = sh->limits;
	const char *(*pay_fn) (const void *, uint32 *) = sh->pay_fn;
	bool volatile ok = false;
	SiftStatus	st;
	*text_out = NULL;
	if (rc != NULL) {
		sh->limits.max_elems = Max(limits.max_elems, SIFT_SHRED_RECHECK_ELEMS);
		sh->limits.max_bytes = Max(limits.max_bytes, SIFT_SHRED_RECHECK_BYTES);
		sh->pay_fn = NULL;
	}
	SIFT_HOST_TRY(NULL, st) {
		if (rc != NULL)
			sift_shred_recheck_begin(rc);
		sift_shred_begin(sh);
		sift_shred_enter(sh, false);
		sift_shred_in_row(sh);
		for (int i = 0; i < natts; i++) {
			SiftShredKey k;
			if (!has_leaves[i] || isnull[i])
				continue;
			k = sift_shred_key(sh, names[i], strlen(names[i]));
			if (k == SIFT_SHRED_SKIP)
				continue;
			sh->ev = NULL;
			if (is_array[i])
				sift_shred_array(sh, DatumGetArrayTypeP(values[i]));
			else
				sift_shred_value_rc(sh, DatumGetJsonbP(values[i]), rc);
			if (k == SIFT_SHRED_STOP)
				break;
		}
		sift_shred_leave(sh);
		sift_shred_finish(sh);
		if (sh->doc.ntext > 0)
			*text_out = memcpy(MemoryContextAlloc(mcxt, sh->doc.ntext), sh->doc.text, sh->doc.ntext);
		ok = true;
	}
	SIFT_HOST_CATCH();
	if (st != SIFT_STATUS_OK)
		ok = false;
	sh->limits = limits;
	sh->pay_fn = pay_fn;
	MemoryContextSwitchTo(old);
	return ok;
}
void
sift_flip7_jsonb_doc_slot(const SiftShred *sh, int col, uint32 idx, Flip7SlotData *out) {
	const SiftShredCol *c = &sh->doc.col[col];
	out->state = c->state[idx];
	out->tag = c->tag[idx];
	out->val_i = c->val[idx].i;
	out->val_f = c->val[idx].f;
	out->str_off = c->val[idx].s.off;
	out->str_len = c->val[idx].s.len;
}
void
sift_flip7_jsonb_doc_group_info(const SiftShred *sh, int grp, uint32 *n_out, uint8 *lstate_out, uint8 *ltag_out) {
	const SiftShredGroup *g = &sh->doc.grp[grp];
	*n_out = g->n;
	*lstate_out = g->lstate[0];
	*ltag_out = g->ltag[0];
}
const char *
sift_flip7_jsonb_doc_group_key(const SiftShred *sh, int grp, uint32 idx, uint32 *len_out) {
	uint32		id = sh->doc.grp[grp].keyid[idx];
	return id == SIFT_SHRED_NO_KEY ? NULL : sift_cdict_str(sh->dict, id, len_out);
}
const char *
sift_flip7_jsonb_doc_pay(const SiftShred *sh, int32 key, uint32 slot, uint32 *len_out, uint8 *tag_out) {
	return sift_shred_pay(&sh->doc, key, slot, len_out, tag_out);
}
SiftColShredAdapter *
sift_col_shred_create_for(MemoryContext mcxt, TupleDesc desc, int natts, const char *paths) {
	char		bad_key[256] = {0};
	SiftFfiFrame frame;
	SiftColShredAdapter *a;
	sift_ffi_frame_push(&frame, NULL);
	a = sift_rs_col_shred_create_for(mcxt, desc, natts, paths, bad_key, sizeof(bad_key));
	sift_ffi_frame_pop(&frame);
	if (a == NULL) {
		if (frame.saved_err != NULL)
			sift_error_rethrow(frame.saved_err);
		ereport(ERROR,
				(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
				 errmsg("the paths option names \"%s\", which is not a jsonb column of the index", bad_key),
				 errhint("A path starts with the name of an indexed jsonb column.")));
	}
	return a;
}
SiftColShredAdapter *
sift_col_shred_create(MemoryContext mcxt, Relation index, uint32 present) {
	TupleDesc	desc = NULL;
	int			natts = 0;
	const char *paths = sift_rs_col_shred_index_paths(index, &desc, &natts);
	SiftColShredAdapter *a;
	if (paths == NULL)
		return NULL;
	a = sift_col_shred_create_for(mcxt, desc, natts, pstrdup(paths));
	sift_rs_col_shred_add_present(a, present);
	return a;
}
void
sift_col_shred_row_rc(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftColRow *row,
					  const int *first, MemoryContext mcxt, SiftShredRecheck *rc) {
	SiftFfiFrame frame;
	bool		ok;
	sift_ffi_frame_push(&frame, NULL);
	ok = sift_rs_col_shred_row_rc(a, values, isnull, row, first, mcxt, rc);
	sift_ffi_frame_pop(&frame);
	if (!ok && frame.saved_err != NULL)
		sift_error_rethrow(frame.saved_err);
}
void
sift_col_shred_row(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftColRow *row,
				   const int *first, MemoryContext mcxt) {
	sift_col_shred_row_rc(a, values, isnull, row, first, mcxt, NULL);
}
#define SAMPLE_CHUNKS	16
#define CHUNK_BLOCKS	32
typedef struct SuggestTree SuggestTree;
extern SuggestTree *sift_rs_suggest_new(int ncols, int ngroups);
extern void sift_rs_suggest_free(SuggestTree *tree);
extern uint32 sift_rs_suggest_docs(const SuggestTree *tree);
extern SiftStatus sift_rs_suggest_walk_doc(SuggestTree *tree, const void *jb, bool over_mem, bool *cont_out, SiftErrBuf *err);
extern char *sift_rs_suggest_emit(SuggestTree *tree, const char *col, int *ncols_io, int *ngroups_io);
static bool
suggest_doc(SuggestTree *tree, SiftMemTracker *mt, TupleTableSlot *slot, AttrNumber attno, MemoryContext doc_cx) {
	bool isnull, cont = false;
	Datum d = slot_getattr(slot, attno, &isnull);
	MemoryContext old;
	CHECK_FOR_INTERRUPTS();
	if (isnull)
		return false;
	old = MemoryContextSwitchTo(doc_cx);
	SIFT_RS_CALL(NULL, sift_rs_suggest_walk_doc(tree, DatumGetJsonbP(d), sift_mem_pressure(mt, false) >= SIFT_MEM_SOFT, &cont, &_sift_eb));
	MemoryContextSwitchTo(old);
	MemoryContextReset(doc_cx);
	return cont;
}
char *
sift_col_suggest_spec(Relation rel, AttrNumber attno, const char *col, int count, int *ncols, int *ngroups,
					  const SiftColSample *sample) {
	MemoryContext tree_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift suggest paths");
	MemoryContext doc_cx = AllocSetContextCreate(CurrentMemoryContext, "sift suggest document", ALLOCSET_SMALL_SIZES);
	SiftMemTracker mt;
	SuggestTree *tree = sift_rs_suggest_new(*ncols, *ngroups);
	char *volatile result = NULL;
	sift_mem_init_sub(&mt, "col_suggest", tree_cx, false, sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1));
	PG_TRY();
	{
		if (sample != NULL) {
			TupleTableSlot *slot = MakeSingleTupleTableSlot(RelationGetDescr(rel), &TTSOpsHeapTuple);
			int			quota = (count + Max(sample->nranges, 1) - 1) / Max(sample->nranges, 1);
			int			range = -1,
						got = 0;
			for (int i = 0; i < sample->nrows && (int) sift_rs_suggest_docs(tree) < count; i++) {
				const SiftColSampleRow *row = &sample->rows[i];
				if (row->range != range) {
					range = row->range;
					got = 0;
				}
				if (got < quota) {
					ExecStoreHeapTuple(row->tuple, slot, false);
					got += suggest_doc(tree, &mt, slot, attno, doc_cx);
				}
			}
			ExecDropSingleTupleTableSlot(slot);
		}
		else {
			BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
			bool		heap = rel->rd_tableam == GetHeapamTableAmRoutine();
			int			nchunks = heap ? (int) Min(SAMPLE_CHUNKS, nblocks) : 1;
			Snapshot	snap = GetActiveSnapshot();
			TupleTableSlot *slot = table_slot_create(rel, NULL);
			for (int c = 0; c < nchunks && (int) sift_rs_suggest_docs(tree) < count; c++) {
				BlockNumber start = (BlockNumber) ((uint64) c * nblocks / nchunks),
							len = Min(CHUNK_BLOCKS, Max(1, nblocks / nchunks));
				int			quota = (count + nchunks - 1) / nchunks,
							got = 0;
				TableScanDesc scan = table_beginscan_strat(rel, snap, 0, NULL, true, false);
				if (heap)
					heap_setscanlimits(scan, start, len);
				while (got < quota && table_scan_getnextslot(scan, ForwardScanDirection, slot))
					got += suggest_doc(tree, &mt, slot, attno, doc_cx);
				table_endscan(scan);
			}
			ExecDropSingleTupleTableSlot(slot);
		}
		result = sift_rs_suggest_emit(tree, col, ncols, ngroups);
		if (result != NULL)
			(void) sift_shred_spec_parse(result);
	}
	PG_FINALLY();
	{
		sift_rs_suggest_free(tree);
		MemoryContextDelete(doc_cx);
		MemoryContextDelete(tree_cx);
	}
	PG_END_TRY();
	return result;
}
Datum
sift_col_suggest_paths(PG_FUNCTION_ARGS) {
	Oid			relid;
	int			sample = PG_ARGISNULL(2) ? 2000 : PG_GETARG_INT32(2);
	char	   *col;
	Relation	rel;
	AttrNumber	attno;
	int			ncols = 0,
				ngroups = 0;
	char	   *result;
	SIFT_ARG_REQUIRED(0, "sift.suggest_paths", "rel");
	SIFT_ARG_REQUIRED(1, "sift.suggest_paths", "column_name");
	relid = sift_rel_must_exist(PG_GETARG_OID(0));
	col = text_to_cstring(PG_GETARG_TEXT_PP(1));
	if (sample < 1 || sample > 100000)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sample must be between 1 and 100000")));
	rel = table_open(relid, AccessShareLock);
	if (rel->rd_rel->relkind != RELKIND_RELATION && rel->rd_rel->relkind != RELKIND_MATVIEW)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a table", RelationGetRelationName(rel))));
	if (pg_class_aclcheck(relid, GetUserId(), ACL_SELECT) != ACLCHECK_OK)
		aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(rel->rd_rel->relkind), RelationGetRelationName(rel));
	if (check_enable_rls(relid, InvalidOid, false) == RLS_ENABLED)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("\"%s\" has row-level security", RelationGetRelationName(rel)),
						errhint("Declare the paths by hand: the documents are not read past a policy.")));
	attno = get_attnum(relid, col);
	if (attno == InvalidAttrNumber)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column \"%s\" does not exist", col)));
	if (TupleDescAttr(RelationGetDescr(rel), attno - 1)->atttypid != JSONBOID)
		ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH), errmsg("column \"%s\" is not jsonb", col)));
	if (sift_attr_is_virtual(TupleDescAttr(RelationGetDescr(rel), attno - 1)))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("column \"%s\" is a virtual generated column: no row stores its documents", col),
						errhint("Ask for the paths of the column it is computed from.")));
	result = sift_col_suggest_spec(rel, attno, col, sample, &ncols, &ngroups, NULL);
	if (result != NULL)
		(void) sift_shred_spec_parse(result);
	table_close(rel, AccessShareLock);
	if (result == NULL)
		PG_RETURN_NULL();
	PG_RETURN_TEXT_P(cstring_to_text(result));
}
