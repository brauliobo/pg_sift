/*
 * col/f2/preagg/v2_compat.h - PAG2 legacy v2..v4 cell size and unpack inline helpers (included by v2.h)
 */
#ifndef SIFT_PREAGG_V2_COMPAT_H
#define SIFT_PREAGG_V2_COMPAT_H

static inline uint32
sift_pag_wire_cell_size(const SiftPreaggCubeDesc *c, uint16 version)
{
	const uint32 hdr = sift_preagg_version_is_legacy(version) ?
		(uint32) sizeof(SiftPreaggGroupHdrV2) : (uint32) sizeof(SiftPreaggGroupHdr);

	return hdr + (sift_pag_cell_size(c) - (uint32) sizeof(SiftPreaggGroupHdr));
}

/* The cells of granule g, cell_first pf[g] to pf[g + 1], lie within a section of slen bytes */
static inline bool
sift_pag_gran_wire_cells_ok(const SiftPreaggCubeDesc *c, uint16 version, const uint32 *pf, uint32 g, uint64 slen)
{
	return pf[g] <= pf[g + 1] && c->cells_off <= slen &&
		(uint64) pf[g + 1] * sift_pag_wire_cell_size(c, version) <= slen - c->cells_off;
}

static inline bool
sift_pag_gran_cells_ok(const SiftPreaggCubeDesc *c, const uint32 *pf, uint32 g, uint64 slen)
{
	return pf[g] <= pf[g + 1] && c->cells_off <= slen && (uint64) pf[g + 1] * sift_pag_cell_size(c) <= slen - c->cells_off;
}

static inline void
sift_preagg_cell_unpack(const SiftPreaggCubeDesc *cd, uint16 version, const void *src, void *dst)
{
	const uint32 csize = sift_pag_cell_size(cd);

	if (!sift_preagg_version_is_legacy(version))
	{
		memcpy(dst, src, csize);
		return;
	}
	sift_preagg_group_hdr_unpack(version, src, (SiftPreaggGroupHdr *) dst);
	if (csize > sizeof(SiftPreaggGroupHdr))
		memcpy((char *) dst + sizeof(SiftPreaggGroupHdr),
			   (const char *) src + sizeof(SiftPreaggGroupHdrV2),
			   csize - sizeof(SiftPreaggGroupHdr));
}

static inline void
sift_preagg_cells_unpack(const SiftPreaggCubeDesc *cd, uint16 version, const void *src, void *dst, uint32 ncells)
{
	const uint32 csize = sift_pag_cell_size(cd);
	const uint32 wsize = sift_pag_wire_cell_size(cd, version);

	if (!sift_preagg_version_is_legacy(version))
	{
		memcpy(dst, src, (size_t) ncells * csize);
		return;
	}
	for (uint32 i = 0; i < ncells; i++)
		sift_preagg_cell_unpack(cd, version, (const char *) src + (uint64) i * wsize,
								(char *) dst + (uint64) i * csize);
}

#endif							/* SIFT_PREAGG_V2_COMPAT_H */
