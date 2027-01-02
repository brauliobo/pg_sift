#include "postgres.h"
#include "access/genam.h"
#include "access/generic_xlog.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/rmgr.h"
#include "access/table.h"
#include "access/xloginsert.h"
#include "catalog/pg_class.h"
#include "catalog/pg_statistic.h"
#include "catalog/storage.h"
#include "commands/defrem.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parse_coerce.h"
#include "parser/parsetree.h"
#include "postmaster/autovacuum.h"
#include "storage/procarray.h"
#include "storage/sinval.h"
#include "tcop/pquery.h"
#include "utils/builtins.h"
#include "utils/hsearch.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/portal.h"
#include "utils/syscache.h"
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "table/f1/ffi.h"
#include "access/reloptions.h"
#include "core/cachebudget.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "utils/rls.h"
#include "utils/ruleutils.h"
#include "postgres/ffi.h"
#undef corrupt
#include "col/f1/portable.h"
#include "col/pg.h"
#include "core/sift.h"
#include "core/runtime.h"
#include "core/f1/lane.h"
#undef corrupt
#include "core/maint/ffi.h"
#include "core/span.h"
#include "access/visibilitymap.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "partitioning/partdesc.h"
#include "pgstat.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "utils/partcache.h"
#include "utils/timestamp.h"
#include "agg/ffi.h"
#include "bm25/segment/segment.h"
#include "bm25/runs.h"
#include "postgres/callbacks/am.h"
extern const struct {
	uint64 (*sift_member_hash)(Oid typid, Datum d);
	SiftKeyMap *(*sift_keymap_open)(Relation rel, AttrNumber att, bool write);
	Oid (*sift_keymap_collation)(const SiftKeyMap *m);
	Oid (*sift_keymap_typid)(const SiftKeyMap *m);
	void (*sift_keymap_collect_begin)(SiftKeyMap *m);
	uint32 *(*sift_keymap_collect_end)(SiftKeyMap *m, bool keep_codes);
	bool (*sift_keymap_code)(SiftKeyMap *m, Datum d, int64 *code);
	Datum (*sift_keymap_datum)(SiftKeyMap *m, int64 code);
} sift_fn_tbl_3_keymap;
#define sift_member_hash (sift_fn_tbl_3_keymap.sift_member_hash)
#define sift_keymap_open (sift_fn_tbl_3_keymap.sift_keymap_open)
#define sift_keymap_collation (sift_fn_tbl_3_keymap.sift_keymap_collation)
#define sift_keymap_typid (sift_fn_tbl_3_keymap.sift_keymap_typid)
#define sift_keymap_collect_begin (sift_fn_tbl_3_keymap.sift_keymap_collect_begin)
#define sift_keymap_collect_end (sift_fn_tbl_3_keymap.sift_keymap_collect_end)
#define sift_keymap_code (sift_fn_tbl_3_keymap.sift_keymap_code)
#define sift_keymap_datum (sift_fn_tbl_3_keymap.sift_keymap_datum)
typedef struct ScopeSrcC {
	Relation rel;
	Oid btree;
	AttrNumber a, b;
	SiftKeyMap *km, *kma;
} ScopeSrcC;
static bool option_holds(Datum options, const char *name, const char *value) {
	ListCell *lc;
	foreach (lc, untransformRelOptions(options)) {
		DefElem *d = lfirst(lc);
		if (strcmp(d->defname, name) == 0)
			return value != NULL && strcmp(defGetString(d), value) == 0;
	}
	return value == NULL;
}
static void write_options(Relation index, List *defs, bool reset, bool validate) {
	Relation pgclass = table_open(RelationRelationId, RowExclusiveLock);
	HeapTuple tuple, newtuple;
	ItemPointerData otid;
	Datum old, newopts, values[Natts_pg_class] = {0};
	bool isnull, nulls[Natts_pg_class] = {false}, repl[Natts_pg_class] = {false};
	List *todo = NIL;
	sift_catalog_write_guard("an index option");
	CommandCounterIncrement();
	tuple = SearchSysCache1(RELOID, ObjectIdGetDatum(RelationGetRelid(index)));
	SIFT_INVARIANT(HeapTupleIsValid(tuple), "sift_col: no pg_class row for index %u", RelationGetRelid(index));
	otid = tuple->t_self;
	LockTuple(pgclass, &otid, InplaceUpdateTupleLock);
	old = SysCacheGetAttr(RELOID, tuple, Anum_pg_class_reloptions, &isnull);
	foreach_node(DefElem, def, defs) if (!option_holds(isnull ? (Datum)0 : old, def->defname, reset ? NULL : defGetString(def))) todo = lappend(todo, def);
	if (todo != NIL) {
		newopts = transformRelOptions(isnull ? (Datum)0 : old, todo, NULL, NULL, false, reset);
		if (validate)
			(void)index_reloptions(index->rd_indam->amoptions, newopts, true);
		values[Anum_pg_class_reloptions - 1] = newopts, nulls[Anum_pg_class_reloptions - 1] = newopts == (Datum)0, repl[Anum_pg_class_reloptions - 1] = true;
		newtuple = heap_modify_tuple(tuple, RelationGetDescr(pgclass), values, nulls, repl);
		sift_cat_update(pgclass, newtuple), heap_freetuple(newtuple);
	}
	UnlockTuple(pgclass, &otid, InplaceUpdateTupleLock);
	ReleaseSysCache(tuple), table_close(pgclass, RowExclusiveLock);
	if (todo != NIL) {
		CommandCounterIncrement();
		sift_maint_options_written(index);
	}
}
static void r3_lower_dir_fn(SiftMetaPageData *m, SiftDirectoryData *d, Page e pg_attribute_unused(), void *a) {
	sift_rs_scope_floor_lower_cb(m, d, (const SiftScopeStamps *)a);
}
static void r3_put_dir_fn(SiftMetaPageData *m, SiftDirectoryData *d pg_attribute_unused(), Page e pg_attribute_unused(), void *a) {
	sift_rs_scope_floor_put_cb(m, (const SiftScopeStamps *)a);
}
SiftStatus sift_pg_f1_col_set_option(void *ptr, void *name, void *value, SiftErrBuf *err) {
	CF_TRY(err, sift_col_set_option(ptr, name, value));
}
SiftStatus sift_pg_f1_scope_info(void *ptr, void *mcxt, uint64 *out_result, int64 *out_num, void **out_ptr2, void **out_ptr3, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation index = ptr;
	SiftScopeSpecs * sp;
	*out_result = (!sift_col_is_index(index) || (sp = sift_scope_specs(index)) == NULL)
																			 ? 0
																			 : (*out_num = sp->n, *out_ptr2 = sp, *out_ptr3 = (void *)sift_col_rel_private(index, mcxt), *out_value = index->rd_index->indrelid, 1));
}
SiftStatus sift_pg_f1_scope_relation(void *ptr, void *specs, int64 num, void *src0, int64 num2, void *rel_p, void *heap, void *mcxt, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(
		err, *out_num = num;
		Relation index = ptr;
		const SiftScopeSpec *sp = ((SiftScopeSpecs *)specs)->s[*out_num];
		ScopeSrcC *src = src0;
		if (num2 == 0) {
			const SiftColRel *r = rel_p;
			src->btree = sift_scope_relation_index(heap, index, sp, &src->rel, &src->a, &src->b);
			MemoryContext old = MemoryContextSwitchTo(mcxt);
			src->km = sift_keymap_open(src->rel, src->b, true), src->kma = sift_keymap_transient(src->rel, src->a);
			MemoryContextSwitchTo(old);
			*out_result = (*out_num = r->first[r->schema->cols[r->scope_leaf[*out_num]].attno], sp->joined ? 3 : 1);
		} else {
			src->btree = sift_scope_hop_index(heap, index, sp, (int)num2, &src->rel, &src->a, &src->b);
			*out_result = 0;
		});
}
SiftStatus sift_pg_f1_scope_config(void *ptr, void *nj_out, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftScopeSpecs *sp = sift_scope_specs(ptr);
	for (int i = 0; i < sp->n; i++)
		((int *)nj_out)[i] = sift_scope_njournals(sp->s[i]);
	*out_result = (uint64)sp->n);
}
SiftStatus sift_pg_f1_scope_count(void *ptr, void *heap, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, SiftScopeSpecs * sp;
	*out_result = (*out_num = (sift_col_is_index(ptr) && (sp = sift_scope_specs(ptr)) != NULL) ? sp->n : 0, RelationGetNumberOfBlocks((Relation)heap)));
}
SiftStatus sift_pg_f1_scope_attribute(void *ptr, void *heap, int64 scope, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, AttrNumber att = get_attnum(RelationGetRelid((Relation)heap), sift_scope_specs(ptr)->s[scope]->fk);
	*out_result = (*out_num = att, get_atttype(RelationGetRelid((Relation)heap), att)));
}
SiftStatus sift_pg_f1_scope_journal(void *ptr, int64 scope, uint64 value, uint64 value2, double ratio, double se, int64 num, uint64 run_blocks, uint64 nblocks, uint64 *out_value, uint64 *out_value2, SiftErrBuf *err) {
	CF_TRY(
		err, *out_value = value;
		*out_value2 = value2;
		const SiftScopeSpec *sp = sift_scope_specs(ptr)->s[scope];
		double sigmas = 0, rows = 0;
		memcpy(&sigmas, out_value, sizeof(sigmas)), memcpy(&rows, out_value2, sizeof(rows)); if (ratio - sigmas * se > sp->max_multiplicity) {
			uint64 scaled = (uint64)(rows / ((double)num * (uint32)run_blocks) * (uint32)nblocks);
			double est = ratio * (double)scaled;
			sift_scope_refuse(sp->key_name, sp->max_multiplicity, (uint64)est, scaled, true, 0, 0);
		});
}
SiftStatus sift_pg_f1_scope_limit_error(uint64 max_entries, void *ptr pg_attribute_unused(), SiftErrBuf *err) {
	CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the rows of a batch expand to more than %u scope entries", (uint32)max_entries),
								errdetail("Each row has an entry for every scope key of its member."), errhint("Declare the scope with fewer keys for each member, or build the index on partitions of the table."))));
}
SiftStatus sift_pg_f1_scope_index_error(void *ptr, SiftErrBuf *err) {
	CF_TRY(err,
		   ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col index \"%s\" has a scope, which sift.col_format_minor %d cannot write", RelationGetRelationName((Relation)ptr), sift_col_format_minor),
						   errdetail("A scope needs the units cut by key, written at sift.col_format_minor %d or "
									 "more, and a release before 5.0 cannot read it.",
									 SIFT_COL_FORMAT_PRESENCE),
						   errhint("Build it at the normal setting, or build the index without the scope, which "
								   "an older library reads."))));
}
SiftStatus sift_pg_f1_keymap_collect_begin(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, sift_keymap_collect_begin(ptr));
}
SiftStatus sift_pg_f1_keymap_collect_end(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, (void)sift_keymap_collect_end(ptr, false));
}
SiftStatus sift_pg_f1_keymap_code(void *km, uint64 datum, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (uint64)sift_keymap_code(km, (Datum)datum, out_num));
}
void sift_pg_f1_keymap_typid(void *km, uint64 *out_result) {
	*out_result = sift_keymap_typid(km);
}
void sift_pg_f1_keymap_collation(void *pr, uint64 *out_result) {
	*out_result = sift_keymap_collation(pr);
}
SiftStatus sift_pg_f1_keymap_datum(void *ptr, int64 num, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (uint64)sift_keymap_datum(ptr, num));
}
static SiftStatus f1_dir_cb(void *ptr, SiftDirMutator fn, void *arg, SiftErrBuf *err) {
	CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = fn, .arg = arg, .extra = InvalidBuffer}));
}
SiftStatus sift_pg_f1_lower_directory(void *ptr, void *mine, SiftErrBuf *err) {
	return f1_dir_cb(ptr, r3_lower_dir_fn, mine, err);
}
SiftStatus sift_pg_f1_put_directory(void *ptr, void *fs, SiftErrBuf *err) {
	return f1_dir_cb(ptr, r3_put_dir_fn, fs, err);
}
SiftStatus sift_pg_f1_keymap_type(uint64 typid, uint64 datum, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (!sift_keymap_type((Oid)typid)) ? 0 : (*out_num = (int64)sift_member_hash((Oid)typid, (Datum)datum), 1));
}
SiftStatus sift_pg_f1_col_is_index(void *ptr, void *mcxt, uint64 *out_result, void **out_ptr2, void **out_ptr3, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation index = ptr;
	const SiftColRel *rel = sift_col_is_index(index) ? sift_col_rel(index) : NULL;
		   *out_result = (!rel || !rel->f1 || rel->f1->nconn == 0)
							 ? 0
							 : (*out_ptr2 = (void *)sift_col_rel_private(index, mcxt), *out_ptr3 = sift_conn_specs(index), *out_value = index->rd_index->indrelid, (uint64)((const SiftColRel *)*out_ptr2)->f1->nconn));
}
SiftStatus sift_pg_f1_conn_index_column(void *ptr, void *ptr2, void *rel_p, void *specs, int64 num, uint64 *out_result, void **out_ptr3, int64 *out_num2, int64 *out_num, int64 *out_num3, double *out_value,
										SiftErrBuf *err) {
	CF_TRY(err, *out_num = num;
	Relation heap = ptr, index = ptr2, parent = NULL;
	const SiftColRel *r = rel_p;
	const SiftConnSpec *s = ((SiftConnSpecs *)specs)->c[*out_num];
		   int a = sift_conn_index_column(index, get_attnum(RelationGetRelid(heap), s->fk));
		   Oid pidx = sift_conn_route_serving(heap, index, s, &parent);
		   *out_ptr3 = parent, *out_num2 = r->f1->conn_found[*out_num], *out_num = r->first[a];
		   if (OidIsValid(pidx))
		   	*out_num3 = get_attnum(RelationGetRelid(parent), s->parent_key), *out_value = sift_conn_rows_of(parent);
		   *out_result = pidx);
}
SiftStatus sift_pg_f1_conn_route_serving(void *ptr, void *heap, void *specs, int64 num, void *snap, uint64 *out_result, void **out_ptr2, void **out_ptr3, uint64 *out_value, uint64 *out_value2, double *out_value3,
										 SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status) {
		Relation index = ptr, parent = NULL;
		Oid pidx = sift_conn_route_serving(heap, index, ((SiftConnSpecs *)specs)->c[num], &parent);
		*out_ptr2 = parent, *out_ptr3 = NULL;
		*out_result = 0;
		if (OidIsValid(pidx)) {
			Relation pi = index_open(pidx, AccessShareLock);
			SiftConnStamp now = {0};
			bool v;
#ifdef SIFT_TESTING
			sift_col_test_inval(index);
#endif
			*out_ptr3 = pi;
			v = sift_conn_take(parent, pi, snap, &now) == SIFT_CONN_OK;
			*out_result = (*out_value = now.lineage, *out_value2 = v ? sift_conn_horizon(pi) : 0, *out_value3 = Max(pi->rd_rel->reltuples, 1), v);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}
void sift_col_set_option(Relation index, const char *name, const char *value) {
	write_options(index, list_make1(makeDefElem((char *)name, value ? (Node *)makeString(pstrdup(value)) : NULL, -1)), value == NULL, true);
}
void sift_col_set_options(Relation index, List *defs) {
	write_options(index, defs, false, false);
}
