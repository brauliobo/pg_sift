/*
 * col/f2/cube/native_v3.c - Format 2.3 native partition-local ScopeRootV3
 * directory, generation runs, emission, and route lookup
 * (SEC_SCOPE_PART_DIR 0x041C, SEC_SCOPE_PART_CUBES 0x041D,
 *  SEC_SCOPE_KEY_PART_ROUTE 0x0422).
 */
/* check-memory: allow-allocs partition directory and stream descriptors follow relation partition count */
#include "core/host.h"

#include "core/bounds.h"
#include "core/cmp.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/native_v3.h"

typedef struct V3PartOrder
{
	uint64		part_id;
	uint32		orig_idx;
} V3PartOrder;

typedef struct V3PartCollector
{
	SiftScopePartMapEntry *parts;
	uint64	   *owners;
	uint32		nparts;
	uint32		cap;
	bool		collecting_owners;
} V3PartCollector;

static uint32
v3_crc32c_update(uint32 crc, const void *data, uint64 len)
{
	const uint8 *p = (const uint8 *) data;

	sift_phase_visit(sift_resource_id(scope_native_v3, crc32c_update_visits, count));

	for (uint64 i = 0; i < len; i++)
	{
		crc ^= p[i];
		for (int b = 0; b < 8; b++)
			crc = (crc & 1U) ? (crc >> 1) ^ 0x82F63B78U : (crc >> 1);
	}
	return crc;
}

uint32
sift_v3_part_dir_crc(const char *buf, uint64 len)
{
	uint32		crc = 0xFFFFFFFFU;

	if (len < sizeof(ScopeRootV3))
		return 0;
	crc = v3_crc32c_update(crc, buf, offsetof(ScopeRootV3, crc32c));
	if (len > sizeof(ScopeRootV3))
		crc = v3_crc32c_update(crc, buf + sizeof(ScopeRootV3), len - sizeof(ScopeRootV3));
	return crc ^ 0xFFFFFFFFU;
}

static uint64
v3_runs_base_off(const SiftScopeMeta *m)
{
	return m->root_v3.directory_off + m->root_v3.npartitions * sizeof(ScopePartitionV3);
}

static int
v3_part_order_cmp(const void *a, const void *b)
{
	const V3PartOrder *x = a,
			   *y = b;

	if (x->part_id != y->part_id)
		return x->part_id < y->part_id ? -1 : 1;
	return x->orig_idx < y->orig_idx ? -1 : x->orig_idx > y->orig_idx;
}

bool
sift_v3_build_part_dir_buf(const SiftScopePartMapEntry *parts, const uint64 *owners,
						   const uint32 *phys_first, uint32 nparts, uint64 owner_gen, uint64 epoch,
						   uint16 root_flags, const ScopeStreamV3 *streams,
						   uint32 nstreams, StringInfo out)
{
	ScopeRootV3 root = {0};
	V3PartOrder *ord = NULL;
	ScopePartitionV3 *pdirs = NULL;
	ScopeGenerationRunV3 *runs = NULL;
	uint64		npartitions = 0,
				live_granules = 0;
	uint64		runs_off;
	uint32		run_pos = 0;
	const int	start = out->len;

	sift_phase_visit(sift_resource_id(scope_native_v3, build_part_dir_visits, count));
	if (nparts > 0)
	{
		ord = palloc(sizeof(*ord) * nparts);
		for (uint32 i = 0; i < nparts; i++)
		{
			ord[i] = (V3PartOrder) {.part_id = owners[i], .orig_idx = i};
			if (parts[i].part_gen != 0)
				live_granules += parts[i].ngranules;
		}
		qsort(ord, nparts, sizeof(*ord), v3_part_order_cmp);
		for (uint32 i = 0; i < nparts; i++)
			if (i == 0 || ord[i].part_id != ord[i - 1].part_id)
				npartitions++;
		pdirs = palloc0(sizeof(*pdirs) * npartitions);
		runs = palloc0(sizeof(*runs) * nparts);
	}
	runs_off = sizeof(ScopeRootV3) + npartitions * sizeof(ScopePartitionV3);
	for (uint32 i = 0, p = 0; i < nparts;)
	{
		uint32		j = i;

		pdirs[p].partition_id = ord[i].part_id;
		pdirs[p].generation_runs_off = runs_off + (uint64) run_pos * sizeof(ScopeGenerationRunV3);
		while (j < nparts && ord[j].part_id == ord[i].part_id)
		{
			const SiftScopePartMapEntry *pe = &parts[ord[j].orig_idx];

			runs[run_pos++] = (ScopeGenerationRunV3) {
				.local_base = pe->base_granule_idx,
				.part_gen = pe->part_gen,
				.physical_first = phys_first != NULL ? phys_first[ord[j].orig_idx] : 0,
				.granule_count = pe->ngranules
			};
			j++;
		}
		pdirs[p].generation_runs_count = (uint64) (j - i);
		p++;
		i = j;
	}
	root = (ScopeRootV3) {
		.magic = SIFT_SCOPE_ROOT_V3_MAGIC,
		.version = SIFT_SCOPE_ROOT_V3_VER,
		.flags = root_flags,
		.owner_gen = owner_gen,
		.epoch = epoch,
		.live_granules = live_granules,
		.directory_off = sizeof(ScopeRootV3),
		.npartitions = npartitions,
		.nstreams = nstreams,
		.crc32c = 0,
		.reserved = 0
	};
	appendBinaryStringInfo(out, (const char *) &root, sizeof(root));
	if (npartitions > 0)
		appendBinaryStringInfo(out, (const char *) pdirs, (int) (npartitions * sizeof(*pdirs)));
	if (nparts > 0)
		appendBinaryStringInfo(out, (const char *) runs, (int) (nparts * sizeof(*runs)));
	if (nstreams > 0 && streams != NULL)
		appendBinaryStringInfo(out, (const char *) streams, (int) (nstreams * sizeof(*streams)));
	root.crc32c = sift_v3_part_dir_crc(out->data + start, (uint64) (out->len - start));
	memcpy(out->data + start, &root, sizeof(root));
	if (ord != NULL)
		pfree(ord);
	if (pdirs != NULL)
		pfree(pdirs);
	if (runs != NULL)
		pfree(runs);
	return true;
}

static void
v3_collect_append(void *arg, const void *bytes, uint64 n)
{
	V3PartCollector *c = arg;
	const Size	esz = c->collecting_owners ? sizeof(uint64) : sizeof(SiftScopePartMapEntry);
	const uint32 add = (uint32) (n / esz);

	if (add == 0)
		return;
	sift_phase_visit(sift_resource_id(scope_native_v3, collect_append_visits, count));
	SIFT_INVARIANT(c->nparts + add <= c->cap, "scope v3 part collector overflow (%u + %u > %u)",
				   c->nparts, add, c->cap);
	if (c->collecting_owners)
		memcpy(c->owners + c->nparts, bytes, (Size) add * esz);
	else
		memcpy(c->parts + c->nparts, bytes, (Size) add * esz);
	c->nparts += add;
}

void
sift_v3_emit_part_dir(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec,
					  const SiftEmit *em, const SiftScopeMetaHeader *hdr)
{
	const SiftScopePartMapEntry *parts = em->parts;
	const uint64 *owners = em->part_owners;
	V3PartCollector col = {0};
	StringInfoData buf;
	ScopeStreamV3 streams[2];
	uint32		nstreams = 0;
	SiftScopePartContribHdr pchdr = {0};
	uint64		s;

	if (em->source != NULL)
	{
		SiftScopeWrite cw = {.append = v3_collect_append, .arg = &col};

		sift_phase_visit(sift_resource_id(scope_native_v3, emit_part_dir_visits, count));

		col.cap = Max(hdr->nparts, 1);
		col.parts = palloc(sizeof(*col.parts) * col.cap);
		col.owners = palloc(sizeof(*col.owners) * col.cap);
		col.collecting_owners = false;
		em->source->write(em->source->arg, &cw);
		col.nparts = 0;
		col.collecting_owners = true;
		em->source->write_owners(em->source->arg, &cw);
		parts = col.parts;
		owners = col.owners;
	}
	if (em->part_contrib.len > 0 && sift_pcontrib_read_hdr(&em->part_contrib, &pchdr) && pchdr.nentries > 0)
	{
		const uint64 route_len = sizeof(ScopeKeyPartRouteHdr) + (uint64) pchdr.nentries * sizeof(ScopeKeyPartEntry);

		nstreams = lengthof(streams);
		streams[0] = (ScopeStreamV3) {
			.raw_len = (uint32) Min(pchdr.dir_off, (uint64) UINT32_MAX),
			.stored_len = (uint32) Min(pchdr.dir_off, (uint64) UINT32_MAX),
			.kind = SIFT_SSTREAM_PART_CUBES
		};
		streams[1] = (ScopeStreamV3) {
			.raw_len = (uint32) Min(route_len, (uint64) UINT32_MAX),
			.stored_len = (uint32) Min(route_len, (uint64) UINT32_MAX),
			.kind = SIFT_SSTREAM_KEY_ROUTE
		};
	}
	initStringInfo(&buf);
	sift_v3_build_part_dir_buf(parts, owners, em->source == NULL ? em->part_phys_first : NULL,
							   hdr->nparts, hdr->max_part_gen, hdr->meta_epoch,
							   SIFT_SRV3_NO_GLOBAL_L2, streams, nstreams, &buf);
	s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_PART_DIR);
	sift_scope_write(out, buf.data, (uint64) buf.len);
	sift_emit_end_section(out, dir, nsec, s);
	pfree(buf.data);
	if (col.parts != NULL)
		pfree(col.parts);
	if (col.owners != NULL)
		pfree(col.owners);
}

void
sift_v3_emit_part_cubes(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec,
						const SiftScopeSection *pcontrib)
{
	SiftScopePartContribHdr pchdr;
	ScopeKeyPartRouteHdr rhdr = {0};
	uint32		nkeys_routed = 0,
				prev_key = UINT32_MAX;
	uint64		s;

	if (pcontrib == NULL || pcontrib->len == 0 || !sift_pcontrib_read_hdr(pcontrib, &pchdr) || pchdr.nentries == 0)
		return;
	sift_phase_visit(sift_resource_id(scope_native_v3, emit_part_cubes_visits, count));
	for (uint32 i = 0; i < pchdr.nentries; i++)
	{
		SiftScopePartContribEntry e;

		sift_scope_bytes_read(pcontrib, pchdr.dir_off + (uint64) i * sizeof(e), sizeof(e), &e);
		if (e.key_ord != prev_key)
		{
			prev_key = e.key_ord;
			nkeys_routed++;
		}
	}
	rhdr = (ScopeKeyPartRouteHdr) {
		.magic = SIFT_SCOPE_KEY_ROUTE_MAGIC,
		.version = SIFT_SCOPE_ROOT_V3_VER,
		.flags = 0,
		.nentries = pchdr.nentries,
		.nkeys_routed = nkeys_routed,
		.entries_off = sizeof(ScopeKeyPartRouteHdr),
		.payload_bytes = pchdr.dir_off
	};
	s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_KEY_PART_ROUTE);
	sift_scope_write(out, &rhdr, sizeof(rhdr));
	for (uint32 i = 0; i < pchdr.nentries; i++)
	{
		SiftScopePartContribEntry pe;
		ScopeKeyPartEntry re;

		sift_scope_bytes_read(pcontrib, pchdr.dir_off + (uint64) i * sizeof(pe), sizeof(pe), &pe);
		re = (ScopeKeyPartEntry) {
			.key_ord = pe.key_ord,
			.cube_len = pe.cube_len,
			.partition_id = pe.part_id,
			.cube_off = pe.cube_off
		};
		sift_scope_write(out, &re, sizeof(re));
	}
	sift_emit_end_section(out, dir, nsec, s);

	s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_PART_CUBES);
	if (pchdr.dir_off > 0)
		sift_scope_stream_range(out, pcontrib, 0, pchdr.dir_off);
	sift_emit_end_section(out, dir, nsec, s);
}

bool
sift_v3_meta_open(SiftScopeMeta *m, bool lazy)
{
	uint64		total_runs = 0,
				pdir_end,
				runs_end,
				streams_end;

	if (m->part_dir.len < sizeof(ScopeRootV3))
		return false;
	sift_phase_visit(sift_resource_id(scope_native_v3, meta_open_visits, count));
	sift_scope_bytes_read(&m->part_dir, 0, sizeof(m->root_v3), &m->root_v3);
	if (m->root_v3.magic != SIFT_SCOPE_ROOT_V3_MAGIC ||
		m->root_v3.version != SIFT_SCOPE_ROOT_V3_VER ||
		m->root_v3.reserved != 0 ||
		m->root_v3.directory_off != sizeof(ScopeRootV3))
		return false;
	if (m->root_v3.npartitions > (m->part_dir.len - sizeof(ScopeRootV3)) / sizeof(ScopePartitionV3))
		return false;
	pdir_end = m->root_v3.directory_off + m->root_v3.npartitions * sizeof(ScopePartitionV3);
	for (uint64 p = 0; p < m->root_v3.npartitions; p++)
	{
		ScopePartitionV3 sp;

		sift_scope_bytes_read(&m->part_dir, m->root_v3.directory_off + p * sizeof(sp), sizeof(sp), &sp);
		if (sp.generation_runs_off != pdir_end + total_runs * sizeof(ScopeGenerationRunV3))
			return false;
		if (sp.generation_runs_count > (m->part_dir.len - pdir_end) / sizeof(ScopeGenerationRunV3) - total_runs)
			return false;
		total_runs += sp.generation_runs_count;
	}
	runs_end = pdir_end + total_runs * sizeof(ScopeGenerationRunV3);
	if (m->root_v3.nstreams > (m->part_dir.len - runs_end) / sizeof(ScopeStreamV3))
		return false;
	streams_end = runs_end + m->root_v3.nstreams * sizeof(ScopeStreamV3);
	if (streams_end != m->part_dir.len || total_runs != m->hdr.nparts)
		return false;
	if (!lazy)
	{
		char	   *owned = NULL;
		const char *bytes = sift_scope_bytes_view(&m->part_dir, 0, m->part_dir.len, &owned);
		const uint32 crc = sift_v3_part_dir_crc(bytes, m->part_dir.len);

		if (owned != NULL)
			pfree(owned);
		if (crc != m->root_v3.crc32c)
			return false;
	}
	if (m->key_part_route.len > 0)
	{
		ScopeKeyPartRouteHdr rhdr;

		if (!sift_v3_route_read_hdr(m, &rhdr) || rhdr.payload_bytes != m->part_cubes.len)
			return false;
	}
	else if (m->part_cubes.len != 0)
		return false;
	return true;
}

void
sift_v3_part_at(const SiftScopeMeta *m, uint32 i, SiftScopePartMapEntry *out)
{
	ScopeGenerationRunV3 run;

	sift_scope_index_check(i, m->hdr.nparts);
	sift_scope_bytes_read(&m->part_dir, v3_runs_base_off(m) + (uint64) i * sizeof(run), sizeof(run), &run);
	*out = (SiftScopePartMapEntry) {
		.part_gen = run.part_gen,
		.base_granule_idx = (uint32) run.local_base,
		.ngranules = run.granule_count
	};
}

uint32
sift_v3_part_phys_first_at(const SiftScopeMeta *m, uint32 i)
{
	ScopeGenerationRunV3 run;

	if (!sift_scope_is_native_v3(m) || i >= m->hdr.nparts)
		return 0;
	sift_scope_bytes_read(&m->part_dir, v3_runs_base_off(m) + (uint64) i * sizeof(run), sizeof(run), &run);
	return run.physical_first;
}

uint64
sift_v3_part_owner_at(const SiftScopeMeta *m, uint32 i)
{
	const uint64 target_off = v3_runs_base_off(m) + (uint64) i * sizeof(ScopeGenerationRunV3);
	uint64		lo = 0,
				hi = m->root_v3.npartitions;

	if (i >= m->hdr.nparts || hi == 0)
		return 0;
	sift_phase_visit(sift_resource_id(scope_native_v3, part_owner_at_visits, count));
	while (lo < hi)
	{
		const uint64 mid = lo + (hi - lo) / 2;
		ScopePartitionV3 sp;

		sift_scope_bytes_read(&m->part_dir, m->root_v3.directory_off + mid * sizeof(sp), sizeof(sp), &sp);
		if (target_off < sp.generation_runs_off)
			hi = mid;
		else if (target_off >= sp.generation_runs_off + sp.generation_runs_count * sizeof(ScopeGenerationRunV3))
			lo = mid + 1;
		else
			return sp.partition_id;
	}
	return 0;
}

void
sift_v3_copy_parts(const SiftScopeMeta *m, SiftScopePartMapEntry *parts, uint64 *owners, uint32 *phys_first)
{
	sift_phase_visit(sift_resource_id(scope_native_v3, copy_parts_visits, count));
	if (!sift_scope_is_native_v3(m))
	{
		if (m->hdr.nparts > 0)
		{
			sift_scope_bytes_read(&m->partmap, 0, sizeof(*parts) * m->hdr.nparts, parts);
			if (owners != NULL && m->part_owner.len == (uint64) m->hdr.nparts * sizeof(uint64))
				sift_scope_bytes_read(&m->part_owner, 0, sizeof(uint64) * m->hdr.nparts, owners);
		}
		return;
	}
	for (uint32 i = 0; i < m->hdr.nparts; i++)
	{
		sift_v3_part_at(m, i, &parts[i]);
		if (owners != NULL)
			owners[i] = sift_v3_part_owner_at(m, i);
		if (phys_first != NULL)
			phys_first[i] = sift_v3_part_phys_first_at(m, i);
	}
}

static bool
v3_find_run_in_part(const SiftScopeMeta *m, const ScopePartitionV3 *sp, uint64 gidx,
					ScopeGenerationRunV3 *run_out)
{
	uint64		lo = 0,
				hi = sp->generation_runs_count;

	sift_phase_visit(sift_resource_id(scope_native_v3, find_run_in_part_visits, count));

	while (lo < hi)
	{
		const uint64 mid = lo + (hi - lo) / 2;
		ScopeGenerationRunV3 run;

		sift_scope_bytes_read(&m->part_dir, sp->generation_runs_off + mid * sizeof(run), sizeof(run), &run);
		if (run.local_base + run.granule_count <= gidx)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo < sp->generation_runs_count)
	{
		sift_scope_bytes_read(&m->part_dir, sp->generation_runs_off + lo * sizeof(*run_out),
							  sizeof(*run_out), run_out);
		return gidx >= run_out->local_base && gidx < run_out->local_base + run_out->granule_count;
	}
	return false;
}

bool
sift_v3_part_dir_find_at(const SiftScopeMeta *m, uint64 partition_id, uint64 *pidx_out, ScopePartitionV3 *out)
{
	uint64		lo = 0,
				hi = m->root_v3.npartitions;

	sift_phase_visit(sift_resource_id(scope_native_v3, part_dir_find_visits, count));

	while (lo < hi)
	{
		const uint64 mid = lo + (hi - lo) / 2;

		sift_scope_bytes_read(&m->part_dir, m->root_v3.directory_off + mid * sizeof(*out), sizeof(*out), out);
		if (out->partition_id == partition_id)
		{
			if (pidx_out != NULL)
				*pidx_out = mid;
			return true;
		}
		if (out->partition_id < partition_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

bool
sift_v3_part_dir_find(const SiftScopeMeta *m, uint64 partition_id, ScopePartitionV3 *out)
{
	return sift_v3_part_dir_find_at(m, partition_id, NULL, out);
}

bool
sift_v3_resolve_local(const SiftScopeMeta *m, uint64 partition_id,
					  uint64 local_granule, uint64 *part_gen, uint32 *physical_granule)
{
	ScopePartitionV3 sp;
	ScopeGenerationRunV3 run;

	sift_phase_visit(sift_resource_id(scope_native_v3, resolve_local_visits, count));
	if (!sift_v3_part_dir_find(m, partition_id, &sp))
		return false;
	if (!v3_find_run_in_part(m, &sp, local_granule, &run) || run.part_gen == 0)
		return false;
	if (part_gen != NULL)
		*part_gen = run.part_gen;
	if (physical_granule != NULL)
		*physical_granule = run.physical_first + (uint32) (local_granule - run.local_base);
	return true;
}

bool
sift_v3_gidx_part(const SiftScopeMeta *m, uint64 gidx, uint64 *part_gen, uint32 *physical_granule)
{
	sift_phase_visit(sift_resource_id(scope_native_v3, gidx_part_visits, count));
	for (uint64 p = 0; p < m->root_v3.npartitions; p++)
	{
		ScopePartitionV3 sp;
		ScopeGenerationRunV3 run;

		sift_scope_bytes_read(&m->part_dir, m->root_v3.directory_off + p * sizeof(sp), sizeof(sp), &sp);
		if (v3_find_run_in_part(m, &sp, gidx, &run))
		{
			if (run.part_gen == 0)
				return false;
			if (part_gen != NULL)
				*part_gen = run.part_gen;
			if (physical_granule != NULL)
				*physical_granule = run.physical_first + (uint32) (gidx - run.local_base);
			return true;
		}
	}
	return false;
}

uint64
sift_v3_granule_part_id(const SiftScopeMeta *m, uint64 gidx)
{
	sift_phase_visit(sift_resource_id(scope_native_v3, granule_part_id_visits, count));
	for (uint64 p = 0; p < m->root_v3.npartitions; p++)
	{
		ScopePartitionV3 sp;
		ScopeGenerationRunV3 run;

		sift_scope_bytes_read(&m->part_dir, m->root_v3.directory_off + p * sizeof(sp), sizeof(sp), &sp);
		if (v3_find_run_in_part(m, &sp, gidx, &run))
			return sp.partition_id;
	}
	return 0;
}

bool
sift_v3_route_read_hdr(const SiftScopeMeta *m, ScopeKeyPartRouteHdr *hdr)
{
	if (m == NULL || m->key_part_route.len < sizeof(*hdr))
		return false;
	sift_scope_bytes_read(&m->key_part_route, 0, sizeof(*hdr), hdr);
	return hdr->magic == SIFT_SCOPE_KEY_ROUTE_MAGIC &&
		hdr->version == SIFT_SCOPE_ROOT_V3_VER &&
		hdr->entries_off == sizeof(*hdr) &&
		hdr->entries_off + (uint64) hdr->nentries * sizeof(ScopeKeyPartEntry) == m->key_part_route.len;
}

void
sift_v3_route_key_range(const SiftScopeMeta *m, const ScopeKeyPartRouteHdr *hdr,
						uint32 key_ord, uint32 *lo_out, uint32 *hi_out)
{
	uint32		lo = 0,
				span = hdr->nentries;

	sift_phase_visit(sift_resource_id(scope_native_v3, route_key_range_visits, count));

	while (span > 0)
	{
		const uint32 half = span >> 1;
		const uint32 mid = lo + half;
		ScopeKeyPartEntry e;

		sift_scope_bytes_read(&m->key_part_route, hdr->entries_off + (uint64) mid * sizeof(e), sizeof(e), &e);
		if (e.key_ord < key_ord)
		{
			lo = mid + 1;
			span -= half + 1;
		}
		else
			span = half;
	}
	*lo_out = lo;
	while (lo < hdr->nentries)
	{
		ScopeKeyPartEntry e;

		sift_scope_bytes_read(&m->key_part_route, hdr->entries_off + (uint64) lo * sizeof(e), sizeof(e), &e);
		if (e.key_ord != key_ord)
			break;
		lo++;
	}
	*hi_out = lo;
}

uint64
sift_v3_unreachable_bytes(const SiftScopeMeta *m)
{
	uint64		live = 0;

	sift_phase_visit(sift_resource_id(scope_native_v3, unreachable_bytes_visits, count));
	if (sift_scope_is_native_v3(m))
	{
		ScopeKeyPartRouteHdr hdr;

		if (!sift_v3_route_read_hdr(m, &hdr))
			return m->part_cubes.len;
		for (uint32 i = 0; i < hdr.nentries; i++)
		{
			ScopeKeyPartEntry e;

			sift_scope_bytes_read(&m->key_part_route, hdr.entries_off + (uint64) i * sizeof(e), sizeof(e), &e);
			live += e.cube_len;
		}
		return m->part_cubes.len > live ? m->part_cubes.len - live : 0;
	}
	{
		SiftScopePartContribHdr hdr;

		if (!sift_pcontrib_read_hdr(&m->part_contrib, &hdr))
			return 0;
		for (uint32 i = 0; i < hdr.nentries; i++)
		{
			SiftScopePartContribEntry e;

			sift_scope_bytes_read(&m->part_contrib, hdr.dir_off + (uint64) i * sizeof(e), sizeof(e), &e);
			live += e.cube_len;
		}
		return hdr.dir_off > live ? hdr.dir_off - live : 0;
	}
}
