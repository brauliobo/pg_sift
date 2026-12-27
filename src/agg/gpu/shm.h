/*
 * agg/gpu/shm.h - the persistent GPU worker (agg/gpu/worker.c) and the segment of dynamic shared memory every backend talks to it through.
 *
 * One background worker owns the one device and its cache of decoded chunks for the whole server; it is registered by the first backend that needs it (never when sift.gpu = off: no
 * segment, no worker, no library of the driver is loaded) and ends after SIFT_GPU_IDLE_US without a job. A backend claims one of SIFT_GPU_SLOTS slots, writes its job (the chunks the device
 * lacks, the granule table, the program) into the staging area of the slot, wakes the worker by its latch and waits, in slices that check for interrupts, until the slot says done; the
 * answer comes back in the same staging area. A backend whose worker is gone, or cannot be had, runs the scan on the CPU, or (sift.gpu = on) on a device of its own.
 */
#ifndef SIFT_AGG_GPU_SHM_H
#define SIFT_AGG_GPU_SHM_H

#include "postgres.h"

#include "port/atomics.h"
#include "storage/procnumber.h"

#include "agg/vk/vk.h"

#define SIFT_GPU_SHM_NAME			"sift_gpu_shm"
#define SIFT_GPU_SLOTS				8
/* MEM[MEM-VK-02]: SiftGpuShm staging DSM (SIFT_GPU_SLOTS * 4MiB = 32MiB of pinned shared memory, pages of idle slots dropped from the worker; was 4 * 16MiB) */
#define SIFT_GPU_STAGE_BYTES		((Size) 4 << 20)

/* The SiftVkJob without its pointers; the arrays are at these offsets of the staging area */
typedef struct SiftGpuWireJob
{
	SiftVkMode	mode;
	uint32		ncols;
	uint32		ngran;
	uint32		nchunks;
	uint32		nops;
	uint32		npool;
	uint32		where_slot;
	uint32		nkeys;
	uint8		key_reg[SIFT_VK_MAXKEYS];
	uint32		naggs;
	SiftVkAgg	agg[SIFT_VK_MAXAGGS];
	int64		dense_kmin[2];
	uint32		dense_span[2];
	uint64		est_groups;
	uint64		tables;
	SiftVkFinish finish;
	bool		partial;
	SiftVkTopk	topk;
	uint32		topn_k;
	bool		topn_desc;
	bool		topn_nulls;
	bool		sort_float;
	uint32		sort_reg;
	uint32		max_cand;
	uint64		host_budget;
	SiftVkTabKey tab;
	uint64		chunk_off;
	uint64		gran_off;
	uint64		ops_off;
	uint64		pool_off;
	uint64		wire_bytes;
} SiftGpuWireJob;

/* Wire bytes of one granule's fixed metadata: header (80), chunk headers (ncols * 88), optional dead bitmap (1024) */

typedef struct SiftGpuSlot
{
	pg_atomic_uint64 word;		/* generation << 32 | SiftGpuSlotState */
	pg_atomic_uint32 cancelled;	/* the generation whose backend left: the worker drops the job and frees the slot */
	uint32		owner_gen;		/* the generation owner_pid is of, written after it */
	int32		owner_pid;
	ProcNumber	owner_procno;
	uint32		kind;			/* SiftGpuReqKind */
	uint32		cache_mb;		/* what sift.gpu_cache_mb and sift.gpu_device were in the backend: the worker follows them when no job runs */
	bool		software;		/* sift.gpu = on: a software device may serve the job */
	char		device[64];
	uint32		nkeys;			/* REQ_RESIDENT */
	uint64		tables;			/* REQ_RESIDENT: SiftVkJob.tables */
	SiftGpuWireJob job;
	uint32		status;			/* SiftVkStatus or SIFT_GPU_NEED_BYTES */
	SiftVkResult res;			/* its pointers mean nothing here: acc and cand are at the start of the staging area */
	uint64		acc_bytes;
	uint64		cand_bytes;
	char		error[160];
} SiftGpuSlot;

typedef struct SiftGpuShm
{
	uint32		magic;
	uint32		version;
	pg_atomic_uint32 worker_state;	/* SiftGpuWorkerState */
	ProcNumber	worker_procno;
	pg_atomic_uint32 worker_pid;
	pg_atomic_uint64 heartbeat_us;
	pg_atomic_uint64 failed_at_us;
	pg_atomic_uint64 host_bytes;	/* the host memory the device layer holds (sift_vk_set_account) */
	pg_atomic_uint32 caps_seq;	/* odd while the worker writes caps: a backend copies them again until the sequence is even and has not moved */
	SiftVkCaps	caps;
	char		last_error[160];
	SiftGpuSlot slot[SIFT_GPU_SLOTS];
} SiftGpuShm;

#define SIFT_GPU_SHM_BYTES	(TYPEALIGN(64, sizeof(SiftGpuShm)) + (Size) SIFT_GPU_SLOTS * SIFT_GPU_STAGE_BYTES)

#endif							/* SIFT_AGG_GPU_SHM_H */
