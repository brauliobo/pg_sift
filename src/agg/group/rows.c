/*
 * agg/group/rows.c - the input rows spilled by a frozen group table (agg/group/rows.h).
 */
#include "postgres.h"

#include "access/detoast.h"
#include "access/tupdesc.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "port/pg_bswap.h"
#include "storage/buffile.h"
#include "utils/datum.h"
#include "utils/memutils.h"
#include "utils/tuplesort.h"

#include "agg/datum.h"
#include "agg/fifo.h"
#include "agg/ht/ht.h"
#include "agg/kern/kern.h"
#include "agg/group/int.h"
#include "agg/group/compact.h"
#include "agg/gen/gen.h"
#include "agg/gpu/cfg.h"
#include "agg/gpu/scan.h"
#include "agg/group/rows.h"
#include "core/hash.h"
#include "core/par/pool.h"

#define ROW_PARTS		32
#define ROW_STAGE		(32 * 1024)
#define ROW_STAGE_MIN	1024
#define ROW_MAX_LEVEL	6
#define VEC_BYTES		(SIFT_VEC_LEN * sizeof(SiftI256) + SIFT_VEC_PAD + SIFT_VEC_ALIGN)
#define ROW_VALID		1
#define ROW_NAN			2
#define ROW_FLAGS		(ROW_VALID | ROW_NAN)
#define ROW_TAG_SHIFT	2
#define ROW_HASH		6
#define ROW_FIXED		(ROW_HASH + sizeof(uint64))

/* a vector of the rows read back: what the vector says and the bytes its rows add up to */
typedef struct RowSlot
{
	SiftVec		vec;
	uint8		tag;			/* 0: none, else the type of the vector + 1 */
	int16		typlen;
	bool		typbyval;
	uint32		typid;
	uint8	   *data;
	uint64		valid[SIFT_VEC_WORDS];
	uint64		nan[SIFT_VEC_WORDS];
	SiftHugeBytes bytes;
	bool		all_valid;
	bool		any_nan;
} RowSlot;

/* what a record says of one vector of its row */
typedef struct RowHead
{
	uint8		tag;
	uint8		flags;
	int16		scale;
	uint32		typid;
	int16		typlen;
	bool		typbyval;
} RowHead;

typedef struct RowInput
{
	RowHead		head;
	const uint8 *payload;
	uint32		len;
} RowInput;

typedef struct RowFile
{
	BufFile    *file;
	uint32		level;
	uint64		rows;
	bool		sort;
} RowFile;

struct AggRows
{
	MemoryContext cx;
	uint32		level;
	uint64		input_rows;
	RowFile		out[ROW_PARTS];
	char	   *stage[ROW_PARTS];
	uint32		used[ROW_PARTS];
	uint32		nparts;
	uint32		stage_bytes;	/* the bytes a partition collects before it writes: ROW_STAGE, less under a small work_mem */
	Tuplesortstate *sort;
	const uint8 *next_sorted;
	uint64		batch_bytes;
	RowFile    *pending;
	int			npending;
	int			cap;
	SiftHugeBytes rec;
	uint64		puts;			/* the rows sent to a partition, and their bytes */
	uint64		bytes;
	uint64		frozen_text_cap;
	int			nslots;
	int			set;
	uint16		n;
	RowSlot    *slot;
	RowInput   *input;
	SiftVec   **keyvec;
	SiftVec   **argvec;
	SiftHugeBytes in;
	int8		hold;			/* 0: not yet known, 1: the groups are held (group_rows_hold), -1: they leave as they are made */
	SiftAggFifo held;
	TupleTableSlot *held_slot;
};

static inline bool
type_is_string(SiftVecType t)
{
	return t == SVEC_STRVIEW || t == SVEC_DICT32;
}

static AggRows *
rows_of(SiftAggGroup *g)
{
	AggRows	   *rs;
	MemoryContext cx;
	MemoryContext old;

	if (g->rows != NULL)
		return g->rows;
	SIFT_INVARIANT(g->nsets <= UINT16_MAX, "agg group rows: %d grouping sets exceeds uint16", g->nsets);
	cx = AllocSetContextCreate(g->cx, "sift agg group rows", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(cx);
	rs = g->rows = palloc0(sizeof(AggRows));
	rs->cx = cx;
	rs->stage_bytes = (uint32) Max(Min(g->budget / (4 * ROW_PARTS), ROW_STAGE), ROW_STAGE_MIN);
	rs->nparts = g->budget == UINT64_MAX ? ROW_PARTS :
		pg_prevpower2_32((uint32) Max(2, Min(ROW_PARTS, (g->budget / 2) / ((uint64) rs->stage_bytes + BLCKSZ))));
	rs->nslots = g->spec->nkeys + sift_agg_spec_nvec(g->spec);
	/* check-memory: allow the columns of the statement, not its rows */
	rs->slot = palloc0(rs->nslots * sizeof(RowSlot));
	/* check-memory: allow one header per vector of the statement */
	rs->input = palloc(rs->nslots * sizeof(RowInput));
	/* check-memory: allow the keys of the statement, not its rows */
	rs->keyvec = palloc0(Max(g->spec->nkeys, 1) * sizeof(SiftVec *));
	/* check-memory: allow the vectors of the statement's aggregates, not its rows */
	rs->argvec = palloc0(Max(sift_agg_spec_nvec(g->spec), 1) * sizeof(SiftVec *));
	sift_hbytes_init(&rs->rec, cx);
	sift_hbytes_init(&rs->in, cx);
	for (int i = 0; i < rs->nslots; i++)
	{
		rs->slot[i].data = (uint8 *) TYPEALIGN(SIFT_VEC_ALIGN, palloc0(VEC_BYTES));
		sift_hbytes_init(&rs->slot[i].bytes, cx);
	}
	MemoryContextSwitchTo(old);
	return rs;
}

static const uint8 *
string_of(const SiftVec *v, uint16 r, uint32 *len)
{
	if (v->type == SVEC_STRVIEW)
	{
		const SiftStrView *s = &((const SiftStrView *) v->data)[r];

		*len = s->len;
		return sift_strview_bytes(s);
	}
	else
	{
		const SiftGranuleDict *d = v->dict;
		const uint32 code = ((const uint32 *) v->data)[r];

		*len = d->off[code + 1] - d->off[code];
		return (const uint8 *) d->bytes + d->off[code];
	}
}

static inline void
put_bytes(SiftHugeBytes *b, const void *p, uint32 len)
{
	sift_hbytes_put(b, p, len);
}

static void
put_u32(SiftHugeBytes *b, uint32 x)
{
	put_bytes(b, &x, sizeof(x));
}

static void
put_slot(SiftHugeBytes *b, const SiftVec *v, uint16 r)
{
	const bool	valid = is_valid(v, r);
	const uint8 tag = (uint8) ((v->type == SVEC_DICT32 ? SVEC_STRVIEW : v->type) + 1);
	const uint8 flags = (valid ? ROW_VALID : 0) | (v->nan != NULL && ((v->nan[r >> 6] >> (r & 63)) & 1) ? ROW_NAN : 0);

	const uint8 header = (tag << ROW_TAG_SHIFT) | flags;

	put_bytes(b, &header, 1);
	put_bytes(b, &v->scale, sizeof(v->scale));
	if (v->type == SVEC_DATUM)
	{
		put_bytes(b, &v->typid, sizeof(v->typid));
		put_bytes(b, &v->typlen, sizeof(v->typlen));
		put_bytes(b, &v->typbyval, 1);
	}
	if (!valid)
		return;
	if (type_is_string(v->type))
	{
		uint32		len;
		const uint8 *p = string_of(v, r, &len);

		put_u32(b, len);
		put_bytes(b, p, len);
	}
	else if (v->type == SVEC_DATUM)
	{
		const Datum d = ((const Datum *) v->data)[r];

		if (v->typbyval)
		{
			const uint32 len = (uint32) sizeof(Datum);

			put_u32(b, len);
			put_bytes(b, (const void *) &d, len);
		}
		else
		{
			struct varlena *flat = v->typlen == -1 && VARATT_IS_EXTERNAL(DatumGetPointer(d)) ? pg_detoast_datum((struct varlena *) DatumGetPointer(d)) : NULL;
			const void *p = flat != NULL ? (const void *) flat : DatumGetPointer(d);
			const uint32 len = (uint32) datumGetSize(PointerGetDatum(p), false, v->typlen);

			put_u32(b, len);
			put_bytes(b, p, len);
			if (flat != NULL && (Pointer) flat != DatumGetPointer(d))
				pfree(flat);
		}
	}
	else
		put_bytes(b, (const uint8 *) v->data + (Size) r * sift_vec_cell_size(v->type), (uint32) sift_vec_cell_size(v->type));
}

static inline uint32
part_of(uint64 hash, uint32 level, uint32 nparts)
{
	return (uint32) (sift_fmix64(hash + level * SIFT_FIB64) >> 32) & (nparts - 1);
}

static void
stage_flush(AggRows *rs, uint32 part)
{
	if (rs->used[part] == 0)
		return;
	BufFileWrite(rs->out[part].file, rs->stage[part], rs->used[part]);
	rs->used[part] = 0;
}

static void
row_write(AggRows *rs, uint32 part, const char *rec, uint32 len)
{
	RowFile    *out = &rs->out[part];

	if (out->file == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(rs->cx);

		out->file = BufFileCreateTemp(false);
		rs->stage[part] = palloc(rs->stage_bytes);
		MemoryContextSwitchTo(old);
	}
	if ((uint64) rs->used[part] + len > rs->stage_bytes)
		stage_flush(rs, part);
	if (len > rs->stage_bytes)
		BufFileWrite(out->file, rec, len);
	else
	{
		memcpy(rs->stage[part] + rs->used[part], rec, len);
		rs->used[part] += len;
	}
	out->rows++;
}

static void
put_row(SiftAggGroup *g, AggRows *rs, AggSet *set, SiftVec *const *keyvec, SiftVec *const *argvec, uint64 hash, uint16 r)
{
	const uint16 s = (uint16) (set - g->set);
	const uint32 part = part_of(hash, rs->level, rs->nparts);
	uint32		len;

	sift_hbytes_reset(&rs->rec);
	put_u32(&rs->rec, 0);
	put_bytes(&rs->rec, &s, sizeof(s));
	put_bytes(&rs->rec, &hash, sizeof(hash));
	for (int i = 0; i < rs->nslots; i++)
	{
		const SiftVec *v = i < g->spec->nkeys ? keyvec[i] : argvec[i - g->spec->nkeys];

		if (v == NULL)
			put_bytes(&rs->rec, &(uint8) {0}, 1);
		else
			put_slot(&rs->rec, v, r);
	}
	if (rs->rec.len > UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a spilled row of %zu bytes is over 4 GB", (size_t) rs->rec.len),
						errhint("Use shorter or fewer key and value columns.")));
	len = (uint32) rs->rec.len;
	memcpy(rs->rec.buf, &len, sizeof(len));
	row_write(rs, part, (const char *) rs->rec.buf, len);
	rs->puts++;
	rs->bytes += len;
}

void
group_rows_stats(const SiftAggGroup *g, uint64 *puts, uint64 *bytes)
{
	*puts += g->rows != NULL ? g->rows->puts : 0;
	*bytes += g->rows != NULL ? g->rows->bytes : 0;
}

static uint64
rows_key_hash(SiftAggGroup *g, const AggSet *set, SiftVec *const *keyvec, uint16 r)
{
	uint64		nulls = 0;
	uint64		hash;

	for (int i = 0; i < set->nk; i++)
	{
		const int	k = set->kidx[i];
		const SiftVec *v = keyvec[k];

		if (!is_valid(v, r) && !(g->gkeys != NULL && sift_agg_genkeys_is(g->gkeys, k) && sift_vec_nan_at(v, r)))
			nulls |= UINT64CONST(1) << i;
	}
	hash = sift_aggk_hash1(nulls);
	for (int i = 0; i < set->nk; i++)
	{
		const int	k = set->kidx[i];
		const SiftVec *v = keyvec[k];
		uint64		kh;

		if ((nulls >> i) & 1)
			continue;
		if (g->gkeys != NULL && sift_agg_genkeys_is(g->gkeys, k))
			kh = sift_agg_genkeys_vec_hash(g->gkeys, k, v, r);
		else if (v->type == SVEC_STRVIEW)
		{
			const SiftStrView *s = &((const SiftStrView *) v->data)[r];

			kh = sift_aggk_hash_bytes(sift_strview_bytes(s), s->len);
		}
		else if (v->type == SVEC_DICT32)
		{
			const SiftGranuleDict *d = v->dict;
			const uint32 c = ((const uint32 *) v->data)[r];

			kh = sift_aggk_hash_bytes(d->bytes + d->off[c], d->off[c + 1] - d->off[c]);
		}
		else
			kh = sift_aggk_hash1((uint64) sift_vec_int(v, r));
		hash = sift_aggk_hash1(hash ^ kh);
	}
	return hash;
}

uint16
group_rows_split(SiftAggGroup *g, AggSet *set, SiftVec *const *keyvec, SiftVec *const *argvec, const uint64 *hash, uint16 n)
{
	uint16		kept = 0;

	for (uint16 k = 0; k < n; k++)
	{
		if (g->slots[k] == NULL)
		{
			if (g->row_prepare != NULL)
			{
				SiftAggRowPrepareFn fn = g->row_prepare;

				g->row_prepare = NULL;
				fn(g->row_prepare_arg);
			}
			put_row(g, g->rows, set, keyvec, argvec, (g->gkeys != NULL || hash == NULL) ? rows_key_hash(g, set, keyvec, g->sel[k]) : hash[k], g->sel[k]);
		}
		else
		{
			g->sel[kept] = g->sel[k];
			g->slots[kept++] = g->slots[k];
		}
	}
	return kept;
}

bool
group_can_freeze(const SiftAggGroup *g)
{
	bool		keyed = false;

	for (int s = 0; s < g->nsets; s++)
		keyed |= g->set[s].nk > 0;
	return keyed;
}

/* Nothing folds the partial states of a thread into the table beside the rows (a granule of cells is scanned when the table is frozen): the threads need a pool and take no float sum added in the
 * order of the rows (sift.agg_exact_float), the unnest maps an extension, the device a setting */
static bool
rows_only(const SiftAggSpec *spec, bool row_order)
{
	return spec->ext == NULL && sift_gpu_mode == SIFT_GPU_OFF && (row_order || sift_par_pool_threads() < 2);
}

bool
group_rows_cheaper(const SiftAggGroup *g)
{
	bool		slots = g->gen == NULL && g->gkeys == NULL && !(g->may_overflow && group_states_spill(g)) && g->ndist == 0 && !g->spilled && g->fold < 0 && g->set[0].tlht == NULL;
	bool		row_order = false;

	for (int j = 0; slots && j < g->spec->naggs; j++)
	{
		slots = !group_is_text_mm(&g->spec->agg[j]);
		row_order |= group_acc_op(&g->spec->agg[j]) == AGGA_SUM_F64_ROW;
	}
	return slots && !g->merge_cells && rows_only(g->spec, row_order) && group_can_freeze(g);
}

/* The groups of the compact tables move to the group tables first: the lock is the groups a table holds, and a frozen state has no compact table to fill or spill */
void
group_freeze(SiftAggGroup *g)
{
	AggRows	   *rs;

	group_sets_unfold(g);
	rs = rows_of(g);
	for (int s = 0; s < g->nsets; s++)
		if (g->set[s].nk > 0)
		{
			group_compact_flush(g, &g->set[s]);
			g->set[s].frozen = true;
			g->set[s].ht.lock_at = Max(g->set[s].ht.count, 1);
		}
	rs->frozen_text_cap = g->tx.cap;
	g->frozen = true;
}

static void
rows_unlock(SiftAggGroup *g)
{
	for (int s = 0; s < g->nsets; s++)
	{
		g->set[s].frozen = false;
		g->set[s].ht.lock_at = 0;
	}
	g->frozen = false;
}

void
group_rows_spill_if_grown(SiftAggGroup *g)
{
	if (g->own_recs && g->tx.cap > g->rows->frozen_text_cap)
	{
		rows_unlock(g);
		group_spill_all(g);
	}
}

/* ---- the rows read back ---- */

static const uint8 *
get_bytes(const uint8 *p, void *out, uint32 len)
{
	memcpy(out, p, len);
	return p + len;
}

static const uint8 *
head_read(const uint8 *p, RowHead *h)
{
	const uint8 header = *p++;

	*h = (RowHead) {.tag = header >> ROW_TAG_SHIFT,.flags = header & ROW_FLAGS};
	if (h->tag == 0)
		return p;
	p = get_bytes(p, &h->scale, sizeof(h->scale));
	if (h->tag - 1 == SVEC_DATUM)
	{
		p = get_bytes(p, &h->typid, sizeof(h->typid));
		p = get_bytes(p, &h->typlen, sizeof(h->typlen));
		p = get_bytes(p, &h->typbyval, 1);
	}
	return p;
}

static const uint8 *
row_input(const uint8 *p, RowInput *in)
{
	const RowHead *h = &in->head;

	p = head_read(p, &in->head);
	in->len = 0;
	if (h->flags & ROW_VALID)
	{
		const SiftVecType type = (SiftVecType) (h->tag - 1);

		if (type == SVEC_STRVIEW || type == SVEC_DATUM)
			p = get_bytes(p, &in->len, sizeof(in->len));
		else
			in->len = (uint32) sift_vec_cell_size(type);
	}
	in->payload = p;
	return p + in->len;
}

static bool
slot_is(const RowSlot *sl, const RowHead *h)
{
	return h->tag == sl->tag && (h->tag == 0 || (h->scale == sl->vec.scale && h->typid == sl->typid && h->typlen == sl->typlen && h->typbyval == sl->typbyval));
}

static void
slot_begin(RowSlot *sl, const RowHead *h)
{
	sl->tag = h->tag;
	sl->typid = h->typid;
	sl->typlen = h->typlen;
	sl->typbyval = h->typbyval;
	sl->vec = (SiftVec) {.data = sl->data,.dense = true,.type = (SiftVecType) (h->tag - 1),.scale = h->scale,.typid = h->typid,.typlen = h->typlen,.typbyval = h->typbyval};
	memset(sl->valid, 0, sizeof(sl->valid));
	memset(sl->nan, 0, sizeof(sl->nan));
	sift_hbytes_reset(&sl->bytes);
	sl->all_valid = true;
	sl->any_nan = false;
}

static void
slot_add(RowSlot *sl, uint16 r, const RowInput *in)
{
	const uint8 flags = in->head.flags;
	const uint8 *p = in->payload;
	const uint32 len = in->len;
	const SiftVecType t = (SiftVecType) (sl->tag - 1);
	const Size	width = sift_vec_cell_size(t);

	if (flags & ROW_VALID)
	{
		sl->valid[r >> 6] |= UINT64CONST(1) << (r & 63);
		if (t == SVEC_STRVIEW)
		{
			SiftStrView *s = &((SiftStrView *) sl->data)[r];
			memset(s, 0, sizeof(*s));
			s->len = len;
			if (len <= 12)
				memcpy((uint8 *) s + offsetof(SiftStrView, prefix), p, len);
			else
			{
				memcpy(s->prefix, p, 4);
				s->u.offset = (uint64) sl->bytes.len;
				put_bytes(&sl->bytes, p, len);
			}
		}
		else if (t == SVEC_DATUM)
		{
			if (sl->typbyval)
				memcpy(&((Datum *) sl->data)[r], p, sizeof(Datum));
			else
			{
				sift_hbytes_align(&sl->bytes);
				((Datum *) sl->data)[r] = (Datum) sl->bytes.len;
				put_bytes(&sl->bytes, p, len);
			}
		}
		else
			memcpy(sl->data + (Size) r * width, p, width);
	}
	else
	{
		sl->all_valid = false;
		memset(sl->data + (Size) r * width, 0, width);
	}
	if (flags & ROW_NAN)
	{
		sl->nan[r >> 6] |= UINT64CONST(1) << (r & 63);
		sl->any_nan = true;
	}
}

/* the pointers of the strings and of the by-reference datums of a batch, now that its bytes stay where they are */
static void
slot_end(RowSlot *sl, uint16 n)
{
	SiftVec    *v = &sl->vec;

	v->len = n;
	v->all_valid = sl->all_valid;
	v->valid = sl->all_valid ? NULL : sl->valid;
	v->nan = sl->any_nan ? sl->nan : NULL;
	for (uint16 r = 0; r < n; r++)
	{
		if (!is_valid(v, r))
			continue;
		if (v->type == SVEC_STRVIEW && ((SiftStrView *) v->data)[r].len > 12)
			((SiftStrView *) v->data)[r].u.ptr = (const char *) sl->bytes.buf + ((SiftStrView *) v->data)[r].u.offset;
		else if (v->type == SVEC_DATUM && !v->typbyval)
			((Datum *) v->data)[r] = PointerGetDatum(sl->bytes.buf + ((Datum *) v->data)[r]);
	}
}

static void
batch_run(SiftAggGroup *g, AggRows *rs)
{
	SiftBatchSel bs;

	if (rs->n == 0)
		return;
	memset(bs.mask, 0, sizeof(bs.mask));
	for (uint16 r = 0; r < rs->n; r++)
		bs.mask[r >> 6] |= UINT64CONST(1) << (r & 63);
	bs.n_raw = bs.n_active = rs->n;
	bs.all_active = true;
	bs.has_sel = false;
	for (int i = 0; i < rs->nslots; i++)
	{
		SiftVec    *v = rs->slot[i].tag != 0 ? &rs->slot[i].vec : NULL;

		if (v != NULL)
			slot_end(&rs->slot[i], rs->n);
		if (i < g->spec->nkeys)
			rs->keyvec[i] = v;
		else
			rs->argvec[i - g->spec->nkeys] = v;
	}
	group_update_set(g, rs->set, &bs, rs->keyvec, rs->argvec);
	rs->n = 0;
}

static void
batch_start(AggRows *rs, uint16 set)
{
	rs->set = set;
	for (int i = 0; i < rs->nslots; i++)
		slot_begin(&rs->slot[i], &rs->input[i].head);
}

static void
batch_add(SiftAggGroup *g, AggRows *rs, const uint8 *row, uint32 len)
{
	const uint8 *p = row + ROW_FIXED;
	uint16		set;
	bool		same;

	memcpy(&set, row + sizeof(uint32), sizeof(set));
	same = set == rs->set;
	for (int i = 0; i < rs->nslots; i++)
	{
		RowInput   *in = &rs->input[i];

		p = row_input(p, in);
		same &= slot_is(&rs->slot[i], &in->head);
	}
	const uint64 replay_cap = g->budget == UINT64_MAX ? (uint64) 256 * 1024 : Min((uint64) 256 * 1024, Max(g->budget / 4, (uint64) 16 * 1024));

	if (rs->n > 0 && (rs->n == SIFT_VEC_LEN || rs->batch_bytes + len > replay_cap || !same))
	{
		batch_run(g, rs);
		rs->batch_bytes = 0;
	}
	if (rs->n == 0)
		batch_start(rs, set);
	for (int i = 0; i < rs->nslots; i++)
	{
		RowInput   *in = &rs->input[i];

		if (in->head.tag != 0)
			slot_add(&rs->slot[i], rs->n, in);
	}
	rs->n++;
	rs->batch_bytes += len;
}

static bool
row_read(AggRows *rs, BufFile *f, uint32 *len)
{
	if (BufFileReadMaybeEOF(f, len, sizeof(*len), true) == 0)
		return false;
	sift_hbytes_reset(&rs->in);
	sift_hbytes_room(&rs->in, *len);
	memcpy(rs->in.buf, len, sizeof(*len));
	BufFileReadExact(f, rs->in.buf + sizeof(*len), *len - sizeof(*len));
	rs->in.len = *len;
	return true;
}

static void
file_rewind(BufFile *f)
{
	if (BufFileSeek(f, 0, 0, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind a spill file of the rows of the groups"),
						errhint("Check the free space of the temporary tablespace.")));
}

static void
file_replay(SiftAggGroup *g, AggRows *rs, BufFile *f)
{
	uint32		len;

	file_rewind(f);
	while (row_read(rs, f, &len))
	{
		batch_add(g, rs, rs->in.buf, len);
		CHECK_FOR_INTERRUPTS();
	}
	batch_run(g, rs);
	rs->batch_bytes = 0;
}

#define SORT_HEAD	(2 * sizeof(uint64))

static void
row_sort_begin(SiftAggGroup *g, AggRows *rs, BufFile *f)
{
	uint32		len;
	uint64		ord = 0;
	MemoryContext old = MemoryContextSwitchTo(rs->cx);

	rs->sort = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int) Max(g->budget / 1024, 64), NULL, TUPLESORT_NONE);
	file_rewind(f);
	while (row_read(rs, f, &len))
	{
		uint64		hash;
		uint64		header[2];

		memcpy(&hash, rs->in.buf + ROW_HASH, sizeof(hash));
		header[0] = pg_hton64(hash);
		header[1] = pg_hton64(ord++);
		sift_hbytes_reset(&rs->rec);
		put_u32(&rs->rec, 0);
		put_bytes(&rs->rec, header, sizeof(header));
		put_bytes(&rs->rec, rs->in.buf, len);
		if (rs->rec.len > MaxAllocSize)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a spilled row of %zu bytes is over 1 GB", (size_t) rs->rec.len),
							errhint("Use shorter or fewer key and value columns.")));
		SET_VARSIZE(rs->rec.buf, (uint32) rs->rec.len);
		tuplesort_putdatum(rs->sort, PointerGetDatum(rs->rec.buf), false);
		CHECK_FOR_INTERRUPTS();
	}
	tuplesort_performsort(rs->sort);
	MemoryContextSwitchTo(old);
}

static const uint8 *
row_sort_read(Tuplesortstate *sort)
{
	Datum		d;
	bool		isnull;

	if (!tuplesort_getdatum(sort, true, false, &d, &isnull, NULL))
		return NULL;
	return (const uint8 *) VARDATA_ANY(DatumGetByteaPP(d));
}

static bool
row_sort_replay(SiftAggGroup *g, AggRows *rs)
{
	const uint8 *row = rs->next_sorted != NULL ? rs->next_sorted : row_sort_read(rs->sort);
	uint64		hash;

	if (row == NULL)
		return false;
	memcpy(&hash, row, sizeof(hash));
	do
	{
		uint32		len;

		memcpy(&len, row + SORT_HEAD, sizeof(len));
		batch_add(g, rs, row + SORT_HEAD, len);
		CHECK_FOR_INTERRUPTS();
		row = row_sort_read(rs->sort);
	} while (row != NULL && memcmp(&hash, row, sizeof(hash)) == 0);
	rs->next_sorted = row;
	batch_run(g, rs);
	rs->batch_bytes = 0;
	return true;
}

bool
group_rows_sorting(const SiftAggGroup *g)
{
	return g->rows != NULL && g->rows->sort != NULL;
}

static void
pending_push(AggRows *rs, RowFile file)
{
	if (rs->npending == rs->cap)
	{
		MemoryContext old = MemoryContextSwitchTo(rs->cx);

		rs->cap = Max(rs->cap * 2, 32);
		rs->pending = rs->pending ? repalloc(rs->pending, rs->cap * sizeof(RowFile)) : palloc(rs->cap * sizeof(RowFile));
		MemoryContextSwitchTo(old);
	}
	rs->pending[rs->npending++] = file;
}

/* the files the rows of the table went to are the tables to come: the rows of the next level of partitions */
static void
out_seal(AggRows *rs)
{
	uint64		input_rows = rs->input_rows;

	if (input_rows == 0)
		for (uint32 p = 0; p < rs->nparts; p++)
			input_rows += rs->out[p].rows;
	for (int p = (int) rs->nparts - 1; p >= 0; p--)
		if (rs->out[p].file != NULL)
		{
			RowFile		file = rs->out[p];

			stage_flush(rs, p);
			pfree(rs->stage[p]);
			rs->stage[p] = NULL;
			file.level = rs->level + 1;
			file.sort = file.level >= ROW_MAX_LEVEL || file.rows >= input_rows - input_rows / 4;
			pending_push(rs, file);
			rs->out[p] = (RowFile) {0};
		}
}

void
group_rows_drain(SiftAggGroup *g)
{
	AggRows	   *rs = g->rows;

	if (!g->spilled || rs == NULL)
		return;
	out_seal(rs);
	while (rs->npending > 0)
	{
		BufFile    *f = rs->pending[--rs->npending].file;

		file_replay(g, rs, f);
		BufFileClose(f);
	}
}

bool
group_rows_replay(SiftAggGroup *g)
{
	AggRows	   *rs = g->rows;
	RowFile		next;
	MemoryContext old;

	if (rs == NULL)
		return false;
	out_seal(rs);
	if (rs->sort != NULL && rs->next_sorted == NULL)
	{
		tuplesort_end(rs->sort);
		rs->sort = NULL;
	}
	if (rs->sort == NULL && rs->npending == 0)
		return false;
	old = MemoryContextSwitchTo(g->cx);
	group_reset_state(g, AGG_RESET_RECYCLE);
	rows_unlock(g);
	if (rs->sort == NULL)
	{
		next = rs->pending[--rs->npending];
		rs->level = next.level;
		rs->input_rows = next.rows;
		if (next.sort)
			row_sort_begin(g, rs, next.file);
		else
			file_replay(g, rs, next.file);
		BufFileClose(next.file);
	}
	if (rs->sort != NULL)
		row_sort_replay(g, rs);
	sift_agg_group_finish(g);
	MemoryContextSwitchTo(old);
	return true;
}

static bool
rows_deferred(const AggRows *rs)
{
	for (uint32 p = 0; p < rs->nparts; p++)
		if (rs->out[p].file != NULL)
			return true;
	return rs->npending > 0 || rs->sort != NULL;
}

static TupleDesc
held_desc(const SiftAggGroup *g)
{
	const SiftAggSpec *spec = g->spec;
	TupleDesc	d = CreateTemplateTupleDesc(spec->nkeys + spec->naggs);

	for (int i = 0; i < spec->nkeys; i++)
	{
		const Oid	typid = g->gkeys != NULL && sift_agg_genkeys_is(g->gkeys, i)
			? sift_agg_genkeys_typid(g->gkeys, i) : spec->key[i].typid;

		TupleDescInitEntry(d, i + 1, NULL, typid, -1, 0);
	}
	for (int j = 0; j < spec->naggs; j++)
		TupleDescInitEntry(d, spec->nkeys + j + 1, NULL, spec->agg[j].restype, -1, 0);
	sift_tupdesc_finalize(d);
	return d;
}

static void
hold_groups(SiftAggGroup *g, AggRows *rs, Datum *values, bool *isnull)
{
	MemoryContext old = MemoryContextSwitchTo(rs->cx);
	TupleDesc	desc = held_desc(g);

	/* MEM[MEM-AGG-02]: SiftAggGroup held groups (a tuplestore of work_mem: every group of the table and of its partitions, made before the first leaves) */
	sift_agg_fifo_open(&rs->held, rs->cx);
	rs->held_slot = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	MemoryContextSwitchTo(rs->held.row_cx);
	while (group_tables_next(g, values, isnull))
		sift_agg_fifo_put(&rs->held, desc, values, isnull);
	MemoryContextSwitchTo(old);
}

bool
group_rows_hold(SiftAggGroup *g, Datum *values, bool *isnull)
{
	AggRows    *rs = g->rows;

	if (rs == NULL)
		return false;
	if (rs->hold == 0)
	{
		rs->hold = (g->gen != NULL || group_may_raise(g)) && rows_deferred(rs) ? 1 : -1;
		if (rs->hold > 0)
			hold_groups(g, rs, values, isnull);
	}
	return rs->hold > 0;
}

bool
group_rows_held_next(SiftAggGroup *g, Datum *values, bool *isnull)
{
	TupleTableSlot *slot = sift_agg_fifo_get(&g->rows->held, g->rows->held_slot);
	const TupleDesc desc = g->rows->held_slot->tts_tupleDescriptor;

	if (slot == NULL)
		return false;
	slot_getallattrs(slot);
	for (int c = 0; c < desc->natts; c++)
	{
		const Form_pg_attribute att = TupleDescAttr(desc, c);

		isnull[c] = slot->tts_isnull[c];
		values[c] = isnull[c] ? (Datum) 0 : datumCopy(slot->tts_values[c], att->attbyval, att->attlen);
	}
	return true;
}

void
group_rows_free(SiftAggGroup *g)
{
	AggRows	   *rs = g->rows;

	if (rs == NULL)
		return;
	if (rs->held_slot != NULL)
		ExecDropSingleTupleTableSlot(rs->held_slot);
	sift_agg_fifo_close(&rs->held);
	for (uint32 p = 0; p < rs->nparts; p++)
		if (rs->out[p].file != NULL)
			BufFileClose(rs->out[p].file);
	for (int i = 0; i < rs->npending; i++)
		BufFileClose(rs->pending[i].file);
	if (rs->sort != NULL)
		tuplesort_end(rs->sort);
	MemoryContextDelete(rs->cx);
	g->rows = NULL;
}
