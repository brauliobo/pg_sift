#include "postgres.h"

#include "col/f1/xstamp.h"
#include "test/common/check.h"

bool
TransactionIdFollows(TransactionId a, TransactionId b)
{
	return (int32) (a - b) > 0;
}

static bool
same_stamp(SiftXStamp a, SiftXStamp b)
{
	return a.next == b.next && a.base == b.base && a.open == b.open;
}

int
main(void)
{
	static const struct
	{
		TransactionId top;
		int			n;
		TransactionId xid[2];
		SiftXStamp	want;
	} pack[] = {
		{100, 0, {0},                 {101, 0, 0}},
		{100, 1, {100},               {101, 100, 1}},
		{100, 1, {90},                {101, 90, 1}},
		{100, 2, {90, 100},           {101, 100, 0x401}},
		{100, 2, {90, 90},            {101, 90, 1}},
		{100, 2, {37, 100},           {101, 100, UINT64CONST(0x8000000000000001)}},
		{100, 2, {36, 100},           {0}},
		{0,   0, {0},                 {0}},
		{2,   0, {0},                 {0}},
		{5,   2, {PG_UINT32_MAX, 5},  {6, 5, 9}},
	};
	static const struct
	{
		SiftXStamp	a;
		SiftXStamp	b;
		SiftXStamp	want;
	} unions[] = {
		{{101, 0, 0},                              {201, 0, 0},      {201, 0, 0}},
		{{201, 0, 0},                              {101, 0, 0},      {201, 0, 0}},
		{{101, 100, 1},                            {201, 0, 0},      {201, 100, 1}},
		{{201, 0, 0},                              {101, 100, 1},    {201, 100, 1}},
		{{101, 100, 1},                            {201, 90, 1},     {201, 100, 0x401}},
		{{101, 90, 1},                             {201, 100, 1},    {201, 100, 0x401}},
		{{101, 100, 1},                            {201, 100, 1},    {201, 100, 1}},
		{{101, 100, UINT64CONST(0x8000000000000001)}, {201, 101, 1},    {0}},
		{{101, 100, UINT64CONST(0x4000000000000001)}, {201, 101, 1},    {201, 101, UINT64CONST(0x8000000000000003)}},
		{{0},                                     {101, 0, 0},      {0}},
		{{101, 100, 1},                            {0},              {0}},
		{{6, 5, 9},                               {100, 4294967290U, 1}, {100, 5, 0x109}},
		{{6, 5, 1},                               {100, 4294967200U, 1}, {0}},
	};

	for (size_t i = 0; i < lengthof(pack); i++)
		SIFT_CHECKF(same_stamp(sift_xstamp_pack(pack[i].top, pack[i].xid, pack[i].n), pack[i].want), "pack %zu", i);
	for (size_t i = 0; i < lengthof(unions); i++)
	{
		SiftXStamp	a = unions[i].a;
		bool		ok = sift_xstamp_union(&a, &unions[i].b);

		SIFT_CHECKF(ok == TransactionIdIsNormal(unions[i].want.next), "union %zu validity", i);
		SIFT_CHECKF(!ok || same_stamp(a, unions[i].want), "union %zu words", i);
	}
	return sift_check_summary();
}
