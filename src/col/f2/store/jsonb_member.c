/*
 * col/f2/store/jsonb_member.c - the paths below a jsonb document of an index or a table of format major 2 (SiftJsonbOps.member_leaf, path_declared): `doc -> 'a' ->> 'k'` reads the leaf the paths
 * option declares at `doc.a.k`, one value a row as a top-level key has, or the member `k` of a map `doc.a.*`: one of the elements of its group, which the scan finds by its key in each row.
 */
#include "postgres.h"

#include <math.h>

#include "access/xlog.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "nodes/value.h"
#include "port/atomics.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "core/shm/dsmreg.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/cache.h"
#include "col/f2/f2.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/slab.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/store/jsonb_path.h"
#include "col/f2/store/store.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#include "core/ring.h"
#include "table/f2/col_delta/col_delta.h"

#define JPATH_MASK_WORDS	8
#define JPATH_MAX_LEAF		(JPATH_MASK_WORDS * 64)
#define JPATH_CACHE_SLOTS	64

typedef struct JpathKey
{
	RelFileLocator locator;
	uint64		manifest_version;
	uint64		total_rows;
	uint64		total_bytes;
	uint64		first_part_gen;
	uint64		limit_bits;
	uint64		l0_hash;
	uint64		mask[JPATH_MASK_WORDS];
	BlockNumber first_header_blk;
	TransactionId snap_xmin;
	TransactionId snap_xmax;
	CommandId	snap_curcid;
	uint32		schema_hash;
	uint32		npartitions;
	uint32		total_parts;
	bool		is_table;
	bool		has_limit;
	bool		has_l0;
	uint16		strict_leaf1;
} JpathKey;

typedef struct JpathLocalEntry
{
	bool		valid;
	bool		covered;
	JpathKey	key;
} JpathLocalEntry;

typedef struct JpathShmSlot
{
	pg_atomic_uint32 seq;		/* 0: empty, odd: write in progress, even >= 2: stable */
	bool		covered;
	JpathKey	key;
} JpathShmSlot;

typedef struct JpathShm
{
	pg_atomic_uint32 next_victim;
	JpathShmSlot slots[JPATH_CACHE_SLOTS];
} JpathShm;

static JpathLocalEntry jpath_local[JPATH_CACHE_SLOTS];
static SiftRing jpath_local_victim;
static JpathShm *jpath_shm;
static bool jpath_shm_failed;

static void
jpath_shm_init(SIFT_DSM_INIT_ARGS)
{
	JpathShm   *s = (JpathShm *) ptr;

	memset(s, 0, sizeof(*s));
	pg_atomic_init_u32(&s->next_victim, 0);
	for (int i = 0; i < JPATH_CACHE_SLOTS; i++)
		pg_atomic_init_u32(&s->slots[i].seq, 0);
}

static JpathShm *
jpath_shm_get(Relation rel)
{
	if (RecoveryInProgress() || RelationUsesLocalBuffers(rel))
		return NULL;
	if (jpath_shm != NULL)
		return jpath_shm;
	if (jpath_shm_failed)
		return NULL;
	jpath_shm = sift_dsm_attach("pg_sift_f2_jpath_1", sizeof(JpathShm), jpath_shm_init,
								&jpath_shm_failed, "the Format 2.0 JSONB path summaries",
								"sift.shared_cache_kb", false);
	return jpath_shm;
}

static bool
plan_unhydrated_tail_hash(Relation rel, const SiftPlanSnapshot *plan, uint64 *out_hash, bool *has_l0)
{
	uint64		h = 0;

	for (int p = 0; p < plan->npartitions; p++)
	{
		const SiftPartitionEntry *e = &plan->partitions[p];
		BlockNumber tail_blk = sift_partentry_disk_tail_blk(e);
		uint64		cd;

		if (BlockNumberIsValid(tail_blk) && RecoveryInProgress())
			return false;
		cd = !RecoveryInProgress() ? sift_part_cd_appends(&rel->rd_locator, (uint32) e->part_id) : 0;
		if (BlockNumberIsValid(tail_blk) || cd != 0)
		{
			*has_l0 = true;
			h = h * UINT64_C(1099511628211) ^ e->part_id;
			h = h * UINT64_C(1099511628211) ^ (uint64) tail_blk;
			h = h * UINT64_C(1099511628211) ^ sift_part_appends(&rel->rd_locator, (uint32) e->part_id);
			h = h * UINT64_C(1099511628211) ^ cd;
		}
	}
	*out_hash = h;
	return true;
}

static bool
jpath_make_key(Relation rel, bool is_table, const SiftF2Store *store, const SiftPlanSnapshot *plan,
			   const Bitmapset *paths, const double *limit, int strict_leaf, JpathKey *out)
{
	uint64		l0_hash = 0;
	bool		has_l0 = false;

	if (plan->slabs_in_memory)
		return false;
	memset(out, 0, sizeof(*out));
	for (int leaf = bms_next_member(paths, -1); leaf >= 0; leaf = bms_next_member(paths, leaf))
	{
		if (leaf >= JPATH_MAX_LEAF)
			return false;
		out->mask[leaf >> 6] |= UINT64_C(1) << (leaf & 63);
	}
	if (plan->tails != NULL)
		for (int p = 0; p < plan->npartitions; p++)
		{
			if (plan->tails[p].has_col_delta)
			{
				const SiftPartTailView *tv = &plan->tails[p];

				has_l0 = true;
				l0_hash = l0_hash * UINT64_C(1099511628211) ^ plan->partitions[p].part_id;
				l0_hash = l0_hash * UINT64_C(1099511628211) ^ tv->tail_gen;
				l0_hash = l0_hash * UINT64_C(1099511628211) ^ tv->tail_seq;
				l0_hash = l0_hash * UINT64_C(1099511628211) ^ (uint64) tv->col_delta.delta_head_blkno;
				l0_hash = l0_hash * UINT64_C(1099511628211) ^ (uint64) tv->col_delta.npages;
				l0_hash = l0_hash * UINT64_C(1099511628211) ^ tv->col_delta.max_xid.value;
			}
			if (BlockNumberIsValid(plan->tails[p].l0_head))
			{
				has_l0 = true;
				l0_hash = l0_hash * UINT64_C(1099511628211) ^ plan->partitions[p].part_id;
				l0_hash = l0_hash * UINT64_C(1099511628211) ^ (uint64) plan->tails[p].l0_head;
			}
		}
	else if (!plan_unhydrated_tail_hash(rel, plan, &l0_hash, &has_l0))
		return false;
	if (has_l0)
	{
		Snapshot	snap = GetActiveSnapshot();

		if (snap == NULL || snap->xcnt > 0 || snap->subxcnt > 0 || snap->snapshot_type != SNAPSHOT_MVCC)
			return false;
		out->has_l0 = true;
		out->l0_hash = l0_hash;
		out->snap_xmin = snap->xmin;
		out->snap_xmax = snap->xmax;
		out->snap_curcid = snap->curcid;
	}
	out->locator = rel->rd_locator;
	out->manifest_version = plan->manifest_version;
	out->total_rows = plan->total_rows;
	out->total_bytes = plan->total_bytes;
	out->schema_hash = store != NULL ? store->schema->hash : sift_col_rel(rel)->schema->hash;
	out->npartitions = (uint32) plan->npartitions;
	out->is_table = is_table;
	out->has_limit = limit != NULL;
	out->strict_leaf1 = strict_leaf + 1;
	if (limit != NULL)
		memcpy(&out->limit_bits, limit, sizeof(double));
	return true;
}

static bool
jpath_key_eq(const JpathKey *a, const JpathKey *b)
{
	return memcmp(a, b, sizeof(*a)) == 0;
}

static bool
jpath_local_lookup(const JpathKey *key, bool *covered)
{
	for (int i = 0; i < JPATH_CACHE_SLOTS; i++)
		if (jpath_local[i].valid && jpath_key_eq(&jpath_local[i].key, key))
		{
			*covered = jpath_local[i].covered;
			return true;
		}
	return false;
}

static void
jpath_local_store(const JpathKey *key, bool covered)
{
	int			slot = -1;

	for (int i = 0; i < JPATH_CACHE_SLOTS; i++)
		if (jpath_local[i].valid && jpath_key_eq(&jpath_local[i].key, key))
		{
			jpath_local[i].covered = covered;
			return;
		}
		else if (!jpath_local[i].valid && slot < 0)
			slot = i;
	if (slot < 0)
		slot = (int) SIFT_RING_SLOT(jpath_local_victim, JPATH_CACHE_SLOTS);
	jpath_local[slot].key = *key;
	jpath_local[slot].covered = covered;
	jpath_local[slot].valid = true;
}

static bool
jpath_shm_lookup(Relation rel, const JpathKey *key, bool *covered)
{
	JpathShm   *shm = jpath_shm_get(rel);

	if (shm == NULL)
		return false;
	for (int i = 0; i < JPATH_CACHE_SLOTS; i++)
	{
		JpathShmSlot *sl = &shm->slots[i];
		uint32		s1 = pg_atomic_read_u32(&sl->seq);
		JpathKey	k;
		bool		c;

		if (s1 == 0 || (s1 & 1) != 0)
			continue;
		pg_read_barrier();
		k = sl->key;
		c = sl->covered;
		pg_read_barrier();
		if (pg_atomic_read_u32(&sl->seq) == s1 && jpath_key_eq(&k, key))
		{
			*covered = c;
			return true;
		}
	}
	return false;
}

static void
jpath_shm_store(Relation rel, const JpathKey *key, bool covered)
{
	JpathShm   *shm = jpath_shm_get(rel);
	int			target = -1;
	uint32		s;
	JpathShmSlot *sl;

	if (shm == NULL)
		return;
	for (int i = 0; i < JPATH_CACHE_SLOTS; i++)
	{
		uint32		s1 = pg_atomic_read_u32(&shm->slots[i].seq);

		if (s1 == 0 && target < 0)
			target = i;
		else if (s1 != 0 && (s1 & 1) == 0)
		{
			JpathKey	k;

			pg_read_barrier();
			k = shm->slots[i].key;
			pg_read_barrier();
			if (pg_atomic_read_u32(&shm->slots[i].seq) == s1 && jpath_key_eq(&k, key))
			{
				target = i;
				break;
			}
		}
	}
	if (target < 0)
		target = (int) (pg_atomic_fetch_add_u32(&shm->next_victim, 1) % JPATH_CACHE_SLOTS);
	sl = &shm->slots[target];
	s = pg_atomic_read_u32(&sl->seq);
	if ((s & 1) != 0 || !pg_atomic_compare_exchange_u32(&sl->seq, &s, s + 1))
		return;
	pg_write_barrier();
	sl->key = *key;
	sl->covered = covered;
	pg_write_barrier();
	pg_atomic_write_u32(&sl->seq, (s + 2 == 0) ? 2 : s + 2);
}

/* the path text the shredder gives a leaf of the keys of path below the attribute named name: name.k1.k2 */
static char *
path_text(const char *name, const List *path)
{
	StringInfoData b;

	initStringInfo(&b);
	appendStringInfoString(&b, name);
	foreach_node(String, k, path)
	{
		if (strpbrk(strVal(k), ".[]*#") != NULL)
			return NULL;
		appendStringInfo(&b, ".%s", strVal(k));
	}
	return b.data;
}

/* the leaf of attribute att whose path text is path followed by suffix, a top-level leaf of one value a row when scalar; -1: none */
static int
leaf_at(const SiftF2Store *st, int att, const List *path, const char *suffix, bool scalar)
{
	const SiftColSchema *sch = st->schema;
	const int	first = att >= 1 && att <= st->natts ? st->att_first[att] : -1;
	char	   *text = first >= 0 && sch->cols[first].name != NULL ? path_text(sch->cols[first].name, path) : NULL;
	const size_t len = text != NULL ? strlen(text) : 0;

	for (int c = first; text != NULL && c < sch->ncols && sch->cols[c].attno == att; c++)
	{
		const SiftColDef *d = &sch->cols[c];

		if (strncmp(d->path, text, len) == 0 && strcmp(d->path + len, suffix) == 0 && d->lane == 0 &&
			(!scalar || (d->kind == SIFT_COLK_SCALAR && d->parent < 0)))
			return c;
	}
	return -1;
}

static bool
float_leaf(const SiftColDef *d)
{
	return d->store == SIFT_COLS_F4 || d->store == SIFT_COLS_F8;
}

/* a leaf of the numbers or the booleans of a path: floats, integers or bool */
static bool
value_leaf(const SiftColDef *d)
{
	return float_leaf(d) || (d->store == SIFT_COLS_INT && ((d->type >= SIFT_COLT_INT2 && d->type <= SIFT_COLT_INT8) || d->type == SIFT_COLT_BOOL));
}

/* the leaf of the values of the map whose member the path names (`doc.a.*` for doc -> 'a' -> 'k'), when they are floats or text and the keys are text; -1: none */
static int
map_value_leaf(const SiftF2Store *st, int att, const List *path)
{
	const int	group = leaf_at(st, att, list_copy_head(path, list_length(path) - 1), ".*", false);
	int			key = -1,
				value = -1;

	for (int c = group + 1; group >= 0 && c < st->schema->ncols; c++)
		if (st->schema->cols[c].parent == group && strstr(st->schema->cols[c].path, "#key") != NULL)
			key = c;
		else if (st->schema->cols[c].parent == group)
			value = c;
	return key >= 0 && value >= 0 && st->schema->cols[key].store == SIFT_COLS_STR &&
		(value_leaf(&st->schema->cols[value]) || st->schema->cols[value].store == SIFT_COLS_STR) ? value : -1;
}

int
sift_f2_jsonb_path_leaf(Oid relid, int att, const List *path)
{
	return leaf_at(sift_f2_store_from_oid(relid), att, path, "", true);
}

int
sift_f2_jsonb_member_leaf(Oid relid, int att, const List *path)
{
	const SiftF2Store *st = sift_f2_store_from_oid(relid);
	const int	leaf = leaf_at(st, att, path, "", true);

	if (leaf >= 0)
		return value_leaf(&st->schema->cols[leaf]) ? leaf : -1;
	return map_value_leaf(st, att, path);
}

/* the paths option declares the leaf at the path, its array, or the map whose member the path is */
bool
sift_f2_jsonb_path_declared(Oid relid, bool is_table, int att, const List *path)
{
	const SiftF2Store *st;

	if (is_table)
		return true;
	st = sift_f2_store_from_oid(relid);
	return leaf_at(st, att, path, "", false) >= 0 || leaf_at(st, att, path, "[]", false) >= 0 ||
		(path != NIL && leaf_at(st, att, list_copy_head(path, list_length(path) - 1), ".*", false) >= 0);
}

bool
sift_f2_path_granule_exact(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const SiftVariantExcSummary *exc)
{
	const SiftGranuleDesc *gd = &dir[exc->granule];
	bool	   *want = palloc0(part->hdr.ncols * sizeof(bool));
	char	   *rec = MemoryContextAllocHuge(CurrentMemoryContext, gd->data_len);	/* check-memory: allow bounded to one granule record */
	SiftGranuleView v;
	SiftExcReader reader;
	bool exact = true;

	want[exc->col] = true;
	sift_part_read_granule_into(rel, part, exc->granule, want, gd, rec);
	v = sift_granule_open_part(rel, part, rec, gd->data_len, gd);
	sift_exc_reader_open(&v, exc->col, &reader);
	for (uint32 i = 0; exact && i < reader.n_entries; i++)
		exact = sift_f2_path_tag_exact(reader.entries[i].reserved);
	sift_exc_reader_close(&reader);
	pfree(rec);
	pfree(want);
	return exact;
}

static bool
part_paths_exact(Relation rel, const SiftF2Store *store, const SiftPartDesc *d, uint32 part_id, const Bitmapset *paths, int strict_leaf)
{
	SiftPart   *part = sift_part_open_desc(rel, d, part_id);
	uint64		len;
	const SiftVariantExcSummary *exc = sift_part_read_section(rel, part, SEC_VARIANT_EXC, &len);
	const SiftGranuleDesc *dir = exc == NULL ? NULL : sift_part_granule_dir(rel, part);
	const int16 *phys = store == NULL ? NULL : sift_f2_store_part_phys(store,
		store->host->build_col_map(store, rel, part, CurrentMemoryContext), CurrentMemoryContext);

	for (int leaf = bms_next_member(paths, -1); leaf >= 0; leaf = bms_next_member(paths, leaf))
	{
		const int col = phys == NULL ? leaf : phys[leaf];

		if (col < 0 || col >= part->hdr.ncols)
			return false;
		for (uint64 i = 0; exc != NULL && i < len / sizeof(*exc); i++)
			if (exc[i].col == col && (leaf == strict_leaf || !sift_f2_path_granule_exact(rel, part, dir, &exc[i])))
				return false;
	}
	return true;
}

static bool
float8_zones_bounded(Relation rel, const SiftF2Store *store, SiftF2PartPin *pin, const Bitmapset *paths, double limit)
{
	const int16 *phys = sift_f2_store_part_phys(store, pin->col_map, CurrentMemoryContext);
	int			nexc;
	const SiftVariantExcSummary *exc = sift_f2_pin_exc(rel, pin, &nexc);
	bool		bounded = true;

	for (int leaf = bms_next_member(paths, -1); bounded && leaf >= 0; leaf = bms_next_member(paths, leaf))
	{
		const int	col = phys == NULL ? leaf : phys[leaf];
		const bool	scalar = store->schema->cols[leaf].parent < 0;
		const SiftZone *zones = col >= 0 ? sift_f2_pin_zones(rel, pin, col) : NULL;

		bounded = zones != NULL;
		for (int i = 0; bounded && i < nexc; i++)
			bounded = exc[i].col != col;
		for (uint32 g = 0; bounded && g < pin->part->hdr.ngranules; g++)
		{
			const SiftZone *z = &zones[g];

			bounded = !(z->flags & SIFT_ZONE_HAS_NAN) &&
				((z->flags & SIFT_ZONE_FLOAT) ? z->fmin >= -limit && z->fmax <= limit : !scalar || z->nnull == pin->gdir[g].nrows);
		}
	}
	return bounded;
}

static bool
part_float8_paths_bounded(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id,
						  const Bitmapset *paths, double limit)
{
	SiftF2PartPin *pin = sift_f2_pin_open(rel, store, d, part_id);
	bool		bounded;

	PG_TRY();
	{
		bounded = float8_zones_bounded(rel, store, pin, paths, limit);
	}
	PG_FINALLY();
	{
		sift_f2_pin_release(pin);
	}
	PG_END_TRY();
	return bounded;
}

static uint64
paths_att_bloom(const SiftColSchema *schema, bool is_table, const Bitmapset *paths)
{
	uint64		bloom = 0;

	for (int leaf = bms_next_member(paths, -1); leaf >= 0; leaf = bms_next_member(paths, leaf))
	{
		bloom |= sift_cd_att_bit((AttrNumber) (leaf + 1));
		if (!is_table && leaf < schema->ncols)
		{
			if (schema->cols[leaf].parent >= 0)
				bloom |= sift_cd_att_bit((AttrNumber) (schema->cols[leaf].parent + 1));
		}
	}
	return bloom;
}

static bool
part_col_delta_misses(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv,
					  const SiftPartDesc *d, uint64 manifest_ver, uint64 att_bloom)
{
	SiftTblVis	vis = {.snap = SnapshotAny};
	uint64		dirty;

	if (!BlockNumberIsValid(d->col_delta_blk) && !tv->has_col_delta)
		return true;
	dirty = sift_col_delta_part_att_bloom(rel, e, tv, d, &vis, manifest_ver, att_bloom);
	return (dirty & att_bloom) == 0;
}

static bool
col_tags_exact(const SiftRowBuf *rb, int leaf, int strict_leaf)
{
	uint32 n;

	if (rb->tag == NULL || rb->tag[leaf] == NULL)
		return true;
	n = sift_rowbuf_is_child(rb, leaf) ?
		rb->estart[rb->parent[leaf]][rb->n] : (uint32) rb->n;
	for (uint32 r = 0; r < n; r++)
	{
		uint8 tag = rb->tag[leaf][r];

		if (!(leaf == strict_leaf ? tag == 0 : sift_f2_path_tag_exact(tag)))
			return false;
	}
	return true;
}

static bool
col_float8_bounded(const SiftRowBuf *rb, int leaf, double limit)
{
	uint32		n;

	if (rb->kinds[leaf] != SIFT_CELL_F8)
		return false;
	n = sift_rowbuf_is_child(rb, leaf) ?
		rb->estart[rb->parent[leaf]][rb->n] : (uint32) rb->n;
	if (n == 0)
		return true;
	if (rb->f[leaf] == NULL)
		return false;
	for (uint32 r = 0; r < n; r++)
	{
		if (rb->tag != NULL && rb->tag[leaf] != NULL && rb->tag[leaf][r] != 0)
			return false;
		if (rb->isnull[leaf] != NULL && rb->isnull[leaf][r])
			continue;
		{
			double		v = rb->f[leaf][r];

			if (isnan(v) || !(v >= -limit && v <= limit))
				return false;
		}
	}
	return true;
}

static bool
l0_paths_covered(Relation rel, const SiftF2Store *store, const SiftPartitionEntry *e,
				 BlockNumber l0_head, const Bitmapset *paths, const double *limit, int strict_leaf)
{
	const SiftPartSpec *spec = &store->spec;
	int			ncols = spec->ncols;
	bool	   *want;
	SiftRowBuf *rb;
	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1);
	Size		rb_bytes;
	bool		ok = true;

	want = palloc0(ncols * sizeof(bool));
	for (int leaf = bms_next_member(paths, -1); leaf >= 0; leaf = bms_next_member(paths, leaf))
	{
		if (leaf < 0 || leaf >= ncols)
		{
			pfree(want);
			return false;
		}
		want[leaf] = true;
		if (spec->parent != NULL && spec->parent[leaf] >= 0)
			want[spec->parent[leaf]] = true;
	}
	rb = sift_rowbuf_new(spec);
	sift_l0_slab_read_cols(rel, e->part_id, l0_head, rb, spec, GetActiveSnapshot(), want);
	rb_bytes = rb->mem_bytes;
	if (rb_bytes > budget)
		ok = false;
	for (int leaf = bms_next_member(paths, -1); ok && leaf >= 0; leaf = bms_next_member(paths, leaf))
		ok = limit == NULL ? col_tags_exact(rb, leaf, strict_leaf) : col_float8_bounded(rb, leaf, *limit);
	sift_rowbuf_free(rb);
	sift_mem_release_os(rb_bytes);
	pfree(want);
	return ok;
}

static bool
sealed_paths(Relation rel, bool is_table, const Bitmapset *paths, const double *limit, int strict_leaf)
{
	SiftF2Store *store;
	const SiftPlanSnapshot *plan;
	const SiftColSchema *schema;
	uint64		att_bloom = 0;
	JpathKey	key;
	bool		cacheable;
	bool		had_tails;
	bool		covered;
	MemoryContext cx;

	bool		flushed = false;

	if (!RecoveryInProgress() && sift_stage_has_pending(rel))
	{
		sift_stage_flush(rel);
		flushed = true;
	}
	if (sift_stage_has_pending(rel))
		return false;
	store = is_table || limit != NULL ? sift_f2_store_open(rel) : NULL;
	plan = flushed ? sift_plan_cache_get(rel, CurrentMemoryContext) : sift_plan_cache_get_plan(rel);
	had_tails = plan->tails != NULL;
	cacheable = jpath_make_key(rel, is_table, store, plan, paths, limit, strict_leaf, &key);
	if (cacheable)
	{
		if (jpath_local_lookup(&key, &covered))
			return covered;
		if (!key.has_l0 && jpath_shm_lookup(rel, &key, &covered))
		{
			jpath_local_store(&key, covered);
			return covered;
		}
	}
	sift_plan_ensure_hydrated(rel, &plan, CurrentMemoryContext);
	schema = store != NULL ? store->schema : sift_col_rel(rel)->schema;
	att_bloom = paths_att_bloom(schema, is_table, paths);
	cx = AllocSetContextCreate(CurrentMemoryContext, "sift sealed paths", ALLOCSET_SMALL_SIZES);
	covered = true;
	for (int p = 0; covered && p < plan->npartitions; p++)
	{
		const SiftPartitionEntry *e = &plan->partitions[p];

		CHECK_FOR_INTERRUPTS();
		if (BlockNumberIsValid(plan->tails[p].l0_head))
		{
			MemoryContext old = MemoryContextSwitchTo(cx);

			if (store == NULL)
				store = sift_f2_store_open(rel);
			covered = l0_paths_covered(rel, store, e, plan->tails[p].l0_head, paths, limit, strict_leaf);
			MemoryContextSwitchTo(old);
			MemoryContextReset(cx);
		}
		for (int j = 0; covered && j < plan->partlists[p].nparts; j++)
		{
			const SiftPartDesc *d = &plan->partlists[p].parts[j];
			MemoryContext old = MemoryContextSwitchTo(cx);

			covered = part_col_delta_misses(rel, e, &plan->tails[p], d, plan->manifest_version, att_bloom) &&
				(limit == NULL ?
					part_paths_exact(rel, is_table ? store : NULL, d, (uint32) e->part_id, paths, strict_leaf) :
					part_float8_paths_bounded(rel, store, d, (uint32) e->part_id, paths, *limit));
			MemoryContextSwitchTo(old);
			MemoryContextReset(cx);
		}
	}
	MemoryContextDelete(cx);
	if (cacheable && plan->manifest_version == key.manifest_version &&
		plan->total_rows == key.total_rows && plan->total_bytes == key.total_bytes)
	{
		bool		store_ok = true;

		if (!had_tails)
		{
			uint64		now_hash = 0;
			bool		now_l0 = false;

			store_ok = plan_unhydrated_tail_hash(rel, plan, &now_hash, &now_l0) &&
				now_l0 == key.has_l0 && now_hash == key.l0_hash;
		}
		if (store_ok)
		{
			jpath_local_store(&key, covered);
			if (!key.has_l0)
				jpath_shm_store(rel, &key, covered);
		}
	}
	return covered;
}

bool
sift_f2_jsonb_paths_plan_cheap(Relation rel, bool is_table)
{
	const SiftPlanSnapshot *plan;

	if (sift_stage_has_pending(rel))
		return false;
	plan = sift_plan_cache_get_plan(rel);
	if (plan->tails != NULL)
	{
		for (int p = 0; p < plan->npartitions; p++)
			if (BlockNumberIsValid(plan->tails[p].l0_head))
				return false;
		return true;
	}
	for (int p = 0; p < plan->npartitions; p++)
		if (BlockNumberIsValid(sift_partentry_disk_tail_blk(&plan->partitions[p])))
			return false;
	return true;
}

bool
sift_f2_jsonb_paths_exact(Relation rel, bool is_table, const Bitmapset *paths)
{
	return sealed_paths(rel, is_table, paths, NULL, -1);
}

bool
sift_f2_jsonb_recordset_exact(Relation rel, bool is_table, int group_leaf, const Bitmapset *paths)
{
	return sealed_paths(rel, is_table, paths, NULL, group_leaf);
}

bool
sift_f2_jsonb_float8_paths_bounded(Relation rel, bool is_table, const Bitmapset *paths, double limit)
{
	return sealed_paths(rel, is_table, paths, &limit, -1);
}
