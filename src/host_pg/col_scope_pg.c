#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/reloptions.h"
#include "catalog/pg_class.h"
#include "col/am/conn_route.h"
#include "col/keystore/keystore.h"
#include "commands/defrem.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/catmemo.h"
#include "core/subxact.h"
#include "utils/lsyscache.h"
#include "utils/rls.h"
#include "utils/ruleutils.h"
#include "utils/syscache.h"

bool sift_agg_scope = true;
double sift_scope_max_multiplicity = 3.0;
int sift_col_scope_refresh_pct = 10;
bool sift_col_journal_empty = false;
bool sift_col_journal_validating = false;
static bool btree_memo_hooked;
static SiftCatMemo scope_memos[3];
typedef struct GmBuf
{
	int64 *m;
	uint32 n, space, cap;
	bool over;
	AttrNumber member;
} GmBuf;
static void
btree_memo_inval(Datum a, int c, uint32 h)
{
	sift_rs_f2b_btree_memo_inval(h);
}

static bool
is_pair_btree(Relation idx, AttrNumber m, AttrNumber k)
{
	const FormData_pg_index *i = idx->rd_index;
	return idx->rd_rel->relam == BTREE_AM_OID && i->indimmediate && i->indisvalid &&
	       i->indisready && i->indnatts == 2 && i->indnkeyatts == 2 &&
	       ((i->indkey.values[0] == m && i->indkey.values[1] == k) ||
	        (i->indkey.values[0] == k && i->indkey.values[1] == m));
}

static uint64
groups_oldest_cb(void *a pg_attribute_unused())
{
	return sift_rs_sj_groups_oldest();
}

static bool
groups_evict_one_cb(void *a pg_attribute_unused())
{
	return sift_rs_sj_groups_evict_one();
}

static void
groups_evict_all_cb(void *a pg_attribute_unused())
{
	sift_rs_sj_groups_evict_all();
}

static const SiftCacheKind groups_kind = {"col_scope_groups", groups_oldest_cb, groups_evict_one_cb,
                                          groups_evict_all_cb, NULL};
static void
groups_fill_cb(SiftConnTags *t, void *arg)
{
	CF_CALL(NULL, sift_rs_sj_groups_fill(t, arg, &_sift_eb));
}

static bool
member_of_group(void *arg, TupleTableSlot *slot)
{
	GmBuf *buf = arg;
	int64 m;
	if (sift_conn_slot_word(slot, buf->member, &m))
	{
		if (buf->n == buf->space)
		{
			buf->space = Max(64U, buf->space * 2);
			SIFT_REGROW(buf->m, buf->space * sizeof(int64));
		}

		buf->m[buf->n++] = m;
	}

	return !buf->over;
}

List *
sift_scope_index_predicate(Oid indexoid)
{
	Relation idx = index_open(indexoid, AccessShareLock);
	List *pred = list_copy(RelationGetIndexPredicate(idx));
	index_close(idx, AccessShareLock);
	return pred;
}
#ifdef SIFT_TESTING
static void
probe_journals_cb(void *arg)
{
	CF_CALL(((void **) arg)[0],
	        sift_rs_scope_probe_open_close(((void **) arg)[0], (int) (uintptr_t) ((void **) arg)[1],
	                                       ((void **) arg)[2], &_sift_eb));
}

int
sift_scope_journals_probe(Relation index, int scope, int fail_at, bool *failed)
{
	int counted = 0;
	void *a[3] = {index, (void *) (uintptr_t) scope, &counted};
	*failed = false;
	sift_rs_scope_probe_arm(fail_at);
	ErrorData *e = sift_run_in_subxact(probe_journals_cb, a, NULL, NULL, 0);
	if (e)
	{
		FreeErrorData(e);
		*failed = true;
	}
	return counted;
}
#endif
/* The scope option of the sift_col index or sift_table owner and the table it is over, from the
 * catalogs alone: owner may be dropped or rebuilt meanwhile, so nothing is opened or locked */
static char *
owner_scope_text(Oid owner, Oid am, Oid *fact)
{
	HeapTuple itup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(owner));
	if (!HeapTupleIsValid(itup))
		return NULL;
	Form_pg_index ix = (Form_pg_index) GETSTRUCT(itup);
	*fact = ix->indrelid;
	AttrNumber member = ix->indnatts > 0 ? ix->indkey.values[0] : InvalidAttrNumber;
	HeapTuple ctup =
	    ix->indisvalid && ix->indisready ? SearchSysCache1(RELOID, ObjectIdGetDatum(owner)) : NULL;
	ReleaseSysCache(itup);
	if (!HeapTupleIsValid(ctup))
		return NULL;
	Oid owner_am = ((Form_pg_class) GETSTRUCT(ctup))->relam;
	bool isnull;
	Datum opts = SysCacheGetAttr(RELOID, ctup, Anum_pg_class_reloptions, &isnull);
	char *text = NULL;
	if (!isnull && (owner_am == am || owner_am == sift_catalog()->scope_am))
	{
		const char *opt = owner_am == sift_catalog()->scope_am ? "pairs" : "scope";
		foreach_node(DefElem, d, untransformRelOptions(opts)) if (strcmp(d->defname, opt) == 0)
		    text = defGetString(d);
	}
	ReleaseSysCache(ctup);
	if (text == NULL || owner_am != sift_catalog()->scope_am)
		return text;
	char *attname = member > 0 ? get_attname(*fact, member, true) : NULL;
	return attname != NULL ? psprintf("_scope: %s -> %s", quote_identifier(attname), text) : NULL;
}

typedef struct SpecView
{
	const char *key_name, *fk, *schema, *name, *a, *b, *index_name, *text;
	List *cols_list;
	double max_mult;
	bool has_joined, has_cols;
} SpecView;

typedef struct ScopeColumn
{
	const char *refusal, *label;
	Oid typid;
	bool is_virtual, selectable, rls, temporary, partition, row_security;
} ScopeColumn;

void
sift_sc_spec_view(const SiftScopeSpec *spec, int hop, SpecView *out)
{
	const SiftScopeRel *rel = &spec->rel;
	if (hop == 1)
		rel = spec->joined;
	else if (hop != 0)
		rel = spec->via;
	if (!rel)
		return;
	*out = (SpecView){spec->key_name,
	                  spec->fk,
	                  rel->schema,
	                  rel->name,
	                  rel->a,
	                  rel->b,
	                  rel->index_name,
	                  spec->text,
	                  spec->cols,
	                  spec->max_multiplicity,
	                  spec->joined != NULL,
	                  spec->cols != NIL};
}

SiftStatus
sift_sc_spec(Relation index, int ord, int *count, SiftScopeSpec **spec, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		SiftScopeSpecs *specs = sift_scope_specs(index);
		*count = specs ? specs->n : 0;
		*spec = ord >= 0 && ord < *count ? specs->s[ord] : NULL;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_has_specs(Relation index, bool *present, SiftErrBuf *eb)
{
	CF_TRY(eb, *present = sift_scope_specs(index) != NULL);
}

SiftStatus
sift_sc_column(Relation rel, AttrNumber att, ScopeColumn *out, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		Oid rid = RelationGetRelid(rel), role = GetUserId();
		Form_pg_attribute fa = att > 0 ? TupleDescAttr(RelationGetDescr(rel), att - 1) : NULL;
		out->is_virtual = fa && sift_attr_is_virtual(fa);
		out->selectable = pg_class_aclcheck(rid, role, ACL_SELECT) == ACLCHECK_OK ||
		                  (fa && pg_attribute_aclcheck(rid, att, role, ACL_SELECT) == ACLCHECK_OK);
		out->rls = check_enable_rls(rid, InvalidOid, true) == RLS_ENABLED;
		out->temporary = rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP;
		out->refusal = fa ? sift_keymap_column_refusal(fa->atttypid, fa->attcollation) : NULL;
		out->label = fa ? format_type_be(fa->atttypid) : GetUserNameFromId(role, false);
		out->typid = fa ? fa->atttypid : InvalidOid;
		out->partition = rel->rd_rel->relispartition;
		out->row_security = rel->rd_rel->relrowsecurity;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_memo_hashes(Oid index, Oid btree, uint32 *ihash, uint32 *bhash, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		if (!btree_memo_hooked)
		{
			sift_syscache_register(RELOID, btree_memo_inval, 0);
			btree_memo_hooked = true;
		}
		*ihash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(index));
		*bhash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(btree));
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_predicate(Oid index, List **pred, SiftErrBuf *eb)
{
	CF_TRY(eb, *pred = sift_scope_index_predicate(index));
}

SiftStatus
sift_sc_predicate_text(Oid index, Relation rel, char **text, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		List *pred = sift_scope_index_predicate(index);
		*text = pred ? deparse_expression(
		                   (Node *) make_ands_explicit(pred),
		                   deparse_context_for(RelationGetRelationName(rel), RelationGetRelid(rel)),
		                   false, false)
		             : NULL;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_predicate_attrs(Oid index, AttrNumber *attrs, int *count, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		Bitmapset *atts = NULL;
		int x = -1;
		*count = 0;
		pull_varattnos((Node *) sift_scope_index_predicate(index), 1, &atts);
		while ((x = bms_next_member(atts, x)) >= 0 && *count < 32)
			attrs[(*count)++] = x + FirstLowInvalidHeapAttributeNumber;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_needs(List *needs, Relation rel, AttrNumber member, AttrNumber key, List **out,
              SiftErrBuf *eb)
{
	CF_TRY(eb, *out = sift_scope_keystore_needs(needs, rel, member, key));
}

SiftStatus
sift_sc_ensure(List *needs, Relation index, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		sift_keystore_ensure_all(needs, index);
		list_free_deep(needs);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_set_option(Relation index, const char *text, SiftErrBuf *eb)
{
	CF_TRY(eb, sift_col_set_option(index, "scope", text));
}

bool
sift_sc_pair(Relation index, AttrNumber member, AttrNumber key, bool *unique)
{
	*unique = index->rd_index->indisunique;
	return is_pair_btree(index, member, key);
}

SiftStatus
sift_sc_parent(Relation rel, Relation edge, Oid *out, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		Relation par = table_open(edge->rd_index->indrelid, AccessShareLock);
		sift_phase_visit(sift_resource_id(col_journal_connect, keep_parent_key_visits, count));
		*out = sift_f2_journal_bind_lock(
		           par, edge, sift_conn_parent_key(rel, edge->rd_index->indrelid), "connect")
		           .unique_oid;
		table_close(par, NoLock);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_index_ref(Relation index, const char **out, SiftErrBuf *eb)
{
	CF_TRY(eb, *out = sift_col_index_ref(index));
}

void
sift_sc_count_btree(void)
{
	SIFT_PLAN_COUNT(btrees);
}

SiftStatus
sift_sc_index_heap(Oid index, bool missing_ok, Oid *heap, SiftErrBuf *eb)
{
	CF_TRY(eb, *heap = IndexGetRelation(index, missing_ok));
}

SiftStatus
sift_sc_names(List *cols, const char ***names, int *n, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		int i = 0;
		*n = list_length(cols);
		*names = *n ? palloc_array(const char *, *n) : NULL;
		foreach_ptr(char, name, cols)(*names)[i++] = name;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_am(Oid *am, SiftErrBuf *eb)
{
	CF_TRY(eb, *am = sift_catalog()->scope_am);
}

SiftStatus
sift_sc_memo_begin(int ring, uint64 *generation, SiftErrBuf *eb)
{
	CF_TRY(eb, *generation = sift_catmemo_begin(&scope_memos[ring]));
}

bool
sift_sc_memo_valid(int ring, uint64 generation)
{
	return sift_catmemo_valid(&scope_memos[ring], generation);
}

SiftStatus
sift_sc_take(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp, int *why,
             SiftErrBuf *eb)
{
	CF_TRY(eb, *why = sift_conn_take(heap, index, snap, stamp, NULL));
}

SiftStatus
sift_sc_vouches(Relation rel, Relation heap, Relation index, const SiftConnStamp *stamp,
                Snapshot snap, int *why, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		SiftConnStamp from = sift_scope_journal_read_stamp(rel, stamp, snap);
		*why = sift_conn_vouches(heap, index, &from, snap);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_changed_by(Relation rel, Relation heap, Relation index, const SiftConnStamp *stamp,
                   Snapshot snap, uint32 cap, SiftConnTags *tags, SiftConnKeys *keys, int *why,
                   SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		SiftConnStamp from = sift_scope_journal_read_stamp(rel, stamp, snap);
		*why = sift_conn_changed_by(heap, index, &from, snap, cap, true, tags, keys);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_group_members(Relation heap, Snapshot snap, const SiftConnKeys *groups, Oid btree,
                      uint32 cap, AttrNumber key, AttrNumber member, int64 **members, uint32 *count,
                      SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		GmBuf buf = {.cap = cap, .member = member};
		if (groups->n)
		{
			SiftConnProbe *p =
			    sift_conn_probe_begin_on(CurrentMemoryContext, heap, btree, key, snap);
			SiftConnProbeScan scan;
			sift_conn_probe_reads(p, member, InvalidAttrNumber);
			sift_conn_probe_open(p, &scan);
			for (uint32 i = 0; i < groups->n && !buf.over; i++)
				sift_conn_probe_key(p, &scan, groups->keys[i], member_of_group, &buf);
			sift_conn_probe_close(&scan);
		}
		*members = buf.m;
		*count = buf.n;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_groups(Relation index, int ord, SiftKeyMap *km, Snapshot snap, const int64 *keys,
               uint32 nkeys, int64 **result, uint32 *count, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		Relation heap = table_open(sift_scope_fact_oid(index), AccessShareLock);
		*result = sift_scope_groups(heap, index, ord, km, snap, keys, nkeys, count);
		table_close(heap, NoLock);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_tags(AttrNumber att, const int64 *keys, uint32 count, SiftKeyMap *km, SiftConnTags **tags,
             SiftErrBuf *eb)
{
	CF_TRY(eb, *tags = sift_conn_tags(att, keys, count, km));
}

SiftStatus
sift_sc_lazy_tags(AttrNumber att, void *arg, SiftConnTags **tags, SiftErrBuf *eb)
{
	CF_TRY(eb, *tags = sift_conn_tags_lazy(att, groups_fill_cb, arg));
}

SiftStatus
sift_sc_enable(Relation heap, Relation index, bool read_after, AttrNumber att, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		LockRelationOid(RelationGetRelid(index), ShareUpdateExclusiveLock);
		(void) sift_conn_enable(heap, index, read_after, att);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_snapshot(Snapshot *snap, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		*snap =
		    RegisterSnapshot(IsInParallelMode() ? GetActiveSnapshot() : GetTransactionSnapshot());
	}
	SIFT_HOST_CATCH();
	return status;
}

void
sift_sc_release_snapshot(Snapshot snap)
{
	UnregisterSnapshot(snap);
}

void
sift_sc_floor(const SiftMetaPageData *meta, int ord, SiftConnStamp *out)
{
	sift_scope_floor_get(meta, ord, out);
}

SiftStatus
sift_sc_paid(Relation index, const SiftMetaPageData *meta, int ord, uint64 *paid, SiftErrBuf *eb)
{
	CF_TRY(eb, *paid = sift_scope_paid(index, meta, ord));
}

SiftStatus
sift_sc_kept(Relation index, int ord, int *kept, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		int all;
		sift_scope_columns(index, sift_scope_specs(index)->s[ord]->key_name, kept, &all);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
sift_sc_register_groups(void)
{
	sift_cache_register(&groups_kind);
}

SiftStatus
sift_sc_rows(Relation rel, double *rows, SiftErrBuf *eb)
{
	CF_TRY(eb, *rows = sift_conn_rows_of(rel));
}

SiftStatus
sift_sc_owner_specs(Oid owner, Relation index, Oid *fact, int *count, SiftScopeSpec ***out,
                    SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		const char *text = owner_scope_text(owner, index->rd_rel->relam, fact);
		const char *err = NULL;
		SiftScopeSpecs *specs =
		    text && strcmp(text, "off") != 0 ? sift_scope_parse(text, &err) : NULL;
		*count = specs ? specs->n : 0;
		*out = specs ? specs->s : NULL;
	}
	SIFT_HOST_CATCH();
	return status;
}
