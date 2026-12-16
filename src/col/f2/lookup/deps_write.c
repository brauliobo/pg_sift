#include "postgres.h"
#include "core/bounds.h"

#include "utils/memutils.h"

#include "col/f2/journal.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/rdep.h"
#include "col/f2/part/tags.h"
#include "col/f2/preagg/stats_test.h"
#include "core/phase.h"
#include "core/span.h"
#include "core/spool.h"

struct SiftLookupDepsWriter
{
	uint32		ngranules;
	uint64		spec;
	uint64		max_bytes;
	SiftLookupDepsHdr hdr;
	SiftLookupDepsSlot *slots;
	SiftSpool  *spool;
	uint64		spool_pos;
	uint64		dir_end;
	bool		any_dep;
	bool		any_refs;
};

SiftLookupDepsWriter *
sift_deps_writer_begin(uint32 ng, const SiftDerivedListHdr *h, uint64 mem_budget)
{
	SiftLookupDepsWriter *w = palloc0_object(SiftLookupDepsWriter);
	const uint64 dir_end = sizeof(SiftLookupDepsHdr) + (uint64) ng * sizeof(SiftLookupDepsSlot);
	const uint64 mem_cap = Min(UINT64CONST(2) << 20, Max(mem_budget / 4, (uint64) BLCKSZ * 8));

	w->ngranules = ng;
	w->spec = sift_kj_make_spec(h->lk_attr_attnum, h->lk_key_attnum[0], h->lk_key_attnum[1]);
	w->dir_end = dir_end;
	w->max_bytes = MaxAllocSize > dir_end ? (uint64) MaxAllocSize - dir_end : 0;
	w->slots = palloc0_array(SiftLookupDepsSlot, Max(ng, 1U));
	w->spool = sift_spool_budget((Size) mem_cap);
	return w;
}

uint64
sift_deps_writer_max_bytes(const SiftLookupDepsWriter *w)
{
	return w != NULL ? w->max_bytes : 0;
}

uint64
sift_deps_writer_used_bytes(const SiftLookupDepsWriter *w)
{
	return w != NULL && w->spool != NULL ? sift_spool_len(w->spool) : 0;
}

void
sift_deps_writer_mark_candidate(SiftLookupDepsWriter *w, uint32 g)
{
	if (w == NULL || g >= w->ngranules)
		return;
	w->any_dep = true;
	w->slots[g] = (SiftLookupDepsSlot) {.flags = SIFT_LDEP_SLOT_CANDIDATE_ONLY};
}

static void
spool_write_chunk(SiftSpool *spool, const void *data, uint64 sz, uint64 *off, uint32 *slot_off)
{
	if (sz == 0)
		return;
	*slot_off = (uint32) *off;
	sift_spool_write(spool, data, (Size) sz);
	*off += sz;
}

void
sift_deps_writer_add(SiftLookupDepsWriter *w, uint32 g, const SiftDerivedGranDeps *gd,
					 const int64 *fks, const int64 *maps, const char *refs_data, uint32 refs_len)
{
	const uint64 fks_sz = (uint64) gd->n_fks * sizeof(int64);
	const uint64 maps_sz = (uint64) gd->n_maps * sizeof(int64);
	const uint64 total = fks_sz + maps_sz + refs_len;
	uint64		off;
	SiftLookupDepsSlot s;

	if (w == NULL || g >= w->ngranules)
		return;
	w->any_dep = true;
	off = sift_spool_len(w->spool);
	if (total > w->max_bytes || off > w->max_bytes - total)
	{
		w->slots[g] = (SiftLookupDepsSlot) {.flags = SIFT_LDEP_SLOT_CANDIDATE_ONLY};
		return;
	}
	s = (SiftLookupDepsSlot) {
		.fk_min = gd->fk_min,
		.fk_max = gd->fk_max,
		.fk_bloom = gd->fk_bloom,
		.map_bloom = gd->map_bloom,
		.nfks = gd->n_fks,
		.nmaps = gd->n_maps,
		.fk_codec = gd->n_fks > 0 ? SIFT_LDEP_CODEC_FIXED64 : SIFT_LDEP_CODEC_NONE,
		.map_codec = gd->n_maps > 0 ? SIFT_LDEP_CODEC_FIXED64 : SIFT_LDEP_CODEC_NONE,
		.flags = SIFT_LDEP_SLOT_FK_COMPLETE | SIFT_LDEP_SLOT_MAP_COMPLETE |
			(refs_len > 0 ? SIFT_LDEP_SLOT_HAS_REFS : 0)
	};
	spool_write_chunk(w->spool, fks, fks_sz, &off, &s.fk_off);
	spool_write_chunk(w->spool, maps, maps_sz, &off, &s.map_off);
	if (refs_len > 0)
	{
		spool_write_chunk(w->spool, refs_data, refs_len, &off, &s.refs_off);
		s.refs_len = refs_len;
		w->any_refs = true;
	}
	w->slots[g] = s;
}

bool
sift_deps_writer_copy_slot(SiftLookupDepsWriter *w, uint32 dst_g,
						   const SiftDerivedListPart *src, uint32 src_g,
						   SiftDerivedListCache *cache, uint32 spec_sig,
						   SiftRdepBuilder *rdep, bool recompute_routes)
{
	const char *refs_ptr = NULL;
	uint32		refs_len = 0;
	SiftGranDepsBuf gbuf = {0};
	SiftDerivedGranDeps deps_hdr;

	if (w == NULL || dst_g >= w->ngranules)
		return true;
	sift_phase_visit(sift_resource_id(col_lookup_deps_v2, deps_copy_slot_visits, count));
	if (!sift_derived_list_granule_dependent(src, src_g))
	{
		w->slots[dst_g] = (SiftLookupDepsSlot) {.flags = SIFT_LDEP_SLOT_BYPASS};
		return true;
	}
	if (!recompute_routes && src->deps_v2_slots != NULL &&
		(src->deps_v2_slots[src_g].fk_codec == SIFT_LDEP_CODEC_NONE ||
		 src->deps_v2_slots[src_g].fk_codec == SIFT_LDEP_CODEC_FIXED64 ||
		 src->deps_v2_slots[src_g].fk_codec == SIFT_LDEP_CODEC_PACKED_OFF) &&
		(src->deps_v2_slots[src_g].map_codec == SIFT_LDEP_CODEC_NONE ||
		 src->deps_v2_slots[src_g].map_codec == SIFT_LDEP_CODEC_FIXED64))
	{
		const SiftLookupDepsSlot *s = &src->deps_v2_slots[src_g];
		const uint64 fks_sz = s->nfks > 0 ? (uint64) s->nfks * sizeof(int64) : 0;
		const uint64 maps_sz = s->map_codec == SIFT_LDEP_CODEC_FIXED64 ? (uint64) s->nmaps * sizeof(int64) : 0;
		const uint64 total = fks_sz + maps_sz + s->refs_len;
		const uint64 spec64 = rdep != NULL ?
			sift_kj_make_spec(src->hdr.lk_attr_attnum, src->hdr.lk_key_attnum[0], src->hdr.lk_key_attnum[1]) : 0;
		uint64		off;
		SiftLookupDepsSlot dst;

		w->any_dep = true;
		if ((s->flags & SIFT_LDEP_SLOT_CANDIDATE_ONLY) || total > w->max_bytes ||
			sift_spool_len(w->spool) > w->max_bytes - total)
		{
			sift_deps_writer_mark_candidate(w, dst_g);
			return true;
		}
		off = sift_spool_len(w->spool);
		dst = *s;
		dst.fk_off = 0;
		dst.map_off = 0;
		dst.refs_off = 0;
		if (fks_sz > 0)
		{
			dst.fk_off = (uint32) off;
			if (s->fk_codec == SIFT_LDEP_CODEC_FIXED64)
			{
				sift_spool_write(w->spool, src->deps_v2_data + s->fk_off, (Size) fks_sz);
				if (rdep != NULL)
				{
					const int64 *fp = (const int64 *) (src->deps_v2_data + s->fk_off);

					for (uint32 i = 0; i < s->nfks; i++)
						sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, fp[i], dst_g);
				}
			}
			else
			{
				const uint8 *fk_src = (const uint8 *) (src->deps_v2_data + s->fk_off);
				const uint8 bw = fk_src[0];

				dst.fk_codec = SIFT_LDEP_CODEC_FIXED64;
				for (uint32 i = 0; i < s->nfks; i++)
				{
					int64		fk = load_packed_fk(fk_src, s->fk_min, bw, i);

					if (rdep != NULL)
						sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, fk, dst_g);
					sift_spool_write(w->spool, &fk, sizeof(fk));
				}
			}
			off += fks_sz;
		}
		if (maps_sz > 0)
		{
			dst.map_off = (uint32) off;
			sift_spool_write(w->spool, src->deps_v2_data + s->map_off, (Size) maps_sz);
			if (rdep != NULL)
			{
				const int64 *mp = (const int64 *) (src->deps_v2_data + s->map_off);

				for (uint32 i = 0; i < s->nmaps; i++)
					sift_rdep_add_hash(rdep, SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec64, (uint64) mp[i], dst_g);
			}
			off += maps_sz;
		}
		if (s->refs_len > 0)
		{
			dst.refs_off = (uint32) off;
			sift_spool_write(w->spool, src->deps_v2_data + s->refs_off, (Size) s->refs_len);
			w->any_refs = true;
		}
		w->slots[dst_g] = dst;
		return true;
	}
	if (src->deps_v2_slots != NULL)
	{
		const SiftLookupDepsSlot *s = &src->deps_v2_slots[src_g];

		if (s->refs_len == 0)
		{
			sift_deps_writer_mark_candidate(w, dst_g);
			return true;
		}
		refs_ptr = src->deps_v2_data + s->refs_off;
		refs_len = s->refs_len;
	}
	else if (src->refs != NULL && (src->hdr.flags & SIFT_DERIVED_LIST_DEPS) &&
			 src->refs[src_g].len >= sizeof(SiftDerivedGranDeps))
	{
		SiftDerivedGranDeps old_gd;
		uint64		fks_sz, maps_sz, prefix;
		const char *base = src->ref_data + src->refs[src_g].off;

		memcpy(&old_gd, base, sizeof(old_gd));
		fks_sz = (uint64) old_gd.n_fks * sizeof(int64);
		maps_sz = (uint64) old_gd.n_maps * sizeof(int64);
		prefix = sizeof(old_gd) + fks_sz + maps_sz;
		if (prefix >= src->refs[src_g].len)
		{
			sift_deps_writer_mark_candidate(w, dst_g);
			return true;
		}
		refs_ptr = base + prefix;
		refs_len = (uint32) (src->refs[src_g].len - prefix);
		if (!recompute_routes)
		{
			const int64 *fp = (const int64 *) (base + sizeof(old_gd));
			const int64 *mp = (const int64 *) (base + sizeof(old_gd) + fks_sz);

			if (rdep != NULL)
			{
				const uint64 spec64 = sift_kj_make_spec(src->hdr.lk_attr_attnum, src->hdr.lk_key_attnum[0], src->hdr.lk_key_attnum[1]);

				for (uint32 i = 0; i < old_gd.n_fks; i++)
					sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, fp[i], dst_g);
				for (uint32 i = 0; i < old_gd.n_maps; i++)
					sift_rdep_add_hash(rdep, SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec64, (uint64) mp[i], dst_g);
			}
			sift_deps_writer_add(w, dst_g, &old_gd, fp, mp, refs_ptr, refs_len);
			return true;
		}
	}
	else
	{
		sift_deps_writer_mark_candidate(w, dst_g);
		return true;
	}
	if (!sift_deps_replay_refs(src, refs_ptr, refs_len, cache, spec_sig, rdep, dst_g, &gbuf))
		goto fail;
	(void) sift_gran_deps_finish(&gbuf, &deps_hdr);
	sift_deps_writer_add(w, dst_g, &deps_hdr, gbuf.fks, gbuf.maps, refs_ptr, refs_len);
	goto done;
fail:
	sift_deps_writer_mark_candidate(w, dst_g);
done:
	if (gbuf.fks != NULL)
		pfree(gbuf.fks);
	if (gbuf.maps != NULL)
		pfree(gbuf.maps);
	return true;
}

static void
deps_writer_fill(void *arg, uint64 off, uint64 n, char *out)
{
	SiftLookupDepsWriter *w = arg;
	uint64		pos = off;
	uint64		left = n;
	char	   *dst = out;

	if (left > 0 && pos < sizeof(w->hdr))
	{
		uint64		take = Min(left, sizeof(w->hdr) - pos);

		memcpy(dst, (const char *) &w->hdr + pos, (Size) take);
		dst += take;
		pos += take;
		left -= take;
	}
	if (left > 0 && pos < w->dir_end)
	{
		uint64		slot_off = pos - sizeof(w->hdr);
		uint64		take = Min(left, w->dir_end - pos);

		memcpy(dst, (const char *) w->slots + slot_off, (Size) take);
		dst += take;
		pos += take;
		left -= take;
	}
	if (left > 0)
	{
		uint64		sp_off = pos - w->dir_end;

		if (sp_off != w->spool_pos)
			sift_spool_seek(w->spool, sp_off);
		sift_spool_read(w->spool, dst, (Size) left);
		w->spool_pos = sp_off + left;
	}
}

void
sift_deps_writer_finish(SiftLookupDepsWriter *w, uint32 ng, SiftRdepBuilder *rdep,
						SiftSecInput *sec_out, bool *has_refs_out)
{
	const uint64 dir_end = sizeof(SiftLookupDepsHdr) + (uint64) ng * sizeof(SiftLookupDepsSlot);
	uint64		data_bytes;
	uint64		rdep_len = 0;
	void	   *rdep_buf = NULL;
	uint64		total_len;

	*sec_out = (SiftSecInput) {0};
	if (has_refs_out != NULL)
		*has_refs_out = false;
	if (w == NULL || ng == 0)
		return;
	sift_phase_visit(sift_resource_id(col_lookup_deps_v2, deps_sec_serialize_visits, count));
	data_bytes = sift_spool_len(w->spool);
	if (rdep != NULL)
	{
		for (uint32 g = 0; g < ng; g++)
			if ((w->slots[g].flags & SIFT_LDEP_SLOT_CANDIDATE_ONLY) != 0)
				sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, g);
		rdep_buf = sift_rdep_builder_finish(rdep, ng, &rdep_len);
		if (rdep_buf != NULL)
			SIFT_PREAGG_STAT_ADD(rdep_parts_written, 1);
	}
	w->ngranules = ng;
	w->dir_end = dir_end;
	w->hdr = (SiftLookupDepsHdr) {
		.magic = SIFT_LOOKUP_DEPS_MAGIC,
		.version = SIFT_LOOKUP_DEPS_VERSION,
		.flags = (!w->any_dep ? SIFT_LDEP_HDR_BYPASS_ONLY : 0) |
			(w->any_refs ? SIFT_LDEP_HDR_HAS_REFS : 0) |
			(rdep_buf != NULL ? SIFT_LDEP_HDR_HAS_RDEP : 0),
		.ngranules = ng,
		.directory_off = sizeof(SiftLookupDepsHdr),
		.spec = w->spec,
		.data_bytes = data_bytes
	};
	if (rdep_buf != NULL)
	{
		const uint64 pad = MAXALIGN(dir_end + data_bytes) - (dir_end + data_bytes);
		static const char zeros[8] = {0};

		if (pad > 0)
			sift_spool_write(w->spool, zeros, (Size) pad);
		sift_spool_write(w->spool, rdep_buf, (Size) rdep_len);
		pfree(rdep_buf);
		total_len = MAXALIGN(dir_end + data_bytes) + rdep_len;
	}
	else
		total_len = dir_end + data_bytes;
	for (uint32 g = 0; g < ng; g++)
	{
		SiftLookupDepsSlot *s = &w->slots[g];

		if (s->flags == 0)
		{
			s->flags = SIFT_LDEP_SLOT_BYPASS;
			continue;
		}
		if (s->fk_codec == SIFT_LDEP_CODEC_FIXED64 && s->nfks > 0)
			s->fk_off += (uint32) dir_end;
		if (s->map_codec == SIFT_LDEP_CODEC_FIXED64 && s->nmaps > 0)
			s->map_off += (uint32) dir_end;
		if (s->refs_len > 0)
			s->refs_off += (uint32) dir_end;
	}
	sift_spool_rewind(w->spool);
	w->spool_pos = 0;
	if (total_len <= (UINT64CONST(4) << 20))
	{
		char	   *buf = palloc((Size) total_len);

		deps_writer_fill(w, 0, total_len, buf);
		sift_deps_writer_close(w);
		*sec_out = (SiftSecInput) {
			.tag = SEC_LOOKUP_DEPS,
			.data = buf,
			.len = total_len
		};
	}
	else
		*sec_out = (SiftSecInput) {
			.tag = SEC_LOOKUP_DEPS,
			.len = total_len,
			.fill = deps_writer_fill,
			.fill_arg = w
		};
	if (has_refs_out != NULL)
		*has_refs_out = w->any_refs;
}

bool
sift_deps_writer_has_rdep(const SiftLookupDepsWriter *w)
{
	return w != NULL && (w->hdr.flags & SIFT_LDEP_HDR_HAS_RDEP) != 0;
}

void
sift_deps_writer_close(SiftLookupDepsWriter *w)
{
	if (w == NULL)
		return;
	if (w->spool != NULL)
	{
		sift_spool_close(w->spool);
		w->spool = NULL;
	}
}
