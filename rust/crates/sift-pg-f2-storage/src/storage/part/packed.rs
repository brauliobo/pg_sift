use crate::f2::consts::{SIFT_PACKED_MAX_SLOTS, SIFT_PACKED_SLOT_MAX_BYTES};
use crate::f2::storage::abi::base::{
    CPackedSlot, CPartDesc, CPartHeaderData, SIFT_PART_FLAG_INLINE_STREAM, sift_f2d_part_open_desc_try,
};
use crate::f2::storage::abi::consts::{SIFT_PACKED_MAGIC, SIFT_PACKED_VERSION};
use crate::f2::storage::part::sec_comp::sift_rs_part_publish_caps;
use crate::f2::storage::root::stor::hooks::{pglz_compress, write_packed_page};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_wire::page::{BLCKSZ, PageWriter, SiftPageType};
use sift_f2_wire::tags::SIFT_PARTHDR_VERSION_2_3;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
const PACKED_PGLZ: u32 = 0x5047_5A33;
const SLOTS_OFF: usize = 16;
const IMAGES_OFF: usize = SLOTS_OFF + SIFT_PACKED_MAX_SLOTS * size_of::<CPackedSlot>();
const _: () = assert!(IMAGES_OFF == 272);
/// One part as it is written into a slot of a packed page.
#[derive(Debug)]
pub struct PackItem {
    part_gen: u64,
    part_id: u32,
    version: u16,
    fmt21_flags: u32,
    /// Empty for a part that does not fit into a slot.
    image: Vec<u8>,
}
impl PackItem {
    pub fn read(rel: &HostRel, desc: &CPartDesc, part_id: u32) -> Result<Self, SiftError> {
        let part = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
            sift_f2d_part_open_desc_try(rel.as_ptr(), desc, part_id, output, eb)
        })?;
        // SAFETY: opened just now, and an inline part holds `inline_len` bytes of its stream.
        let (hdr, inline) = unsafe {
            let p = &*part;
            (p.hdr(), opt_slice(p.inline_payload_ptr().cast::<u8>(), p.inline_len() as usize))
        };
        let fits = hdr.flags & SIFT_PART_FLAG_INLINE_STREAM != 0 && inline.len() <= SIFT_PACKED_SLOT_MAX_BYTES as usize;
        let image = match fits {
            false => Vec::new(),
            true if hdr.version >= SIFT_PARTHDR_VERSION_2_3 && hdr.inline_meta_len > 0 => {
                compressed(inline, hdr.inline_meta_off as usize).unwrap_or_else(|| inline.to_vec())
            }
            true => inline.to_vec(),
        };
        Ok(Self {
            part_gen: desc.part_gen,
            part_id: hdr.part_id,
            version: hdr.version,
            fmt21_flags: hdr.fmt21_flags,
            image,
        })
    }
    pub fn len(&self) -> usize {
        self.image.len()
    }
    pub fn is_empty(&self) -> bool {
        self.image.is_empty()
    }
}
/// `image` with everything from `meta` on compressed, when that makes it smaller.
fn compressed(image: &[u8], meta: usize) -> Option<Vec<u8>> {
    let source = image.get(meta..)?;
    let mut out = vec![0; meta + source.len() + 4];
    let len = meta + pglz_compress(source, &mut out[meta..])?;
    if len >= image.len() {
        return None;
    }
    out[..meta].copy_from_slice(&image[..meta]);
    out[..4].copy_from_slice(&PACKED_PGLZ.to_le_bytes());
    out.truncate(len);
    Some(out)
}
/// Writes the items into the slots of one new page and returns its block.
pub fn pack_write(rel: &HostRel, items: &[PackItem]) -> Result<u32, SiftError> {
    if items.len() > SIFT_PACKED_MAX_SLOTS {
        return Err(SiftError::invalid(format!("{} parts do not fit into one packed page", items.len())));
    }
    let mut page = [0u8; BLCKSZ];
    let mut writer = PageWriter::init(&mut page, SiftPageType::PackedPart, 0, 0);
    let data = writer.payload_area_mut();
    data[0..4].copy_from_slice(&SIFT_PACKED_MAGIC.to_le_bytes());
    data[4..6].copy_from_slice(&SIFT_PACKED_VERSION.to_le_bytes());
    data[6..8].copy_from_slice(&(items.len() as u16).to_le_bytes());
    let mut end = IMAGES_OFF;
    for (i, item) in items.iter().enumerate() {
        let slot = SLOTS_OFF + i * size_of::<CPackedSlot>();
        if item.len() >= size_of::<CPartHeaderData>() {
            // SAFETY: the relation is open.
            unsafe { sift_rs_part_publish_caps(rel.as_ptr(), item.version, item.fmt21_flags, 0)? };
        }
        end = end.next_multiple_of(8);
        data[slot..slot + 8].copy_from_slice(&item.part_gen.to_le_bytes());
        data[slot + 8..slot + 12].copy_from_slice(&item.part_id.to_le_bytes());
        data[slot + 12..slot + 14].copy_from_slice(&(end as u16).to_le_bytes());
        data[slot + 14..slot + 16].copy_from_slice(&(item.len() as u16).to_le_bytes());
        let room = data.get_mut(end..end + item.len());
        room.ok_or_else(|| SiftError::invalid("a packed page is too small for its parts"))?
            .copy_from_slice(&item.image);
        end += item.len();
    }
    data[12..14].copy_from_slice(&(end as u16).to_le_bytes());
    writer.set_used(end)?;
    writer.seal()?;
    write_packed_page(rel, &page)
}
