/*
 * test/unit/table/f2/lock/mx_lowered.c - a lock request that is not granted after all takes its member out of the MultiXactId of the holders past the room of the entry, or lowers it to
 * the mode the (sub)transaction held before (table/f2/lock/mxid.c, sift_mx_lowered): the other members stay, and a MultiXactId left with none is no MultiXactId (R2-B4-11).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"

#include "table/f2/lock/mxid.c"

#define MX			500
#define MADE		600
#define ME			100

static MultiXactMember made[8];
static int	nmade = -1;

MultiXactId
MultiXactIdCreateFromMembers(int nmembers, MultiXactMember *members)
{
	nmade = nmembers;
	memcpy(made, members, sizeof(MultiXactMember) * nmembers);
	return MADE;
}

void
MultiXactIdSetOldestMember(void)
{
}

static bool
made_has(TransactionId xid, MultiXactStatus status)
{
	for (int i = 0; i < nmade; i++)
		if (made[i].xid == xid && made[i].status == status)
			return true;
	return false;
}

typedef struct LowerCase
{
	int			keep;
	MultiXactId want;
	int			nwant;
} LowerCase;

int
main(void)
{
	MultiXactMember members[] = {{200, MultiXactStatusForShare}, {ME, MultiXactStatusForUpdate}, {300, MultiXactStatusForKeyShare}};
	SiftMxMembers s = {.mx = MX,.members = members,.n = lengthof(members)};
	SiftMxMembers alone = {.mx = MX,.members = &members[1],.n = 1};
	static const LowerCase cases[] = {{-1, MADE, 2}, {LockTupleKeyShare, MADE, 3}, {LockTupleExclusive, MX, -1}};

	for (int i = 0; i < (int) lengthof(cases); i++)
	{
		MultiXactId got;

		nmade = -1;
		got = sift_mx_lowered(&s, ME, cases[i].keep);
		SIFT_CHECKF(got == cases[i].want && nmade == cases[i].nwant, "keep %d: MultiXactId %u of %d members, want %u of %d", cases[i].keep, got, nmade, cases[i].want, cases[i].nwant);
		SIFT_CHECKF(nmade < 0 || (made_has(200, MultiXactStatusForShare) && made_has(300, MultiXactStatusForKeyShare) && !made_has(ME, MultiXactStatusForUpdate)),
					"keep %d: the other members went or the member kept its mode", cases[i].keep);
		SIFT_CHECKF(cases[i].keep != LockTupleKeyShare || made_has(ME, MultiXactStatusForKeyShare), "the member did not go back to KEY SHARE");
	}
	nmade = -1;
	SIFT_CHECKF(sift_mx_lowered(&s, 999, -1) == MX && nmade < 0, "a transaction that is no member changed the MultiXactId");
	SIFT_CHECKF(sift_mx_lowered(&alone, ME, -1) == InvalidMultiXactId && nmade < 0, "the last member left a MultiXactId");
	return sift_check_summary();
}
