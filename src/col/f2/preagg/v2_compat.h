/*
 * col/f2/preagg/v2_compat.h - PAG2 wire layout discriminator (RC1..RC7 88/48 vs RC8 152/144 on v2..v4,
 * and Format 2.4 compact v5..v7) plus legacy cell size and unpack inline helpers (included by v2.h).
 */
#ifndef SIFT_PREAGG_V2_COMPAT_H
#define SIFT_PREAGG_V2_COMPAT_H

/* Key-field offset guards proving the deterministic stride discriminator is ABI-safe */
StaticAssertDecl(offsetof(SiftPreaggSecHdr, magic) == 0, "SiftPreaggSecHdr.magic at offset 0");
StaticAssertDecl(offsetof(SiftPreaggSecHdr, version) == 4, "SiftPreaggSecHdr.version at offset 4");
StaticAssertDecl(offsetof(SiftPreaggSecHdr, ncubes) == 6, "SiftPreaggSecHdr.ncubes at offset 6");
StaticAssertDecl(offsetof(SiftPreaggSecHdr, cubes_off) == 16, "SiftPreaggSecHdr.cubes_off at offset 16");
StaticAssertDecl(offsetof(SiftPreaggSecHdr, dist_off) == 24, "SiftPreaggSecHdr.dist_off at offset 24");
StaticAssertDecl(offsetof(SiftPreaggCubeDescV2, gran_dir_off) == 4, "SiftPreaggCubeDescV2.gran_dir_off at offset 4");
StaticAssertDecl(offsetof(SiftPreaggCubeDescV2, cells_off) == 8, "SiftPreaggCubeDescV2.cells_off at offset 8");
StaticAssertDecl(offsetof(SiftPreaggCubeDesc, gran_dir_off) == 4, "SiftPreaggCubeDesc.gran_dir_off at offset 4");
StaticAssertDecl(offsetof(SiftPreaggCubeDesc, cells_off) == 8, "SiftPreaggCubeDesc.cells_off at offset 8");
StaticAssertDecl(offsetof(SiftPreaggGroupHdrV2, dim_null_mask) == 8, "SiftPreaggGroupHdrV2.dim_null_mask at offset 8");
StaticAssertDecl(offsetof(SiftPreaggGroupHdrV2, keys) == 16, "SiftPreaggGroupHdrV2.keys at offset 16");
StaticAssertDecl(offsetof(SiftPreaggGroupHdr, dim_null_mask) == 8, "SiftPreaggGroupHdr.dim_null_mask at offset 8");
StaticAssertDecl(offsetof(SiftPreaggGroupHdr, keys) == 16, "SiftPreaggGroupHdr.keys at offset 16");

static inline bool
sift_preagg_version_is_soa(uint16 version)
{
	return version == SIFT_PREAGG_SOA_VERSION || version == SIFT_PREAGG_SEEK_VERSION;
}

static inline bool
sift_pag_layout_is_byte_dir(SiftPreaggWireLayout layout)
{
	return layout == SIFT_PAG_WIRE_COMPACT || layout == SIFT_PAG_WIRE_SOA;
}

/*
 * Deterministic stride discriminator for PAG2 v2..v4:
 *   first_gran_dir_off == cubes_off + ncubes * 88  -> RC1..RC7 legacy (88 B CubeDescV2 + 48 B GroupHdrV2)
 *   first_gran_dir_off == cubes_off + ncubes * 152 -> RC8 legacy (152 B CubeDesc + 144 B GroupHdr)
 * Strictly distinct for every ncubes > 0 since 88 != 152.
 */
static inline SiftPreaggWireLayout
sift_preagg_wire_layout(const SiftPreaggSecHdr *hdr, uint32 first_gran_dir_off)
{
	if (!sift_preagg_version_ok(hdr->version) || hdr->ncubes < 1 || hdr->ncubes > SIFT_PREAGG_MAX_CUBES)
		return SIFT_PAG_WIRE_INVALID;
	if (sift_preagg_version_is_soa(hdr->version))
		return SIFT_PAG_WIRE_SOA;
	if (!sift_preagg_version_is_legacy(hdr->version))
		return SIFT_PAG_WIRE_COMPACT;
	if ((uint64) first_gran_dir_off == hdr->cubes_off + (uint64) hdr->ncubes * sizeof(SiftPreaggCubeDescV2))
		return SIFT_PAG_WIRE_LEGACY_V2;
	if ((uint64) first_gran_dir_off == hdr->cubes_off + (uint64) hdr->ncubes * sizeof(SiftPreaggCubeDesc))
		return SIFT_PAG_WIRE_LEGACY_RC8;
	return SIFT_PAG_WIRE_INVALID;
}

/*
 * Discriminate RC8 fixed-width PAG2 v5..v7 (152 B CubeDesc + 144 B GroupHdr + cell-index gran_dir)
 * from Format 2.4 compact PAG2 v5..v7 (152 B CubeDesc + compact cells + byte-offset gran_dir).
 * For any non-empty cube (last_dir > 0), wire_cell_size >= 144 > 1, so MAXALIGN(last_dir) and
 * MAXALIGN(last_dir * wire_cell_size) can never collide.
 */
static inline SiftPreaggWireLayout
sift_preagg_v5_layout_from_span(const SiftPreaggCubeDesc *cd, uint32 last_dir, uint64 span)
{
	const uint64 wsize = sift_pag_cell_size(cd);

	if (last_dir == 0)
		return SIFT_PAG_WIRE_INVALID;
	if (MAXALIGN((uint64) last_dir) == span)
		return SIFT_PAG_WIRE_COMPACT;
	if (wsize > 0 && (uint64) last_dir <= span / wsize && MAXALIGN((uint64) last_dir * wsize) == span)
		return SIFT_PAG_WIRE_LEGACY_RC8;
	return SIFT_PAG_WIRE_COMPACT;
}

static inline SiftPreaggWireLayout
sift_preagg_wire_layout_buf(const void *sec, uint64 slen)
{
	SiftPreaggSecHdr hdr;
	uint32		first_gdir = 0;

	if (slen < sizeof(hdr))
		return SIFT_PAG_WIRE_INVALID;
	memcpy(&hdr, sec, sizeof(hdr));
	if (hdr.magic != SIFT_PREAGG_MAGIC || !sift_preagg_version_ok(hdr.version) ||
		hdr.ncubes < 1 || hdr.ncubes > SIFT_PREAGG_MAX_CUBES)
		return SIFT_PAG_WIRE_INVALID;
	if (sift_preagg_version_is_soa(hdr.version))
		return SIFT_PAG_WIRE_SOA;
	if (!sift_preagg_version_is_legacy(hdr.version))
	{
		if (hdr.cubes_off <= slen && (uint64) hdr.ncubes * sizeof(SiftPreaggCubeDesc) <= slen - hdr.cubes_off)
		{
			for (int k = 0; k < hdr.ncubes; k++)
			{
				SiftPreaggCubeDesc cd;
				uint32		last_dir = 0;
				uint64		next_off;

				memcpy(&cd, (const char *) sec + hdr.cubes_off + (uint64) k * sizeof(cd), sizeof(cd));
				if ((uint64) cd.gran_dir_off > slen ||
					((uint64) hdr.ngranules + 1) * sizeof(uint32) > slen - cd.gran_dir_off)
					break;
				memcpy(&last_dir, (const char *) sec + cd.gran_dir_off + (uint64) hdr.ngranules * sizeof(uint32), sizeof(last_dir));
				if (last_dir == 0)
					continue;
				if (k + 1 < hdr.ncubes)
				{
					SiftPreaggCubeDesc next_cd;

					memcpy(&next_cd, (const char *) sec + hdr.cubes_off + (uint64) (k + 1) * sizeof(next_cd), sizeof(next_cd));
					next_off = next_cd.gran_dir_off;
				}
				else
					next_off = hdr.dist_off != 0 ? hdr.dist_off : slen;
				if (cd.cells_off <= next_off && next_off <= slen)
					return sift_preagg_v5_layout_from_span(&cd, last_dir, next_off - cd.cells_off);
				break;
			}
		}
		return SIFT_PAG_WIRE_COMPACT;
	}
	if (hdr.cubes_off > slen || slen - hdr.cubes_off < 8)
		return SIFT_PAG_WIRE_INVALID;
	memcpy(&first_gdir, (const char *) sec + hdr.cubes_off + 4, sizeof(first_gdir));
	return sift_preagg_wire_layout(&hdr, first_gdir);
}

static inline uint32
sift_preagg_layout_cube_desc_size(SiftPreaggWireLayout layout)
{
	return layout == SIFT_PAG_WIRE_LEGACY_V2 ?
		(uint32) sizeof(SiftPreaggCubeDescV2) : (uint32) sizeof(SiftPreaggCubeDesc);
}

static inline void
sift_preagg_layout_cube_desc_unpack(SiftPreaggWireLayout layout, const void *raw, SiftPreaggCubeDesc *out)
{
	if (layout == SIFT_PAG_WIRE_LEGACY_V2)
		sift_preagg_cube_desc_unpack(SIFT_PREAGG_V2_VERSION, raw, out);
	else
		memcpy(out, raw, sizeof(*out));
}

static inline uint32
sift_pag_layout_wire_cell_size(const SiftPreaggCubeDesc *c, SiftPreaggWireLayout layout)
{
	const uint32 hdr = layout == SIFT_PAG_WIRE_LEGACY_V2 ?
		(uint32) sizeof(SiftPreaggGroupHdrV2) : (uint32) sizeof(SiftPreaggGroupHdr);

	return hdr + (sift_pag_cell_size(c) - (uint32) sizeof(SiftPreaggGroupHdr));
}

static inline uint32
sift_pag_wire_cell_size(const SiftPreaggCubeDesc *c, uint16 version)
{
	return sift_pag_layout_wire_cell_size(c, sift_preagg_version_is_legacy(version) ?
										  SIFT_PAG_WIRE_LEGACY_V2 : SIFT_PAG_WIRE_COMPACT);
}

static inline bool
sift_pag_layout_gran_wire_ok(const SiftPreaggCubeDesc *c, SiftPreaggWireLayout layout, const uint32 *pf, uint32 g, uint64 slen)
{
	if (sift_pag_layout_is_byte_dir(layout))
		return pf[g] <= pf[g + 1] && c->cells_off <= slen && (uint64) pf[g + 1] <= slen - c->cells_off;
	return pf[g] <= pf[g + 1] && c->cells_off <= slen &&
		(uint64) pf[g + 1] * sift_pag_layout_wire_cell_size(c, layout) <= slen - c->cells_off;
}

static inline void
sift_preagg_layout_cell_unpack(const SiftPreaggCubeDesc *cd, SiftPreaggWireLayout layout, const void *src, void *dst)
{
	const uint32 csize = sift_pag_cell_size(cd);

	if (layout != SIFT_PAG_WIRE_LEGACY_V2)
	{
		memcpy(dst, src, csize);
		return;
	}
	sift_preagg_group_hdr_unpack(SIFT_PREAGG_V2_VERSION, src, (SiftPreaggGroupHdr *) dst);
	if (csize > sizeof(SiftPreaggGroupHdr))
		memcpy((char *) dst + sizeof(SiftPreaggGroupHdr),
			   (const char *) src + sizeof(SiftPreaggGroupHdrV2),
			   csize - sizeof(SiftPreaggGroupHdr));
}

static inline void
sift_preagg_layout_cells_unpack(const SiftPreaggCubeDesc *cd, SiftPreaggWireLayout layout,
								const void *src, void *dst, uint32 ncells)
{
	const uint32 csize = sift_pag_cell_size(cd);
	const uint32 wsize = sift_pag_layout_wire_cell_size(cd, layout);

	if (layout != SIFT_PAG_WIRE_LEGACY_V2)
	{
		memcpy(dst, src, (size_t) ncells * csize);
		return;
	}
	for (uint32 i = 0; i < ncells; i++)
		sift_preagg_layout_cell_unpack(cd, layout, (const char *) src + (uint64) i * wsize,
									   (char *) dst + (uint64) i * csize);
}

static inline void
sift_pag_layout_gran_wire_range(const SiftPreaggCubeDesc *cd, SiftPreaggWireLayout layout,
								const uint32 *pf, uint32 g, uint64 *from, uint64 *to)
{
	if (!sift_pag_layout_is_byte_dir(layout))
	{
		const uint32 wsize = sift_pag_layout_wire_cell_size(cd, layout);

		*from = cd->cells_off + (uint64) pf[g] * wsize;
		*to = cd->cells_off + (uint64) pf[g + 1] * wsize;
	}
	else
	{
		*from = cd->cells_off + (uint64) pf[g];
		*to = cd->cells_off + (uint64) pf[g + 1];
	}
}

#endif							/* SIFT_PREAGG_V2_COMPAT_H */
