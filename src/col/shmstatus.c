/*
 * col/shmstatus.c - sift.shared_memory(): the tables of the dynamic shared memory directory
 * (core/shm/dsmreg.c) and why one is not shared.
 */
#include "postgres.h"

#include <ctype.h>

#include "funcapi.h"
#include "storage/spin.h"
#include "utils/builtins.h"

#include "core/inspect.h"
#include "core/shm/dsmreg.h"

PG_FUNCTION_INFO_V1(sift_shared_memory);
PG_FUNCTION_INFO_V1(sift_shared_memory_pools);
PG_FUNCTION_INFO_V1(sift_shared_memory_pools_visible);

#define NOTES_NAME		"sift_shm_notes_1"
#define NOTES_MAX		24
#define NOTE_REASON_LEN	200

typedef struct ShmNote
{
	char		name[SIFT_DSM_NAME_LEN];
	char		reason[NOTE_REASON_LEN];
} ShmNote;

typedef struct ShmNotes
{
	slock_t		mutex;
	int			n;
	ShmNote		note[NOTES_MAX];
} ShmNotes;

static void
notes_init(SIFT_DSM_INIT_ARGS)
{
	ShmNotes   *s = ptr;

	memset(s, 0, sizeof(*s));
	SpinLockInit(&s->mutex);
}

bool
sift_shm_first(const char *name, const char *reason)
{
	ShmNotes   *s = sift_dsm_try(NOTES_NAME, sizeof(ShmNotes), notes_init);
	bool		first = true;
	int			i;

	if (s == NULL)
		return true;
	SpinLockAcquire(&s->mutex);
	for (i = 0; i < s->n && strcmp(s->note[i].name, name) != 0; i++)
		;
	if (i < s->n)
		first = strcmp(s->note[i].reason, reason) != 0;
	if (i < NOTES_MAX)
	{
		strlcpy(s->note[i].name, name, sizeof(s->note[i].name));
		strlcpy(s->note[i].reason, reason, sizeof(s->note[i].reason));
		s->n = Max(s->n, i + 1);
	}
	SpinLockRelease(&s->mutex);
	return first;
}

/* Strip layout version numbers (sift_col_wbuf_arena_4_seg3 -> sift_col_wbuf_arena_seg3). */
static void
display_name(const char *table, char *out, Size len)
{
	const char *p;

	for (p = table; *p; p++)
		if (*p == '_' && isdigit((unsigned char) p[1]))
		{
			const char *q = p + 1;

			while (isdigit((unsigned char) *q))
				q++;
			if (*q == '\0' || strncmp(q, "_seg", 4) == 0)
				break;
		}
	if (*p == '\0')
		strlcpy(out, table, len);
	else
	{
		const char *q = p + 1;

		while (isdigit((unsigned char) *q))
			q++;
		snprintf(out, len, "%.*s%s", (int) (p - table), table, q);
	}
}

static int
notes_copy(ShmNote *copy)
{
	ShmNotes   *notes = sift_dsm_find(NOTES_NAME, NULL);
	int			n = 0;

	if (notes != NULL)
	{
		SpinLockAcquire(&notes->mutex);
		n = notes->n;
		memcpy(copy, notes->note, n * sizeof(ShmNote));
		SpinLockRelease(&notes->mutex);
	}
	return n;
}

Datum
sift_shared_memory(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	ShmNote		copy[NOTES_MAX];
	int			ncopy;
	bool		listed[NOTES_MAX] = {false};
	char		table[SIFT_DSM_NAME_LEN];
	uint64		size;

	sift_require_stats_reader("sift.shared_memory()");
	InitMaterializedSRF(fcinfo, 0);
	ncopy = notes_copy(copy);
	for (int i = 0; sift_dsm_list(i, table, &size); i++)
	{
		char		name[SIFT_DSM_NAME_LEN];
		Datum		v[8] = {0};
		bool		nulls[8] = {false, true, false, true, true, true, false, false};
		const char *reason = NULL;

		if (table[0] == '\0' || strcmp(table, NOTES_NAME) == 0)
			continue;
		display_name(table, name, sizeof(name));
		for (int j = 0; j < ncopy; j++)
			if (strcmp(copy[j].name, table) == 0)
			{
				reason = copy[j].reason;
				listed[j] = true;
			}
		v[0] = CStringGetTextDatum(name);
		v[2] = Int64GetDatum((int64) size);
		v[6] = BoolGetDatum(true);
		nulls[7] = reason == NULL;
		if (reason != NULL)
			v[7] = CStringGetTextDatum(reason);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	for (int j = 0; j < ncopy; j++)
	{
		char		name[SIFT_DSM_NAME_LEN];
		Datum		v[8] = {0};
		bool		nulls[8] = {false, true, true, true, true, true, false, false};

		if (listed[j])
			continue;
		display_name(copy[j].name, name, sizeof(name));
		v[0] = CStringGetTextDatum(name);
		v[6] = BoolGetDatum(false);
		v[7] = CStringGetTextDatum(copy[j].reason);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	return (Datum) 0;
}

/* No shared cache pools remain; pg_sift relies on PostgreSQL shared_buffers and backend-local caches. */
Datum
sift_shared_memory_pools(PG_FUNCTION_ARGS)
{
	sift_require_stats_reader("sift.shared_memory_pools()");
	InitMaterializedSRF(fcinfo, 0);
	return (Datum) 0;
}

Datum
sift_shared_memory_pools_visible(PG_FUNCTION_ARGS)
{
	InitMaterializedSRF(fcinfo, 0);
	return (Datum) 0;
}
