/*
 * agg/win/carry.c - the carry of agg/win/carry.h: an open-addressing table from the tag of a row to its variables, with the deletion that closes the gap (no tombstones).
 */
#include "agg/win/carry.h"

#include "catalog/pg_type_d.h"

#include "agg/batch.h"

#define CARRY_FIRST_SLOTS	4096

struct SiftWinCarry
{
	MemoryContext cx;
	SiftWinCarrySpec spec;
	uint64		slots;			/* a power of two */
	uint64		max_slots;
	uint64		live;
	uint64	   *tag;
	uint8	   *used;
	bool	   *nulls;
	bool	   *row_nulls;
	Datum	   *row_vals;
	Datum	   *val;			/* slots * nvars */
};

static bool
sift_win_carry_type_ok(Oid typid, SiftVecType type)
{
	switch (typid)
	{
		case INT2OID:
		case INT4OID:
		case DATEOID:
			return type == SVEC_I32;
		case INT8OID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			return type == SVEC_I64;
		case FLOAT8OID:
			return type == SVEC_F64;
		default:
			return false;
	}
}

static inline uint64
slot_of(const SiftWinCarry *c, uint64 tag)
{
	return (tag * UINT64CONST(0x9E3779B97F4A7C15)) >> 20 & (c->slots - 1);
}

static inline size_t
slot_bytes(int nvars)
{
	return sizeof(uint64) + sizeof(uint8) + nvars * (sizeof(Datum) + sizeof(bool));
}

static void
table_alloc(SiftWinCarry *c, uint64 slots)
{
	c->slots = slots;
	c->tag = MemoryContextAllocZero(c->cx, slots * sizeof(uint64));
	c->used = MemoryContextAllocZero(c->cx, slots);
	c->nulls = MemoryContextAlloc(c->cx, slots * c->spec.nvars * sizeof(bool));
	c->val = MemoryContextAllocZero(c->cx, slots * c->spec.nvars * sizeof(Datum));
}

SiftWinCarry *
sift_win_carry_create(MemoryContext cx, const SiftWinCarrySpec *spec)
{
	SiftWinCarry *c = MemoryContextAllocZero(cx, sizeof(SiftWinCarry));
	uint64		max_slots = 2;

	c->cx = cx;
	c->spec = *spec;
	c->row_vals = MemoryContextAlloc(cx, spec->nvars * sizeof(Datum));
	c->row_nulls = MemoryContextAlloc(cx, spec->nvars * sizeof(bool));
	while ((max_slots << 1) * slot_bytes(spec->nvars) <= spec->max_bytes && (max_slots << 1) * spec->nvars * sizeof(Datum) <= MaxAllocSize)
		max_slots <<= 1;
	c->max_slots = max_slots;
	table_alloc(c, Min(CARRY_FIRST_SLOTS, max_slots));
	return c;
}

SiftWinCarry *
sift_win_carry_open(MemoryContext cx, SiftAggInput *in, const Var *const *vars, int nvars, uint64 max_bytes)
{
	SiftWinCarrySpec cs = {.nvars = nvars,.max_bytes = max_bytes};
	SiftAggInput candidate = *in;

	if (nvars == 0)
		return NULL;
	cs.slot = MemoryContextAlloc(cx, nvars * sizeof(int));
	cs.typid = MemoryContextAlloc(cx, nvars * sizeof(Oid));
	for (int i = 0; i < nvars; i++)
	{
		SiftAggInCol col;

		if (!sift_agg_vec_type(vars[i]->vartype, vars[i]->vartypmod, &col) || !sift_win_carry_type_ok(vars[i]->vartype, col.type))
			return NULL;
		cs.slot[i] = sift_agg_input_add_var(&candidate, vars[i]);
		cs.typid[i] = vars[i]->vartype;
		if (cs.slot[i] < 0)
			return NULL;
	}
	*in = candidate;
	return sift_win_carry_create(cx, &cs);
}

static void
insert_slot(SiftWinCarry *c, uint64 tag, const Datum *vals, const bool *nulls)
{
	uint64		i = slot_of(c, tag);

	while (c->used[i] && c->tag[i] != tag)
		i = (i + 1) & (c->slots - 1);
	c->live += !c->used[i];
	c->used[i] = 1;
	c->tag[i] = tag;
	memcpy(&c->nulls[i * c->spec.nvars], nulls, c->spec.nvars * sizeof(bool));
	memcpy(&c->val[i * c->spec.nvars], vals, c->spec.nvars * sizeof(Datum));
}

static void
grow(SiftWinCarry *c)
{
	const uint64 old_slots = c->slots;
	uint64	   *old_tag = c->tag;
	uint8	   *old_used = c->used;
	bool	   *old_nulls = c->nulls;
	Datum	   *old_val = c->val;

	c->live = 0;
	table_alloc(c, old_slots << 1);
	for (uint64 i = 0; i < old_slots; i++)
		if (old_used[i])
			insert_slot(c, old_tag[i], &old_val[i * c->spec.nvars], &old_nulls[i * c->spec.nvars]);
	pfree(old_tag);
	pfree(old_used);
	pfree(old_nulls);
	pfree(old_val);
}

static inline Datum
datum_at(Oid typid, const SiftVec *v, uint32 r)
{
	switch (typid)
	{
		case INT2OID:
			return Int16GetDatum((int16) ((const int32 *) v->data)[r]);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum(((const int32 *) v->data)[r]);
		case FLOAT8OID:
			return Float8GetDatum(((const double *) v->data)[r]);
		default:
			return Int64GetDatum(((const int64 *) v->data)[r]);
	}
}

void
sift_win_carry_put(SiftWinCarry *c, const SiftAggBatch *b)
{
	const int	nvars = c->spec.nvars;
	Datum	   *vals = c->row_vals;
	bool	   *nulls = c->row_nulls;

	for (uint32 r = 0; r < b->n; r++)
	{
		if (b->mask != NULL && !((b->mask[r >> 6] >> (r & 63)) & 1))
			continue;
		if (c->live * 4 >= c->slots * 3)
		{
			if ((c->slots << 1) > c->max_slots)
				return;
			grow(c);
		}
		for (int i = 0; i < nvars; i++)
		{
			const SiftVec *v = &b->col[c->spec.slot[i]];
			const bool	valid = sift_vec_valid_at(v, r);

			nulls[i] = !valid;
			vals[i] = valid ? datum_at(c->spec.typid[i], v, r) : (Datum) 0;
		}
		insert_slot(c, b->tag[r], vals, nulls);
	}
}

bool
sift_win_carry_take(SiftWinCarry *c, uint64 tag, Datum *values, bool *isnull)
{
	const uint64 mask = c->slots - 1;
	uint64		i = slot_of(c, tag),
				hole,
				j;

	while (c->used[i] && c->tag[i] != tag)
		i = (i + 1) & mask;
	if (!c->used[i])
		return false;
	for (int k = 0; k < c->spec.nvars; k++)
	{
		values[k] = c->val[i * c->spec.nvars + k];
		isnull[k] = c->nulls[i * c->spec.nvars + k];
	}
	hole = i;
	for (j = (i + 1) & mask; c->used[j]; j = (j + 1) & mask)
	{
		const uint64 home = slot_of(c, c->tag[j]);

		if (((j - home) & mask) >= ((j - hole) & mask))
		{
			c->tag[hole] = c->tag[j];
			memcpy(&c->nulls[hole * c->spec.nvars], &c->nulls[j * c->spec.nvars], c->spec.nvars * sizeof(bool));
			memcpy(&c->val[hole * c->spec.nvars], &c->val[j * c->spec.nvars], c->spec.nvars * sizeof(Datum));
			hole = j;
		}
	}
	c->used[hole] = 0;
	c->live--;
	return true;
}

void
sift_win_carry_free(SiftWinCarry *c)
{
	pfree(c->row_vals);
	pfree(c->row_nulls);
	pfree(c->tag);
	pfree(c->used);
	pfree(c->nulls);
	pfree(c->val);
	pfree(c);
}
