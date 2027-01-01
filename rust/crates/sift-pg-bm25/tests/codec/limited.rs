use super::*;
use crate::SIFT_OR_HEAP_MIN;
use crate::cursor_ops::CursorSlots;
use sift_bm25::bitmap::{BlobKind, ContainerType, EncodeOpts, encode_blob};
use sift_pg_core::bm25::simd::sift_kern_scalar;

fn grouped(tids: &[u64]) -> Vec<u8> {
    let opts = EncodeOpts { kind: Some(BlobKind::Grouped), ctype: ContainerType::Bitmap, ..Default::default() };
    encode_blob(tids, None, None, &opts)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_codec_limited_seeks() {
    sift_init();
    let group = 1 << (16 + SIFT_GROUP_SHIFT);
    let left = grouped(&[1, group + 1]);
    let filler = grouped(&[3 * group + 1]);
    for (op, offsets) in [(Op::And, [1, 2]), (Op::Except, [2, 1])] {
        let right = grouped(&[offsets[0], group + offsets[1]]);
        for wrapped in [false, true] {
            let mut heap = [core::mem::MaybeUninit::uninit(); SIFT_OR_HEAP_MIN as usize + 1];
            let mut cursor = join(op, &[Input::Blob(&left), Input::Blob(&right)]);
            if wrapped {
                let mut kids = vec![cursor];
                kids.extend((0..SIFT_OR_HEAP_MIN).map(|_| Cursor::open(Input::Blob(&filler))));
                cursor = Cursor::join(Op::Or, kids);
                cursor.raw.u.op.heap = unsafe { CursorSlots::bind(&mut heap) };
            }
            let mut seek = |gid| unsafe { cur_seek_eq(&mut cursor.raw, gid).copied() };
            assert!(seek(0).is_some());
            assert!(seek(1).is_none());
            assert!(seek(1).is_none());
            if wrapped {
                let group = seek(3).unwrap();
                assert_eq!(unsafe { (sift_kern_scalar.count_mask)(&group, ptr::null()) }, 1);
            }
            assert!(cursor.next().is_none());
        }
    }
}
