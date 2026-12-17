#include "postgres.h"
#include "core/bounds.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "catalog/dependency.h"
#include "catalog/pg_class.h"
#include "catalog/pg_depend.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"
#include "utils/varlena.h"

#include "col/am/conn_route.h"
#include "col/am/int.h"
#include "col/f2/derived/derived.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/lookup/deps.h"
#include "core/catalog.h"
#include "core/catmemo.h"
#include "core/cmp.h"
#include "core/depend.h"

#define MAP_SPEC_MEMO_N 8

typedef struct MapSpecMemo
{
	Oid			heap;
	Oid			index;
	uint64		gen;
	int			n;
	bool		overflow;
	SiftJournalMapSpec specs[SIFT_KJ_MAP_SPECS_MAX];
} MapSpecMemo;

static MapSpecMemo map_spec_memo[MAP_SPEC_MEMO_N];
static SiftCatMemo map_spec_ring;

#ifdef SIFT_TESTING
static uint64 jl_test_heap_fetches;
static uint64 jl_test_map_hashes;

PG_FUNCTION_INFO_V1(sift_test_journal_lookup_stats);

Datum
sift_test_journal_lookup_stats(PG_FUNCTION_ARGS)
{
	const int32 which = PG_GETARG_INT32(0);
	const bool	reset = PG_GETARG_BOOL(1);
	const uint64 val = which == 0 ? jl_test_heap_fetches : jl_test_map_hashes;

	if (reset)
	{
		jl_test_heap_fetches = 0;
		jl_test_map_hashes = 0;
	}
	PG_RETURN_INT64((int64) val);
}
#endif

static void
add_spec(MapSpecMemo *m, AttrNumber lk_attr, AttrNumber key0, AttrNumber key1)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, add_spec_visits, count));
	uint32		sig;

	if (!AttributeNumberIsValid(lk_attr) || !AttributeNumberIsValid(key0))
		return;
	for (int i = 0; i < m->n; i++)
		if (m->specs[i].lk_attr == lk_attr &&
			m->specs[i].key[0] == key0 &&
			m->specs[i].key[1] == key1)
			return;
	if (m->n >= SIFT_KJ_MAP_SPECS_MAX)
	{
		m->overflow = true;
		return;
	}
	sig = sift_lookup_spec_sig(lk_attr, key0, key1);
	m->specs[m->n++] = (SiftJournalMapSpec) {
		.lk_attr = lk_attr,
		.key = {key0, key1},
		.sig = sig,
		.spec64 = sift_kj_make_spec(lk_attr, key0, key1)
	};
}

static void
discover_specs(Relation heap, Oid index_oid, MapSpecMemo *m)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, discover_specs_visits, count));
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift journal map specs", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cx);
	const Oid	heap_oid = RelationGetRelid(heap);
	SiftDependScan scan;
	SiftDependEdge e;

	sift_depend_scan_begin(&scan, RelationRelationId, index_oid, true);
	while (sift_depend_scan_next(&scan, &e))
	{
		Relation	dep = NULL;
		const char *list;
		SiftListLookupDecl *d;
		Oid			lmap_oid;

		if (e.deptype != DEPENDENCY_NORMAL || e.subid || e.rel_subid ||
			(!sift_col_is_index_oid(e.rel) && sift_derived_kind(sift_relid_relam(e.rel)) != SIFT_AM_PREAGG))
			continue;
		if (!sift_list_lookup_open_index(e.rel, false, &dep))
		{
			m->overflow = true;
			continue;
		}
		if (dep == NULL)
			continue;
		if (dep->rd_index != NULL && dep->rd_index->indrelid != heap_oid &&
			(list = sift_list_lookup_option(dep)) != NULL)
		{
			d = sift_list_lookup_parse(list, "");
			lmap_oid = sift_conn_relation_oid(dep->rd_index->indrelid, d->schema[1], d->relation[1], NoLock, true);
			if (lmap_oid == heap_oid)
			{
				AttrNumber	lk_attr = get_attnum(heap_oid, d->lk_attr);
				AttrNumber	k0 = get_attnum(heap_oid, d->key[0]);
				AttrNumber	k1 = d->key[1] != NULL ? get_attnum(heap_oid, d->key[1]) : InvalidAttrNumber;

				if (AttributeNumberIsValid(lk_attr) && AttributeNumberIsValid(k0) &&
					(d->key[1] == NULL || AttributeNumberIsValid(k1)))
					add_spec(m, lk_attr, k0, k1);
			}
		}
		index_close(dep, AccessShareLock);
	}
	sift_depend_scan_end(&scan);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

static int
map_specs(Relation heap, Oid index_oid, SiftJournalMapSpec *out, bool *overflow)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, map_specs_visits, count));
	const SiftCatMemoSnap snap = sift_catmemo_begin(&map_spec_ring);
	MapSpecMemo m = {.heap = RelationGetRelid(heap),.index = index_oid,.gen = snap.gen};
	const MapSpecMemo *hit = NULL;

	*overflow = false;
	for (int i = 0; snap.keep && i < MAP_SPEC_MEMO_N; i++)
	{
		if (map_spec_memo[i].heap == m.heap &&
			map_spec_memo[i].index == m.index &&
			map_spec_memo[i].gen == m.gen)
		{
			hit = &map_spec_memo[i];
			break;
		}
	}
	if (hit != NULL)
	{
		*overflow = hit->overflow;
		if (hit->n > 0)
			memcpy(out, hit->specs, hit->n * sizeof(*out));
		return hit->n;
	}
	discover_specs(heap, index_oid, &m);
	if (sift_catmemo_valid(&map_spec_ring, snap))
		map_spec_memo[SIFT_CATMEMO_SLOT(map_spec_ring, MAP_SPEC_MEMO_N)] = m;
	*overflow = m.overflow;
	if (m.n > 0)
		memcpy(out, m.specs, m.n * sizeof(*out));
	return m.n;
}

static bool
tuple_map_hash(TupleDesc desc, HeapTuple tup, Relation index, const Datum *values, const bool *isnull,
			   const SiftJournalMapSpec *spec, bool *covered, int64 *hash_out)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, tuple_map_hash_visits, count));
	const AttrNumber atts[3] = {spec->lk_attr, spec->key[0], spec->key[1]};
	text	   *vals[3] = {NULL, NULL, NULL};
	bool		detoasted[3] = {false, false, false};
	const char *p[3] = {NULL, NULL, NULL};
	uint32		len[3] = {0, 0, 0};
	bool		ok = true;

	if (covered != NULL)
		*covered = true;
	for (int i = 0; i < 3; i++)
	{
		bool		att_null;
		Datum		d;
		text	   *t;

		if (atts[i] == InvalidAttrNumber)
			continue;
		if (atts[i] <= 0 || atts[i] > desc->natts || TupleDescAttr(desc, atts[i] - 1)->attisdropped)
		{
			ok = false;
			break;
		}
		if (tup != NULL)
			d = heap_getattr(tup, atts[i], desc, &att_null);
		else
		{
			const int	natts = IndexRelationGetNumberOfAttributes(index);
			int			idx_att = -1;

			for (int j = 0; j < natts; j++)
			{
				if (index->rd_index->indkey.values[j] == atts[i])
				{
					idx_att = j;
					break;
				}
			}
			if (idx_att < 0)
			{
				if (covered != NULL)
					*covered = false;
				ok = false;
				break;
			}
			att_null = isnull[idx_att];
			d = values[idx_att];
		}
		if (att_null)
		{
			ok = false;
			break;
		}
		t = DatumGetTextPP(d);
		vals[i] = t;
		detoasted[i] = ((Pointer) t != DatumGetPointer(d));
		p[i] = VARDATA_ANY(t);
		len[i] = VARSIZE_ANY_EXHDR(t);
	}
	if (ok)
	{
#ifdef SIFT_TESTING
		jl_test_map_hashes++;
#endif
		*hash_out = (int64) sift_map_key_hash(spec->sig, p[0], len[0], p[1], len[1], p[2], len[2]);
	}
	for (int i = 0; i < 3; i++)
		if (detoasted[i])
			pfree(vals[i]);
	return ok;
}

uint32
sift_f2_journal_capture_maps(Relation heap, Oid index, HeapTuple old, HeapTuple replacement, uint64 attrs,
							 uint64 *spec64_out, bool *complete_out)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, journal_capture_maps_visits, count));
	SiftJournalMapSpec specs[SIFT_KJ_MAP_SPECS_MAX];
	bool		overflow = false;
	int			nspecs = map_specs(heap, index, specs, &overflow);
	TupleDesc	desc;
	const uint8 op = replacement != NULL ? SIFT_KJ_OP_UPDATE : SIFT_KJ_OP_DELETE;

	if (spec64_out != NULL)
		*spec64_out = 0;
	if (complete_out != NULL)
		*complete_out = false;
	if (overflow)
	{
		sift_f2_journal_hold_edit(index, 0, op, SIFT_KJ_DOM_MAPPING, 0, 0, 0, 0, 0, attrs);
		return 0;
	}
	if (nspecs == 0)
		return 0;
	desc = RelationGetDescr(heap);
	for (int i = 0; i < nspecs; i++)
	{
		int64		h_old = 0;
		int64		h_new = 0;
		const uint64 key_mask = sift_journal_attr(specs[i].lk_attr) | sift_journal_attr(specs[i].key[0]) |
			(specs[i].key[1] > 0 ? sift_journal_attr(specs[i].key[1]) : 0);
		bool		has_old = false;
		bool		has_new = false;

		if (old != NULL && replacement != NULL && attrs == 0)
		{
			/* No attribute changed; record coverage without hashing either tuple. */
		}
		else if (old != NULL && replacement != NULL && (attrs & key_mask) == 0)
		{
			has_old = tuple_map_hash(desc, old, NULL, NULL, NULL, &specs[i], NULL, &h_old);
			has_new = has_old;
			h_new = h_old;
		}
		else
		{
			has_old = old != NULL && tuple_map_hash(desc, old, NULL, NULL, NULL, &specs[i], NULL, &h_old);
			has_new = replacement != NULL && tuple_map_hash(desc, replacement, NULL, NULL, NULL, &specs[i], NULL, &h_new);
		}
		uint16		eflags = SIFT_KJ_FL_COMPLETE |
			(has_old ? SIFT_KJ_FL_BEFORE : 0) |
			(has_new ? SIFT_KJ_FL_AFTER : 0) |
			((replacement != NULL && (attrs & ~key_mask) != 0) ? SIFT_KJ_FL_PREDICATE_CHANGED : 0);
		uint32		kind = (!has_old && !has_new) ?
			sift_kj_make_kind(SIFT_KJ_MAP_COV, specs[i].sig) :
			sift_kj_make_kind(SIFT_KJ_MAP, specs[i].sig);

		sift_f2_journal_hold_edit(index, kind, op, SIFT_KJ_DOM_MAPPING, eflags,
								  specs[i].spec64, has_old ? h_old : 0, has_new ? h_new : 0, 0, attrs);
	}
	if (spec64_out != NULL)
		*spec64_out = nspecs == 1 ? specs[0].spec64 : 0;
	if (complete_out != NULL)
		*complete_out = true;
	return nspecs == 1 ? specs[0].sig : SIFT_KJ_MULTI_SPEC;
}

void
sift_f2_journal_ended(Oid index, AttrNumber att, Relation heap, HeapTuple old, HeapTuple replacement)
{
	TupleDesc	desc = RelationGetDescr(heap);
	bool		isnull;
	Datum		key = heap_getattr(old, att, desc, &isnull);
	int64		k = 1;
	uint64		attrs = sift_f2_journal_changed_attrs(desc, old, replacement);
	uint64		tid = replacement ? sift_f2_tid(&replacement->t_self) : 0;
	uint64		spec64 = 0;
	bool		map_complete = false;
	uint32		tag = sift_f2_journal_capture_maps(heap, index, old, replacement, attrs, &spec64, &map_complete);
	const uint8 op = replacement != NULL ? SIFT_KJ_OP_UPDATE : SIFT_KJ_OP_DELETE;
	const uint16 complete_fl = map_complete ? SIFT_KJ_FL_COMPLETE : 0;

	if (isnull)
		sift_f2_journal_hold_edit(index, SIFT_KJ_ADD, op, SIFT_KJ_DOM_UNKEYED, SIFT_KJ_FL_BEFORE, 0, 1, 0, tid, attrs);
	else if (sift_col_int_datum(TupleDescAttr(desc, att - 1)->atttypid, key, &k))
	{
		int64		after = k;
		uint16		eflags = SIFT_KJ_FL_BEFORE | complete_fl;

		if (replacement != NULL)
		{
			if (attrs & sift_journal_attr(att))
			{
				key = heap_getattr(replacement, att, desc, &isnull);
				if (!isnull && sift_col_int_datum(TupleDescAttr(desc, att - 1)->atttypid, key, &after))
					eflags |= SIFT_KJ_FL_AFTER;
				else if (isnull)
					sift_f2_journal_hold_edit(index, SIFT_KJ_ADD, op, SIFT_KJ_DOM_UNKEYED, SIFT_KJ_FL_AFTER, 0, 0, 1, 0, attrs);
			}
			else
				eflags |= SIFT_KJ_FL_AFTER;
		}
		sift_f2_journal_hold_edit(index, sift_kj_make_kind(SIFT_KJ_CHG, tag), op, SIFT_KJ_DOM_ENTITY, eflags,
								  spec64, k, (eflags & SIFT_KJ_FL_AFTER) ? after : 0, tid, attrs);
	}
}

void
sift_f2_journal_added(Relation index, Relation heap, const Datum *values, const bool *isnull, ItemPointer heap_tid)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, journal_added_visits, count));
	Oid			index_oid = RelationGetRelid(index);
	uint64		tid = sift_f2_tid(heap_tid);
	AttrNumber	key_att = InvalidAttrNumber;
	int64		k = 0;
	bool		has_key = false;
	uint32		tag = 0;
	uint64		spec64 = 0;
	bool		map_complete = false;
	SiftJournalMapSpec specs[SIFT_KJ_MAP_SPECS_MAX];
	bool		overflow = false;
	int			nspecs;

	if (!sift_f2_journal_on(index))
		return;
	if (OidIsValid(sift_f2_journal_key(heap, index, &key_att)))
	{
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
		{
			if (index->rd_index->indkey.values[i] == key_att)
			{
				if (!isnull[i] &&
					sift_col_int_datum(TupleDescAttr(RelationGetDescr(heap), key_att - 1)->atttypid, values[i], &k))
					has_key = true;
				break;
			}
		}
	}
	nspecs = map_specs(heap, index_oid, specs, &overflow);
	if (overflow)
		sift_f2_journal_hold_edit(index_oid, 0, SIFT_KJ_OP_INSERT, SIFT_KJ_DOM_MAPPING, 0, 0, 0, 0, tid, UINT64_MAX);
	else if (nspecs > 0)
	{
		TupleDesc	desc = RelationGetDescr(heap);
		HeapTupleData tup;
		Buffer		buf = InvalidBuffer;
		bool		fetched = false;
		bool		fetch_ok = false;
		bool		all_ok = true;

		for (int i = 0; i < nspecs; i++)
		{
			int64		h = 0;
			bool		covered = false;
			bool		has_map = tuple_map_hash(desc, NULL, index, values, isnull, &specs[i], &covered, &h);

			if (!covered)
			{
				if (!fetched)
				{
					tup.t_self = *heap_tid;
#ifdef SIFT_TESTING
					jl_test_heap_fetches++;
#endif
					fetch_ok = heap_fetch(heap, SnapshotAny, &tup, &buf, false);
					fetched = true;
				}
				if (!fetch_ok)
				{
					sift_f2_journal_hold_edit(index_oid, 0, SIFT_KJ_OP_INSERT, SIFT_KJ_DOM_MAPPING, 0, 0, 0, 0, tid, UINT64_MAX);
					all_ok = false;
					break;
				}
				has_map = tuple_map_hash(desc, &tup, NULL, NULL, NULL, &specs[i], NULL, &h);
			}
			uint16		eflags = SIFT_KJ_FL_COMPLETE | (has_map ? SIFT_KJ_FL_AFTER : 0);
			uint32		kind = has_map ?
				sift_kj_make_kind(SIFT_KJ_MAP, specs[i].sig) :
				sift_kj_make_kind(SIFT_KJ_MAP_COV, specs[i].sig);

			sift_f2_journal_hold_edit(index_oid, kind, SIFT_KJ_OP_INSERT, SIFT_KJ_DOM_MAPPING, eflags,
									  specs[i].spec64, 0, has_map ? h : 0, tid, UINT64_MAX);
		}
		if (BufferIsValid(buf))
			ReleaseBuffer(buf);
		if (all_ok)
		{
			tag = nspecs == 1 ? specs[0].sig : SIFT_KJ_MULTI_SPEC;
			spec64 = nspecs == 1 ? specs[0].spec64 : 0;
			map_complete = true;
		}
	}
	if (has_key)
		sift_f2_journal_hold_edit(index_oid, sift_kj_make_kind(SIFT_KJ_INS, tag), SIFT_KJ_OP_INSERT,
								  SIFT_KJ_DOM_ENTITY, SIFT_KJ_FL_AFTER | (map_complete ? SIFT_KJ_FL_COMPLETE : 0),
								  spec64, 0, k, tid, UINT64_MAX);
	else
		sift_f2_journal_hold_edit(index_oid, SIFT_KJ_ADD, SIFT_KJ_OP_INSERT, SIFT_KJ_DOM_UNKEYED,
								  SIFT_KJ_FL_AFTER, 0, 0, 1, tid, UINT64_MAX);
}

typedef struct I64Vec
{
	int64	   *v;
	uint32		n;
	uint32		cap;
} I64Vec;

static void
i64_vec_push(I64Vec *vec, int64 val)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, i64_vec_push_visits, count));
	if (vec->n == vec->cap)
	{
		uint32		next = vec->cap == 0 ? 32 : vec->cap * 2;

		vec->v = vec->v == NULL ? palloc_array(int64, next) : repalloc_array(vec->v, int64, next);
		vec->cap = next;
	}
	vec->v[vec->n++] = val;
}

static void
i64_vec_unique(I64Vec *vec)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, i64_vec_unique_visits, count));
	uint32		w = 0;

	if (vec->n <= 1)
		return;
	sift_sort_i64(vec->v, vec->n);
	for (uint32 i = 0; i < vec->n; i++)
		if (i == 0 || vec->v[i] != vec->v[i - 1])
			vec->v[w++] = vec->v[i];
	vec->n = w;
}

typedef struct DirtyCollect
{
	uint32		spec_sig;
	uint64		spec64;
	bool		has_unkeyed_add;
	bool		map_exact;
	I64Vec		keys;
	I64Vec		maps;
	I64Vec		multi_xids;
	I64Vec		cov_xids;
} DirtyCollect;

static void
dirty_collect(void *arg, const SiftKeyJrnlEdit *edit)
{
	DirtyCollect *c = arg;
	const bool	v2_spec = (edit->spec >> 48) == SIFT_KJ_SPEC_ENC_TAG;

	if (edit->domain == SIFT_KJ_DOM_UNKEYED)
	{
		c->has_unkeyed_add = true;
		c->map_exact = false;
	}
	else if (edit->domain == SIFT_KJ_DOM_ENTITY)
	{
		if (edit->flags & SIFT_KJ_FL_BEFORE)
			i64_vec_push(&c->keys, edit->before_key);
		if ((edit->flags & SIFT_KJ_FL_AFTER) && (!(edit->flags & SIFT_KJ_FL_BEFORE) || edit->after_key != edit->before_key))
			i64_vec_push(&c->keys, edit->after_key);
		if (c->spec64 != 0 || c->spec_sig != 0)
		{
			if (!(edit->flags & SIFT_KJ_FL_COMPLETE))
				c->map_exact = false;
			else if (v2_spec)
			{
				if (edit->spec != c->spec64)
					c->map_exact = false;
			}
			else if (edit->spec == 0 || edit->spec == SIFT_KJ_MULTI_SPEC)
				i64_vec_push(&c->multi_xids, (int64) edit->xid);
			else if (edit->spec != c->spec_sig)
				c->map_exact = false;
		}
	}
	else if (edit->domain == SIFT_KJ_DOM_MAPPING)
	{
		if (!(edit->flags & SIFT_KJ_FL_COMPLETE))
		{
			if (edit->spec == 0 || edit->spec == c->spec64)
				c->map_exact = false;
		}
		else if ((c->spec64 != 0 && edit->spec == c->spec64) ||
				 (c->spec_sig != 0 && !v2_spec && edit->spec == c->spec_sig))
		{
			i64_vec_push(&c->cov_xids, (int64) edit->xid);
			if (edit->flags & SIFT_KJ_FL_BEFORE)
				i64_vec_push(&c->maps, edit->before_key);
			if ((edit->flags & SIFT_KJ_FL_AFTER) && (!(edit->flags & SIFT_KJ_FL_BEFORE) || edit->after_key != edit->before_key))
				i64_vec_push(&c->maps, edit->after_key);
		}
	}
}

static bool
all_xids_covered(const I64Vec *need, const I64Vec *have)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, all_xids_covered_visits, count));
	uint32		j = 0;

	for (uint32 i = 0; i < need->n; i++)
	{
		while (j < have->n && have->v[j] < need->v[i])
			j++;
		if (j == have->n || have->v[j] != need->v[i])
			return false;
	}
	return true;
}

SiftConnWhy
sift_f2_journal_dirty(Relation heap, Relation index, const SiftConnStamp *stamp,
					  Snapshot snap, uint64 attrs, uint32 spec_sig, uint64 spec64, SiftJournalDirty *out)
{
	DirtyCollect c = {.spec_sig = spec_sig, .spec64 = spec64, .map_exact = spec_sig != 0 || spec64 != 0};
	SiftConnWhy why;

	*out = (SiftJournalDirty) {0};
	if (sift_f2_journal_unaffected(heap, index, stamp, snap, attrs))
	{
		out->ok = true;
		out->unchanged = true;
		out->map_exact = true;
		return SIFT_CONN_OK;
	}
	why = sift_f2_journal_walk_edits(heap, index, stamp, snap, dirty_collect, &c);
	if (why != SIFT_CONN_OK)
	{
		if (c.keys.v)
			pfree(c.keys.v);
		if (c.maps.v)
			pfree(c.maps.v);
		if (c.multi_xids.v)
			pfree(c.multi_xids.v);
		if (c.cov_xids.v)
			pfree(c.cov_xids.v);
		return why;
	}
	i64_vec_unique(&c.keys);
	i64_vec_unique(&c.maps);
	if (c.map_exact)
	{
		if (c.multi_xids.n > 0)
		{
			i64_vec_unique(&c.multi_xids);
			i64_vec_unique(&c.cov_xids);
		}
		if (!all_xids_covered(&c.multi_xids, &c.cov_xids))
			c.map_exact = false;
	}
	if (c.multi_xids.v)
		pfree(c.multi_xids.v);
	if (c.cov_xids.v)
		pfree(c.cov_xids.v);
	out->ok = true;
	out->has_unkeyed_add = c.has_unkeyed_add;
	out->map_exact = c.map_exact;
	out->unchanged = !c.has_unkeyed_add && c.keys.n == 0 && c.maps.n == 0;
	out->keys = (SiftConnKeys) {.keys = c.keys.v,.n = c.keys.n,.cap = c.keys.cap};
	out->map_hashes = (SiftConnKeys) {.keys = c.maps.v,.n = c.maps.n,.cap = c.maps.cap};
	return SIFT_CONN_OK;
}
