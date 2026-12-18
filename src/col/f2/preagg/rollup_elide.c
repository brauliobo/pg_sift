/*
 * col/f2/preagg/rollup_elide.c - per_fact rollup cubes that leave out the cells with a single child in the full cube.
 *
 * A per_fact rollup keeps the dimensions of cube 0 but its last element ones. A rollup cell whose group holds one cell
 * of cube 0 folds the same elements of the same rows in the same order, so it is that cell with the dropped dimensions
 * cleared. The writer leaves such a cell out once it compared it with the projected child (SIFT_PCUBE_ROLLUP_ELIDED);
 * the reader puts the projected child back. A granule keeps at least one stored cell, so a granule without cells still
 * means the cube does not cover it.
 */
#include "core/host.h"

#include "col/f2/part/format.h"
#include "core/bounds.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/f2/preagg/v2_compact.h"

#define ROLLUP_SAME_CELLS (SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN)

typedef struct ChildOrder
{
	const char *cells;
	uint32		csize;
	int			ndims;
} ChildOrder;

static inline const SiftPreaggGroupHdr *
cell_at(const char *cells, uint32 csize, uint32 i)
{
	return (const SiftPreaggGroupHdr *) (cells + (uint64) i * csize);
}

static inline uint16
projected_mask(const SiftPreaggGroupHdr *g, int ndims)
{
	return (uint16) (g->dim_null_mask & ((1U << ndims) - 1));
}

static inline int
projected_cmp(const SiftPreaggGroupHdr *child, const SiftPreaggGroupHdr *cell, int ndims)
{
	return sift_preagg_key_cmp(projected_mask(child, ndims), child->keys, cell->dim_null_mask, cell->keys, ndims);
}

static int
child_cmp(const void *a, const void *b, void *arg)
{
	const ChildOrder *o = arg;
	const SiftPreaggGroupHdr *x = cell_at(o->cells, o->csize, *(const uint32 *) a);
	const SiftPreaggGroupHdr *y = cell_at(o->cells, o->csize, *(const uint32 *) b);

	return sift_preagg_key_cmp(projected_mask(x, o->ndims), x->keys, projected_mask(y, o->ndims), y->keys, o->ndims);
}

/* The cells of cube 0 in the order of their groups in the rollup */
static uint32 *
children_by_group(const char *cells, uint32 n, uint32 csize, int ndims)
{
	ChildOrder	o = {.cells = cells,.csize = csize,.ndims = ndims};
	uint32	   *idx = palloc_array(uint32, Max(n, 1));

	sift_phase_visit(sift_resource_id(col_preagg_rollup_elide, children_visits, count));
	for (uint32 i = 0; i < n; i++)
		idx[i] = i;
	qsort_arg(idx, n, sizeof(uint32), child_cmp, &o);
	return idx;
}

static uint32
group_end(const char *cells, uint32 csize, int ndims, const uint32 *idx, uint32 n, uint32 at)
{
	const SiftPreaggGroupHdr *first = cell_at(cells, csize, idx[at]);
	SiftPreaggGroupHdr key = {.dim_null_mask = projected_mask(first, ndims)};
	uint32		end = at + 1;

	sift_phase_visit(sift_resource_id(col_preagg_rollup_elide, group_end_visits, count));
	memcpy(key.keys, first->keys, ndims * sizeof(int64));
	while (end < n && projected_cmp(cell_at(cells, csize, idx[end]), &key, ndims) == 0)
		end++;
	return end;
}

static void
project_child(const SiftPreaggGroupHdr *child, uint32 csize, int ndims, char *out)
{
	SiftPreaggGroupHdr *cell = (SiftPreaggGroupHdr *) out;

	memcpy(out, child, csize);
	cell->dim_null_mask = projected_mask(child, ndims);
	memset(&cell->keys[ndims], 0, (SIFT_PREAGG_MAX_DIMS - ndims) * sizeof(int64));
}

bool
sift_preagg_rollup_elidable(const SiftPreaggCubeDesc *full, const SiftPreaggCubeDesc *cd)
{
	return (full->flags & SIFT_PCUBE_PER_FACT) && ((full->flags ^ cd->flags) & ROLLUP_SAME_CELLS) == 0 &&
		cd->ndims < full->ndims &&
		memcmp(cd->dim_leaf, full->dim_leaf, cd->ndims * sizeof(cd->dim_leaf[0])) == 0 &&
		memcmp(cd->dim_kind, full->dim_kind, cd->ndims * sizeof(cd->dim_kind[0])) == 0 &&
		cd->nmeasures == full->nmeasures && cd->ndistinct == full->ndistinct && cd->nsketches == full->nsketches &&
		memcmp(cd->meas_kind, full->meas_kind, sizeof(cd->meas_kind)) == 0 &&
		memcmp(cd->meas_leaf, full->meas_leaf, sizeof(cd->meas_leaf)) == 0 &&
		memcmp(cd->dist_leaf, full->dist_leaf, sizeof(cd->dist_leaf)) == 0 &&
		cd->bin_meas == full->bin_meas && memcmp(cd->bin_cut, full->bin_cut, sizeof(cd->bin_cut)) == 0 &&
		(!(cd->flags & SIFT_PCUBE_ELEM_ENUM) || cd->enum_leaf == full->enum_leaf) &&
		sift_pag_cell_size(cd) == sift_pag_cell_size(full);
}

static bool
same_refs(const char *a, const char *b, uint32 n, const SiftPartBuf *dist)
{
	sift_phase_visit(sift_resource_id(col_preagg_rollup_elide, same_refs_visits, count));
	for (uint32 i = 0; i < n; i++)
	{
		SiftPreaggDistRef x,
					y;

		memcpy(&x, a + (uint64) i * sizeof(x), sizeof(x));
		memcpy(&y, b + (uint64) i * sizeof(y), sizeof(y));
		if (x.len != y.len || x.mode != y.mode || x.count != y.count)
			return false;
		if (x.len == 0 ? x.off != y.off : memcmp(dist->data + x.off, dist->data + y.off, x.len) != 0)
			return false;
	}
	return true;
}

/* The stored cell is the projected child: every byte but the offsets of the sets, which must name equal bytes */
static bool
same_cell(const SiftPreaggCubeDesc *cd, const char *projected, const char *cell, const SiftPartBuf *dist)
{
	const uint64 refs = (const char *) sift_pag_sketch(cd, (const SiftPreaggGroupHdr *) cell, 0) - cell;
	const uint32 nrefs = cd->nsketches + sift_pag_cell_ndist(cd);

	StaticAssertStmt(sizeof(SiftPreaggSketchRef) == sizeof(SiftPreaggDistRef), "sketch and distinct references share a size");
	return memcmp(projected, cell, refs) == 0 && same_refs(projected + refs, cell + refs, nrefs, dist);
}

typedef struct ElideGran
{
	uint32		kept;
	uint32		children;
	bool		paired;
} ElideGran;

/* The cells of one granule of the rollup that stay, appended to out; paired false when its groups and cells differ */
static ElideGran
elide_granule(const SiftPreaggCubeDesc *cd, const char *full, uint32 nfull, const char *cells, uint32 ncells,
			  const SiftPartBuf *dist, SiftPartBuf *out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	const uint64 base = out->len;
	uint32	   *idx = children_by_group(full, nfull, csize, cd->ndims);
	char	   *projected = palloc(csize);
	ElideGran	r = {.children = nfull,.paired = true};
	uint32		j = 0;

	sift_phase_visit(sift_resource_id(col_preagg_rollup_elide, elide_granule_visits, count));
	for (uint32 at = 0, end; r.paired && at < nfull; at = end, j++)
	{
		const char *cell = (const char *) cell_at(cells, csize, j);

		end = group_end(full, csize, cd->ndims, idx, nfull, at);
		r.paired = j < ncells && projected_cmp(cell_at(full, csize, idx[at]), (const SiftPreaggGroupHdr *) cell, cd->ndims) == 0;
		if (!r.paired)
			continue;
		if (end - at == 1)
			project_child(cell_at(full, csize, idx[at]), csize, cd->ndims, projected);
		if (end - at > 1 || !same_cell(cd, projected, cell, dist))
		{
			sift_part_buf_append(out, cell, csize);
			r.kept++;
		}
	}
	r.paired &= j == ncells;
	if (!r.paired)
		out->len = base;
	else if (r.kept == 0)
	{
		sift_part_buf_append(out, cells, csize);
		r.kept = 1;
	}
	pfree(projected);
	pfree(idx);
	return r;
}

/*
 * The cells of cube k without those its granules can take from cube 0, when that saves at least as many cells as a read
 * of the cube then decodes in cube 0 on top of them: 2 * (left out) >= (cells of cube 0 under the stored granules)
 */
bool
sift_preagg_rollup_elide(const SiftPreaggCubeDesc *full, const uint32 *ffirst, const SiftPartBuf *fcells,
						 const SiftPreaggCubeDesc *cd, const uint32 *first, const SiftPartBuf *cells, uint32 ng,
						 const SiftPartBuf *dist, SiftPartBuf *out, uint32 *out_first)
{
	const uint32 csize = sift_pag_cell_size(cd);
	uint64		saved = 0,
				extra = 0;

	sift_phase_visit(sift_resource_id(col_preagg_rollup_elide, elide_visits, count));
	*out = (SiftPartBuf) {0};
	for (uint32 g = 0; g < ng; g++)
	{
		const uint32 nfull = ffirst[g + 1] - ffirst[g];
		const uint32 ncells = first[g + 1] - first[g];
		const char *gcells = cells->data + (uint64) first[g] * csize;

		out_first[g] = (uint32) (out->len / csize);
		if (nfull == 0 || ncells == 0)
			sift_part_buf_append(out, gcells, (uint64) ncells * csize);
		else
		{
			ElideGran	r = elide_granule(cd, fcells->data + (uint64) ffirst[g] * csize, nfull, gcells, ncells, dist, out);

			if (!r.paired)
			{
				sift_part_buf_free(out);
				return false;
			}
			saved += ncells - r.kept;
			extra += r.children;
		}
	}
	out_first[ng] = (uint32) (out->len / csize);
	if (saved == 0 || 2 * saved < extra)
	{
		sift_part_buf_free(out);
		return false;
	}
	return true;
}

/*
 * The cells of a granule of an elided rollup: its stored cells, and the projected cell of cube 0 of every group with one
 * child and no stored cell, in the order of the groups. out holds nfull + nstored cells; UINT32_MAX for a group of several
 * children without its cell.
 */
uint32
sift_preagg_rollup_fill(const SiftPreaggCubeDesc *cd, const char *full, uint32 nfull, const char *stored, uint32 nstored,
						char *out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	uint32	   *idx = children_by_group(full, nfull, csize, cd->ndims);
	uint32		n = 0,
				at = 0,
				j = 0;

	sift_phase_visit(sift_resource_id(col_preagg_rollup_elide, fill_visits, count));
	while (at < nfull || j < nstored)
	{
		const uint32 end = at < nfull ? group_end(full, csize, cd->ndims, idx, nfull, at) : at;
		const SiftPreaggGroupHdr *child = at < nfull ? cell_at(full, csize, idx[at]) : NULL;
		const int	cmp = child == NULL ? 1 : j == nstored ? -1 : projected_cmp(child, cell_at(stored, csize, j), cd->ndims);

		if (cmp >= 0)
			memcpy(out + (uint64) n * csize, cell_at(stored, csize, j++), csize);
		else if (end - at == 1)
			project_child(child, csize, cd->ndims, out + (uint64) n * csize);
		else
		{
			pfree(idx);
			return UINT32_MAX;
		}
		n++;
		if (cmp <= 0)
			at = end;
	}
	pfree(idx);
	return n;
}

static bool
sec_gran_unpack(const char *sec, uint64 slen, SiftPreaggWireLayout layout, const SiftPreaggCubeDesc *cd, uint32 g,
				SiftPartBuf *cells, uint32 *ncells)
{
	const uint32 *pf = (const uint32 *) (sec + cd->gran_dir_off);
	const uint32 csize = sift_pag_cell_size(cd);

	*ncells = 0;
	if ((uint64) cd->gran_dir_off + ((uint64) g + 2) * sizeof(uint32) > slen || !sift_pag_layout_gran_wire_ok(cd, layout, pf, g, slen))
		return false;
	if (!sift_pag_layout_is_byte_dir(layout))
	{
		const uint64 base = cells->len;

		*ncells = pf[g + 1] - pf[g];
		sift_part_buf_reserve(cells, base + (uint64) *ncells * csize);
		sift_preagg_layout_cells_unpack(cd, layout, sec + cd->cells_off + (uint64) pf[g] * sift_pag_layout_wire_cell_size(cd, layout),
										cells->data + base, *ncells);
		cells->len = base + (uint64) *ncells * csize;
		return true;
	}
	if (layout == SIFT_PAG_WIRE_SOA)
		return sift_preagg_soa_gran_unpack_into(cd, sec + cd->cells_off + pf[g], pf[g + 1] - pf[g], cells, ncells);
	return sift_preagg_gran_unpack_into(cd, sec + cd->cells_off + pf[g], pf[g + 1] - pf[g], cells, ncells);
}

/* The cells of granule g of cube k of a section in memory, appended to cells, those of an elided rollup filled from cube 0 */
bool
sift_preagg_sec_gran_cells(const char *sec, uint64 slen, SiftPreaggWireLayout layout, const SiftPreaggCubeDesc *cubes,
						   int k, uint32 g, SiftPartBuf *cells, uint32 *ncells)
{
	const SiftPreaggCubeDesc *cd = &cubes[k];
	const uint32 csize = sift_pag_cell_size(cd);
	const uint64 base = cells->len;
	SiftPartBuf full = {0};
	uint32		nfull = 0;
	char	   *filled;

	sift_phase_visit(sift_resource_id(col_preagg_section_cells, cells_visits, count));
	if (!sec_gran_unpack(sec, slen, layout, cd, g, cells, ncells))
		return false;
	if (k == 0 || !(cd->flags & SIFT_PCUBE_ROLLUP_ELIDED) || *ncells == 0)
		return true;
	if (!sec_gran_unpack(sec, slen, layout, &cubes[0], g, &full, &nfull))
		return false;
	if (nfull > 0)
	{
		filled = palloc((Size) (nfull + *ncells) * csize);
		*ncells = sift_preagg_rollup_fill(cd, full.data, nfull, cells->data + base, *ncells, filled);
		if (*ncells == UINT32_MAX)
			return false;
		cells->len = base;
		sift_part_buf_append(cells, filled, (uint64) *ncells * csize);
		pfree(filled);
	}
	sift_part_buf_free(&full);
	return true;
}
