use crate::abi::bm::{SIFT_COL_FORMAT_ROOT, SIFT_CPOINT_RECLEN, SIFT_SEC_DICT, SetsHeaderC, SetsLeafC};
use crate::pagg::types::SiftCHistDimC;
use crate::seg::pagg::pagg_start;
use crate::seg::points_read::point_leaves;
use crate::seg::segment::Segment;
use crate::seg::sets::{LeafPart, RUNS, SETS, key_tables_span, super_span, unit_run};
use crate::seg::unitbuf::unit_room;
use crate::seg::{SIFT_COL_PAD, SIFT_CRUN_HDR, SIFT_CSET_HDR, SegPriv, seg_corrupt};
use crate::table::col::ktab::sift_ktab_decode;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
use sift_pg_base::zero::FromZeros;
/* ---------- test.c (testing feature only) ---------- */
/// Whether a segment gets a whole buffer for its units after another one failed to get its own.
pub fn unit_room_after_failure() -> Result<bool, SiftError> {
    // SAFETY: the test runs on the backend thread, and the current context outlives it.
    let outer = unsafe { McxtRef::from_raw(ptr::null_mut()) };
    let failed = PgMemCtx::small(outer, c"sift test failed segment")?;
    let private = failed.mcxt().alloc(SegPriv::default())?;
    // SAFETY: `failed` owns `private`.
    let _ = unsafe { unit_room(failed.mcxt().as_ptr(), private, 1 << 31) };
    drop(failed);
    let next = PgMemCtx::small(outer, c"sift test next segment")?;
    let private = next.mcxt().alloc(SegPriv::default())?;
    // SAFETY: `next` owns `private`, and the buffer has `unitcap` bytes.
    unsafe {
        unit_room(next.mcxt().as_ptr(), private, 100_000)?;
        private.unitbuf.get().write_bytes(0x5a, private.unitcap.get());
    }
    Ok(private.unitcap.get() >= 100_000 + SIFT_COL_PAD)
}
pub(super) struct DamageSpan<'a> {
    pub offset: u64,
    pub len: u64,
    pub used: Option<&'a mut [u8]>,
}

fn leaf_span<'a>(
    s: Segment<'_>,
    cx: McxtRef<'a>,
    part: &LeafPart,
    unit_head: impl Fn(Segment<'_>, i32, u32) -> Result<Option<(u64, usize)>, SiftError>,
) -> Result<Option<DamageSpan<'a>>, SiftError> {
    let Some((rel_off, len)) = part.span(s)? else { return Ok(None) };
    let offset = pagg_start(s) + rel_off;
    let sh: SetsHeaderC = s.read_one(offset)?;
    let map = cx.alloc_zeroed_slice::<u8>(len as usize)?;
    let hdr_len = size_of::<SetsHeaderC>() + sh.nleaves as usize * size_of::<SetsLeafC>();
    map[..hdr_len].fill(2);
    let dir_bytes = (s.nsb as usize + 1) * size_of::<u64>();
    for c in 0..s.columns().len() as i32 {
        let Some(meta) = part.leaf(s, c)? else { continue };
        let dir = (meta.dir_off - rel_off) as usize;
        let data = dir + dir_bytes;
        map[dir..data].fill(2);
        map[data..data + meta.bytes as usize].fill(1);
        for u in 0..s.nsb {
            if let Some((at, head)) = unit_head(s, c, u)? {
                let start = (at - offset) as usize;
                map[start..start + head].fill(2);
            }
        }
    }
    Ok(Some(DamageSpan { offset, len, used: Some(map) }))
}

fn key_span<'a>(seg: Segment<'_>, cx: McxtRef<'a>) -> Result<Option<DamageSpan<'a>>, SiftError> {
    let Some((offset, len)) = key_tables_span(seg)? else { return Ok(None) };
    let map = cx.alloc_zeroed_slice::<u8>(len as usize)?;
    map.fill(1);
    let scratch = PgMemCtx::small(cx, c"key table damage map")?;
    let mut buf = vec![0u8; len as usize];
    seg.read(offset, &mut buf)?;
    let mut rest = buf.as_slice();
    while !rest.is_empty() {
        let mut dim: SiftCHistDimC = FromZeros::new_zeroed();
        let at = buf.len() - rest.len();
        let n = unsafe {
            sift_ktab_decode(seg.schema(), rest.as_ptr(), rest.len() as u32, scratch.mcxt().as_ptr(), &mut dim)
        };
        if n == 0 {
            return Err(seg_corrupt(format!("The key table at {at} of the section is malformed.")));
        }
        map[at..at + 16].fill(2);
        rest = &rest[n as usize..];
    }
    Ok(Some(DamageSpan { offset, len, used: Some(map) }))
}

fn point_span<'a>(s: Segment<'_>, cx: McxtRef<'a>) -> Result<Option<DamageSpan<'a>>, SiftError> {
    let leaves = point_leaves(s)?;
    if leaves.is_empty() {
        return Ok(None);
    }
    let sec = s.section(SIFT_SEC_DICT);
    let dict_end = s.state().dict_end.get();
    let (offset, len) = (sec.off + dict_end, sec.len - dict_end);
    let hat = if s.entry.format >= SIFT_COL_FORMAT_ROOT { len - 32 } else { 0 };
    let hdr: [u32; 4] = s.read_one(offset + hat)?;
    let map = cx.alloc_zeroed_slice::<u8>(len as usize)?;
    let rec = if hat > 0 { hat - u64::from(hdr[2] + hdr[3]) * SIFT_CPOINT_RECLEN } else { 16 };
    map[hat as usize..][..16].fill(2);
    map[rec as usize..][..hdr[2] as usize * SIFT_CPOINT_RECLEN as usize].fill(2);
    map[len as usize - 16..].fill(2);
    for p in leaves {
        if p.nslots > 0 {
            let bytes = p.words as usize * 4 + if p.packed { 0 } else { p.nslots as usize * 8 };
            map[(p.at - offset) as usize..][..bytes].fill(1);
        }
    }
    Ok(Some(DamageSpan { offset, len, used: Some(map) }))
}

pub(super) fn damage_span<'a>(
    seg: Segment<'_>,
    cx: McxtRef<'a>,
    which: i32,
) -> Result<Option<DamageSpan<'a>>, SiftError> {
    match which {
        0 => Ok(super_span(seg)?.map(|(offset, len)| DamageSpan { offset, len, used: None })),
        1 => {
            leaf_span(seg, cx, &RUNS, |seg, c, u| Ok(unit_run(seg, c, u)?.map(|(_, at)| (at, SIFT_CRUN_HDR as usize))))
        }
        2 => leaf_span(seg, cx, &SETS, |seg, c, u| {
            let Some(meta) = SETS.leaf(seg, c)? else { return Ok(None) };
            if SETS.blob(seg, c, u)?.is_empty() {
                return Ok(None);
            }
            let starts = pagg_start(seg) + meta.dir_off;
            let start: u64 = seg.read_one(starts + u64::from(u) * 8)?;
            Ok(Some((starts + u64::from(seg.nsb + 1) * 8 + start, SIFT_CSET_HDR)))
        }),
        3 => key_span(seg, cx),
        _ => point_span(seg, cx),
    }
}
