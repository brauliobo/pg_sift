/*
 * src/host_pg/f1_pg_conn.c - Thin PG catalog/ixscan/tombstone leaf primitives and ops for Format 1 connections
 * (decl/auto/fill/stale/horizon orchestration lives in r3_f1_bm_ffi/conn/).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "agg/vclass.h"
#include "catalog/dependency.h"
#include "catalog/partition.h"
#include "catalog/pg_constraint.h"
#include "col/am/conn_route.h"
#include "col/f1/conn/conn.h"
#include "col/f1/store_ops.h"
#include "col/f1/wbuf.h"
#include "core/depend.h"
#include "nodes/bitmapset.h"
bool sift_col_auto_connect = true;
int sift_col_connect_refresh_pct = 10;
#ifdef SIFT_TESTING
int sift_test_conn_fill = 0;
bool sift_test_conn_no_horizon = false;
#endif
typedef struct ConnTombRecC {
	uint64 succ;
	uint32 xid;
	uint16 flags;
	uint8 kind, _pad;
} ConnTombRecC;
typedef struct ConnWalkHandle {
	MemoryContext cx;
	Oid relid;
	SiftTombKeyWalk walk;
	SiftJournalWalk *pages;
	SiftMemTracker mt;
	uint64 i;
} ConnWalkHandle;
extern const SiftColJournalOps sift_f1_journal_ops;
extern const SiftConnOps sift_f1_conn_ops;
static uint16 r3_key_tag(int64 key) {
	return 1 + (((uint64)key * UINT64CONST(0x9E3779B97F4A7C15)) >> 50) % SIFT_TOMB_TAG_MAX;
}
static uint64 journal_lineage(Relation index) {
	SiftTombKeys k;
	uint64 n;
	SiftDirSnapshot *dir;
	SiftErrCtx ctx;
	if (sift_col_rel(index)->journal_known)
		return sift_col_rel(index)->journal_lineage;
	sift_errctx_push(&ctx, RelationGetRelid(index));
	dir = sift_dir_read(index);
	if (!sift_tomb_peek_keys(index, dir, &k, &n))
		memset(&k, 0, sizeof(k));
	sift_dir_free(dir);
	sift_errctx_pop(&ctx);
	sift_col_rel(index)->journal_known = true;
	sift_col_rel(index)->journal_lineage = k.lineage;
	sift_col_rel(index)->f1->journal_tagatt = SIFT_TOMB_KEYS_TAGATT(k.flags);
	return k.lineage;
}
static bool journal_word(Oid typid, Datum d, bool member, int64 *out) {
	if (member && sift_keymap_type(typid)) {
		*out = (int64)sift_member_hash(typid, d);
		return true;
	}
	return sift_col_int_datum(typid, d, out);
}
static bool journal_record(Relation index, Oid keytype, Datum key, bool member, SiftTombKind kind, uint16 flags, SiftTomb *rec) {
	int64 k;
	if (!sift_col_track_on(index) || journal_lineage(index) == 0 || !journal_word(keytype, key, member, &k))
		return false;
	*rec = (SiftTomb){.key = SIFT_TOMB_KEYS_KEY, .xid = GetCurrentTransactionId(), .cid = sift_col_stmt_cid(), .succ = (uint64)k, .kind = kind, .flags = flags};
	return true;
}
bool sift_conn_record(Relation index, Oid keytype, Datum key, uint16 flags, SiftTomb *rec) {
	return journal_record(index, keytype, key, false, SIFT_TOMB_KEYCHG, flags, rec);
}
static void journal_row(Relation index, Relation heap, SiftTombKind kind, Datum key, bool isnull, Datum tagkey, bool tagnull, uint16 flags) {
	SiftTomb rec;
	AttrNumber att = index->rd_index->indkey.values[0], tagatt = sift_col_rel(index)->f1->journal_tagatt;
	int64 tagval;
	if (tagatt != InvalidAttrNumber && !tagnull && journal_word(TupleDescAttr(RelationGetDescr(heap), tagatt - 1)->atttypid, tagkey, true, &tagval))
		flags |= r3_key_tag(tagval) << SIFT_TOMB_TAG_SHIFT;
	if (!isnull && journal_record(index, TupleDescAttr(RelationGetDescr(heap), att - 1)->atttypid, key, true, kind, flags, &rec))
		sift_col_tomb_hold_rec(index, &rec);
}
void sift_conn_ended_row(Relation index, Relation heap, HeapTuple old, bool hot) {
	bool isnull, tagnull = true;
	Datum key = heap_getattr(old, index->rd_index->indkey.values[0], RelationGetDescr(heap), &isnull), tag = 0;
	journal_lineage(index);
	if (sift_col_rel(index)->f1->journal_tagatt != InvalidAttrNumber)
		tag = heap_getattr(old, sift_col_rel(index)->f1->journal_tagatt, RelationGetDescr(heap), &tagnull);
	journal_row(index, heap, SIFT_TOMB_KEYCHG, key, isnull, tag, tagnull, hot ? SIFT_TOMB_KEY_WITNESS : 0);
}
void sift_conn_added_row(Relation index, Relation heap, const Datum *values, const bool *isnull) {
	AttrNumber tagatt;
	Datum tag = 0;
	bool tagnull = true;
	journal_lineage(index);
	tagatt = sift_col_rel(index)->f1->journal_tagatt;
	for (int i = 0; tagatt != InvalidAttrNumber && i < index->rd_index->indnatts; i++)
		if (index->rd_index->indkey.values[i] == tagatt) {
			tag = values[i];
			tagnull = isnull[i];
		}
	journal_row(index, heap, SIFT_TOMB_KEYADD, values[0], isnull[0], tag, tagnull, 0);
}
bool sift_conn_journal_on(Relation index) {
	return sift_col_track_on(index) && journal_lineage(index) != 0;
}
AttrNumber sift_conn_journal_tagatt(Relation index) {
	journal_lineage(index);
	return sift_col_rel(index)->f1->journal_tagatt;
}
static bool keep_all(SiftTomb *e, void *arg) {
	(void)e;
	(void)arg;
	return true;
}
static uint64 journal_make(Relation heap, Relation index, TransactionId trim, AttrNumber tag_att) {
	SiftTombLog *log = sift_col_log(index);
	SiftTombKeys k = {0};
	(void)heap;
	if (log == NULL) {
		sift_col_log_create(index);
		log = sift_col_log(index);
	}
	if (log->keys_cover && log->keys.lineage != 0) {
		if (tag_att != InvalidAttrNumber && SIFT_TOMB_KEYS_TAGATT(log->keys.flags) == InvalidAttrNumber) {
			k = log->keys;
			k.flags |= (uint32)tag_att << SIFT_TOMB_KEYS_TAGATT_SHIFT;
			sift_tomb_set_keys(index, log, &k);
			CacheInvalidateRelcache(index);
		}
		return log->keys.lineage;
	}
	if (!log->keys_cover) {
		(void)sift_tomb_rewrite(index, log, keep_all, NULL);
		log = sift_col_log(index);
	}
	do {
		bool ok = pg_strong_random(&k.lineage, sizeof(k.lineage));
		SIFT_INVARIANT(ok, "sift: could not generate a journal id");
	} while (k.lineage == 0);
	k.trim = TransactionIdIsValid(trim) ? trim : ReadNextTransactionId();
	k.flags = (uint32)tag_att << SIFT_TOMB_KEYS_TAGATT_SHIFT;
	sift_tomb_set_keys(index, log, &k);
	sift_tomb_set_format(index, sift_col_track_ctid(index) ? SIFT_COL_FORMAT_SCOPE : SIFT_COL_FORMAT_KEYJOURNAL);
	CacheInvalidateRelcache(index);
	return k.lineage;
}
static void check_key(Relation heap, Relation index) {
	AttrNumber hatt;
	Oid typid;
	if (!sift_col_track_on(index) || (sift_col_track_ctid(index) && index->rd_index->indkey.values[0] == 0))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("index \"%s\" cannot be connected: it does not track a key column", RelationGetRelationName(index)), errhint("Connect to an index with track_changes naming the unique key of its table.")));
	hatt = sift_col_track_ctid(index) ? index->rd_index->indkey.values[0] : index->rd_index->indkey.values[sift_col_rel(index)->rowkey_attno - 1];
	typid = TupleDescAttr(RelationGetDescr(heap), hatt - 1)->atttypid;
	if (typid != INT2OID && typid != INT4OID && typid != INT8OID && !(sift_col_track_ctid(index) && sift_keymap_column_refusal(typid, TupleDescAttr(RelationGetDescr(heap), hatt - 1)->attcollation) == NULL))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("index \"%s\" cannot be connected: its key column is not an integer", RelationGetRelationName(index)), errhint("The key of the parent index is an int2, int4 or int8 column.")));
}
SiftConnSpecs *sift_conn_specs(Relation child_index) {
	const char *text = sift_col_options_connect(child_index);
	const char *err = NULL;
	SiftConnSpecs *s;
	if (text[0] == '\0' || strcmp(text, "off") == 0 || strcmp(text, "auto") == 0 || strcmp(text, "auto:") == 0)
		return NULL;
	s = sift_conn_parse(text, &err);
	if (s == NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid connect option \"%s\": %s", text, err)));
	return s;
}
AttrNumber sift_conn_parent_key(Relation child_index, Oid parent) {
	SiftConnSpecs *specs = sift_conn_specs(child_index);
	AttrNumber key = InvalidAttrNumber;
	for (int i = 0; specs != NULL && i < specs->n && key == InvalidAttrNumber; i++)
		if (sift_conn_relation_oid(child_index->rd_index->indrelid, specs->c[i]->parent_schema, specs->c[i]->parent_table, NoLock, true) == parent)
			key = get_attnum(parent, specs->c[i]->parent_key);
	if (specs != NULL)
		sift_conn_specs_free(specs);
	return key;
}
AttrNumber sift_conn_index_column(Relation index, AttrNumber heap_att) {
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
		if (index->rd_index->indkey.values[i] == heap_att)
			return i + 1;
	return InvalidAttrNumber;
}
bool sift_conn_is_consumer_edge(const SiftDependEdge *e, Oid parent_heap) {
	const SiftCatalog *cat = sift_catalog();
	Oid am, child_heap;
	if (e->deptype != DEPENDENCY_NORMAL || e->rel_subid != 0 || e->subid != 0 || get_rel_relkind(e->rel) != RELKIND_INDEX)
		return false;
	am = get_rel_relam(e->rel);
	if (am != cat->col_am && am != cat->scope_am && am != cat->preagg_am)
		return false;
	child_heap = IndexGetRelation(e->rel, true);
	return OidIsValid(child_heap) && child_heap != parent_heap;
}
List *sift_conn_children(Oid parent_index) {
	Oid parent_heap = IndexGetRelation(parent_index, true);
	SiftDependScan scan;
	SiftDependEdge e;
	List *children = NIL;
	if (!OidIsValid(parent_heap))
		return NIL;
	sift_depend_scan_begin(&scan, RelationRelationId, parent_index, true);
	while (sift_depend_scan_next(&scan, &e))
		if (sift_conn_is_consumer_edge(&e, parent_heap))
			children = lappend_oid(children, e.rel);
	sift_depend_scan_end(&scan);
	return children;
}
List *sift_conn_build_children(Relation heap, Relation index, Oid *origin_out) {
	Oid origin = RelationGetRelid(index);
	List *children = sift_conn_children(origin);
	if (children == NIL) {
		Oid swap = sift_col_swap_origin(heap, index, false);
		if (OidIsValid(swap)) {
			origin = swap;
			children = sift_conn_children(origin);
		}
	}
	if (origin_out != NULL)
		*origin_out = origin;
	return children;
}
void sift_conn_depend(Relation child_index, Relation parent_index) {
	ObjectAddress child, parent;
	if (list_member_oid(sift_conn_children(RelationGetRelid(parent_index)), RelationGetRelid(child_index)))
		return;
	ObjectAddressSet(child, RelationRelationId, RelationGetRelid(child_index));
	ObjectAddressSet(parent, RelationRelationId, RelationGetRelid(parent_index));
	sift_depend(&child, &parent, DEPENDENCY_NORMAL);
}
void sift_conn_connect(Relation child_index, Relation parent_heap, Relation parent_index) {
	(void)sift_conn_enable(parent_heap, parent_index, false, InvalidAttrNumber);
	sift_conn_depend(child_index, parent_index);
}
void sift_conn_build(Relation heap, Relation index) {
	List *children = sift_conn_build_children(heap, index, NULL);
	AttrNumber tag_att = InvalidAttrNumber;
	if (children != NIL && sift_col_track_on(index)) {
		check_key(heap, index);
		foreach_oid(child, children)
			if (tag_att == InvalidAttrNumber)
				tag_att = sift_scope_journal_tagatt(child, heap, index);
		(void)journal_make(heap, index, InvalidTransactionId, tag_att);
	}
	list_free(children);
}
Oid sift_conn_relation_oid(Oid index_table, const char *schema, const char *name, LOCKMODE lock, bool missing_ok) {
	char *home = schema ? NULL : get_namespace_name(get_rel_namespace(index_table));
	RangeVar *rv = makeRangeVar(schema ? (char *)schema : home, (char *)name, -1);
	bool try_ancestors = schema == NULL && OidIsValid(index_table) && get_rel_relispartition(index_table);
	Oid relid = RangeVarGetRelid(rv, lock, missing_ok || try_ancestors);
	pfree(rv);
	if (!OidIsValid(relid) && try_ancestors) {
		List *ancestors = get_partition_ancestors(index_table);
		foreach_oid(anc, ancestors) {
			char *ns = get_namespace_name(get_rel_namespace(anc));
			rv = makeRangeVar(ns, (char *)name, -1);
			relid = RangeVarGetRelid(rv, lock, true);
			pfree(rv);
			if (ns != NULL)
				pfree(ns);
			if (OidIsValid(relid))
				break;
		}
		list_free(ancestors);
		if (!OidIsValid(relid) && !missing_ok) {
			rv = makeRangeVar(home, (char *)name, -1);
			relid = RangeVarGetRelid(rv, lock, false);
			pfree(rv);
		}
	}
	if (home != NULL)
		pfree(home);
	return relid;
}
char *sift_conn_text(const SiftConnSpec *s) {
	StringInfoData t;
	initStringInfo(&t);
	appendStringInfo(&t, "%s -> ", quote_identifier(s->fk));
	if (s->parent_schema)
		appendStringInfo(&t, "%s.", quote_identifier(s->parent_schema));
	appendStringInfo(&t, "%s(%s)", quote_identifier(s->parent_table), quote_identifier(s->parent_key));
	return t.data;
}
static bool has_sift_index(Relation table) {
	bool found = false;
	foreach_oid(ioid, RelationGetIndexList(table)) {
		Relation idx = index_open(ioid, AccessShareLock);
		found |= sift_col_is_index(idx);
		index_close(idx, AccessShareLock);
	}
	return found;
}
SiftStatus sift_cpg_conn_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
		case 0:
			c->p[1] = sift_conn_specs(c->p[0]);
			break;
		case 1: {
			Relation heap = c->p[0], index = c->p[1];
			SiftConnParent refs[SIFT_CONN_MAX_CONNECTIONS];
			Oid *tbls, *idxs;
			int n;
			if (!sift_col_is_index(index) || heap->rd_rel->relam != HEAP_TABLE_AM_OID)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("connect: the index must be a sift_col index on a heap table"), errhint("Connect a sift_col index of a heap table to a sift_col index of another heap table.")));
			n = sift_conn_parents(heap, index, c->p[2], refs);
			tbls = palloc(Max(n, 1) * sizeof(Oid));
			idxs = palloc(Max(n, 1) * sizeof(Oid));
			for (int i = 0; i < n; i++) {
				tbls[i] = refs[i].table;
				idxs[i] = refs[i].index;
			}
			c->i[0] = n;
			c->p[3] = tbls;
			c->p[4] = idxs;
			break;
		}
		case 2: {
			Relation index = c->p[0];
			Relation pindex = index_open((Oid)c->u[1], c->b[0] ? ShareUpdateExclusiveLock : AccessShareLock);
			if (c->b[0]) {
				Relation parent = table_open((Oid)c->u[0], NoLock);
				(void)sift_conn_enable(parent, pindex, false, InvalidAttrNumber);
				table_close(parent, NoLock);
			} else
				sift_conn_depend(index, pindex);
			index_close(pindex, NoLock);
			break;
		}
		case 3: {
			Oid child = RelationGetRelid((Relation)c->p[0]);
			const Oid *keep = c->p[1];
			int nkeep = (int)c->i[0];
			SiftDependScan scan;
			SiftDependEdge e;
			List *stale = NIL;
			sift_depend_scan_begin(&scan, RelationRelationId, child, false);
			while (sift_depend_scan_next(&scan, &e)) {
				bool k = false;
				for (int i = 0; i < nkeep && !k; i++)
					k = keep[i] == e.rel;
				if (e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && !k && sift_col_is_index_oid(e.rel) && !sift_scope_is_journal(e.rel))
					stale = lappend_oid(stale, e.rel);
			}
			sift_depend_scan_end(&scan);
			foreach_oid(old, stale)
				sift_undepend(RelationRelationId, child, DEPENDENCY_NORMAL, RelationRelationId, old);
			list_free(stale);
			break;
		}
		case 4:
			c->p[1] = table_open(((Relation)c->p[0])->rd_index->indrelid, AccessShareLock);
			break;
		case 5:
			table_close(c->p[0], NoLock);
			break;
		case 6: {
			Relation index = c->p[0];
			const char *fk = c->p[1];
			c->i[0] = sift_conn_index_column(index, get_attnum(index->rd_index->indrelid, fk));
			if (c->i[0] != InvalidAttrNumber)
				c->p[2] = psprintf("%s#found", fk);
			break;
		}
		case 7: {
			Relation heap = c->p[0], index = c->p[1], parent;
			const SiftConnSpec *s = c->p[2];
			c->b[0] = sift_conn_index_column(index, get_attnum(RelationGetRelid(heap), s->fk)) == (AttrNumber)c->i[0] && sift_conn_relation_oid(RelationGetRelid(heap), s->parent_schema, s->parent_table, NoLock, false) == (Oid)c->u[0] && get_attnum((Oid)c->u[0], s->parent_key) == (AttrNumber)c->i[1];
			if (c->b[0]) {
				const SiftColIndexMeta *meta = sift_col_index_defs(index);
				char *flag = psprintf("%s#found", s->fk);
				c->i[2] = -1;
				for (int i = 0; i < meta->ncols; i++)
					if ((meta->cols[i].flags & SIFT_COLD_FOUND) && strcmp(meta->cols[i].path, flag) == 0)
						c->i[2] = i;
				c->u[1] = sift_conn_route_serving(heap, index, s, &parent);
				table_close(parent, NoLock);
			}
			break;
		}
		case 8: {
			Relation heap = c->p[0], index = c->p[1];
			const char *opt = sift_col_options_connect(index);
			c->b[0] = sift_col_is_index(index) && heap->rd_rel->relam == HEAP_TABLE_AM_OID && (opt[0] == '\0' ? sift_col_auto_connect : strcmp(opt, "auto") == 0);
			if (c->b[0]) {
				List *fks = RelationGetFKeyList(heap);
				int n = list_length(fks), i = 0;
				void **arr = n > 0 ? palloc(n * sizeof(void *)) : NULL;
				foreach_ptr(ForeignKeyCacheInfo, fk, fks)
					arr[i++] = fk;
				c->i[0] = n;
				c->p[2] = arr;
			}
			break;
		}
		case 9: {
			Relation heap = c->p[0], index = c->p[1], parent = NULL;
			const ForeignKeyCacheInfo *fk = c->p[2];
			HeapTuple tup = SearchSysCache1(CONSTROID, ObjectIdGetDatum(fk->conoid));
			Form_pg_constraint con;
			AttrNumber fkatt = fk->conkey[0], key = fk->confkey[0];
			const char *why = NULL;
			bool valid, say = false;
			SIFT_INVARIANT(HeapTupleIsValid(tup), "sift_col: no pg_constraint row for %u", fk->conoid);
			con = (Form_pg_constraint)GETSTRUCT(tup);
			c->p[3] = pstrdup(NameStr(con->conname));
			valid = con->convalidated;
			ReleaseSysCache(tup);
			c->i[0] = fkatt;
			if (fk->confrelid == RelationGetRelid(heap))
				why = "it references its own table";
			else {
				bool inside = false;
				for (int i = 0; i < fk->nkeys; i++)
					inside |= sift_conn_index_column(index, fk->conkey[i]) != InvalidAttrNumber;
				if (!inside)
					why = "its columns are not in the index";
			}
			if (why == NULL) {
				parent = table_open(fk->confrelid, AccessShareLock);
				if (parent->rd_rel->relkind != RELKIND_RELATION || parent->rd_rel->relam != HEAP_TABLE_AM_OID)
					why = "the referenced table is not a plain heap table";
				else if (!has_sift_index(parent))
					why = "the referenced table has no sift_col index";
				if (why == NULL) {
					say = true;
					if (fk->nkeys != 1)
						why = "it has more than one column";
					else if (sift_conn_index_column(index, fkatt) == InvalidAttrNumber)
						why = "its column is not in the index";
					else if (!valid)
						why = "it is not validated";
					else if (!sift_conn_integer_type(TupleDescAttr(RelationGetDescr(heap), fkatt - 1)->atttypid))
						why = "its column is not an int2, int4 or int8";
					else if (!sift_conn_integer_type(TupleDescAttr(RelationGetDescr(parent), key - 1)->atttypid))
						why = "the referenced column is not an int2, int4 or int8";
					else if (!OidIsValid(sift_conn_serving_index(parent, key, sift_col_format_major(index))))
						why = "no sift_col index of the referenced table in the format of this index is ready and tracks the referenced column";
				}
			}
			c->b[0] = why == NULL;
			c->b[1] = say;
			if (why == NULL) {
				SiftConnSpec *s = palloc0(sizeof(SiftConnSpec));
				s->fk = get_attname(RelationGetRelid(heap), fkatt, false);
				s->parent_schema = parent->rd_rel->relnamespace == heap->rd_rel->relnamespace ? NULL : get_namespace_name(parent->rd_rel->relnamespace);
				s->parent_table = pstrdup(RelationGetRelationName(parent));
				s->parent_key = get_attname(RelationGetRelid(parent), key, false);
				c->p[4] = s;
				c->p[5] = sift_conn_text(s);
			} else
				c->p[4] = (void *)why;
			if (parent != NULL)
				table_close(parent, NoLock);
			break;
		}
		case 10:
			ereport(c->b[0] ? NOTICE : DEBUG1, (errmsg("sift_col index \"%s\": foreign key \"%s\" is not connected: %s", sift_col_final_name(c->p[0]), (const char *)c->p[1], (const char *)c->p[2])));
			break;
		case 11: {
			const SiftConnSpec *s = c->p[2];
			ereport(NOTICE, (errmsg("sift_col index \"%s\" connected to %s(%s) through foreign key \"%s\"", sift_col_final_name(c->p[0]), quote_identifier(s->parent_table), quote_identifier(s->parent_key), (const char *)c->p[1]), errhint("connect = 'off' on the index turns it off.")));
			break;
		}
		case 12:
			sift_col_set_option(c->p[0], "connect", pstrdup(c->p[1]));
			break;
		case 13: {
			Relation heap = c->p[0], index = c->p[1];
			check_key(heap, index);
			c->b[0] = sift_conn_children(RelationGetRelid(index)) != NIL;
			c->b[1] = (AttrNumber)c->i[0] == InvalidAttrNumber || sift_conn_journal_tagatt(index) != InvalidAttrNumber;
			break;
		}
		case 14: {
			Relation heap = c->p[0], index = c->p[1];
			SiftErrCtx ctx;
			sift_col_drain_writers(RelationGetRelid(heap), ShareLock);
			LockRelationOid(RelationGetRelid(heap), ShareLock);
			sift_errctx_push(&ctx, RelationGetRelid(index));
			c->u[0] = journal_make(heap, index, c->b[0] ? GetLatestSnapshot()->xmin : InvalidTransactionId, (AttrNumber)c->i[0]);
			sift_errctx_pop(&ctx);
			break;
		}
		case 15: {
			Relation index = c->p[0];
			SiftErrCtx ctx;
			SiftDirSnapshot *dir;
			sift_errctx_push(&ctx, RelationGetRelid(index));
			sift_col_f1_flush_held();
			dir = sift_dir_read(index);
			sift_errctx_pop(&ctx);
			c->p[1] = dir;
			c->p[2] = dir->segs;
			c->i[0] = dir->nsegs;
			c->u[0] = dir->meta.inserted;
			break;
		}
		case 16:
			sift_dir_free(c->p[0]);
			break;
		case 17:
			InitMaterializedSRF((FunctionCallInfo)c->p[0], 0);
			break;
		case 18: {
			SiftDirSnapshot *snap = sift_dir_read(c->p[0]);
			c->p[1] = snap->segs;
			c->i[0] = snap->nsegs;
			c->p[2] = CurrentMemoryContext;
			break;
		}
		case 19: {
			ReturnSetInfo *rsi = (ReturnSetInfo *)((FunctionCallInfo)c->p[0])->resultinfo;
			Datum v[3] = {Int32GetDatum((int32)c->i[0]), Int64GetDatum(c->i[1]), Int64GetDatum(c->i[2])};
			bool nulls[3] = {false};
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
			break;
		}
		case 20:
			sift_conn_stamp_set_horizon(c->p[0], (uint32)c->u[0]);
			break;
		case 21: {
			Relation index = c->p[0];
			const SiftSegEntry *e = c->p[1];
			TransactionId xmin = (TransactionId)c->u[0], xs;
			c->u[1] = 0;
			if (sift_tomb_is_seg(e))
				break;
			if (e->kind == SIFT_SEG_IMMUTABLE)
				c->u[1] = !sift_seg_xstamp(e, &xs) || TransactionIdFollows(xs, xmin) ? e->ndocs : 0;
			else if (sift_seg_is_wbuf(e))
				c->u[1] = sift_cwbuf_inserted_since(index, e, sift_col_rel(index)->schema, xmin);
			break;
		}
		default:
			break;
		}
	);
}
SiftStatus sift_r3_conn_journal_info(Relation heap, Relation index, Snapshot snap, int *why_out, uint64 *lineage_out, uint32 *trim_out, int16 *tagatt_out, uint32 *snap_xmin_out, uint32 *next_xid_out, void **log_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftErrCtx ctx;
		SiftTombLog *log = NULL;
		sift_errctx_push(&ctx, RelationGetRelid(index));
		*why_out = SIFT_CONN_OK;
		*lineage_out = 0;
		*trim_out = InvalidTransactionId;
		*tagatt_out = InvalidAttrNumber;
		*snap_xmin_out = snap->xmin;
		*next_xid_out = ReadNextTransactionId();
		*log_out = NULL;
		if (snap->snapshot_type != SNAPSHOT_MVCC || IsolationIsSerializable() || !TransactionIdIsNormal(snap->xmin))
			*why_out = SIFT_CONN_SNAPSHOT;
		else if (!sift_col_track_on(index) || (log = sift_col_log_header(index)) == NULL || !log->keys_cover || log->keys.lineage == 0)
			*why_out = SIFT_CONN_NO_JOURNAL;
		else if (!sift_col_track_ok_log(index, heap, snap, log))
			*why_out = SIFT_CONN_NOT_COMPLETE;
		else {
			*lineage_out = log->keys.lineage;
			*trim_out = log->keys.trim;
			*tagatt_out = SIFT_TOMB_KEYS_TAGATT(log->keys.flags);
			*log_out = log;
		}
		sift_errctx_pop(&ctx);
	);
}
SiftStatus sift_r3_conn_gen_of(Relation index, SiftConnGen *gen_out, bool *ok_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftErrCtx ctx;
		SiftDirSnapshot *dir;
		SiftTombKeys k;
		uint64 n;
		bool cover;
		sift_errctx_push(&ctx, RelationGetRelid(index));
		sift_col_tombs_flush();
		dir = sift_dir_read(index);
		cover = sift_tomb_peek_keys(index, dir, &k, &n);
		sift_dir_free(dir);
		*gen_out = (SiftConnGen){.lineage = k.lineage, .records = n, .trim = k.trim};
		*ok_out = cover && k.lineage != 0;
		sift_errctx_pop(&ctx);
	);
}
SiftStatus sift_r3_conn_walk_begin(Relation index, void *log, uint32 xmin, bool adds, const SiftConnTags *tags, int16 tagatt, void **walk_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftErrCtx ctx;
		MemoryContext walkcx = AllocSetContextCreate(CurrentMemoryContext, "sift key journal walk", ALLOCSET_SMALL_SIZES);
		ConnWalkHandle *h = MemoryContextAllocZero(walkcx, sizeof(ConnWalkHandle));
		sift_errctx_push(&ctx, RelationGetRelid(index));
		h->cx = walkcx;
		h->relid = RelationGetRelid(index);
		sift_mem_init_sub(&h->mt, "col_conn_changed", walkcx, false, 32 * 1024);
		if (tags != NULL || adds) {
			const bool filter = tags != NULL && !tags->fill && !tags->all && tags->att == tagatt;
			h->pages = sift_journal_begin(index, (SiftTombLog *)log, xmin, filter ? tags->page_tags : NULL, walkcx);
		} else
			sift_tomb_key_begin(&h->walk, sift_col_log(index), SIFT_TOMB_KEYS_KEY, walkcx);
		*walk_out = h;
		sift_errctx_pop(&ctx);
	);
}
SiftStatus sift_r3_conn_walk_next(void *walk, ConnTombRecC *rec_out, bool *has_out, SiftErrBuf *err) {
	ConnWalkHandle *h = walk;
	CF_TRY(err,
		SiftErrCtx ctx;
		const SiftTomb *rec;
		sift_errctx_push(&ctx, h->relid);
		rec = h->pages ? sift_journal_next(h->pages) : sift_tomb_key_next(&h->walk);
		sift_errctx_pop(&ctx);
		if (rec == NULL)
			*has_out = false;
		else {
			if ((h->i++ & 1023) == 0)
				sift_mem_assert_within(&h->mt);
			*rec_out = (ConnTombRecC){rec->succ, rec->xid, rec->flags, (uint8)rec->kind, 0};
			*has_out = true;
		}
	);
}
SiftStatus sift_r3_conn_walk_end(void *walk, SiftErrBuf *err) {
	ConnWalkHandle *h = walk;
	CF_TRY(err,
		if (!h->pages)
			sift_tomb_key_end(&h->walk);
		MemoryContextDelete(h->cx);
	);
}
SiftStatus sift_r3_conn_xid_aborted(TransactionId xid, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_xid_state(xid) == SIFT_XID_ABORTED);
}
SiftStatus sift_r3_conn_tags_fill_cb(SiftConnTags *tags, Relation index, SiftErrBuf *err) {
	(void)index;
	CF_TRY(err,
		void (*fill)(SiftConnTags *, void *) = tags->fill;
		tags->fill = NULL;
		fill(tags, tags->arg);
	);
}
SiftStatus sift_r3_conn_keymap_hashes(SiftKeyMap *km, const int64 *keys, uint32 nkeys, int64 *words_out, SiftErrBuf *err) {
	CF_TRY(err,
		sift_keymap_hold(km);
		for (uint32 i = 0; i < nkeys; i++)
			words_out[i] = (int64)sift_keymap_member_hash(km, keys[i]);
		sift_keymap_release(km);
	);
}
SiftStatus sift_r3_conn_wbuf_rows(Relation index, const SiftSegEntry *e, bool *is_wbuf_out, uint64 *rows_out, SiftErrBuf *err) {
	CF_TRY(err,
		*is_wbuf_out = sift_seg_is_wbuf(e);
		*rows_out = 0;
		if (*is_wbuf_out) {
			uint64 pages;
			sift_cwbuf_summary(index, e, rows_out, &pages);
		}
	);
}
bool sift_r3_conn_stamp_inserted_since(const SiftConnStamp *st, uint32 horizon, uint64 *inserted_out) {
	return sift_conn_stamp_inserted_since(st, horizon, inserted_out);
}
SiftStatus sift_r3_conn_register_drop(MemoryContext mcxt, void *state, MemoryContextCallbackFunction drop_fn, SiftErrBuf *err) {
	return sift_host_mcxt_register_cb(mcxt, drop_fn, state, err);
}
SiftStatus sift_r3_conn_scan_keys(Relation parent, AttrNumber key, Snapshot snap, SiftConnKeyFn cb, void *arg, SiftErrBuf *err) {
	CF_TRY(err, sift_conn_scan_pairs(parent, InvalidOid, key, NULL, InvalidAttrNumber, NULL, snap, cb, arg));
}
uint64 sift_conn_inserted_rows(Relation heap, Relation index, const SiftConnStamp *stamp) {
	(void)heap;
	CF_RET(index, uint64, 0, sift_rs_conn_inserted_rows(index, stamp, &_cf_o, &_sift_eb));
}
void sift_conn_resolve(Relation heap, Relation index) {
	CF_CALL(index, sift_rs_conn_lifecycle(0, heap, index, &_sift_eb));
}
void sift_conn_start(Relation heap, Relation index) {
	CF_CALL(index, sift_rs_conn_lifecycle(1, heap, index, &_sift_eb));
}
void sift_conn_alter(Relation index) {
	CF_CALL(index, sift_rs_conn_lifecycle(2, NULL, index, &_sift_eb));
}
int sift_conn_leaves(Relation index, SiftColDef *defs, int n, int max, int *found, int *nconn) {
	CF_RET(index, int, n, sift_rs_conn_leaves(index, defs, n, max, found, nconn, &_cf_o, &_sift_eb));
}
int sift_conn_find(Relation heap, Relation index, AttrNumber fk, Oid parent_relid, AttrNumber parent_key, int *found, Oid *parent_index) {
	CF_RET(index, int, -1, sift_rs_conn_find(heap, index, fk, parent_relid, parent_key, found, parent_index, &_cf_o, &_sift_eb));
}
void sift_conn_auto(Relation heap, Relation index) {
	CF_CALL(index, sift_rs_conn_auto(heap, index, &_sift_eb));
}
uint64 sift_conn_enable(Relation heap, Relation index, bool read_after, AttrNumber tag_att) {
	CF_RET(index, uint64, 0, sift_rs_conn_enable(heap, index, read_after, tag_att, &_cf_o, &_sift_eb));
}
uint32 sift_conn_horizon(Relation index) {
	CF_RET(index, uint32, 0, sift_rs_conn_horizon(index, &_cf_o, &_sift_eb));
}
SiftConnTags *sift_conn_tags(AttrNumber att, const int64 *keys, uint32 nkeys, SiftKeyMap *km) {
	CF_RET(NULL, SiftConnTags *, NULL, sift_rs_conn_tags(att, keys, nkeys, km, &_cf_o, &_sift_eb));
}
SiftConnWhy sift_conn_take(Relation heap, Relation index, Snapshot resolve, SiftConnStamp *stamp, SiftConnGen *gen) {
	CF_RET(index, int, 0, sift_rs_conn_take(heap, index, resolve, stamp, gen, &_cf_o, &_sift_eb));
}
bool sift_conn_gen(Relation index, SiftConnGen *gen) {
	CF_RET(index, bool, false, sift_rs_conn_gen(index, gen, &_cf_o, &_sift_eb));
}
SiftConnWhy sift_conn_vouches(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap) {
	CF_RET(index, int, 0, sift_rs_conn_vouches(heap, index, stamp, snap, &_cf_o, &_sift_eb));
}
SiftConnWhy sift_conn_changed_by(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool adds, SiftConnTags *tags, SiftConnKeys *out) {
	CF_RET(index, int, 0, sift_rs_conn_changed(heap, index, stamp, snap, cap, adds, 0, tags, out, &_cf_o, &_sift_eb));
}
SiftConnWhy sift_conn_changed(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out) {
	CF_RET(index, int, 0, sift_rs_conn_changed(heap, index, stamp, snap, cap, false, heap_rows ? 1 : 0, NULL, out, &_cf_o, &_sift_eb));
}
static SiftConnWhy r3_f1_take(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp) {
	return sift_conn_take(heap, index, snap, stamp, NULL);
}
static bool r3_f1_state(Relation index, uint64 *lineage, uint64 *records) {
	SiftConnGen gen;
	if (!sift_conn_gen(index, &gen))
		return false;
	*lineage = gen.lineage;
	*records = gen.records;
	return true;
}
static void r3_f1_alter(Relation heap, Relation index) {
	(void)heap;
	sift_conn_alter(index);
}
static Datum r3_f1_fill(Relation index, FunctionCallInfo fcinfo) {
	CF_CALL(index, sift_rs_conn_fill_srf(index, fcinfo, &_sift_eb));
	return (Datum)0;
}
const SiftColJournalOps sift_f1_journal_ops = {.on = sift_conn_journal_on, .take = r3_f1_take, .vouches = sift_conn_vouches, .inserted_rows = sift_conn_inserted_rows, .changed = sift_conn_changed, .state = r3_f1_state, .alter = r3_f1_alter, .fill = r3_f1_fill};
static int r3_found_conn(Relation heap, Relation index, AttrNumber fk, Oid parent, AttrNumber key, Oid *parent_index) {
	int leaf;
	return sift_conn_find(heap, index, fk, parent, key, &leaf, parent_index);
}
static const char *r3_found_proof(Relation index, int c, SiftConnStamp *oldest, bool *clean) {
	CF_RET(index, const char *, NULL, sift_rs_conn_found_proof(index, c, oldest, clean, &_cf_o, &_sift_eb));
}
const SiftConnOps sift_f1_conn_ops = {.conn = r3_found_conn, .proof = r3_found_proof};
const SiftSrcLeaf *sift_f1_found_leaf(Relation index, const SiftSrcLayout *lay, int attno) {
	const int c = sift_agg_attno_found(attno);
	SIFT_INVARIANT(c >= 0 && c < sift_col_rel(index)->f1->nconn, "index %u has no connection %d to read the found flag of", RelationGetRelid(index), c);
	return &lay->leaf[sift_col_rel(index)->f1->conn_found[c]];
}
