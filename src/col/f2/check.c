/*
 * col/f2/check.c - the key invariants of the parts of an index of format major 2: the sort cells of the rows of a part do not descend (rows that tie on them may be in any order of
 * their addresses: sift_rowbuf_cluster), the key range of a part in the manifest is exactly that of its rows (the least and the greatest), every granule's rows lie inside it
 * and the part lies inside its partition. Every chunk of a granule is decoded against SEC_ZONES and SEC_VARIANT_EXC (col/f2/check_int.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/table.h"
#include "access/tableam.h"
#include "common/int.h"
#include "catalog/index.h"
#include "catalog/pg_class.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "lib/qunique.h"
#include "miscadmin.h"
#include "pgstat.h"
#include "utils/snapmgr.h"

#include "col/f2/check_aux.h"
#include "col/f2/check_int.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/del/delvec.h"
#include "col/f2/f2.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/marks.h"
#include "col/f2/part/wide.h"
#include "col/f2/point_dir.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/sink/sink.h"
#include "col/f2/store/store.h"
#include "col/f2/tid/hash.h"
#include "col/granule/part/int.h"
#include "core/derived.h"
#include "core/errctx.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "col/shred/dyn.h"
#include "col/skip/skip.h"
#include "core/page_io.h"
#include "core/parbuild.h"
#include "table/f2/row/pack.h"

static void
cells_of_row(const SiftPartSpec *spec, int nint, int64 *const *ints, bool *const *nulls, int r, SiftCell *cells)
{
	for (int k = 0; k < nint; k++)
		cells[spec->sort_cols[k]] = (SiftCell) {.isnull = nulls[k][r],.i = ints[k][r]};
}

/* The quantile sketches of a part: the section is well formed and no sketch holds more values than the part has rows */
static void
check_sketches(Relation rel, const SiftPartSpec *spec, const SiftPart *part, const SiftPartDesc *d)
{
	SiftF2KllSec sec;

	if (!sift_f2_kll_load(rel, part, &sec))
		return;
	for (int i = 0; spec->kll != NULL && i < spec->kll->n; i++)
	{
		const uint8 *blob;
		uint32		len;
		uint64		n;

		if (sift_kll_sec_find(sec.data, sec.len, spec->kll->col[i], SIFT_KLL_WHOLE_PART, &blob, &len, &n) && n > d->nrows)
			SIFT_CORRUPT(rel, "Part %llu: the quantile sketch of leaf %u holds %llu values and the part has %llu rows.", (unsigned long long) d->part_gen, (unsigned) spec->kll->col[i],
						 (unsigned long long) n, (unsigned long long) d->nrows);
	}
}

/* The spec of the part: the sort order its SEC_SCHEMA records, which is the one its rows keep whatever order the index asks for now (a key_order set or a primary key added after the rows were written) */
/* The columns of a sift_table part as its identities give them, whatever columns the table has dropped or added since it was written */
static void
own_columns(SiftPartSpec *own, const SiftAuxSchema *s)
{
	SiftCellKind *kinds = palloc(Max(s->ncols, 1) * sizeof(SiftCellKind));
	uint8	   *hints = palloc(Max(s->ncols, 1));

	for (int c = 0; c < s->ncols; c++)
	{
		kinds[c] = (SiftCellKind) s->ids[c].phys_kind;
		hints[c] = s->ids[c].phys_hint;
	}
	own->ncols = s->ncols;
	own->kinds = kinds;
	own->hints = hints;
}

/* The spec of the part: the order its schema says it is sorted in, by columns of the part and of the spec they are read with */
static SiftPartSpec
part_spec(Relation rel, const SiftPartSpec *spec, const SiftPart *part, uint16 *sort_cols)
{
	const SiftAuxPart ap = {.ncols = part->hdr.ncols};
	SiftPartSpec own = *spec;
	uint64		len;
	char	   *schema = sift_part_read_section(rel, part, SEC_SCHEMA, &len);
	SiftAuxSchema s;
	const char *err;

	if (schema == NULL)
		SIFT_CORRUPT(rel, "Part %llu: it has no schema.", (unsigned long long) part->hdr.part_gen);
	if ((err = sift_aux_schema(&ap, (const uint8 *) schema, len, &s)) != NULL)
		SIFT_CORRUPT(rel, "Part %llu: %s.", (unsigned long long) part->hdr.part_gen, err);
	if (s.ids != NULL)
		own_columns(&own, &s);
	if (own.ncols != part->hdr.ncols)
		SIFT_CORRUPT(rel, "Part %llu: it has %u columns, and is read with %d.", (unsigned long long) part->hdr.part_gen, (unsigned) part->hdr.ncols, own.ncols);
	for (int k = 0; k < s.nsort; k++)
		if (s.sort_cols[k] >= own.ncols)
			SIFT_CORRUPT(rel, "Part %llu: it sorts by column %u, and the index has %d.", (unsigned long long) part->hdr.part_gen, (unsigned) s.sort_cols[k], own.ncols);
	own.nsort = s.nsort;
	memcpy(sort_cols, s.sort_cols, s.nsort * sizeof(uint16));
	memcpy(own.sort_flags, s.sort_flags, s.nsort);
	own.sort_cols = sort_cols;
	pfree(schema);
	return own;
}

/* The dynamic JSONB subcolumns: the section decodes and covers exactly the rows and granules of the part */
static void
check_dyn_jsonb(Relation rel, const SiftPart *part)
{
	uint64		len;
	char	   *buf = sift_part_read_section(rel, part, SEC_DYN_JSONB, &len);
	SiftDynPart *dp = sift_dyn_deserialize(buf, len);
	SiftDynStats st;

	pfree(buf);
	if (dp == NULL)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Its dynamic JSONB section of %llu bytes does not decode.", (unsigned long long) len);
	st = sift_dyn_part_stats(dp);
	sift_dyn_part_free(dp);
	if (st.nrows != part->hdr.nrows || st.ngranules != part->hdr.ngranules)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Its dynamic JSONB section holds %u rows in %u granules and the part %llu in %u.", st.nrows, st.ngranules,
						 (unsigned long long) part->hdr.nrows, (unsigned) part->hdr.ngranules);
}


/*
 * The auxiliary sections a reader trusts once their checksum matches, checked whole (col/f2/check_aux.h) and the row versions its granules need, then the skipping indexes, the delete vector and
 * the address sections. The key marks are of the sort order of the part (spec), which its writer kept them in.
 */
static void
check_sections(Relation rel, const SiftPartSpec *spec, const SiftPartDesc *d, const SiftPart *part, uint32 part_id, const uint16 *granule_rows)
{
	SiftKeySpec km;
	const SiftAuxPart ap = {.ngranules = part->hdr.ngranules,.ncols = part->hdr.ncols,.km_spec = sift_f2_part_key_spec(spec, &km) ? &km : NULL,
		.dir = part->hdr.ngranules > 0 ? sift_part_granule_dir(rel, part) : NULL,.dict_n = sift_part_dict_strings(rel, part),
		.compact_vers = (part->hdr.fmt21_flags & SIFT_PART_F24_COMPACT_VERS) != 0};
	const char *err;

	sift_part_dicts_verify(rel, part);
	for (int i = 0; i < part->hdr.nsec; i++)
	{
		uint16		tag = part->secdir[i].tag;
		uint64		len;
		void	   *sec;

		if (!sift_aux_checked(tag))
			continue;
		sec = sift_part_read_section(rel, part, tag, &len);
		if ((err = sift_aux_check(&ap, tag, sec, len)) != NULL)
			SIFT_CORRUPT(rel, "Part %llu: section 0x%04x: %s.", (unsigned long long) d->part_gen, tag, err);
		pfree(sec);
	}
	if (sift_part_section(part, SEC_VERS) == NULL && (err = sift_aux_check_absent(&ap, SEC_VERS)) != NULL)
		SIFT_CORRUPT(rel, "Part %llu: %s.", (unsigned long long) d->part_gen, err);
	if (sift_part_section(part, SEC_SKIP_INDEX) != NULL)
		sift_skip_check(rel, part);
	if (d->dv_blk != InvalidBlockNumber)
		(void) sift_dv_read(rel, d, part_id, granule_rows);
	if (sift_part_section(part, SEC_TID_HASH) != NULL)
		sift_tid_hash_check(rel, part, part->hdr.nrows);
	if (sift_part_section(part, SEC_ROW_PACK) != NULL)
		sift_row_pack_check(rel, part, part->hdr.nrows);
	if (sift_part_section(part, SEC_DYN_JSONB) != NULL)
		check_dyn_jsonb(rel, part);
	sift_wide_check(rel, part);
}

/* A section of the part read whole when it is size bytes (a section of another size is the damage check_sections names), else NULL */
static void *
section_of_size(Relation rel, const SiftPart *part, uint16 tag, uint64 size)
{
	const SiftSecDirEntry *e = sift_part_section(part, tag);
	uint64		len;

	return e != NULL && e->len == size ? sift_part_read_section(rel, part, tag, &len) : NULL;
}

/* What the chunks of the granules of the part are checked against: its kinds, SEC_ZONES, SEC_TID_OFFSETS, SEC_KEY_MARKS, SEC_VARIANT_EXC and the reader of the wide values of a sift_table */
static SiftChunkCheck
chunk_check(Relation rel, const SiftPartSpec *spec, const SiftPart *part, MemoryContext col_cx)
{
	SiftChunkCheck cc = {.rel = rel,.part_gen = part->hdr.part_gen,.kinds = spec->kinds,.ngranules = part->hdr.ngranules,.col_cx = col_cx,
	.read_wide = sift_am_oid_is_derived(rel->rd_rel->relam) ? NULL : sift_f2_store_open(rel)->host->read_wide_blob};
	const SiftSecDirEntry *ex = sift_part_section(part, SEC_VARIANT_EXC);

	/* check-memory: allow per-(column, granule) zones of one part, as its writer holds them */
	cc.zones = section_of_size(rel, part, SEC_ZONES, (uint64) part->hdr.ncols * part->hdr.ngranules * sizeof(SiftZone));
	cc.tid_ends = section_of_size(rel, part, SEC_TID_OFFSETS, (uint64) part->hdr.ngranules * sizeof(uint32));
	cc.sort_cols = spec->sort_cols;
	if (sift_part_section(part, SEC_KEY_MARKS) != NULL && sift_f2_part_key_spec(spec, &cc.km_spec))
	{
		uint64		len;
		void	   *blob = sift_part_read_section(rel, part, SEC_KEY_MARKS, &len);

		cc.has_marks = sift_key_marks_open(blob, len, &cc.km_spec, part->hdr.ngranules, &cc.marks) == NULL;
	}
	if (ex != NULL && ex->len % sizeof(SiftVariantExcSummary) == 0)
	{
		cc.exc = section_of_size(rel, part, SEC_VARIANT_EXC, ex->len);
		cc.nexc = (uint32) (ex->len / sizeof(SiftVariantExcSummary));
	}
	return cc;
}

void
sift_f2_check_part(Relation rel, const SiftPartSpec *current, const SiftPartitionEntry *e, const SiftPartDesc *d, uint64 *granules, uint64 *rows)
{
	SiftPart   *part = sift_part_open_desc(rel, d, (uint32) e->part_id);
	uint16		sort_cols[SIFT_KEY_ORDER_MAX];
	SiftPartSpec own;

	part->read_uncached = true;
	own = part_spec(rel, current, part, sort_cols);
	const SiftPartSpec *spec = &own;
	SiftCell   *cells = palloc0(Max(spec->ncols, 1) * sizeof(SiftCell));
	MemoryContext granule_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 check granule");
	SiftChunkCheck cc = chunk_check(rel, spec, part, sift_mem_allocset_create(CurrentMemoryContext, "sift f2 check column"));
	int			nint = sift_spec_int_keys(spec);
	uint8		prev[SIFT_BOUND_BYTES],
				least[SIFT_BOUND_BYTES],
				greatest[SIFT_BOUND_BYTES] = {0},
				key[SIFT_BOUND_BYTES] = {0},
				prefix[SIFT_BOUND_BYTES];
	bool		have_prev = false;
	/* check-memory: allow one count for each granule of the part */
	uint16	   *granule_rows = palloc(Max(part->hdr.ngranules, 1) * sizeof(uint16));

	memset(least, 0xFF, sizeof(least));
	for (uint32 g = 0; g < part->hdr.ngranules; g++)
	{
		MemoryContext old = MemoryContextSwitchTo(granule_cx);
		bool	   *want = palloc(Max(part->hdr.ncols, 1));
		SiftGranuleDesc gd;
		char	   *rec;
		SiftGranuleView v;
		uint64	   *tids;
		int64	   *ints[SIFT_KEY_ORDER_MAX];
		bool	   *nulls[SIFT_KEY_ORDER_MAX];

		CHECK_FOR_INTERRUPTS();
		memset(want, true, Max(part->hdr.ncols, 1));
		rec = sift_part_read_granule_cols(rel, part, g, want, &gd);
		v = sift_granule_open_part(rel, part, rec, gd.data_len, &gd);
		/* check-memory: allow the rows of one granule, at most SIFT_GRANULE_ROWS */
		tids = palloc(gd.nrows * sizeof(uint64));
		sift_granule_tids(&v, tids);
		sift_f2_check_chunks(&cc, &v, g);
		for (int k = 0; k < nint; k++)
		{
			/* check-memory: allow the rows of one granule, at most SIFT_GRANULE_ROWS */
			ints[k] = palloc(gd.nrows * sizeof(int64));
			nulls[k] = palloc(gd.nrows);
			sift_granule_ints(&v, spec->sort_cols[k], ints[k], nulls[k]);
		}
		for (int r = 0; r < gd.nrows; r++)
		{
			cells_of_row(spec, nint, ints, nulls, r, cells);
			sift_row_key(spec, cells, tids[r], key);
			sift_row_key_prefix(spec, cells, prefix);
			if (have_prev && memcmp(prev, prefix, SIFT_BOUND_BYTES) > 0)
				SIFT_CORRUPT(rel, "Part %llu: the keys of its rows do not ascend at granule %u row %d.", (unsigned long long) d->part_gen, g, r);
			if (memcmp(key, least, SIFT_BOUND_BYTES) < 0)
				memcpy(least, key, SIFT_BOUND_BYTES);
			if (memcmp(key, greatest, SIFT_BOUND_BYTES) > 0)
				memcpy(greatest, key, SIFT_BOUND_BYTES);
			memcpy(prev, prefix, SIFT_BOUND_BYTES);
			have_prev = true;
			if (memcmp(key, d->key_lo, SIFT_BOUND_BYTES) < 0 || memcmp(key, d->key_hi, SIFT_BOUND_BYTES) > 0 || memcmp(key, e->key_lo, SIFT_BOUND_BYTES) < 0 ||
				(memcmp(e->key_hi, (uint8[SIFT_BOUND_BYTES]) {0}, SIFT_BOUND_BYTES) != 0 && memcmp(key, e->key_hi, SIFT_BOUND_BYTES) >= 0))
				SIFT_CORRUPT(rel, "Part %llu: a row of granule %u lies outside the key range of its part or of its partition.", (unsigned long long) d->part_gen, g);
		}
		granule_rows[g] = gd.nrows;
		*rows += gd.nrows;
		(*granules)++;
		MemoryContextSwitchTo(old);
		MemoryContextReset(granule_cx);
	}
	MemoryContextDelete(granule_cx);
	MemoryContextDelete(cc.col_cx);
	if (have_prev && (memcmp(least, d->key_lo, SIFT_BOUND_BYTES) != 0 || memcmp(greatest, d->key_hi, SIFT_BOUND_BYTES) != 0))
		SIFT_CORRUPT(rel, "Part %llu: its key range in the manifest is not that of its least and greatest row.", (unsigned long long) d->part_gen);
	check_sketches(rel, spec, part, d);
	sift_f2_check_section_sums(rel, part);
	check_sections(rel, spec, d, part, (uint32) e->part_id, granule_rows);
}

typedef struct KeyCheckCounts
{
	uint64		parts;
	uint64		granules;
	uint64		rows;
} KeyCheckCounts;

#define SIFT_CHECK_KEY_MAX_UNITS 32768

typedef struct KeyCheckUnit
{
	SiftPartitionEntry entry;
	SiftPartDesc desc;
	bool		l0;
} KeyCheckUnit;

typedef struct KeyCheckShared
{
	SiftParCommon common;
	pg_atomic_uint32 next;
	uint32		nunits;
	KeyCheckUnit units[FLEXIBLE_ARRAY_MEMBER];
} KeyCheckShared;

static KeyCheckCounts
check_key_units(Relation rel, const KeyCheckUnit *units, uint32 nunits, pg_atomic_uint32 *next)
{
	const SiftPartSpec *spec = &sift_f2_store_open(rel)->spec;
	MemoryContext part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 check part");
	KeyCheckCounts counts = {0};
	uint32		i;

	while ((i = pg_atomic_fetch_add_u32(next, 1)) < nunits)
	{
		const KeyCheckUnit *u = &units[i];
		MemoryContext old = MemoryContextSwitchTo(part_cx);

		CHECK_FOR_INTERRUPTS();
		if (u->l0)
			sift_f2_check_l0(rel, spec, &u->entry);
		else
		{
			sift_f2_check_part(rel, spec, &u->entry, &u->desc, &counts.granules, &counts.rows);
			counts.parts++;
		}
		MemoryContextSwitchTo(old);
		MemoryContextReset(part_cx);
	}
	MemoryContextDelete(part_cx);
	return counts;
}

PGDLLEXPORT void sift_f2_check_keys_worker(dsm_segment *seg, shm_toc *toc);

void
sift_f2_check_keys_worker(dsm_segment *seg pg_attribute_unused(), shm_toc *toc)
{
	SiftParWorker w;
	SiftErrCtx	err;
	KeyCheckShared *shared;

	sift_par_worker_begin(&w, toc);
	shared = w.shared;
	sift_errctx_push_diagnostic(&err, RelationGetRelid(w.index));
	((KeyCheckCounts *) w.parts)[ParallelWorkerNumber] = check_key_units(w.index, shared->units, shared->nunits, &shared->next);
	sift_errctx_pop(&err);
	sift_par_worker_end(&w);
}

static void
add_key_check_counts(KeyCheckCounts *total, KeyCheckCounts batch)
{
	total->parts += batch.parts;
	total->granules += batch.granules;
	total->rows += batch.rows;
}

static bool
check_key_batch_parallel(Relation rel, const KeyCheckUnit *units, uint32 nunits, KeyCheckCounts *counts)
{
	int			nworkers = Min(max_parallel_maintenance_workers, (int) nunits - 1);
	Size		bytes = nunits * sizeof(*units);
	SiftParLeader *leader = sift_par_enter(false);
	KeyCheckShared *shared;

	if (!sift_par_setup(leader, "sift_f2_check_keys_worker", nworkers, offsetof(KeyCheckShared, units) + bytes,
						nworkers * sizeof(KeyCheckCounts), NULL))
		return false;
	shared = leader->shared;
	shared->common = (SiftParCommon) {.indexrelid = RelationGetRelid(rel)};
	shared->nunits = nunits;
	pg_atomic_init_u32(&shared->next, 0);
	memcpy(shared->units, units, bytes);
	PG_TRY();
	{
		int			launched = sift_par_launch_workers(leader);

		add_key_check_counts(counts, check_key_units(rel, shared->units, nunits, &shared->next));
		sift_par_wait(leader);
		for (int i = 0; i < launched; i++)
			add_key_check_counts(counts, ((KeyCheckCounts *) leader->parts)[i]);
	}
	PG_FINALLY();
	{
		sift_par_end(leader);
	}
	PG_END_TRY();
	return true;
}

static void
check_key_batch(Relation rel, const KeyCheckUnit *units, uint32 nunits, bool parallel, MemoryContext batch_cx, KeyCheckCounts *counts)
{
	MemoryContext old = MemoryContextSwitchTo(batch_cx);

	if (nunits != 0 && (nunits == 1 || !parallel || !check_key_batch_parallel(rel, units, nunits, counts)))
	{
		pg_atomic_uint32 next;

		pg_atomic_init_u32(&next, 0);
		add_key_check_counts(counts, check_key_units(rel, units, nunits, &next));
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(batch_cx);
}

char *
sift_f2_check_keys(Relation rel)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	MemoryContext batch_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 check work batch");
	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4);
	uint32		limit = Min((Size) sift_limit(check_key_units, SIFT_CHECK_KEY_MAX_UNITS), budget / (2 * sizeof(KeyCheckUnit)));
	uint64		planned = mr.n;
	uint32		nunits = 0;
	KeyCheckCounts counts = {0};
	bool		parallel = max_parallel_maintenance_workers > 0 && !RELATION_IS_LOCAL(rel) && !IsInParallelMode();

	for (int i = 0; i < mr.n; i++)
		planned += mr.entries[i].nparts;
	uint32		cap = Min(planned, limit);
	/* check-memory: allow one batch and its DSM copy in the maintenance budget */
	KeyCheckUnit *units = palloc(cap * sizeof(*units));

	for (int i = 0; i < mr.n; i++)
	{
		const SiftPartitionEntry *entry = &mr.entries[i];
		int			np;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, entry, &np);

		for (int p = 0;; p++)
		{
			KeyCheckUnit *unit = &units[nunits++];

			unit->entry = *entry;
			unit->l0 = p == np;
			if (!unit->l0)
				unit->desc = parts[p];
			if (nunits == cap)
			{
				check_key_batch(rel, units, nunits, parallel, batch_cx, &counts);
				nunits = 0;
			}
			if (p == np)
				break;
		}
		pfree(parts);
	}
	check_key_batch(rel, units, nunits, parallel, batch_cx, &counts);
	MemoryContextDelete(batch_cx);
	pfree(units);
	pfree(mr.entries);
	sift_f2_check_objects(rel);
	return psprintf("parts=%llu granules=%llu rows=%llu exact", (unsigned long long) counts.parts,
					(unsigned long long) counts.granules, (unsigned long long) counts.rows);
}

/* A pass costs a scan of the whole index, so the set of its addresses never holds less than a megabyte; the heap pass finds the addresses above the set in the index this many at a time */
#define HEAP_TIDS_MIN_BYTES	(1024 * 1024)
#define HEAP_RECHECK_BATCH	8192

/* The live addresses of the index, sorted: those of the blocks below cut, which one pass of the index keeps within the budget; the heap pass finds the others in the index by address */
typedef struct HeapTids
{
	uint64	   *tids;
	int64		n;
	int64		cap;
	BlockNumber cut;
} HeapTids;

/* The addresses of the heap above the cut that the index pass dropped, found in the index a batch at a time in address order, at the row written there or one a column delta moved there */
typedef struct HeapCheck
{
	Relation	index;
	SiftCdiValidation *moves;
	HeapTids	kept;
	uint64	   *recheck;
	int			nrecheck;
	int			recheck_cap;
} HeapCheck;

#ifdef SIFT_TESTING
int			sift_test_check_index_passes = 0;
int			sift_test_check_heap_passes = 0;
int			sift_test_check_rechecks = 0;
#endif

static int
tid_cmp(const void *a, const void *b)
{
	return pg_cmp_u64(*(const uint64 *) a, *(const uint64 *) b);
}

static int64
tids_from_block(const HeapTids *t, BlockNumber blk)
{
	int64		lo = 0,
				hi = t->n;

	while (lo < hi)
	{
		int64		mid = lo + (hi - lo) / 2;

		if (t->tids[mid] >> 16 < blk)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

static void
tids_sort(HeapTids *t)
{
	qsort(t->tids, t->n, sizeof(uint64), tid_cmp);
	t->n = qunique(t->tids, t->n, sizeof(uint64), tid_cmp);
}

/* A full set keeps the blocks below the address in its middle: a block holds fewer addresses than half the set (cap >= 2 * SIFT_MAX_OFFSET), so the cut keeps at least one */
static void
tids_cut(HeapTids *t)
{
	tids_sort(t);
	if (t->n < t->cap)
		return;
	t->cut = (BlockNumber) (t->tids[t->n / 2] >> 16);
	t->n = tids_from_block(t, t->cut);
}

static void
mark_live_rows(void *arg, const SiftF2Batch *b)
{
	HeapTids   *t = arg;

	for (int r = 0; r < b->n; r++)
		if ((b->live[r >> 6] >> (r & 63)) & 1 && (BlockNumber) (b->tid[r] >> 16) < t->cut)
		{
			if (t->n == t->cap)
			{
				tids_cut(t);
				if ((BlockNumber) (b->tid[r] >> 16) >= t->cut)
					continue;
			}
			t->tids[t->n++] = b->tid[r];
		}
}

static void
index_tids_fill(Relation heap, Relation index, Snapshot snap, HeapTids *t)
{
	IndexScanDesc scan = sift_index_beginscan(heap, index, snap, 0);

	index_rescan(scan, NULL, 0, NULL, 0);
	pgstat_count_index_scan(index);
	sift_f2_scan_sink(scan, mark_live_rows, t, NULL, 0);
	index_endscan(scan);
	tids_sort(t);
#ifdef SIFT_TESTING
	sift_test_check_index_passes++;
#endif
}

static void
report_missing(Relation index, uint64 tid)
{
	SIFT_CORRUPT(index, "The heap tuple (%u,%u) is visible to the snapshot and is not in the index.", (BlockNumber) (tid >> 16), (unsigned) (tid & 0xFFFF));
}

static void
recheck_flush(HeapCheck *hc)
{
	qsort(hc->recheck, hc->nrecheck, sizeof(uint64), tid_cmp);
	for (int i = 0; i < hc->nrecheck; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if (!sift_cdi_validation_holds(hc->index, hc->moves, hc->recheck[i]))
			report_missing(hc->index, hc->recheck[i]);
	}
#ifdef SIFT_TESTING
	sift_test_check_rechecks += hc->nrecheck;
#endif
	hc->nrecheck = 0;
}

static void
heap_tid_cb(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool alive, void *state)
{
	HeapCheck  *hc = state;
	uint64		addr = sift_f2_tid(tid);

	if (!alive)
		return;
	if (ItemPointerGetBlockNumber(tid) >= hc->kept.cut)
	{
		hc->recheck[hc->nrecheck++] = addr;
		if (hc->nrecheck == hc->recheck_cap)
			recheck_flush(hc);
	}
	else if (bsearch(&addr, hc->kept.tids, hc->kept.n, sizeof(uint64), tid_cmp) == NULL)
		report_missing(index, addr);
}

/* The heap tuples that the snapshot of the index scan sees, in one pass over the heap */
static void
heap_tids_check(Relation heap, Relation index, Snapshot snap, HeapCheck *hc)
{
	IndexInfo  *info = BuildIndexInfo(index);
	ItemPointerData lo,
				hi;

	info->ii_Concurrent = true;
	ItemPointerSet(&lo, 0, FirstOffsetNumber);
	ItemPointerSet(&hi, MaxBlockNumber, MaxOffsetNumber);
	table_index_build_range_scan(heap, index, info, true, false, false, 0, InvalidBlockNumber, heap_tid_cb, hc, sift_table_beginscan_tidrange(heap, snap, &lo, &hi));
	if (hc->nrecheck > 0)
		recheck_flush(hc);
#ifdef SIFT_TESTING
	sift_test_check_heap_passes++;
#endif
}

/*
 * The snapshot the heap is checked by: the transaction's, unless the index was built by CREATE INDEX CONCURRENTLY after that snapshot was taken (indcheckxmin), when the snapshot
 * may see versions the build left out by right (the planner does not use the index for it either). The latest snapshot sees only versions the index holds.
 */
static Snapshot
heap_check_snapshot(Relation index)
{
	Snapshot	snap = GetTransactionSnapshot();

	if (index->rd_index->indcheckxmin && !TransactionIdPrecedes(HeapTupleHeaderGetXmin(index->rd_indextuple->t_data), snap->xmin))
		snap = GetLatestSnapshot();
	return RegisterSnapshot(snap);
}

/* Every row the heap shows to a snapshot is a live row of the index: the index may hold more, the versions that UPDATE, DELETE and aborted INSERTs left until its next VACUUM */
void
sift_f2_check_heap(Relation index)
{
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	Snapshot	snap = heap_check_snapshot(index);
	Size		bytes = Min(Max(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2), (Size) HEAP_TIDS_MIN_BYTES), (Size) 256 << 20);
	int64		cap = Max(sift_limit_or(check_heap_tids, bytes / sizeof(uint64)), 2 * SIFT_MAX_OFFSET);
	HeapCheck	hc = {
		.index = index,
		.moves = sift_cdi_validation_begin(snap),
		/* check-memory: allow one set of addresses of the maintenance budget */
		.kept = {.tids = palloc(cap * sizeof(uint64)),.cap = cap,.cut = InvalidBlockNumber},
		.recheck_cap = (int) Min(cap / 8 + 1, HEAP_RECHECK_BATCH),
	};

	hc.recheck = palloc(hc.recheck_cap * sizeof(uint64));
	index_tids_fill(heap, index, snap, &hc.kept);
	heap_tids_check(heap, index, snap, &hc);
	sift_cdi_validation_end(hc.moves);
	pfree(hc.recheck);
	pfree(hc.kept.tids);
	UnregisterSnapshot(snap);
	table_close(heap, AccessShareLock);
}
