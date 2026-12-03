/*
 * agg/join/par.c - Parallel DSM coordination for Sift Hash Join (agg/join/par.h).
 */
#include "postgres.h"

#include "miscadmin.h"
#include "utils/wait_event.h"

#include "agg/join/par.h"

static uint64
jpar_buf_cap(uint64 est_build_bytes)
{
	const uint64 lim = Min((uint64) work_mem * 512, (uint64) SIFT_JPAR_MAX_DSM);

	if (est_build_bytes == 0)
		return Min((uint64) (1024 * 1024), lim);
	if (est_build_bytes > lim)
		return 0;				/* large spill: skip DSM buffer, go straight to local Grace */
	return MAXALIGN(Min(Max(est_build_bytes * 2, (uint64) (64 * 1024)), lim));
}

static inline uint8 *
jpar_data(SiftJoinParDsm *dsm)
{
	return (uint8 *) dsm + MAXALIGN(sizeof(SiftJoinParDsm));
}

static inline const uint8 *
jpar_cdata(const SiftJoinParDsm *dsm)
{
	return (const uint8 *) dsm + MAXALIGN(sizeof(SiftJoinParDsm));
}

Size
sift_jpar_dsm_estimate(uint64 est_build_bytes)
{
	return MAXALIGN(sizeof(SiftJoinParDsm)) + jpar_buf_cap(est_build_bytes);
}

void
sift_jpar_dsm_init(void *coordinate, uint64 est_build_bytes)
{
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) coordinate;

	memset(dsm, 0, MAXALIGN(sizeof(SiftJoinParDsm)));
	dsm->magic = SIFT_JPAR_MAGIC;
	pg_atomic_init_u32(&dsm->state, SJPAR_UNCLAIMED);
	ConditionVariableInit(&dsm->cv);
	pg_atomic_init_u64(&dsm->build_rows, 0);
	pg_atomic_init_u64(&dsm->probe_rows, 0);
	pg_atomic_init_u64(&dsm->spilled_bytes, 0);
	pg_atomic_init_u64(&dsm->peak_bytes, 0);
	pg_atomic_init_u32(&dsm->partitions, 0);
	pg_atomic_init_u32(&dsm->participants, 0);
	dsm->buf_cap = jpar_buf_cap(est_build_bytes);
	dsm->buf_used = 0;
	dsm->rec_count = 0;
}

void
sift_jpar_dsm_reinit(void *coordinate)
{
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) coordinate;
	const uint64 cap = dsm->buf_cap;

	memset(dsm, 0, MAXALIGN(sizeof(SiftJoinParDsm)));
	dsm->magic = SIFT_JPAR_MAGIC;
	pg_atomic_init_u32(&dsm->state, SJPAR_UNCLAIMED);
	ConditionVariableInit(&dsm->cv);
	pg_atomic_init_u64(&dsm->build_rows, 0);
	pg_atomic_init_u64(&dsm->probe_rows, 0);
	pg_atomic_init_u64(&dsm->spilled_bytes, 0);
	pg_atomic_init_u64(&dsm->peak_bytes, 0);
	pg_atomic_init_u32(&dsm->partitions, 0);
	pg_atomic_init_u32(&dsm->participants, 0);
	dsm->buf_cap = cap;
}

bool
sift_jpar_try_claim_build(SiftJoinParDsm *dsm)
{
	uint32		expected = SJPAR_UNCLAIMED;

	if (dsm == NULL || dsm->buf_cap == 0)
		return false;
	return pg_atomic_compare_exchange_u32(&dsm->state, &expected, SJPAR_BUILDING);
}

SiftJoinParState
sift_jpar_wait_build(SiftJoinParDsm *dsm)
{
	uint32		s;

	if (dsm == NULL || dsm->buf_cap == 0)
		return SJPAR_LOCAL_FALLBACK;
	ConditionVariablePrepareToSleep(&dsm->cv);
	for (;;)
	{
		s = pg_atomic_read_u32(&dsm->state);
		if (s == SJPAR_SHARED_READY || s == SJPAR_LOCAL_FALLBACK)
			break;
		ConditionVariableSleep(&dsm->cv, PG_WAIT_EXTENSION);
	}
	ConditionVariableCancelSleep();
	pg_read_barrier();
	return (SiftJoinParState) s;
}

bool
sift_jpar_buf_append(SiftJoinParDsm *dsm, const void *key, uint32 klen, bool key_null,
					 const void *payload, uint32 plen)
{
	const uint64 need = MAXALIGN(sizeof(SiftJoinParRec) + (uint64) klen + (uint64) plen);
	uint8	   *dst;
	SiftJoinParRec hdr = {.klen = klen, .plen = plen, .key_null = key_null ? 1 : 0};

	if (dsm == NULL || dsm->buf_used + need > dsm->buf_cap)
		return false;
	dst = jpar_data(dsm) + dsm->buf_used;
	memcpy(dst, &hdr, sizeof(hdr));
	if (klen > 0)
		memcpy(dst + sizeof(hdr), key, klen);
	if (plen > 0)
		memcpy(dst + sizeof(hdr) + klen, payload, plen);
	dsm->buf_used += need;
	dsm->rec_count++;
	return true;
}

void
sift_jpar_publish(SiftJoinParDsm *dsm, bool shared_ok)
{
	if (dsm == NULL)
		return;
	pg_write_barrier();
	pg_atomic_write_u32(&dsm->state, shared_ok ? SJPAR_SHARED_READY : SJPAR_LOCAL_FALLBACK);
	ConditionVariableBroadcast(&dsm->cv);
}

void
sift_jpar_replay_into(const SiftJoinParDsm *dsm, SiftGraceJoin *gj)
{
	const uint8 *base = jpar_cdata(dsm);
	uint64		off = 0;

	for (uint64 i = 0; i < dsm->rec_count && off < dsm->buf_used; i++)
	{
		SiftJoinParRec hdr;
		const uint8 *key;
		const uint8 *pay;

		CHECK_FOR_INTERRUPTS();
		memcpy(&hdr, base + off, sizeof(hdr));
		key = base + off + sizeof(hdr);
		pay = key + hdr.klen;
		sift_gjoin_build(gj, key, hdr.klen, hdr.key_null != 0, pay, hdr.plen);
		off += MAXALIGN(sizeof(SiftJoinParRec) + (uint64) hdr.klen + (uint64) hdr.plen);
	}
}

static void
atomic_max_u64(pg_atomic_uint64 *dst, uint64 val)
{
	uint64		cur = pg_atomic_read_u64(dst);

	while (val > cur && !pg_atomic_compare_exchange_u64(dst, &cur, val))
		;
}

static void
atomic_max_u32(pg_atomic_uint32 *dst, uint32 val)
{
	uint32		cur = pg_atomic_read_u32(dst);

	while (val > cur && !pg_atomic_compare_exchange_u32(dst, &cur, val))
		;
}

void
sift_jpar_record_stats(SiftJoinParDsm *dsm, const SiftGraceStats *st, bool is_builder)
{
	if (dsm == NULL)
		return;
	pg_atomic_fetch_add_u32(&dsm->participants, 1);
	if (is_builder)
		atomic_max_u64(&dsm->build_rows, st->build_rows);
	pg_atomic_fetch_add_u64(&dsm->probe_rows, st->probe_rows);
	pg_atomic_fetch_add_u64(&dsm->spilled_bytes, st->spilled_bytes);
	atomic_max_u64(&dsm->peak_bytes, st->peak_bytes);
	atomic_max_u32(&dsm->partitions, st->partitions);
}

void
sift_jpar_read_stats(const SiftJoinParDsm *dsm, SiftGraceStats *out)
{
	if (dsm == NULL)
		return;
	out->build_rows = pg_atomic_read_u64(&((SiftJoinParDsm *) dsm)->build_rows);
	out->probe_rows = pg_atomic_read_u64(&((SiftJoinParDsm *) dsm)->probe_rows);
	out->spilled_bytes = pg_atomic_read_u64(&((SiftJoinParDsm *) dsm)->spilled_bytes);
	out->peak_bytes = pg_atomic_read_u64(&((SiftJoinParDsm *) dsm)->peak_bytes);
	out->partitions = pg_atomic_read_u32(&((SiftJoinParDsm *) dsm)->partitions);
}
