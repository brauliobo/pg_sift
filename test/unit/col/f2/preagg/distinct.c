/*
 * test/unit/col/f2/preagg/distinct.c - col/f2/preagg/distinct.c: an integer set of distinct values reads back as written at every size up to
 * SIFT_PAG_DIST_PACKED_MAX, and taking the values of deleted rows from it (sift_preagg_distinct_retract) leaves exactly the set a build of the
 * rows left writes, byte for byte, over random sequences of deletions checked against a multiset, with exact multiplicities of any size;
 * values not in the set, or taken more often than they are held, refuse; in a set of the older 2-bit layout a value held three times or
 * more keeps an unknown multiplicity after a take, which the result says.
 */
#include "postgres.h"

#include "col/f2/preagg/ffi.h"
#include "test/common/testrng.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

typedef struct Member
{
	int64		value;
	uint32		count;			/* rows holding the value */
	bool		touched;		/* a 2-bit set held it three times or more: its multiplicity is not known */
} Member;

static uint64 rng = 0x5eed;

static uint32
rnd(uint32 n)
{
	return (uint32) (sift_splitmix_next(&rng) % n);
}

static int
member_cmp(const void *a, const void *b)
{
	const Member *x = a,
			   *y = b;

	return (x->value > y->value) - (x->value < y->value);
}

/* n members, ascending: dense runs or values spread over all of int64, multiplicities mostly 1 to 5, some up to 300 */
static Member *
random_members(uint32 n)
{
	Member	   *m = palloc0_array(Member, n);
	const bool	spread = rnd(3) == 0;
	int64		at = (int64) rnd(1000) - 500;

	for (uint32 i = 0; i < n; i++)
	{
		at += spread ? (int64) (sift_splitmix_next(&rng) >> 20) + 1 : 1 + rnd(3);
		m[i] = (Member) {.value = spread && i == 0 ? -at : at,.count = 1 + (rnd(4) == 0 ? rnd(5) : 0) + (rnd(64) == 0 ? rnd(300) : 0)};
	}
	qsort(m, n, sizeof(*m), member_cmp);
	return m;
}

/* The set a build of the rows writes: one add a row, in shuffled order */
static SiftPreaggDistRef
build(SiftPartBuf *buf, const Member *m, uint32 n)
{
	SiftPreaggDistinct set = {.packed = n > SIFT_PAG_DIST_LIST_MAX || rnd(2) == 0};
	uint32		rows = 0;
	int64	   *order;

	for (uint32 i = 0; i < n; i++)
		rows += m[i].count;
	order = palloc_array(int64, Max(rows, 1));
	rows = 0;
	for (uint32 i = 0; i < n; i++)
		for (uint32 c = 0; c < m[i].count; c++)
			order[rows++] = m[i].value;
	for (uint32 i = rows; i > 1; i--)
	{
		const uint32 j = rnd(i);
		const int64 t = order[i - 1];

		order[i - 1] = order[j];
		order[j] = t;
	}
	for (uint32 i = 0; i < rows; i++)
		sift_preagg_distinct_add(&set, order[i], NULL, 1);
	pfree(order);
	return sift_preagg_distinct_write(buf, &set, NULL);
}

static const uint8 *
bytes_of(const SiftPartBuf *buf, const SiftPreaggDistRef *ref)
{
	return ref->len > 0 ? (const uint8 *) buf->data + ref->off : NULL;
}

/* The set holds exactly the members, each with its multiplicity */
static bool
holds(const SiftPreaggDistRef *ref, const uint8 *bytes, const Member *m, uint32 n)
{
	SiftPreaggDistIter it;
	uint32		i = 0;
	int64		v;
	uint32		mult;

	if (n == 0)
		return ref->mode == SIFT_PDIST_EMPTY;
	if (!sift_preagg_dist_iter_init(&it, ref, bytes))
		return false;
	while (sift_preagg_dist_iter_next(&it, &v, &mult))
		if (i == n || v != m[i].value || mult != (m[i].touched ? SIFT_PDIST_MULT_SAT : m[i].count))
			return false;
		else
			i++;
	return !it.bad && i == n && sift_preagg_distinct_unpack(ref, bytes, NULL, NULL, 0) == 1;
}

static bool
same_set(const SiftPartBuf *a, const SiftPreaggDistRef *ra, const SiftPartBuf *b, const SiftPreaggDistRef *rb)
{
	if (ra->mode != rb->mode || ra->count != rb->count || ra->len != rb->len)
		return false;
	if (ra->len == 0)
		return ra->off == rb->off || ra->mode == SIFT_PDIST_EMPTY;
	return memcmp(bytes_of(a, ra), bytes_of(b, rb), ra->len) == 0;
}

static int
i64_cmp(const void *a, const void *b)
{
	const int64 x = *(const int64 *) a,
				y = *(const int64 *) b;

	return (x > y) - (x < y);
}

/*
 * One deletion of random rows: the values taken by the rows, once each, against the multiset m. One time in sixteen it also takes a value
 * the set does not hold, or one more time than its multiplicity allows, and the take must refuse and leave m alone.
 */
static void
delete_rows(SiftPartBuf *cur, SiftPreaggDistRef *ref, Member *m, uint32 *n)
{
	uint32	   *k = palloc0_array(uint32, *n);
	const uint32 bad = rnd(16) == 0 ? 1 + rnd(2) : 0;
	const uint32 over = bad == 2 ? rnd(*n) : 0;
	int64	   *taken = palloc_array(int64, 2 * 8 + 1 + (bad == 2 ? m[over].count + 1 : 0));
	uint32		nt = 0;
	bool		sat = false;
	bool		ok;
	SiftPartBuf out = {0};
	SiftPreaggDistRef kept;
	uint32		live = 0;

	for (uint32 pick = 1 + rnd(Min(*n, 8)); pick > 0; pick--)
	{
		const uint32 i = rnd(*n);
		const uint32 room = m[i].count - k[i];
		const uint32 take = room == 0 ? 0 : 1 + rnd(Min(room, 2));

		for (uint32 c = 0; c < take; c++)
			taken[nt++] = m[i].value;
		k[i] += take;
	}
	if (bad == 1)
		taken[nt++] = m[*n - 1].value + 1;
	else if (bad == 2)
		for (uint32 c = k[over]; c <= m[over].count; c++)
			taken[nt++] = m[over].value;
	qsort(taken, nt, sizeof(int64), i64_cmp);
	ok = sift_preagg_distinct_retract(&out, ref, bytes_of(cur, ref), taken, nt, &kept, &sat);
	SIFT_CHECKF(ok == (bad == 0), "a take %s", bad == 1 ? "of a value not held must refuse" : bad == 2 ? "past a multiplicity must refuse" : "of held rows applies");
	if (ok && bad == 0)
	{
		SiftPartBuf fresh = {0};
		SiftPreaggDistRef rebuilt;

		for (uint32 i = 0; i < *n; i++)
		{
			m[i].count -= k[i];
			if (m[i].count > 0)
				m[live++] = m[i];
		}
		*n = live;
		rebuilt = build(&fresh, m, *n);
		SIFT_CHECKF(!sat, "a take from a set of exact multiplicities leaves them exact");
		SIFT_CHECKF(holds(&kept, bytes_of(&out, &kept), m, *n), "the set left holds the rows left (%u values)", *n);
		SIFT_CHECKF(same_set(&out, &kept, &fresh, &rebuilt), "the set left is the set a build of the rows left writes (%u values)", *n);
		*cur = out;
		*ref = kept;
	}
	pfree(taken);
	pfree(k);
}

/* Deletes random rows until the set is empty */
static void
delete_sequence(uint32 size)
{
	Member	   *m = random_members(size);
	SiftPartBuf cur = {0};
	SiftPreaggDistRef ref = build(&cur, m, size);
	uint32		n = size;

	SIFT_CHECKF(holds(&ref, bytes_of(&cur, &ref), m, n), "size %u: a built set reads back", size);
	for (int round = 0; n > 0 && round < 64; round++)
		delete_rows(&cur, &ref, m, &n);
	pfree(m);
}

/* A list of the older 2-bit layout: values, then multiplicities 1, 2 and 3 for three or more */
static void
test_list_layout(void)
{
	uint8		bytes[3 * sizeof(int64) + 1];
	const int64 vals[] = {-5, 7, 11};
	const SiftPreaggDistRef ref = {.len = sizeof(bytes),.mode = SIFT_PDIST_I64_LIST,.count = 3};
	const int64 keep_one[] = {7, 11, 11};
	const int64 three[] = {11, 11, 11};
	const int64 absent[] = {8};
	SiftPartBuf out = {0};
	SiftPreaggDistRef kept;
	bool		sat = false;
	Member		left[] = {{-5, 1}, {7, 1}, {11, 3, true}};

	memcpy(bytes, vals, sizeof(vals));
	bytes[sizeof(vals)] = 1 | (2 << 2) | (3 << 4);
	SIFT_CHECK(sift_preagg_distinct_retract(&out, &ref, bytes, keep_one, lengthof(keep_one), &kept, &sat) && sat &&
			   holds(&kept, bytes_of(&out, &kept), left, lengthof(left)));
	SIFT_CHECK(!sift_preagg_distinct_retract(&out, &ref, bytes, three, lengthof(three), &kept, &sat));
	SIFT_CHECK(!sift_preagg_distinct_retract(&out, &ref, bytes, absent, lengthof(absent), &kept, &sat));
}

/* A single int32 value is inline while its multiplicity is below the 2-bit code 3, else a counted set; counts past one byte round trip */
static void
test_single(void)
{
	Member		twice[] = {{-7, 2}};
	Member		thrice[] = {{-7, 3}};
	Member		many[] = {{5, 300}, {9, 1}};
	const int64 one[] = {-7};
	SiftPartBuf buf = {0},
				out = {0};
	SiftPreaggDistRef ref = build(&buf, twice, 1),
				kept;
	bool		sat = false;

	SIFT_CHECK(ref.mode == SIFT_PDIST_INLINE_I64 && ref.count == 2 && holds(&ref, NULL, twice, 1));
	ref = build(&buf, thrice, 1);
	SIFT_CHECK(ref.mode == SIFT_PDIST_I64_COUNTED && holds(&ref, bytes_of(&buf, &ref), thrice, 1));
	SIFT_CHECK(sift_preagg_distinct_retract(&out, &ref, bytes_of(&buf, &ref), one, 1, &kept, &sat) && !sat &&
			   kept.mode == SIFT_PDIST_INLINE_I64 && kept.count == 2);
	ref = build(&buf, many, 2);
	SIFT_CHECK(ref.mode == SIFT_PDIST_I64_COUNTED && holds(&ref, bytes_of(&buf, &ref), many, 2));
}

/* The last value leaves an empty set; one value outside int32 stays a packed set */
static void
test_edges(void)
{
	Member		wide[] = {{INT64_C(1) << 40, 1}, {(INT64_C(1) << 40) + 1, 1}};
	const int64 first[] = {INT64_C(1) << 40};
	const int64 second[] = {(INT64_C(1) << 40) + 1};
	SiftPartBuf buf = {0},
				out = {0},
				last = {0};
	SiftPreaggDistRef ref = build(&buf, wide, 2),
				kept,
				gone;
	bool		sat = false;

	SIFT_CHECK(sift_preagg_distinct_retract(&out, &ref, bytes_of(&buf, &ref), first, 1, &kept, &sat) && !sat &&
			   kept.mode == SIFT_PDIST_I64_DELTA_C && holds(&kept, bytes_of(&out, &kept), &wide[1], 1));
	SIFT_CHECK(sift_preagg_distinct_retract(&last, &kept, bytes_of(&out, &kept), second, 1, &gone, &sat) && gone.mode == SIFT_PDIST_EMPTY && last.len == 0);
}

int
main(void)
{
	static const uint32 sizes[] = {1, 2, 3, 63, 64, 65, 255, 256, 1000, SIFT_PAG_DIST_PACKED_MAX};

	pgshim_keep();
	test_list_layout();
	test_single();
	test_edges();
	for (int s = 0; s < lengthof(sizes); s++)
		for (int trial = 0; trial < 8; trial++)
			delete_sequence(sizes[s]);
	printf("distinct sets: round trip to 8192 values with exact multiplicities, retraction equals a rebuild of the rows left\n");
	return sift_check_summary();
}
