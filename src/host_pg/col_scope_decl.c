/*
 * src/host_pg/col_scope_decl.c - Thin PG catalog/ACL/SysCache op-dispatcher and entrypoints
 * for scope declarations (resolution, btree selection, edge sync, leaves, legs live in scope_decl.rs).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include "catalog/dependency.h"
#include "catalog/indexing.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_index.h"
#include "col/keystore/keystore.h"
#include "common/int.h"
#include "core/bounds.h"
#include "core/depend.h"
#include "utils/acl.h"
#include "utils/hsearch.h"
#include "utils/rls.h"
#include "utils/ruleutils.h"
#include <ctype.h>
#include "access/reloptions.h"
#include "col/am/conn_route.h"
#include "core/catmemo.h"
#include "core/subxact.h"
#include "storage/sinval.h"
#include "utils/resowner.h"
typedef struct F2bRsPairBtreeCand {
	uint32 oid;
	bool ok;
	bool named;
	bool has_pred;
	bool is_unique;
} F2bRsPairBtreeCand;
bool sift_agg_scope = true;
double sift_scope_max_multiplicity = 3.0;
int sift_col_scope_refresh_pct = 10;
static bool btree_memo_hooked = false;
static void btree_memo_inval(Datum arg, int cacheid, uint32 hashvalue) { sift_rs_f2b_btree_memo_inval(hashvalue); }
static const SiftScopeRel *decl_rel(const SiftScopeSpec *s, int i) { return i == 0 ? &s->rel : i == 1 ? s->joined : s->via; }
static bool is_pair_btree(Relation idx, AttrNumber member, AttrNumber key) {
	const FormData_pg_index *i = idx->rd_index;
	return idx->rd_rel->relam == BTREE_AM_OID && i->indimmediate && i->indisvalid && i->indisready && i->indnatts == 2 && i->indnkeyatts == 2 &&
		   ((i->indkey.values[0] == member && i->indkey.values[1] == key) || (i->indkey.values[0] == key && i->indkey.values[1] == member));
}
static AttrNumber relation_column(Relation rel, const SiftScopeSpec *s, const SiftScopeRel *r, const char *name, bool via, bool key) {
	AttrNumber att = get_attnum(RelationGetRelid(rel), name);
	if (att == InvalidAttrNumber)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("scope \"%s\": relation \"%s\" has no column \"%s\"", s->key_name, r->name, name)));
	Form_pg_attribute a = TupleDescAttr(RelationGetDescr(rel), att - 1);
	if (sift_attr_is_virtual(a))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": column \"%s\" of \"%s\" is a virtual generated column", s->key_name, name, r->name),
						errhint("A virtual column stores nothing for the scope to read: name a stored column.")));
	const char *why = key && sift_scope_word_type(a->atttypid) ? NULL : sift_keymap_column_refusal(a->atttypid, a->attcollation);
	if (why != NULL)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": column \"%s\" of \"%s\" %s", s->key_name, name, r->name, why),
						errhint("The member and scope key columns are int2, int4, int8, text, varchar or uuid columns.")));
	if (via && !sift_conn_integer_type(a->atttypid))
		ereport(ERROR,
				(errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": the group column \"%s\" of \"%s\" is of type %s, which a scope of two paths does not take as a group", s->key_name, name, r->name, format_type_be(a->atttypid)),
				 errhint("The group column that joins the two relations of the second path is an int2, int4 or int8 column; the member and the scope key may be text, varchar or uuid.")));
	if (!a->attnotnull && s->joined == NULL)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": column \"%s\" of \"%s\" is nullable", s->key_name, name, r->name), errhint("Declare the member and scope key columns NOT NULL: a pair has both keys.")));
	return att;
}
static void open_table_and_cols(Relation heap, const SiftScopeSpec *s, const SiftScopeRel *r, Relation *rel, AttrNumber *a, AttrNumber *b) {
	Oid roid = sift_conn_relation_oid(RelationGetRelid(heap), r->schema, r->name, AccessShareLock, false);
	if (roid == RelationGetRelid(heap))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": the scope relation is the table of the index", s->key_name), errhint("Name the table of (member, scope key) pairs.")));
	*rel = table_open(roid, AccessShareLock);
	if ((*rel)->rd_rel->relkind != RELKIND_RELATION || (*rel)->rd_rel->relam != HEAP_TABLE_AM_OID)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": \"%s\" is not a plain heap table", s->key_name, r->name),
						errhint("The scope relation is a heap table that is not partitioned: a view or a partitioned table is not supported.")));
	if ((*rel)->rd_rel->relpersistence == RELPERSISTENCE_TEMP && heap->rd_rel->relpersistence != RELPERSISTENCE_TEMP)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": \"%s\" is a temporary table", s->key_name, r->name),
						errdetail("The index depends on the btree and the journal of the scope relation, so it would be dropped with the table when the session ends."), errhint("Name a permanent table of pairs.")));
	*a = relation_column(*rel, s, r, r->a, r != &s->rel, false);
	*b = relation_column(*rel, s, r, r->b, false, r == &s->rel);
	if (*a == *b)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": the member and scope key columns are the same column", s->key_name), errhint("A scope relation has two columns: the member key and the scope key.")));
}
static void check_select(const SiftScopeSpec *s, Relation rel, AttrNumber att) {
	Oid role = GetUserId();
	if (pg_class_aclcheck(RelationGetRelid(rel), role, ACL_SELECT) == ACLCHECK_OK || pg_attribute_aclcheck(RelationGetRelid(rel), att, role, ACL_SELECT) == ACLCHECK_OK)
		return;
	const char *tbl = quote_qualified_identifier(get_namespace_name(RelationGetNamespace(rel)), RelationGetRelationName(rel));
	const char *col = get_attname(RelationGetRelid(rel), att, false);
	ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_PRIVILEGE), errmsg("scope \"%s\": permission denied for column \"%s\" of table \"%s\"", s->key_name, col, RelationGetRelationName(rel)),
					errdetail("A scope index reads the pairs of \"%s\" when it is built (CREATE INDEX, REINDEX): the role that builds it needs SELECT on the columns the scope reads.", RelationGetRelationName(rel)),
					errhint("GRANT SELECT (%s) ON %s TO %s.", quote_identifier(col), tbl, quote_identifier(GetUserNameFromId(role, false)))));
}
static void check_same_type(const SiftScopeSpec *s, const char *role, Relation x, AttrNumber xa, Relation y, AttrNumber ya) {
	Oid tx = get_atttype(RelationGetRelid(x), xa), ty = get_atttype(RelationGetRelid(y), ya);
	if (tx != ty)
		ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH),
						errmsg("scope \"%s\": the %s columns \"%s\" of \"%s\" (%s) and \"%s\" of \"%s\" (%s) differ in type", s->key_name, role, get_attname(RelationGetRelid(x), xa, false), RelationGetRelationName(x), format_type_be(tx),
							   get_attname(RelationGetRelid(y), ya, false), RelationGetRelationName(y), format_type_be(ty)),
						errhint("The columns a scope joins are of one type: change a column or the declaration.")));
}
void sift_scope_relation(Relation heap, Relation index, const SiftScopeSpec *s, Relation *rel, AttrNumber *member, AttrNumber *scope_key) {
	AttrNumber fk = get_attnum(RelationGetRelid(heap), s->fk);
	if (fk == InvalidAttrNumber || sift_conn_index_column(index, fk) == InvalidAttrNumber)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("scope \"%s\": \"%s\" is not a column of this index", s->key_name, s->fk), errhint("Name the column of the index that holds the member key.")));
	Form_pg_attribute fkatt = TupleDescAttr(RelationGetDescr(heap), fk - 1);
	const char *why = sift_keymap_column_refusal(fkatt->atttypid, fkatt->attcollation);
	if (why != NULL)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": column \"%s\" %s", s->key_name, s->fk, why), errhint("The member key is an int2, int4, int8, text, varchar or uuid column.")));
	AttrNumber named = get_attnum(RelationGetRelid(heap), s->key_name);
	if (sift_col_is_index(index) && named != InvalidAttrNumber && sift_conn_index_column(index, named) != InvalidAttrNumber)
		ereport(ERROR, (errcode(ERRCODE_DUPLICATE_COLUMN), errmsg("scope \"%s\": the name of the derived key is a column of this index", s->key_name),
						errhint("Give the derived key a name that no column of the index has: key_order names a column or a derived key.")));
	open_table_and_cols(heap, s, &s->rel, rel, member, scope_key);
	if (s->cols != NIL) {
		TupleDesc desc = RelationGetDescr(index);
		bool seen_key = false;
		bool *seen = palloc0_array(bool, Max(desc->natts, 1));
		foreach_ptr(char, name, s->cols) {
			if (strcmp(name, s->key_name) == 0) {
				if (seen_key)
					ereport(ERROR, (errcode(ERRCODE_DUPLICATE_COLUMN), errmsg("scope \"%s\": cols(..) names \"%s\" twice", s->key_name, name), errhint("Name each column once.")));
				seen_key = true;
				continue;
			}
			int found = -1;
			for (int a = 0; a < desc->natts; a++) {
				Form_pg_attribute att = TupleDescAttr(desc, a);
				if (!att->attisdropped && strcmp(NameStr(att->attname), name) == 0) {
					found = a;
					break;
				}
			}
			if (found < 0)
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("scope \"%s\": cols(..) names \"%s\", which is not a column of this index", s->key_name, name),
								errhint("Name columns of the index: the scope segments keep those, the member key and the column the units are cut by.")));
			if (seen[found])
				ereport(ERROR, (errcode(ERRCODE_DUPLICATE_COLUMN), errmsg("scope \"%s\": cols(..) names \"%s\" twice", s->key_name, name), errhint("Name each column once.")));
			seen[found] = true;
		}
		pfree(seen);
	}
	if (!sift_keymap_same_kind(fkatt->atttypid, get_atttype(RelationGetRelid(*rel), *member)))
		ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH),
						errmsg("scope \"%s\": the member column \"%s\" of \"%s\" (%s) and the column \"%s\" of the index (%s) are not of one kind", s->key_name, s->rel.a, s->rel.name,
							   format_type_be(get_atttype(RelationGetRelid(*rel), *member)), s->fk, format_type_be(fkatt->atttypid)),
						errhint("Both are integers, both text or varchar, or both uuid: their values are equal when their bytes are.")));
}
static List *dependent_indexes(Oid index) {
	SiftDependScan scan;
	SiftDependEdge e;
	List *edges = NIL;
	sift_depend_scan_begin(&scan, RelationRelationId, index, false);
	while (sift_depend_scan_next(&scan, &e)) {
		if (e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && e.rel_subid == 0 && get_rel_relkind(e.rel) == RELKIND_INDEX)
			edges = lappend_oid(edges, e.rel);
	}
	sift_depend_scan_end(&scan);
	return edges;
}
static bool btree_unique(Oid btree) {
	Relation idx = index_open(btree, AccessShareLock);
	bool u = idx->rd_index->indisunique;
	index_close(idx, AccessShareLock);
	return u;
}
static bool col_is_text(Relation index, const SiftScopeSpec *s, bool key) {
	Oid rel = sift_conn_relation_oid(index->rd_index->indrelid, s->rel.schema, s->rel.name, NoLock, true);
	return OidIsValid(rel) && sift_keymap_type(get_atttype(rel, get_attnum(rel, key ? s->rel.b : s->rel.a)));
}
SiftStatus sift_cpg_sd_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
		case 1: {
			Relation idx = c->p[0];
			SiftScopeSpecs *sp = sift_scope_specs(idx);
			c->b[0] = idx->rd_index != NULL;
			c->u[0] = sift_scope_fact_oid(idx);
			if (c->i[0] == -2) {
				const SiftScopeSpec *s = c->p[2];
				c->b[1] = s->joined != NULL;
			} else if (c->i[0] >= 0 && sp != NULL && c->i[0] < sp->n) {
				const SiftScopeSpec *s = sp->s[(int)c->i[0]];
				c->p[1] = (void *)s;
				c->b[1] = s->joined != NULL;
				if (c->p[2] != NULL)
					c->b[2] = decl_rel(c->p[2], (int)c->i[1])->index_name != NULL;
			} else {
				c->i[0] = sp != NULL ? sp->n : 0;
			}
			break;
		}
		case 2: {
			Relation rel = NULL;
			AttrNumber a = 0, b = 0;
			sift_scope_relation(c->p[0], c->p[1], c->p[2], &rel, &a, &b);
			c->p[3] = rel;
			c->i[0] = a;
			c->i[1] = b;
			break;
		}
		case 3: {
			Relation rel = NULL;
			AttrNumber a = 0, b = 0;
			const SiftScopeSpec *s = c->p[1];
			open_table_and_cols(c->p[0], s, decl_rel(s, (int)c->i[0]), &rel, &a, &b);
			c->p[2] = rel;
			c->i[1] = a;
			c->i[2] = b;
			break;
		}
		case 4: {
			const SiftScopeSpec *s = c->p[0];
			Relation rel = c->p[1];
			check_select(s, rel, (AttrNumber)c->i[1]);
			check_select(s, rel, (AttrNumber)c->i[2]);
			if (check_enable_rls(RelationGetRelid(rel), InvalidOid, true) == RLS_ENABLED)
				ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_PRIVILEGE), errmsg("scope \"%s\": row-level security applies to \"%s\" for this role", s->key_name, RelationGetRelationName(rel)),
								errdetail("The segments of a scope index hold every pair of the relation, which the policies hide from this role."),
								errhint("Build the index with a role the policies do not apply to (the owner of the relation or a role with BYPASSRLS).")));
			sift_scope_notice_relation(s->key_name, decl_rel(s, (int)c->i[0])->name, rel);
			break;
		}
		case 5: {
			Relation rel = c->p[0];
			const SiftScopeRel *r = decl_rel(c->p[1], (int)c->i[0]);
			List *oids = RelationGetIndexList(rel);
			int n = list_length(oids), k = 0;
			F2bRsPairBtreeCand *cands = n > 0 ? palloc_array(F2bRsPairBtreeCand, n) : NULL;
			foreach_oid(ioid, oids) {
				Relation idx = index_open(ioid, AccessShareLock);
				cands[k++] = (F2bRsPairBtreeCand){.oid = ioid,
												  .ok = is_pair_btree(idx, (AttrNumber)c->i[1], (AttrNumber)c->i[2]),
												  .named = r->index_name != NULL && strcmp(RelationGetRelationName(idx), r->index_name) == 0,
												  .has_pred = !heap_attisnull(idx->rd_indextuple, Anum_pg_index_indpred, NULL),
												  .is_unique = idx->rd_index->indisunique};
				index_close(idx, AccessShareLock);
			}
			c->p[2] = cands;
			c->u[0] = (uint64)k;
			c->b[0] = r->index_name != NULL;
			break;
		}
		case 6: {
			const SiftScopeSpec *s = c->p[0];
			const SiftScopeRel *r = decl_rel(s, (int)c->i[0]);
			int rc = (int)c->i[1];
			if (rc == 1)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": index \"%s\" is not a valid immediate btree on exactly (%s, %s)", s->key_name, r->index_name, r->a, r->b),
								errhint("Name a btree of %s on its member and scope key columns, in either order; it may be unique or not, and partial.", r->name)));
			if (rc == 2)
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_OBJECT), errmsg("scope \"%s\": \"%s\" has no index \"%s\"", s->key_name, r->name, r->index_name), errhint("USING names a btree of the scope relation.")));
			if (rc == 3 || rc == 4)
				ereport(ERROR, (errcode(ERRCODE_AMBIGUOUS_PARAMETER), errmsg("scope \"%s\": \"%s\" has two partial %sbtrees on (%s, %s)", s->key_name, r->name, rc == 4 ? "" : "unique ", r->a, r->b),
								errhint("The predicate of the btree says which rows are pairs: name the one that does with USING <index> after the columns.")));
			break;
		}
		case 7: {
			Oid found = InvalidOid;
			Relation rel = c->p[0];
			foreach_oid(edge, dependent_indexes((Oid)c->u[0])) {
				if (IndexGetRelation(edge, true) != RelationGetRelid(rel))
					continue;
				Relation idx = index_open(edge, AccessShareLock);
				bool ok = is_pair_btree(idx, (AttrNumber)c->i[0], (AttrNumber)c->i[1]);
				index_close(idx, AccessShareLock);
				if (ok) {
					found = edge;
					break;
				}
			}
			c->u[1] = found;
			break;
		}
		case 8:
			if (!btree_memo_hooked) {
				sift_syscache_register(RELOID, btree_memo_inval, (Datum)0);
				btree_memo_hooked = true;
			}
			c->u[2] = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum((Oid)c->u[0]));
			c->u[3] = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum((Oid)c->u[1]));
			break;
		case 9: {
			Relation fact = c->p[0];
			const SiftScopeSpec *s = c->p[1];
			Oid roid = sift_conn_relation_oid(RelationGetRelid(fact), s->rel.schema, s->rel.name, AccessShareLock, true);
			Oid bt = InvalidOid;
			Relation rel = NULL;
			AttrNumber a = 0, b = 0;
			if (OidIsValid(roid) && roid != RelationGetRelid(fact)) {
				rel = table_open(roid, AccessShareLock);
				a = get_attnum(roid, s->rel.a);
				b = get_attnum(roid, s->rel.b);
				if (rel->rd_rel->relkind == RELKIND_RELATION && rel->rd_rel->relam == HEAP_TABLE_AM_OID && a > 0 && b > 0 && a != b && TupleDescAttr(rel->rd_att, a - 1)->attnotnull && TupleDescAttr(rel->rd_att, b - 1)->attnotnull) {
					foreach_oid(ioid, RelationGetIndexList(rel)) {
						Relation idx = index_open(ioid, AccessShareLock);
						bool plain = is_pair_btree(idx, a, b) && idx->rd_index->indisunique && heap_attisnull(idx->rd_indextuple, Anum_pg_index_indpred, NULL) &&
									 (s->rel.index_name == NULL || strcmp(RelationGetRelationName(idx), s->rel.index_name) == 0);
						index_close(idx, AccessShareLock);
						if (plain) {
							bt = ioid;
							break;
						}
					}
				}
				if (!OidIsValid(bt)) {
					table_close(rel, NoLock);
					rel = NULL;
				}
			}
			c->p[2] = rel;
			c->i[0] = a;
			c->i[1] = b;
			c->u[0] = bt;
			break;
		}
		case 10: {
			Relation idx = c->p[0];
			const SiftScopeSpec *s = c->p[1];
			const SiftScopeRel *r = decl_rel(s, (int)c->i[0]);
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_OBJECT), errmsg("scope \"%s\": index \"%s\" has no recorded btree on (%s, %s) of \"%s\"", s->key_name, RelationGetRelationName(idx), r->a, r->b, r->name),
							errhint("REINDEX INDEX %s records it again.", sift_col_index_ref(idx))));
			break;
		}
		case 11: {
			const SiftScopeSpec *s = c->p[0];
			int i = (int)c->i[0];
			const SiftScopeRel *r = decl_rel(s, i);
			if (c->i[1] == 1)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": the scope segments were written under the pairs of \"%s\", not \"%s\"", s->key_name, get_rel_name((Oid)c->u[0]), r->index_name),
								errhint("Change the btree that defines the pairs with DROP INDEX and CREATE INDEX of this index, or make the index again without the scope and with it.")));
			else if (c->i[1] == 2)
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_OBJECT), errmsg("scope \"%s\": \"%s\" has no btree index on (%s, %s)", s->key_name, r->name, r->a, r->b),
								errhint("CREATE UNIQUE INDEX on %s (%s, %s), or make them its primary key: an immediate btree on exactly those two columns (a non-unique one makes the pairs a multiset of rows).", r->name, r->a, r->b)));
			else {
				static const char *const what[] = {"direct pairs", "joined pairs", "via relation"};
				Relation rel = c->p[1];
				Oid bt = (Oid)c->u[0];
				List *pred = sift_scope_index_predicate(bt);
				const char *txt = pred == NIL ? NULL : deparse_expression((Node *)make_ands_explicit(pred), deparse_context_for(RelationGetRelationName(rel), RelationGetRelid(rel)), false, false);
				if (!btree_unique(bt))
					ereport(NOTICE, (errmsg("scope \"%s\": the %s of \"%s\" (%s, %s) are the distinct rows of its non-unique btree \"%s\"%s", s->key_name, s->joined == NULL ? "pairs" : what[i], r->name, r->a, r->b, get_rel_name(bt),
											txt == NULL ? "" : psprintf(" that satisfy %s", txt)),
									 errdetail("A pair may be several rows: a read with the meaning of IN or EXISTS counts a fact once, a join counts it once for each row and runs as written.")));
				else if (s->joined == NULL && pred == NIL)
					ereport(NOTICE, (errmsg("scope \"%s\": the pairs of \"%s\" are the rows of its unique btree \"%s\"", s->key_name, r->name, get_rel_name(bt))));
				else if (s->joined == NULL)
					ereport(NOTICE, (errmsg("scope \"%s\": the pairs of \"%s\" are the rows of its unique btree \"%s\" that satisfy %s", s->key_name, r->name, get_rel_name(bt), txt)));
				else if (pred == NIL)
					ereport(NOTICE, (errmsg("scope \"%s\": the %s of \"%s\" (%s, %s) are the rows of its unique btree \"%s\"", s->key_name, what[i], r->name, r->a, r->b, get_rel_name(bt))));
				else
					ereport(NOTICE, (errmsg("scope \"%s\": the %s of \"%s\" (%s, %s) are the rows of its unique btree \"%s\" that satisfy %s", s->key_name, what[i], r->name, r->a, r->b, get_rel_name(bt), txt)));
			}
			break;
		}
		case 12:
			if (c->b[0]) {
				check_same_type(c->p[0], "via", c->p[2], (AttrNumber)c->i[2], c->p[3], (AttrNumber)c->i[4]);
				check_same_type(c->p[0], "member", c->p[1], (AttrNumber)c->i[0], c->p[3], (AttrNumber)c->i[5]);
				check_same_type(c->p[0], "scope key", c->p[1], (AttrNumber)c->i[1], c->p[2], (AttrNumber)c->i[3]);
			} else {
				Bitmapset *atts = NULL;
				int x = -1;
				pull_varattnos((Node *)sift_scope_index_predicate((Oid)c->u[0]), 1, &atts);
				while ((x = bms_next_member(atts, x)) >= 0)
					check_select(c->p[0], c->p[1], x + FirstLowInvalidHeapAttributeNumber);
			}
			break;
		case 13: {
			Relation heap = c->p[0], idx = c->p[1];
			SiftScopeSpecs *sp = sift_scope_specs(idx);
			Oid origin = sp != NULL ? sift_col_swap_origin(heap, idx, false) : InvalidOid;
			if (sp != NULL && idx->rd_rel->relam != sift_catalog()->scope_am && (!sift_col_is_index(idx) || heap->rd_rel->relam != HEAP_TABLE_AM_OID))
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope: the index must be a sift_col index on a heap table"), errhint("Declare a scope on a sift_col index of a heap table.")));
			if (sp != NULL && !c->b[0] && heap->rd_rel->relispartition)
				ereport(NOTICE, (errmsg("scope: \"%s\" is a partition: a statement over the partitioned table reads no scope", RelationGetRelationName(heap)),
								 errdetail("A statement on this partition reads the scope units of its index; the scope index of each partition is declared on that partition.")));
			c->i[0] = sp != NULL ? sp->n : 0;
			c->u[0] = OidIsValid(origin) ? origin : RelationGetRelid(idx);
			c->b[1] = sift_col_is_index(idx);
			break;
		}
		case 14:
			if (!c->b[0])
				c->p[0] = sift_scope_keystore_needs(c->p[0], c->p[1], (AttrNumber)c->i[0], (AttrNumber)c->i[1]);
			else {
				sift_keystore_ensure_all(c->p[0], c->p[1]);
				list_free_deep(c->p[0]);
			}
			break;
		case 15: {
			Relation rel = c->p[0];
			Oid idx_oid = RelationGetRelid(rel);
			const uint32 *karr = c->p[1];
			List *keep = NIL, *present = NIL;
			ObjectAddress from;
			for (uint64 i = 0; i < c->u[0]; i++)
				keep = list_append_unique_oid(keep, karr[i]);
			CommandCounterIncrement();
			foreach_oid(edge, dependent_indexes(idx_oid)) {
				if (sift_col_is_index_oid(edge) && (!sift_scope_is_journal(edge) || (rel->rd_rel->relam == sift_catalog()->scope_am && IndexGetRelation(edge, true) == rel->rd_index->indrelid))) {
					if (sift_col_is_index(rel)) {
						sift_phase_visit(sift_resource_id(col_journal_connect, keep_parent_key_visits, count));
						Relation ei = index_open(edge, AccessShareLock);
						if (!sift_col_row_key_on(ei) && sift_meta_peek_format(ei).major == SIFT_FORMAT2_MAJOR) {
							Oid poid = ei->rd_index->indrelid;
							Relation par = table_open(poid, AccessShareLock);
							SiftJournalIdentity id = sift_f2_journal_bind_lock(par, ei, sift_conn_parent_key(rel, poid), "connect");
							keep = list_append_unique_oid(keep, id.unique_oid);
							table_close(par, NoLock);
						}
						index_close(ei, AccessShareLock);
					}
					continue;
				}
				present = lappend_oid(present, edge);
			}
			foreach_oid(old, present) {
				if (!list_member_oid(keep, old))
					sift_undepend(RelationRelationId, idx_oid, DEPENDENCY_NORMAL, RelationRelationId, old);
			}
			ObjectAddressSet(from, RelationRelationId, idx_oid);
			foreach_oid(bt, keep) {
				if (!list_member_oid(present, bt)) {
					ObjectAddress to;
					ObjectAddressSet(to, RelationRelationId, bt);
					sift_depend(&from, &to, DEPENDENCY_NORMAL);
				}
			}
			list_free(present);
			list_free(keep);
			CommandCounterIncrement();
			break;
		}
		case 16: {
			Relation idx = c->p[0];
			const SiftScopeSpecs *sp = sift_scope_specs(idx);
			StringInfoData txt;
			bool missing = false;
			initStringInfo(&txt);
			for (int i = 0; i < sp->n; i++) {
				appendStringInfo(&txt, "%s%s", i > 0 ? "; " : "", sp->s[i]->text);
				if (sp->s[i]->max_multiplicity == 0) {
					appendStringInfo(&txt, " max_multiplicity(%g)", sift_scope_max_multiplicity);
					missing = true;
				}
			}
			if (missing)
				sift_col_set_option(idx, "scope", txt.data);
			break;
		}
		case 17:
			if (sift_meta_resolve_major(c->p[0]) != SIFT_FORMAT2_MAJOR)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a sift_col index of format major 1 has no scope keyed by a date or a timestamp"), errhint("REINDEX the index in format major 2, then declare the scope.")));
			break;
		case 18: {
			Relation idx = c->p[0];
			const SiftScopeSpec *s = sift_scope_specs(idx)->s[(int)c->i[0]];
			c->b[0] = col_is_text(idx, s, true);
			c->b[1] = col_is_text(idx, s, false);
			break;
		}
		case 19: {
			Relation idx = c->p[0];
			const SiftScopeSpec *s = sift_scope_specs(idx)->s[(int)c->i[0]];
			Oid rel = sift_conn_relation_oid(idx->rd_index->indrelid, s->rel.schema, s->rel.name, NoLock, true);
			Oid ty = OidIsValid(rel) ? get_atttype(rel, get_attnum(rel, s->rel.b)) : InvalidOid;
			c->b[0] = sift_scope_word_type(ty) && !sift_conn_integer_type(ty);
			break;
		}
		case 20: {
			Relation idx = c->p[0];
			SiftColDef *defs = c->p[1];
			const SiftScopeSpec *s = sift_scope_specs(idx)->s[(int)c->i[0]];
			int n = (int)c->i[1];
			AttrNumber fk = sift_conn_index_column(idx, get_attnum(idx->rd_index->indrelid, s->fk));
			if (fk == InvalidAttrNumber)
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("scope \"%s\": \"%s\" is not a column of this index", s->key_name, s->fk), errhint("Name the column of the index that holds the member key.")));
			bool coded = col_is_text(idx, s, true) || col_is_text(idx, s, false);
			defs[n] =
				(SiftColDef){.id = n, .parent = -1, .kind = SIFT_COLK_SCALAR, .store = SIFT_COLS_INT, .flags = SIFT_COLD_SCOPE | (coded ? SIFT_COLD_CODED : 0), .attno = fk, .type = SIFT_COLT_INT8, .path = psprintf("%s#scope", s->key_name)};
			break;
		}
		case 21: {
			Relation idx = c->p[0];
			const SiftScopeSpec *s = sift_scope_specs(idx)->s[(int)c->i[0]];
			c->b[0] = s->cols != NIL;
			if (s->cols != NIL) {
				TupleDesc desc = RelationGetDescr(idx);
				int cap = list_length(s->cols) + 1;
				int16 *atts = palloc_array(int16, cap);
				int natt = 0;
				atts[natt++] = sift_conn_index_column(idx, get_attnum(idx->rd_index->indrelid, s->fk));
				foreach_ptr(char, name, s->cols) {
					for (int a = 0; a < desc->natts; a++) {
						Form_pg_attribute att = TupleDescAttr(desc, a);
						if (!att->attisdropped && strcmp(NameStr(att->attname), name) == 0) {
							atts[natt++] = a + 1;
							break;
						}
					}
				}
				c->p[1] = atts;
				c->u[0] = (uint64)natt;
			}
			break;
		}
		case 22: {
			Relation idx = c->p[0];
			const SiftScopeSpec *s = c->p[1];
			Oid roid = sift_conn_relation_oid(idx->rd_index->indrelid, s->rel.schema, s->rel.name, AccessShareLock, false);
			c->p[2] = table_open(roid, AccessShareLock);
			c->i[0] = get_attnum(roid, s->rel.a);
			c->i[1] = get_attnum(roid, s->rel.b);
			break;
		}
		case 23:
			c->p[0] = sift_scope_index_predicate((Oid)c->u[0]);
			break;
		case 24:
			if (c->b[0])
				c->p[0] = table_open((Oid)c->u[0], AccessShareLock);
			else
				table_close(c->p[0], NoLock);
			break;
		case 25: {
			const SiftColDef *d = &((const SiftColDef *)c->p[0])[(int)c->i[0]];
			c->i[1] = d->parent;
			c->i[2] = d->lane;
			c->u[0] = d->flags;
			c->i[3] = d->type;
			c->i[4] = d->attno;
			break;
		}
		case 26:
			SIFT_PLAN_COUNT(btrees);
			break;
		case 27: {
			const SiftScopeSpec *s = c->p[0];
			const SiftScopeRel *r = decl_rel(s, (int)c->i[0]);
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\": the declaration reads \"%s\" (%s, %s) twice", s->key_name, r->name, r->a, r->b),
							errhint("The direct pairs, the pairs by the via column and the via relation are three different sets of columns.")));
			break;
		}
		case 28:
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("an index with a scope holds at most %d columns", (int)c->i[0]), errhint("Leave out the columns the queries do not read, or create several indexes.")));
			break;
		case 29:
			c->b[0] = btree_unique((Oid)c->u[0]);
			break;
		default:
			break;
		}
	);
}
Oid sift_scope_fact_oid(Relation owner) { return owner->rd_index != NULL ? owner->rd_index->indrelid : RelationGetRelid(owner); }
bool sift_scope_is_journal(Oid oid) {
	Relation idx = try_index_open(oid, AccessShareLock);
	bool ctid = idx != NULL && sift_col_is_index(idx) && strcmp(sift_col_options_row_key(idx), "ctid") == 0 && sift_meta_peek_format(idx).major == SIFT_FORMAT_MAJOR;
	if (idx != NULL)
		index_close(idx, AccessShareLock);
	return ctid;
}
Oid sift_scope_relation_index(Relation heap, Relation index, const SiftScopeSpec *s, Relation *rel, AttrNumber *member, AttrNumber *scope_key) {
	CF_RET(index, Oid, InvalidOid, sift_rs_scope_path_index(heap, index, s, 0, (void **)rel, member, scope_key, &_cf_o, &_sift_eb));
}
Oid sift_scope_hop_index(Relation heap, Relation index, const SiftScopeSpec *s, int hop, Relation *rel, AttrNumber *a, AttrNumber *b) {
	CF_RET(index, Oid, InvalidOid, sift_rs_scope_path_index(heap, index, s, hop, (void **)rel, a, b, &_cf_o, &_sift_eb));
}
void sift_scope_resolve(Relation heap, Relation index, bool sticky, SiftJournalMake make) { CF_CALL(index, sift_rs_scope_resolve(heap, index, sticky, make, &_sift_eb)); }
void sift_scope_alter(Relation heap, Relation index) { CF_CALL(index, sift_rs_scope_alter(heap, index, &_sift_eb)); }
int sift_scope_time_leaf(const SiftColDef *defs, int n) { CF_RET(NULL, int, -1, sift_rs_scope_time_leaf(defs, n, &_cf_o, &_sift_eb)); }
bool sift_scope_coded(Relation index) { CF_RET(index, bool, false, sift_rs_scope_coded(index, &_cf_o, &_sift_eb)); }
bool sift_scope_stamp_key_of(Relation index, int ord) { CF_RET(index, bool, false, sift_rs_scope_stamp_key_of(index, ord, &_cf_o, &_sift_eb)); }
bool sift_scope_stamp_key(Relation index) { CF_RET(index, bool, false, sift_rs_scope_stamp_key(index, &_cf_o, &_sift_eb)); }
int sift_scope_leaves(Relation index, SiftColDef *defs, int n, int max, int *leaf, int *nscope, bool (*kept)[SIFT_COL_MAX_COLS]) {
	CF_RET(index, int, n, sift_rs_scope_leaves(index, defs, n, max, leaf, nscope, &kept[0][0], &_cf_o, &_sift_eb));
}
bool sift_scope_pairs_multiset(Relation index, const SiftScopeSpec *s) { CF_RET(index, bool, false, sift_rs_scope_pairs_multiset(index, s, &_cf_o, &_sift_eb)); }
int sift_scope_legs_find(Relation index, int scope, SiftScopeLeg legs[2]) { CF_RET(index, int, 0, sift_rs_scope_legs_find(index, scope, legs, &_cf_o, &_sift_eb)); }
static SiftCatMemo sj_memo_ring;
static SiftCatMemo sg_memo_ring;
static uint64 groups_oldest_cb(void *arg) {
	(void)arg;
	return sift_rs_sj_groups_oldest();
}
static bool groups_evict_one_cb(void *arg) {
	(void)arg;
	return sift_rs_sj_groups_evict_one();
}
static void groups_evict_all_cb(void *arg) {
	(void)arg;
	sift_rs_sj_groups_evict_all();
}
static const SiftCacheKind groups_kind = {"col_scope_groups", groups_oldest_cb, groups_evict_one_cb, groups_evict_all_cb, NULL};
static void groups_fill_cb(SiftConnTags *t, void *arg) { CF_CALL(NULL, sift_rs_sj_groups_fill(t, arg, &_sift_eb)); }
typedef struct GmBuf {
	int64 *m;
	uint32 n;
	uint32 space;
	uint32 cap;
	bool over;
	AttrNumber member;
} GmBuf;
static bool member_of_group(void *arg, TupleTableSlot *slot) {
	GmBuf *buf = arg;
	int64 member;
	if (sift_conn_slot_word(slot, buf->member, &member)) {
		if (buf->n == buf->space) {
			buf->space = Max(buf->space * 2, 64U);
			buf->m = buf->m == NULL ? palloc_array(int64, buf->space) : repalloc_array(buf->m, int64, buf->space);
		}
		buf->m[buf->n++] = member;
	}
	return !buf->over;
}
static AttrNumber hop_tagatt(const SiftScopeSpec *s, int j, Oid fact, Relation heap, Relation index) {
	const SiftScopeRel *r = j == 0 ? &s->rel : j == 1 ? s->joined : s->via;
	Oid relid = (r->schema != NULL || OidIsValid(fact)) ? sift_conn_relation_oid(fact, r->schema, r->name, NoLock, true) : InvalidOid;
	if (relid != RelationGetRelid(heap))
		return InvalidAttrNumber;
	AttrNumber a = get_attnum(RelationGetRelid(heap), r->a);
	AttrNumber b = get_attnum(RelationGetRelid(heap), r->b);
	if (a <= 0 || b <= 0 || index->rd_index->indkey.values[0] != (j == 2 ? b : a) || sift_conn_index_column(index, j == 2 ? a : b) == InvalidAttrNumber)
		return InvalidAttrNumber;
	return j == 2 ? a : b;
}
static AttrNumber resolve_tagatt(Oid owner, Relation heap, Relation index) {
	if (!sift_col_track_ctid(index))
		return InvalidAttrNumber;
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift scope journal tag", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cx);
	AttrNumber att = InvalidAttrNumber;
	HeapTuple itup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(owner));
	if (HeapTupleIsValid(itup)) {
		Form_pg_index ix = (Form_pg_index)GETSTRUCT(itup);
		Oid fact = ix->indrelid;
		AttrNumber member = ix->indnatts > 0 ? ix->indkey.values[0] : InvalidAttrNumber;
		HeapTuple ctup = ix->indisvalid && ix->indisready ? SearchSysCache1(RELOID, ObjectIdGetDatum(owner)) : NULL;
		ReleaseSysCache(itup);
		if (HeapTupleIsValid(ctup)) {
			Oid oam = ((Form_pg_class)GETSTRUCT(ctup))->relam;
			bool isnull;
			Datum opts = SysCacheGetAttr(RELOID, ctup, Anum_pg_class_reloptions, &isnull);
			char *txt = NULL;
			if (!isnull && (oam == index->rd_rel->relam || oam == sift_catalog()->scope_am)) {
				const char *opt = oam == sift_catalog()->scope_am ? "pairs" : "scope";
				foreach_node(DefElem, d, untransformRelOptions(opts)) {
					if (strcmp(d->defname, opt) == 0)
						txt = defGetString(d);
				}
			}
			ReleaseSysCache(ctup);
			if (txt != NULL && oam == sift_catalog()->scope_am) {
				char *an = member > 0 ? get_attname(fact, member, true) : NULL;
				txt = an != NULL ? psprintf("_scope: %s -> %s", quote_identifier(an), txt) : NULL;
			}
			const char *err = NULL;
			SiftScopeSpecs *specs = txt != NULL && strcmp(txt, "off") != 0 ? sift_scope_parse(txt, &err) : NULL;
			for (int i = 0; specs != NULL && i < specs->n && att == InvalidAttrNumber; i++) {
				for (int j = 0; j < sift_scope_njournals(specs->s[i]) && att == InvalidAttrNumber; j++)
					att = hop_tagatt(specs->s[i], j, fact, heap, index);
			}
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return att;
}
SiftStatus sift_cpg_sj_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
		case 1: {
			Relation idx = (Relation)c->p[0];
			int sc = (int)c->i[0];
			SiftScopeSpecs *sp = sift_scope_specs(idx);
			c->i[0] = sp != NULL ? sp->n : 0;
			c->i[1] = (sp != NULL && sc >= 0 && sc < sp->n) ? sift_scope_njournals(sp->s[sc]) : 0;
			c->u[0] = (sp != NULL && sc >= 0 && sc < sp->n) ? sift_scope_fact_oid(idx) : InvalidOid;
			c->b[0] = false;
			for (int i = 0; sp != NULL && i < sp->n; i++) {
				if (sp->s[i]->joined != NULL)
					c->b[0] = true;
			}
			break;
		}
		case 2:
			c->u[0] = sift_catmemo_begin(c->i[0] == 0 ? &sj_memo_ring : &sg_memo_ring);
			break;
		case 3:
			c->b[0] = sift_catmemo_valid(c->i[0] == 0 ? &sj_memo_ring : &sg_memo_ring, c->u[0]);
			break;
		case 4:
			c->p[0] = table_open((Oid)c->u[0], (LOCKMODE)c->i[0]);
			break;
		case 5:
			table_close((Relation)c->p[0], NoLock);
			break;
		case 6:
			c->p[0] = index_open((Oid)c->u[0], (LOCKMODE)c->i[0]);
			break;
		case 7:
			index_close((Relation)c->p[0], NoLock);
			break;
		case 8: {
			Relation heap = c->p[0], idx = c->p[1], rel = NULL;
			const SiftScopeSpec *s = sift_scope_specs(idx)->s[(int)c->i[0]];
			int j = (int)c->i[1];
			AttrNumber a = 0, b = 0;
			Oid bt = j == 0 ? sift_scope_relation_index(heap, idx, s, &rel, &a, &b) : sift_scope_hop_index(heap, idx, s, j, &rel, &a, &b);
			c->p[2] = rel;
			c->u[0] = bt;
			c->u[1] = OidIsValid(bt) ? sift_scope_hop_journal(rel, j, a, b, bt) : InvalidOid;
			c->i[2] = a;
			c->i[3] = b;
			break;
		}
		case 9:
			c->i[0] = (int64)sift_conn_take(c->p[0], c->p[1], c->p[2], c->p[3], NULL);
			break;
		case 10: {
			SiftConnStamp from = sift_scope_journal_read_stamp(c->p[0], c->p[3], c->p[4]);
			c->i[0] = (int64)sift_conn_vouches(c->p[1], c->p[2], &from, c->p[4]);
			break;
		}
		case 11: {
			SiftConnStamp from = sift_scope_journal_read_stamp(c->p[0], c->p[3], c->p[4]);
			c->i[0] = (int64)sift_conn_changed_by(c->p[1], c->p[2], &from, c->p[4], (uint32)c->u[0], true, c->p[5], (SiftConnKeys *)(uintptr_t)c->u[1]);
			break;
		}
		case 12:
			sift_conn_keys_free(c->p[0]);
			break;
		case 13: {
			const SiftConnKeys *groups = c->p[2];
			GmBuf buf = {.cap = (uint32)c->u[1], .member = (AttrNumber)c->i[1]};
			if (groups->n > 0) {
				SiftConnProbe *p = sift_conn_probe_begin_on(CurrentMemoryContext, c->p[0], (Oid)c->u[0], (AttrNumber)c->i[0], c->p[1]);
				SiftConnProbeScan sc;
				sift_conn_probe_reads(p, buf.member, InvalidAttrNumber);
				sift_conn_probe_open(p, &sc);
				for (uint32 i = 0; i < groups->n && !buf.over; i++)
					sift_conn_probe_key(p, &sc, groups->keys[i], member_of_group, &buf);
				sift_conn_probe_close(&sc);
			}
			c->p[3] = buf.m;
			c->u[2] = buf.n;
			break;
		}
		case 14: {
			Relation idx = c->p[0], heap = table_open(sift_scope_fact_oid(idx), AccessShareLock);
			uint32 n = 0;
			c->p[4] = sift_scope_groups(heap, idx, (int)c->i[0], c->p[1], c->p[2], c->p[3], (uint32)c->u[0], &n);
			table_close(heap, NoLock);
			c->u[1] = n;
			break;
		}
		case 15:
			sift_conn_tags_add(c->p[0], c->p[1], (uint32)c->u[0]);
			break;
		case 16:
			c->p[2] = c->i[0] == 2 ? sift_conn_tags_lazy((AttrNumber)c->i[1], groups_fill_cb, c->p[0]) : sift_conn_tags((AttrNumber)c->i[1], c->p[0], (uint32)c->u[0], c->p[1]);
			break;
		case 17: {
			const SiftConnTags *vt = c->p[0];
			c->b[0] = vt != NULL && vt->fill == NULL && !vt->all && !vt->saw_untagged;
			break;
		}
		case 18:
			LockRelationOid(RelationGetRelid((Relation)c->p[1]), ShareUpdateExclusiveLock);
			(void)sift_conn_enable(c->p[0], c->p[1], c->b[0], (AttrNumber)c->i[0]);
			break;
		case 19: {
			Relation idx = c->p[0];
			if (!sift_col_is_index(idx) || sift_col_rel(idx)->nscope == 0) {
				c->i[0] = 0;
				break;
			}
			c->i[0] = sift_col_rel(idx)->nscope;
			c->p[1] = table_open(idx->rd_index->indrelid, AccessShareLock);
			c->p[2] = RegisterSnapshot(IsInParallelMode() ? GetActiveSnapshot() : GetTransactionSnapshot());
			break;
		}
		case 20:
			table_close(c->p[0], NoLock);
			UnregisterSnapshot(c->p[1]);
			break;
		case 21: {
			Relation idx = c->p[0];
			SiftDirSnapshot *dir = sift_dir_read(idx);
			uint64 paid = 0, rows = 0, entries = 0;
			double ecol = 0;
			bool stored = false;
			int nsc = (int)c->i[0];
			for (int i = 0; i < dir->nsegs; i++) {
				if (dir->segs[i].kind == SIFT_SEG_IMMUTABLE && !sift_seg_is_scope(&dir->segs[i])) {
					rows += dir->segs[i].ndocs;
					stored = true;
				}
			}
			for (int i = 0; i < nsc; i++) {
				int kept, all;
				if ((c->u[0] >> i) & 1)
					paid += sift_scope_paid(idx, &dir->meta, i);
				sift_scope_columns(idx, sift_scope_specs(idx)->s[i]->key_name, &kept, &all);
				for (int j = 0; j < dir->nsegs; j++) {
					if (sift_seg_is_scope(&dir->segs[j]) && sift_seg_scope_ordinal(&dir->segs[j]) == i) {
						entries += dir->segs[j].ndocs;
						ecol += (double)dir->segs[j].ndocs * kept;
					}
				}
			}
			pfree(dir);
			c->u[1] = paid;
			c->u[2] = rows;
			c->u[3] = entries;
			c->d[0] = ecol;
			c->b[0] = stored;
			break;
		}
		case 22: {
			SiftDirSnapshot *dir = sift_dir_read(c->p[0]);
			sift_scope_floor_get(&dir->meta, (int)c->i[0], c->p[1]);
			pfree(dir);
			break;
		}
		case 23:
			c->i[0] = resolve_tagatt((Oid)c->u[0], c->p[0], c->p[1]);
			break;
		case 24:
			sift_catalog_memo_hits++;
			break;
		case 25:
			c->b[0] = TransactionIdIsValid(GetTopTransactionIdIfAny());
			break;
		case 26:
			sift_cache_register(&groups_kind);
			break;
		case 27:
			c->u[0] = sift_cache_tick();
			break;
		case 28:
			ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("injected error before open %d of the journals", (int)c->i[0]), errhint("Raised by sift._test_scope_journals_open, which asks for it.")));
			break;
		case 29:
			c->b[0] = IsBinaryUpgrade;
			break;
		case 30:
			c->d[0] = sift_conn_rows_of(c->p[0]);
			break;
		case 31:
			c->d[1] = sift_scope_refresh_price(c->u[0], c->u[1], c->d[0]);
			break;
		case 32:
			c->i[0] = sift_col_scope_refresh_pct;
			break;
		default:
			break;
		}
	);
}
#ifdef SIFT_TESTING
typedef struct ProbeCtx {
	Relation index;
	int scope;
	int counted;
} ProbeCtx;
static void probe_journals_cb(void *arg) {
	ProbeCtx *ctx = arg;
	CF_CALL(ctx->index, sift_rs_scope_probe_open_close(ctx->index, ctx->scope, &ctx->counted, &_sift_eb));
}
int sift_scope_journals_probe(Relation index, int scope, int fail_at, bool *failed) {
	ProbeCtx ctx = {index, scope, 0};
	*failed = false;
	sift_rs_scope_probe_arm(fail_at);
	ErrorData *e = sift_run_in_subxact(probe_journals_cb, &ctx, NULL, NULL, 0);
	if (e != NULL) {
		FreeErrorData(e);
		*failed = true;
	}
	return ctx.counted;
}
#endif
bool sift_scope_has_journal(Relation index, int scope) { CF_RET(index, bool, false, sift_rs_scope_has_journal(index, scope, &_cf_o, &_sift_eb)); }
bool sift_scope_two_paths(Relation index) { CF_RET(index, bool, false, sift_rs_scope_two_paths(index, &_cf_o, &_sift_eb)); }
SiftConnWhy sift_scope_take(Relation index, int scope, Snapshot snap, SiftConnStamp *stamp) { CF_RET(index, int, SIFT_CONN_NO_JOURNAL, sift_rs_scope_take(index, scope, snap, stamp, &_cf_o, &_sift_eb)); }
SiftConnWhy sift_scope_vouch(Relation index, int scope, const SiftConnStamp *stamp, Snapshot snap) { CF_RET(index, int, SIFT_CONN_NO_JOURNAL, sift_rs_scope_vouch(index, scope, stamp, snap, &_cf_o, &_sift_eb)); }
SiftConnWhy sift_scope_changed(Relation index, int scope, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftConnKeys *out) {
	CF_RET(index, int, SIFT_CONN_NO_JOURNAL, sift_rs_scope_changed(index, scope, stamp, snap, cap, keys, nkeys, km, out, &_cf_o, &_sift_eb));
}
AttrNumber sift_scope_journal_tagatt(Oid owner, Relation heap, Relation index) { CF_RET(index, AttrNumber, InvalidAttrNumber, sift_rs_scope_journal_tagatt(owner, heap, index, &_cf_o, &_sift_eb)); }
void sift_scope_start(Relation heap, Relation index, bool read_after) { CF_CALL(index, sift_rs_scope_start(index, read_after, &_sift_eb)); }
SiftScopeStale *sift_scope_stale_begin(Relation index, MemoryContext mcxt) { CF_RET(index, void *, NULL, sift_rs_scope_stale_begin(index, mcxt, &_cf_o, &_sift_eb)); }
bool sift_scope_floor_stale(SiftScopeStale *st) { CF_RET(NULL, bool, false, sift_rs_scope_floor_stale(st, &_cf_o, &_sift_eb)); }
bool sift_scope_stale(SiftScopeStale *st, const SiftColSegment *seg) { return (seg->entry.flags & SIFT_SEG_SCOPE) && sift_scope_floor_stale(st); }
void sift_scope_stale_end(SiftScopeStale *st) { CF_CALL(NULL, sift_rs_scope_stale_end(st, &_sift_eb)); }
