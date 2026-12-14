#include "core/store/fold.h"
#include "test/common/check.h"

static const char *
apply(void *work, const void *batch, int sign, void *ctx)
{
	*(int *) work += sign * *(const int *) batch;
	return sign == *(int *) ctx ? "rejected" : NULL;
}

static void
release(void *value)
{
	*(int *) value = -1;
}

int
main(void)
{
	const SiftDeltaFoldOps ops = {sizeof(int), apply, release};

	for (int mask = 0; mask < 256; mask++)
		for (int fail = -1; fail <= 1; fail++)
		{
			int			total = 0, visible = 0, before = 0, after = 0, work;
			const char *reason;

			for (int i = 0; i < 8; i++)
			{
				total += i;
				visible += (mask >> i) & 1 ? 2 * i : i;
				if ((mask >> i) & 1)
				{
					before += i;
					after += 2 * i;
				}
			}
			work = total;
			reason = sift_delta_fold(&ops, &total, &work, &before, &after, &fail);
			SIFT_CHECK((reason != NULL) == (fail != 0));
			SIFT_CHECK(total == (fail ? 28 : visible));
			SIFT_CHECK(work == (fail ? -1 : visible));
		}
	return 0;
}
