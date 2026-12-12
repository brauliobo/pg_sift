#include "postgres.h"

#include <ctype.h>

#include "access/table.h"
#include "access/relation.h"
#include "access/reloptions.h"
#include "access/genam.h"
#include "access/transam.h"
#include "access/xact.h"
#include "catalog/pg_depend.h"
#include "catalog/index.h"
#include "commands/defrem.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/fmgroids.h"
#include "core/errctx.h"
#include "core/depend.h"
#include "core/restrict.h"
#include "catalog/dependency.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parse_clause.h"
#include "parser/parse_collate.h"
#include "parser/parse_relation.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "common/keywords.h"
#include "parser/scanner.h"
#include "parser/parser.h"

#include "agg/safety.h"
#include "col/am/int.h"
#include "col/am/conn_route.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"
#include "core/compat.h"
#include "core/subxact.h"
#include "core/catname.h"
#include "core/catalog.h"
#include "core/f2/meta.h"
#include "col/api/ident.h"
#include "col/api/journal.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "col/f2/preagg/am.h"

const char *
sift_list_lookup_option(Relation index)
{
	if (index->rd_rel->relam == sift_catalog()->preagg_am)
	{
		const SiftPreaggIndexOptions *opts = (const SiftPreaggIndexOptions *) index->rd_options;

		return opts != NULL ? GET_STRING_RELOPTION(opts, list_lookup) : NULL;
	}
	const SiftColOptions *opts = sift_col_is_index(index) ? sift_col_options(index) : NULL;

	return opts != NULL ? GET_STRING_RELOPTION(opts, list_lookup) : NULL;
}

SiftListLookupSource
sift_list_lookup_source(Relation index)
{
	const char *value = sift_list_lookup_option(index);

	return (SiftListLookupSource) {
		.index = index,.base = index,.schema = sift_col_rel(index)->schema,
		.decl = value ? sift_list_lookup_parse(value, NULL) : NULL
	};
}

static void
syntax_error(const char *expected)
{
	ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("invalid list_lookup declaration: expected %s", expected)));
}

static void
space(const char **p)
{
	*p += strspn(*p, " \t\n\r\f\v");
}

static bool
take(const char **p, const char *token)
{
	size_t		n = strlen(token);

	space(p);
	if (strncmp(*p, token, n) != 0 || (isalpha((unsigned char) token[0]) && !isspace((unsigned char) (*p)[n])))
		return false;
	*p += n;
	space(p);
	return true;
}

static void
need(const char **p, const char *token)
{
	if (!take(p, token))
		syntax_error(token);
}

static char *
name(const char **p, const char *stops)
{
	char	   *result = sift_ident_take(p, stops);

	if (*result == '\0')
		syntax_error("a name");
	return result;
}

static void
relation_name(const char **p, SiftListLookupDecl *d, int side)
{
	char	   *first = name(p, ".(");

	if (take(p, "."))
	{
		d->schema[side] = first;
		first = name(p, "(");
	}
	d->relation[side] = first;
	need(p, "(");
}

static bool
bypass_suffix(const char *p)
{
	const char *end;

	if (strncmp(p, "bypass", 6) != 0 || !isspace((unsigned char) p[6]))
		return false;
	p += 6;
	space(&p);
	if (*p == '"')
	{
		for (end = p + 1; *end && (*end != '"' || end[1] == '"'); end += *end == '"' ? 2 : 1)
			;
		if (*end != '"')
			return false;
		end++;
	}
	else
		end = p + strcspn(p, " \t\n\r\f\v");
	if (end == p)
		return false;
	space(&end);
	return *end == '\0';
}

/* The SQL scanner keeps bypass inside literals and comments out of the option grammar. */
static void
read_where(const char **p, SiftListLookupDecl *d)
{
	core_yy_extra_type extra;
	core_yyscan_t scanner = scanner_init(*p, &extra, &ScanKeywords, ScanKeywordTokens);
	core_YYSTYPE token;
	YYLTYPE		loc;
	int			kind,
				depth = 0;
	const char *end = *p + strlen(*p);
	List	   *raw;

	while ((kind = core_yylex(&token, &loc, scanner)) != 0)
	{
		if (depth == 0 && loc > 0 && isspace((unsigned char) (*p)[loc - 1]) && bypass_suffix(*p + loc))
		{
			end = *p + loc;
			break;
		}
		depth += kind == '(' || kind == '[';
		depth -= kind == ')' || kind == ']';
	}
	scanner_finish(scanner);
	d->where = pnstrdup(*p, end - *p);
	*p = end;
	raw = raw_parser(psprintf("CREATE INDEX ON t (x) WHERE (%s\n)", d->where), RAW_PARSE_DEFAULT);
	if (list_length(raw) != 1 || !IsA(linitial_node(RawStmt, raw)->stmt, IndexStmt))
		syntax_error("a WHERE expression");
}

SiftListLookupDecl *
sift_list_lookup_parse(const char *p, const char *unnest)
{
	SiftListLookupDecl *d = palloc0(sizeof(*d));

	char	   *first = name(&p, unnest != NULL ? ":-" : ":");

	if (take(&p, ":"))
	{
		d->list_path = first;
		d->fk = name(&p, "-");
	}
	else
	{
		if (unnest == NULL)
			syntax_error(":");
		d->list_path = pstrdup(unnest);
		d->fk = first;
	}
	need(&p, "->");
	relation_name(&p, d, 0);
	d->entity_pk = name(&p, ",");
	need(&p, ",");
	d->entity_attr = name(&p, ")");
	need(&p, ")");
	need(&p, "|");
	relation_name(&p, d, 1);
	d->lk_attr = name(&p, ",");
	need(&p, ",");
	for (int i = 0; i < 2; i++)
	{
		d->key[i] = name(&p, "=");
		need(&p, "=");
		d->raw[i] = name(&p, ",)");
		if (i == 1 || !take(&p, ","))
			break;
	}
	need(&p, ")");
	need(&p, "->");
	need(&p, "(");
	d->out[0] = name(&p, ",)");
	if (take(&p, ","))
		d->out[1] = name(&p, ")");
	need(&p, ")");
	if (take(&p, "where"))
		read_where(&p, d);
	if (take(&p, "bypass"))
		d->bypass = name(&p, " \t\n\r\f\v");
	space(&p);
	if (*p)
		syntax_error("the end of the declaration");
	return d;
}

void
sift_list_lookup_validate(const char *value)
{
	if (value != NULL)
		(void) sift_list_lookup_parse(value, NULL);
}

static bool
unsafe_predicate(Node *node, void *context)
{
	if (node == NULL)
		return false;
	if (IsA(node, Var))
	{
		Var		   *v = castNode(Var, node);

		return v->varno != 1 || v->varlevelsup != 0 || v->varattno <= 0;
	}
	return IsA(node, Param) || IsA(node, SubLink) || expression_tree_walker(node, unsafe_predicate, context);
}

static bool
where_value_atts_walker(Node *node, void *context)
{
	Bitmapset **atts = context;

	if (node == NULL)
		return false;
	if (IsA(node, NullTest))
	{
		NullTest   *test = castNode(NullTest, node);
		Node	   *arg = (Node *) test->arg;

		while (IsA(arg, RelabelType))
			arg = (Node *) castNode(RelabelType, arg)->arg;
		if (!test->argisrow && IsA(arg, Var))
			return false;
	}
	if (IsA(node, Var))
	{
		Var		   *v = castNode(Var, node);

		if (get_typlen(v->vartype) == -1)
			*atts = bms_add_member(*atts, v->varattno);
		return false;
	}
	return expression_tree_walker(node, where_value_atts_walker, context);
}

static bool
unverified_const_call(Node *node, void *context)
{
	Oid			fid = InvalidOid;
	List	   *args = NIL;

	if (node == NULL)
		return false;
	if (IsA(node, FuncExpr))
	{
		fid = ((const FuncExpr *) node)->funcid;
		args = ((const FuncExpr *) node)->args;
	}
	else if (IsA(node, OpExpr) || IsA(node, DistinctExpr) || IsA(node, NullIfExpr))
	{
		OpExpr	   *o = (OpExpr *) node;

		set_opfuncid(o);
		fid = o->opfuncid;
		args = o->args;
	}
	else if (IsA(node, ScalarArrayOpExpr))
	{
		ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) node;

		set_sa_opfuncid(sa);
		fid = sa->opfuncid;
		args = sa->args;
	}
	if (OidIsValid(fid) && fid >= FirstNormalObjectId)
	{
		bool		all_const = true;

		foreach_ptr(Node, a, args)
			if (!IsA(a, Const))
			{
				all_const = false;
				break;
			}
		if (all_const)
			return true;
	}
	return expression_tree_walker(node, unverified_const_call, context);
}

static List *
parse_predicate(Relation rel, const char *text, List **columns)
{
	ParseState *ps;
	Node	   *expr;
	char	   *sql;
	List	   *raw;

	if (text == NULL)
		return NIL;
	sql = psprintf("CREATE INDEX ON t (x) WHERE (%s\n)", text);
	raw = raw_parser(sql, RAW_PARSE_DEFAULT);
	if (list_length(raw) != 1 || !IsA(linitial_node(RawStmt, raw)->stmt, IndexStmt))
		syntax_error("a WHERE expression");
	ps = make_parsestate(NULL);
	ps->p_sourcetext = sql;
	addNSItemToQuery(ps, addRangeTableEntryForRelation(ps, rel, AccessShareLock, NULL, false, true), false, true, true);
	expr = transformWhereClause(ps, castNode(IndexStmt, linitial_node(RawStmt, raw)->stmt)->whereClause, EXPR_KIND_INDEX_PREDICATE, "WHERE");
	assign_expr_collations(ps, expr);
	if (unsafe_predicate(expr, NULL) || contain_mutable_functions(expr))
		ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("list_lookup WHERE must be immutable and reference only lookup columns")));
	if (agg_unplanned_node_may_raise(expr) || ((IsInParallelMode() || !IsTransactionState()) && unverified_const_call(expr, NULL)))
		ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("list_lookup WHERE must not raise errors")));
	if (columns)
		*columns = pull_var_clause(expr, 0);
	expr = eval_const_expressions(NULL, expr);
	free_parsestate(ps);
	return make_ands_implicit(canonicalize_qual((Expr *) expr, true));
}

static List *
owner_predicate(Relation index, Relation lookup, const char *text, List **columns)
{
	Oid			uid;
	int			sec,
				nest;
	List	   *qual = NIL;

	if (!text)
		return NIL;
	GetUserIdAndSecContext(&uid, &sec);
	SetUserIdAndSecContext(index->rd_rel->relowner, sec | SECURITY_LOCAL_USERID_CHANGE | SECURITY_RESTRICTED_OPERATION);
	nest = NewGUCNestLevel();
	RestrictSearchPath();
	PG_TRY();
	{
		qual = parse_predicate(lookup, text, columns);
	}
	PG_FINALLY();
	{
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
	}
	PG_END_TRY();
	return qual;
}

typedef struct LookupPredicate
{
	Relation	index;
	Relation	lookup;
	const char *text;
	List	   *qual;
} LookupPredicate;

static void
owner_predicate_cb(void *arg)
{
	LookupPredicate *p = arg;

	p->qual = owner_predicate(p->index, p->lookup, p->text, NULL);
}

bool
sift_list_lookup_prepare_error(int code)
{
	const int	category = ERRCODE_TO_CATEGORY(code);

	return category == ERRCODE_SYNTAX_ERROR_OR_ACCESS_RULE_VIOLATION || category == ERRCODE_DATA_EXCEPTION ||
		category == ERRCODE_FEATURE_NOT_SUPPORTED || category == ERRCODE_INVALID_SCHEMA_NAME ||
		category == ERRCODE_INVALID_CATALOG_NAME || code == ERRCODE_RAISE_EXCEPTION;
}

bool
sift_list_lookup_predicate(Relation index, Relation lookup, const char *text, List **qual)
{
	LookupPredicate p = {.index = index,.lookup = lookup,.text = text};
	ErrorData  *e;

	*qual = NIL;
	if (text == NULL)
		return true;
	if (IsInParallelMode() || !IsTransactionState())
	{
		SIFT_PG_TRY_QUIET();
		{
			*qual = owner_predicate(index, lookup, text, NULL);
		}
		SIFT_PG_CATCH_QUIET();
		{
			if (!sift_list_lookup_prepare_error(geterrcode()))
				PG_RE_THROW();
			FlushErrorState();
			return false;
		}
		SIFT_PG_END_TRY_QUIET();
		return true;
	}
	e = sift_run_in_subxact(owner_predicate_cb, &p, NULL, NULL, 0);
	if (e == NULL)
	{
		*qual = p.qual;
		return true;
	}
	if (!sift_list_lookup_prepare_error(e->sqlerrcode))
		sift_error_rethrow(e);
	FreeErrorData(e);
	return false;
}

static bool
journal_index(Relation idx, Oid heap)
{
	return idx->rd_index->indrelid == heap && sift_index_ready(idx) && idx->rd_index->indisvalid &&
		sift_col_is_index(idx) && sift_col_row_key_on(idx) && sift_meta_resolve_major(idx) == SIFT_FORMAT2_MAJOR &&
		RelationGetIndexPredicate(idx) == NIL;
}

bool
sift_list_lookup_journal(Relation idx, Oid heap)
{
	return journal_index(idx, heap) && sift_jrnl_on(idx);
}

bool
sift_list_lookup_open_index(Oid oid, bool ddl, Relation *index)
{
	Relation	rel;

	if (ddl)
		rel = try_index_open(oid, AccessShareLock);
	else
	{
		if (!ConditionalLockRelationOid(oid, AccessShareLock))
			return false;
		rel = try_index_open(oid, NoLock);
	}
	if (!rel && !ddl)
		UnlockRelationOid(oid, AccessShareLock);
	*index = rel;
	return true;
}

static Relation
find_journal(Relation heap, bool ddl, SiftLookupStatus *status)
{
	const Oid heap_oid = RelationGetRelid(heap);
	List	   *oids = RelationGetIndexList(heap);
	Oid			candidate = InvalidOid;
	Relation	found = NULL;

	foreach_oid(oid, oids)
	{
		Relation	j;

		if (!sift_list_lookup_open_index(oid, ddl, &j))
		{
			*status = SIFT_LOOKUP_BUSY;
			break;
		}
		if (!j)
			continue;
		if (journal_index(j, heap_oid) && !sift_index_quarantined(j))
		{
			if (ddl ? sift_f2_journal_ready(heap, j) : sift_jrnl_on(j))
			{
				if (ddl && !ConditionalLockRelation(j, ShareUpdateExclusiveLock))
					ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE),
									errmsg("could not lock list_lookup journal \"%s\"", RelationGetRelationName(j))));
				if (ddl && (!journal_index(j, heap_oid) || !sift_f2_journal_ready(heap, j)))
					ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
									errmsg("list_lookup journal \"%s\" changed during binding", RelationGetRelationName(j)),
									errhint("Verify track_changes on the journal and recreate the lookup index.")));
				found = j;
				break;
			}
			if (!OidIsValid(candidate))
				candidate = oid;
		}
		index_close(j, AccessShareLock);
	}
	list_free(oids);
	if (!found && ddl && OidIsValid(candidate))
	{
		LockRelationOid(heap_oid, ShareUpdateExclusiveLock);
		sift_col_drain_writers(heap_oid, ShareLock);
		LockRelationOid(heap_oid, ShareLock);
		found = try_index_open(candidate, ShareUpdateExclusiveLock);
		if (found && journal_index(found, heap_oid) && !sift_index_quarantined(found))
			sift_f2_journal_enable(heap, found);
		else if (found)
		{
			index_close(found, ShareUpdateExclusiveLock);
			found = NULL;
		}
		UnlockRelationOid(heap_oid, ShareLock);
	}
	return found;
}

static AttrNumber
column(Relation rel, const char *col, bool integer, bool ddl)
{
	AttrNumber	a = attnameAttNum(rel, col, false);
	Form_pg_attribute attr;
	Oid			type;

	if (!AttributeNumberIsValid(a))
	{
		if (ddl)
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("list_lookup: column %s.%s does not exist", RelationGetRelationName(rel), col)));
		return InvalidAttrNumber;
	}
	attr = TupleDescAttr(RelationGetDescr(rel), a - 1);
	type = getBaseType(attr->atttypid);

	if (integer ? !sift_conn_integer_type(type) : type != TEXTOID && type != VARCHAROID)
	{
		if (ddl)
			ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH), errmsg("list_lookup: %s.%s must be an existing %s column",
																	RelationGetRelationName(rel), col, integer ? "integer" : "text or varchar")));
		return InvalidAttrNumber;
	}
	if (!integer && !get_collation_isdeterministic(attr->attcollation))
	{
		if (ddl)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("list_lookup column %s.%s must have deterministic collation",
																		RelationGetRelationName(rel), col),
								errhint("Use a deterministic collation on list_lookup columns.")));
		return InvalidAttrNumber;
	}
	return a;
}

static int
leaf(Relation index, const SiftColSchema *s, const char *name, int parent)
{
	TupleDesc	desc = RelationGetDescr(index);

	for (int i = 0; i < s->ncols; i++)
	{
		const SiftColDef *d = &s->cols[i];
		const char *att = NameStr(TupleDescAttr(desc, d->attno - 1)->attname);
		size_t		n = strlen(att);
		const char *path = name;

		if (d->parent != parent || d->lane != 0 || d->flags & SIFT_COLD_DERIVED)
			continue;
		if (parent < 0 && strncmp(name, att, n) == 0 && name[n] == '.')
			path += n + 1;
		if ((parent < 0 && *d->path == '\0' && strcmp(att, name) == 0) || (*d->path != '\0' && (strcmp(d->path, path) == 0 || strcmp(d->path, name) == 0)))
			return i;
		if (parent >= 0 && strncmp(d->path, s->cols[parent].path, strlen(s->cols[parent].path)) == 0)
		{
			const char *sub = d->path + strlen(s->cols[parent].path);

			if (*sub == '.' && strcmp(sub + 1, name) == 0)
				return i;
		}
	}
	return -1;
}

void
sift_list_lookup_resolved_close(SiftListLookupResolved *r, LOCKMODE lock)
{
	for (int i = 0; i < 2; i++)
	{
		if (r->journal[i])
			index_close(r->journal[i], lock);
		if (r->heap[i])
			relation_close(r->heap[i], lock);
	}
}

static Relation
open_heap(Oid fact, const char *schema, const char *name, bool ddl, SiftLookupStatus *status)
{
	Oid			oid;

	if (ddl)
		oid = sift_conn_relation_oid(fact, schema, name, AccessShareLock, false);
	else
	{
		oid = sift_conn_relation_oid(fact, schema, name, NoLock, true);
		if (!OidIsValid(oid))
			return NULL;
		if (!ConditionalLockRelationOid(oid, AccessShareLock))
		{
			*status = SIFT_LOOKUP_BUSY;
			return NULL;
		}
		if (sift_conn_relation_oid(fact, schema, name, NoLock, true) != oid)
		{
			UnlockRelationOid(oid, AccessShareLock);
			return NULL;
		}
	}
	return relation_open(sift_rel_must_exist(oid), NoLock);
}

SiftLookupStatus
sift_list_lookup_resolve(const SiftListLookupSource *source, SiftListLookupResolved *r, bool ddl, const Oid *journals)
{
	Relation	index = source->index;
	Relation	base = source->base;
	const SiftColSchema *s = source->schema;
	const SiftListLookupDecl *d = source->decl;
	const char *key;
	int			keylen, first;

	r->fk = leaf(base, s, d->fk, -1);
	r->group = leaf(base, s, d->list_path, -1);
	if (r->group < 0)
		r->group = leaf(base, s, psprintf("%s[]", d->list_path), -1);
	r->bypass = d->bypass ? leaf(base, s, d->bypass, -1) : -1;
	if (r->fk < 0 || r->group < 0 || s->cols[r->group].kind != SIFT_COLK_GROUP ||
		!sift_conn_integer_type(getBaseType(TupleDescAttr(RelationGetDescr(base), s->cols[r->fk].attno - 1)->atttypid)) ||
		(d->bypass && (r->bypass < 0 || !sift_f2_def_top_key(&s->cols[r->bypass], &key, &keylen) || s->cols[r->bypass].kind != SIFT_COLK_SCALAR)))
		goto bad_leaf;
	for (int i = 0; i < 2; i++)
	{
		r->raw[i] = d->raw[i] ? leaf(base, s, d->raw[i], r->group) : -1;
		if (d->raw[i] && (r->raw[i] < 0 || s->cols[r->raw[i]].type != SIFT_COLT_TEXT))
			goto bad_leaf;
	}
	if (d->bypass && d->out[1] && !d->raw[1])
		goto bad_leaf;

	for (int i = 0; i < 2; i++)
	{
		Oid			oid;
		SiftLookupStatus status = SIFT_LOOKUP_BIND;

		r->heap[i] = open_heap(index->rd_index->indrelid, d->schema[i], d->relation[i], ddl, &status);
		if (!r->heap[i])
			return status;
		oid = RelationGetRelid(r->heap[i]);
		if (oid == index->rd_index->indrelid)
		{
			if (ddl)
				ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("list_lookup relations must differ from the indexed table")));
			return SIFT_LOOKUP_BIND;
		}
		if (pg_class_aclcheck(oid, index->rd_rel->relowner, ACL_SELECT) != ACLCHECK_OK)
		{
			if (!ddl)
				return SIFT_LOOKUP_BIND;
			aclcheck_error(ACLCHECK_NO_PRIV, OBJECT_TABLE, d->relation[i]);
		}
		if (r->heap[i]->rd_rel->relkind != RELKIND_RELATION || r->heap[i]->rd_rel->relam != HEAP_TABLE_AM_OID)
		{
			if (ddl)
				ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("list_lookup: %s must be a heap table", d->relation[i])));
			return SIFT_LOOKUP_BIND;
		}
	}
	r->entity_pk = column(r->heap[0], d->entity_pk, true, ddl);
	r->entity_attr = column(r->heap[0], d->entity_attr, false, ddl);
	r->lk_attr = column(r->heap[1], d->lk_attr, false, ddl);
	if (!r->entity_pk || !r->entity_attr || !r->lk_attr)
		return SIFT_LOOKUP_BIND;
	r->unique = sift_col_row_key_unique(r->heap[0], r->entity_pk);
	if (!OidIsValid(r->unique))
	{
		if (ddl)
			ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("list_lookup entity key must be unique")));
		return SIFT_LOOKUP_BIND;
	}
	for (int i = 0; i < 2; i++)
	{
		if (d->key[i] && !(r->key[i] = column(r->heap[1], d->key[i], false, ddl)))
			return SIFT_LOOKUP_BIND;
		if (d->out[i] && !(r->out[i] = column(r->heap[1], d->out[i], false, ddl)))
			return SIFT_LOOKUP_BIND;
	}
	if (ddl)
		r->qual = owner_predicate(index, r->heap[1], d->where, &r->where_columns);
	else
	{
		if (!sift_list_lookup_predicate(index, r->heap[1], d->where, &r->qual))
			return SIFT_LOOKUP_PREDICATE;
		where_value_atts_walker((Node *) r->qual, &r->where_value_atts);
	}
	r->where = d->where;
	first = RelationGetRelid(r->heap[0]) > RelationGetRelid(r->heap[1]);

	for (int j = 0; j < 2; j++)
	{
		const int i = first ^ j;
		Relation	journal;
		SiftLookupStatus status = SIFT_LOOKUP_JOURNAL;

		if (journals)
		{
			if (!sift_list_lookup_open_index(journals[i], ddl, &journal))
				return SIFT_LOOKUP_BUSY;
		}
		else
			journal = find_journal(r->heap[i], ddl, &status);
		if (!journal)
		{
			if (!ddl)
				return status;
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_OBJECT), errmsg("list_lookup: %s has no Format 2 key journal", d->relation[i]),
							errhint("Create a non-partial sift_col index with track_changes on an integer primary key.")));
		}
		r->journal[i] = journal;
	}
	return SIFT_LOOKUP_OK;

bad_leaf:
	if (ddl)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("list_lookup: invalid foreign key, list, element key or bypass leaf")));
	return SIFT_LOOKUP_BIND;
}

Node *
sift_list_lookup_raw_index_expr(Relation index, AttrNumber att)
{
	bool		isnull;
	Datum		expr = SysCacheGetAttr(INDEXRELID, index->rd_indextuple, att, &isnull);
	char	   *raw;
	Node	   *node;

	if (isnull)
		return NULL;
	raw = TextDatumGetCString(expr);
	node = stringToNode(raw);
	pfree(raw);
	return node;
}

static bool
native_table_ref(Node *node, void *context)
{
	if (node == NULL)
		return false;
	if (IsA(node, Const))
	{
		Const	   *c = castNode(Const, node);

		return c->consttype == REGCLASSOID && !c->constisnull && DatumGetObjectId(c->constvalue) == *(Oid *) context;
	}
	return expression_tree_walker(node, native_table_ref, context);
}

typedef struct OldLookupDeps
{
	Oid         table[2];
	Oid         fact;
	Node       *predicate;
	Node       *expressions;
	bool        standalone;
} OldLookupDeps;

static bool
old_lookup_dependency(Oid relid, const OldLookupDeps *old)
{
	Oid         table = old->standalone ? IndexGetRelation(relid, true) : InvalidOid;
	bool        matches = false;

	for (int i = 0; i < lengthof(old->table); i++)
		matches |= OidIsValid(old->table[i]) && (relid == old->table[i] || (table != old->fact && table == old->table[i]));
	return matches && !native_table_ref(old->predicate, &relid) && !native_table_ref(old->expressions, &relid);
}

static void
clear_lookup_columns(Relation index, const OldLookupDeps *old)
{
	Relation	catalog = table_open(DependRelationId, RowExclusiveLock);
	ScanKeyData keys[2];
	SysScanDesc scan;
	HeapTuple	tuple;

	ScanKeyInit(&keys[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
	ScanKeyInit(&keys[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(index)));
	scan = systable_beginscan(catalog, DependDependerIndexId, true, NULL, lengthof(keys), keys);
	while (HeapTupleIsValid(tuple = systable_getnext(scan)))
	{
		Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tuple);

		if (d->refclassid == RelationRelationId && d->deptype == DEPENDENCY_NORMAL && d->objsubid == 0 &&
			d->refobjid != index->rd_index->indrelid &&
			(d->refobjsubid > 0 || (old != NULL && old_lookup_dependency(d->refobjid, old))))
			sift_cat_delete(catalog, &tuple->t_self);
	}
	systable_endscan(scan);
	table_close(catalog, RowExclusiveLock);
}

static void
depend_on_lookup(Relation index, const SiftListLookupResolved *r)
{
	ObjectAddress from;
	ObjectAddress to;
	AttrNumber	entity[] = {r->entity_pk, r->entity_attr};
	AttrNumber	lookup[] = {r->lk_attr, r->key[0], r->key[1], r->out[0], r->out[1]};
	List	   *columns = r->where_columns;
	RangeTblEntry *rte = makeNode(RangeTblEntry);

	LockRelationOid(r->unique, AccessShareLock);
	if (sift_col_row_key_unique(r->heap[0], r->entity_pk) != r->unique)
		ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("list_lookup entity key must be unique")));

	ObjectAddressSet(from, RelationRelationId, RelationGetRelid(index));
	ObjectAddressSet(to, RelationRelationId, r->unique);
	sift_depend(&from, &to, DEPENDENCY_NORMAL);
	for (int i = 0; i < lengthof(entity); i++)
	{
		ObjectAddressSubSet(to, RelationRelationId, RelationGetRelid(r->heap[0]), entity[i]);
		sift_depend(&from, &to, DEPENDENCY_NORMAL);
	}
	for (int i = 0; i < lengthof(lookup); i++)
		if (lookup[i])
		{
			Form_pg_attribute a = TupleDescAttr(RelationGetDescr(r->heap[1]), lookup[i] - 1);

			columns = lappend(columns, makeVar(1, lookup[i], a->atttypid, a->atttypmod, a->attcollation, 0));
		}
	rte->rtekind = RTE_RELATION;
	rte->relid = RelationGetRelid(r->heap[1]);
	sift_depend_expr(&from, (Node *) columns, list_make1(rte), DEPENDENCY_NORMAL);
	for (int i = 0; i < 2; i++)
		sift_conn_depend(index, r->journal[i]);
}

void
sift_list_lookup_ddl(const SiftListLookupSource *source)
{
	SiftListLookupResolved r = {0};

	if (source->decl != NULL && sift_list_lookup_resolve(source, &r, true, NULL) == SIFT_LOOKUP_OK)
	{
		clear_lookup_columns(source->index, NULL);
		depend_on_lookup(source->index, &r);
	}
	sift_list_lookup_resolved_close(&r, NoLock);
}

void
sift_list_lookup_reset(Relation index, Datum before)
{
	const char *lookup = NULL;
	const char *unnest = NULL;
	const char *current;
	SiftListLookupDecl *d;
	OldLookupDeps deps;

	foreach_ptr(DefElem, option, untransformRelOptions(before))
	{
		if (strcmp(option->defname, "list_lookup") == 0)
			lookup = defGetString(option);
		else if (strcmp(option->defname, "unnest") == 0)
			unnest = defGetString(option);
	}
	if (lookup == NULL)
		return;
	current = sift_list_lookup_option(index);
	if (current != NULL && strcmp(lookup, current) == 0)
		return;
	d = sift_list_lookup_parse(lookup, unnest);
	deps = (OldLookupDeps) {.predicate = sift_list_lookup_raw_index_expr(index, Anum_pg_index_indpred),
		.expressions = sift_list_lookup_raw_index_expr(index, Anum_pg_index_indexprs),.fact = index->rd_index->indrelid,
		.standalone = index->rd_rel->relam == sift_catalog()->preagg_am};
	for (int i = 0; i < lengthof(deps.table); i++)
		deps.table[i] = sift_conn_relation_oid(deps.fact, d->schema[i], d->relation[i], NoLock, true);
	clear_lookup_columns(index, &deps);
}

void
sift_list_lookup_journal_alter(Relation index, Datum before)
{
	const SiftColOptions *old = (const SiftColOptions *) am_col_amoptions(before, false);
	const char *key = old && old->track_changes ? GET_STRING_RELOPTION(old, track_changes) : "auto";
	SiftDependScan scan;
	SiftDependEdge e;

	if (strcmp(key, sift_col_options_row_key(index)) == 0)
		return;
	sift_depend_scan_begin(&scan, RelationRelationId, RelationGetRelid(index), true);
	while (sift_depend_scan_next(&scan, &e))
	{
		Relation	user;

		if (e.deptype != DEPENDENCY_NORMAL || e.subid || e.rel_subid ||
			(!sift_col_is_index_oid(e.rel) && sift_relid_relam(e.rel) != sift_catalog()->preagg_am) ||
			IndexGetRelation(e.rel, true) == index->rd_index->indrelid)
			continue;
		if (!sift_list_lookup_open_index(e.rel, false, &user))
			ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE),
							errmsg("could not lock dependent index \"%s\"", get_rel_name(e.rel))));
		if (!user)
			continue;
		if (sift_list_lookup_option(user))
			ereport(ERROR, (errcode(ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST),
							errmsg("cannot change track_changes on list_lookup journal \"%s\"", RelationGetRelationName(index)),
							errdetail("Index \"%s\" depends on this journal.", RelationGetRelationName(user))));
		index_close(user, AccessShareLock);
	}
	sift_depend_scan_end(&scan);
}

void
sift_list_lookup_check_type(Oid heap, const char *col)
{
	AttrNumber	att = get_attnum(heap, col);
	SiftDependScan scan;
	SiftDependEdge e;

	if (!AttributeNumberIsValid(att))
		return;
	sift_depend_scan_begin(&scan, RelationRelationId, heap, true);
	while (sift_depend_scan_next(&scan, &e))
		if (e.subid == att && e.deptype == DEPENDENCY_NORMAL && e.rel_subid == 0 &&
			(sift_col_is_index_oid(e.rel) || sift_relid_relam(e.rel) == sift_catalog()->preagg_am) &&
			IndexGetRelation(e.rel, true) != heap)
			ereport(ERROR, (errcode(ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST),
							errmsg("cannot alter type of a column used by list_lookup"),
							errdetail("Index %s depends on column \"%s\".", get_rel_name(e.rel), col)));
	sift_depend_scan_end(&scan);
}

void
sift_list_lookup_format1(Relation index)
{
	if (sift_list_lookup_option(index))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("list_lookup requires Format 2"),
							errhint("Use a Format 2 index for list_lookup.")));
}
