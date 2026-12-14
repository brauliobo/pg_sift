/*
 * test/unit/col/f2/cube/bounds.c - the bounds a summary read keeps on damaged counts, and the cuts of binned measures:
 *   - the granules of a key (col/f2/cube/object.c, sift_scope_key_refs) are counted wide: past the most one allocation holds, the summary is damaged, never a
 *     count that wrapped and an array too small for the granules written into it
 *   - the groups of a dimension of a cube on the wire (col/f2/cube/cubewire.c) are checked against the limit of the dimension before they are narrowed: a
 *     count of 2^32 + 1 is damage, not one group
 *   - a cube keeps no pointer to the cuts its rows were binned around (SiftScopeShape is plain data): a copy outlives the cuts and the cube it was made from
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"
#include "core/memtrack.h"

volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
}

#define WIDE_NODES	65538

typedef struct KeyRefs
{
	SiftScopeMeta *m;
	SiftScopeL2Root *r;
	uint32		n;
} KeyRefs;

static void
count_refs(void *arg)
{
	KeyRefs    *k = arg;

	k->n = sift_scope_key_refs(k->m, k->r, NULL);
}

/* 65538 nodes of 65535 granules each: 2^32 + 65534 granules, 65534 once wrapped to 32 bits */
static void
check_key_refs_overflow(void)
{
	SiftScopeMeta m = {0};
	SiftScopeL2Root r = {.l1_first = 0,.l1_count = WIDE_NODES};
	KeyRefs		k = {&m, &r, 0};
	SiftScopeL1Node *nodes = palloc0(sizeof(SiftScopeL1Node) * WIDE_NODES);

	for (uint32 i = 0; i < WIDE_NODES; i++)
		nodes[i].nrefs = PG_UINT16_MAX;
	m.nodes = nodes;
	m.hdr.nl1_nodes = WIDE_NODES;
	SIFT_CHECKF(!pgshim_try(count_refs, &k), "the granules of a key that pass one allocation counted %u", k.n);
	SIFT_CHECKF(strstr(pgshim_errmsg, "corrupt scope object") != NULL, "the damage is named: %s", pgshim_errmsg);
	r.l1_count = 2;
	SIFT_CHECKF(pgshim_try(count_refs, &k) && k.n == 2 * PG_UINT16_MAX, "two nodes count %u granules", k.n);
	pfree(nodes);
}

/* The wire of a cube of one dimension of no measure whose group count is ng, with one group after it */
static bool
read_groups(uint64 ng)
{
	SiftScopeCubeHeader h = {.flags = SIFT_SCUBE_SPARSE_DIM,.ndims = 1,.row_count = 1};
	const int64 tb[2] = {0, 0};
	StringInfoData b;
	SiftScopeCubeAcc a;
	bool		ok;

	initStringInfo(&b);
	appendBinaryStringInfo(&b, (const char *) &h, sizeof(h));
	wire_put_u8(&b, 0);
	appendBinaryStringInfo(&b, (const char *) tb, sizeof(tb));
	wire_put_var(&b, ng);
	wire_put_u8(&b, 0);
	wire_put_var(&b, wire_zig(7));
	wire_put_var(&b, 1);
	wire_put_var(&b, 0);
	h.raw_len = h.comp_len = (uint32) (b.len - sizeof(h));
	memcpy(b.data, &h, sizeof(h));
	ok = sift_scube_read(b.data, (uint32) b.len, &a);
	if (ok)
	{
		SIFT_CHECKF(a.dim[0].ngroups == 1 && *sift_rec_key(sift_dim_rec(&a.shape, &a.dim[0], 0)) == 7, "the one group reads back");
		sift_scube_free(&a);
	}
	pfree(b.data);
	return ok;
}

static void
check_wire_group_count(void)
{
	SIFT_CHECKF(read_groups(1), "a cube of one group is read");
	SIFT_CHECKF(!read_groups(UINT64CONST(0x100000001)), "a group count of 2^32 + 1 is read as one group");
	SIFT_CHECKF(!read_groups(UINT64CONST(1) << 40), "a group count past 32 bits is read");
}

static void
check_null_masks(void)
{
	const uint64 masks[][3] = {{0, 0, 0}, {3, 0, 0}, {1, 2, 0}, {1, 0, 2}, {UINT64CONST(1) << 32, 0, 0}};
	SiftScopeCubeHeader h = {.flags = SIFT_SCUBE_NULL_LEAVES, .nleaf_aggs = 1, .row_count = 1};
	const int64 tb[2] = {0};
	StringInfoData buf;
	SiftScopeCubeAcc a;
	uint64		rows, nn;
	uint16		flags, n;

	initStringInfo(&buf);
	for (uint32 i = 0; i < lengthof(masks); i++)
	{
		resetStringInfo(&buf);
		appendBinaryStringInfo(&buf, (const char *) &h, sizeof(h));
		wire_put_u8(&buf, 0);
		appendBinaryStringInfo(&buf, (const char *) tb, sizeof(tb));
		for (uint32 j = 0; j < 3; j++)
			wire_put_var(&buf, masks[i][j]);
		h.raw_len = h.comp_len = buf.len - sizeof(h);
		memcpy(buf.data, &h, sizeof(h));
		SIFT_CHECKF(!sift_scube_read(buf.data, buf.len, &a), "bad NULL mask %u accepted", i);
		SIFT_CHECKF(!sift_scube_read_leaf_nn(buf.data, buf.len, 1, &rows, &nn, &flags, &n), "bad count mask %u accepted", i);
	}
	pfree(buf.data);
}

static void
check_late_measures(void)
{
	const SiftScopeShape shape = {.nmeas = 32};
	const uint32 order[] = {31, 8, 0, 27};
	SiftScopeRows r = {.n = 1};
	SiftScopeCubeAcc group, dense, run, merged, back;
	StringInfoData buf;
	int64		value = 0;
	uint8		empty = 1;

	sift_scube_init_group(&group, shape);
	sift_scube_init(&dense, shape);
	for (uint32 m = 0; m < shape.nmeas; m++)
	{
		r.meas[m] = &value;
		r.meas_null[m] = &empty;
	}
	for (uint32 i = 0; i < lengthof(order); i++)
	{
		value = order[i] + 1;
		r.meas_null[order[i]] = NULL;
		sift_scube_add_row(&group, &r, 0, NULL, NULL);
		sift_scube_add_row(&dense, &r, 0, NULL, NULL);
	}
	SIFT_CHECK(sift_scube_bytes(&group) < sift_scube_bytes(&dense));
	initStringInfo(&buf);
	sift_scube_dump(&buf, &group);
	SIFT_CHECK(sift_scube_undump(buf.data, buf.len, &run));
	sift_scube_init_group(&merged, shape);
	sift_scube_merge(&merged, &run, NULL);
	sift_scube_free(&run);
	resetStringInfo(&buf);
	sift_scube_write(&buf, &merged);
	SIFT_CHECK(sift_scube_read(buf.data, buf.len, &back));
	SIFT_CHECK(sift_scube_equal(&dense, &back));
	sift_scube_free(&back);
	sift_scube_free(&merged);
	sift_scube_free(&dense);
	sift_scube_free(&group);
	pfree(buf.data);
}

/* Rows of one measure binned around cuts that go before the cube they made is copied and used */
static void
check_cuts_not_kept(void)
{
	const SiftScopeShape shape = {.nmeas = 1,.bin_meas = 1};
	double		(*cut)[2] = palloc0(sizeof(double[SIFT_SCOPE_MEAS_CAP][2]));
	const int64 v[4] = {5, 10, 15, 30};
	SiftScopeRows r = {.n = lengthof(v),.meas = {v}};
	SiftScopeCubeAcc a,
				b;

	cut[0][0] = 10;
	cut[0][1] = 20;
	sift_scube_init(&a, shape);
	sift_scube_add_rows(&a, &r, NULL, r.n, NULL, (const double (*)[2]) cut);
	pfree(cut);
	SIFT_CHECKF((a.leaf[0].zflags & SIFT_SLA_BINS) && a.leaf[0].bin_n[0] == 1 && a.leaf[0].bin_n[1] == 1 && a.leaf[0].bin_n[2] == 1 &&
				a.leaf[0].bin_n[3] == 0 && a.leaf[0].bin_n[4] == 1, "the rows fall in the bins of their cuts");
	sift_scube_copy(&b, &a);
	sift_scube_free(&a);
	sift_scube_add_rows(&b, &r, NULL, 1, NULL, NULL);
	SIFT_CHECKF(!(b.leaf[0].zflags & SIFT_SLA_BINS) && b.row_count == 5, "a row added without cuts leaves the bins of the copy known");
	sift_scube_free(&b);
}

static void
check_dset_cap_and_wire(void)
{
	const SiftScopeShape shape = {.nmeas = 1,.ndsets = 1};
	SiftScopeCubeAcc a,
				b,
				w;
	StringInfoData wire;
	int64		id;

	sift_scube_init(&a, shape);
	for (int64 i = 1; i <= 5; i++)
		sift_scube_dset_append(&a, 0, &i, 1);
	id = 3;
	sift_scube_dset_append(&a, 0, &id, 1);
	SIFT_CHECKF(a.dset[0] != NULL && !a.dset[0]->overflow && sift_scube_distinct(&a, 0) == 5,
				"exact dset tracks 5 distinct ids");
	initStringInfo(&wire);
	sift_scube_write(&wire, &a);
	SIFT_CHECKF(sift_scube_read(wire.data, (uint32) wire.len, &w) && sift_scube_equal(&a, &w),
				"exact dset round-trips through wire");
	pfree(wire.data);
	sift_scube_free(&w);

	for (int64 i = 6; i <= SIFT_SCOPE_DSET_CAP + 1; i++)
		sift_scube_dset_append(&a, 0, &i, 1);
	SIFT_CHECKF(a.dset[0]->overflow && a.dset[0]->ids == NULL && sift_scube_distinct(&a, 0) == 0,
				"exceeding SIFT_SCOPE_DSET_CAP marks overflow and frees ids");
	sift_scube_copy(&b, &a);
	SIFT_CHECKF(b.dset[0] != NULL && b.dset[0]->overflow && sift_scube_equal(&a, &b),
				"copy preserves overflow state");
	initStringInfo(&wire);
	sift_scube_write(&wire, &a);
	SIFT_CHECKF(sift_scube_read(wire.data, (uint32) wire.len, &w) && w.dset[0] != NULL && w.dset[0]->overflow && sift_scube_equal(&a, &w),
				"overflow dset sentinel round-trips through wire");
	pfree(wire.data);
	{
		SiftScopeCubeAcc dst;
		uint32		sub_mask;

		sift_scube_init(&dst, shape);
		dst.row_count = 10;
		id = 1;
		sift_scube_dset_append(&dst, 0, &id, 1);
		sub_mask = sift_scube_sub_masked(&dst, &a, SIFT_SCOPE_NEED_ALL);
		SIFT_CHECKF((sub_mask & SIFT_SUB_DSETS) != 0,
					"subtracting an overflowed dset sets SIFT_SUB_DSETS");
		sift_scube_free(&dst);
	}
	sift_scube_free(&a);
	sift_scube_free(&b);
	sift_scube_free(&w);
}

int
main(void)
{
	check_key_refs_overflow();
	check_wire_group_count();
	check_null_masks();
	check_late_measures();
	check_cuts_not_kept();
	check_dset_cap_and_wire();
	return sift_check_summary();
}
