use super::*;
use crate::SiftTermInfo;
use crate::postw_api::{CSiftPostingWriter, CSiftScoreRef};
use crate::seg_abi::{SIFT_TERM_INLINE, SIFT_TERM_POS};
use sift_abi::{HostMemCtx, varint::put_varint};
use sift_bm25::bitmap::{ContainerType, chunk::chunk_encode, chunk_check_cstr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

struct Seeds<'a> {
    dir: &'a Path,
    state: u64,
}
impl Seeds<'_> {
    fn draw(&mut self, n: u64) -> u64 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        self.state % n
    }
    fn emit(&self, name: &str, k: u32, mode: u8, head: &[u8], payload: &[u8]) {
        let arg = if mode == 3 { 0 } else { k };
        let bytes = [&[mode][..], &arg.to_ne_bytes(), head, payload].concat();
        std::fs::write(self.dir.join(format!("{name}-{k}")), bytes).unwrap();
    }
    fn chunks(&mut self) {
        self.state = 0x2545F4914F6CDD1D;
        for k in 0..8 {
            let mut pages = [0; 4];
            let mut offsets = Vec::new();
            for pg in 0..256 {
                if self.draw(if k % 2 == 1 { 3 } else { 40 }) != 0 {
                    continue;
                }
                pages[pg / 64] |= 1 << (pg % 64);
                let mut mask = [0u64; 8];
                let mut b = 0;
                while b < 1 + self.draw(6) {
                    let off = self.draw(if k < 4 { 40 } else { 500 }) as usize;
                    mask[off / 64] |= 1 << (off % 64);
                    b += 1;
                }
                offsets.extend(mask);
            }
            if offsets.is_empty() {
                continue;
            }
            let kind = match k % 4 {
                2 => ContainerType::Array,
                3 => ContainerType::Bitmap,
                _ => ContainerType::Auto,
            };
            let bytes = chunk_encode(&pages, &offsets, kind);
            assert!(chunk_check_cstr(&bytes).is_none());
            self.emit("chunk", k, 3, &[], &bytes);
        }
    }
    fn keys(&mut self, n: u32, span: u64, width: u64) -> Vec<u64> {
        let mut keys: Vec<_> = (0..n).map(|_| (self.draw(span) << 16) | (1 + self.draw(width))).collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }
    fn codecs(&mut self) {
        for k in 0..12 {
            let keys = self.keys(
                if k < 4 { 3 + k } else { 100 + 700 * k },
                if k < 6 { 40 } else { 3000 },
                if k & 1 == 1 { 300 } else { 60 },
            );
            let (tf, ub): (Vec<_>, Vec<_>) =
                keys.iter().map(|_| (1 + self.draw(3) as u8, self.draw(256) as u8)).unzip();
            let opts =
                SiftEncOpts { kind: (k % 3) as i32, ctype: (k % 4) as i32, tf: (k & 1) as i32, ..Default::default() };
            let blob = encode(&keys, &tf, &ub, opts);
            self.emit("codec", k, 0, &[], &blob);
            self.emit("codecchecked", k, 1, &[], &blob);
        }
    }
    unsafe fn terms(&mut self, mcxt: *mut HostMemCtx, grouped: *mut i32) {
        let shapes = [
            (1, 4, false, 8192),
            (2, 4, true, 8192),
            (5, 50, false, 8192),
            (40, 3, true, 8192),
            (300, 5000, false, 8192),
            (300, 20, true, 8),
            (1500, 30, false, 8),
            (3000, 3000, true, 8),
            (20, 5, true, 8),
            (9000, 400, true, 8192),
        ];
        let score = CSiftScoreRef { k1: 1.2, b: 0.75, avgdl: 100.0, ..Default::default() };
        for (k, (df, span, pos, min)) in shapes.into_iter().enumerate() {
            let k = k as u32;
            let keys = self.keys(df, span, if k % 3 == 0 { 400 } else { 200 });
            let (mut tf, mut dl, mut bytes, mut lengths) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for _ in &keys {
                let n = if self.draw(7) == 0 { 2 + self.draw(4) } else { 1 };
                tf.push(n as u8);
                dl.push(20 + self.draw(300) as u16);
                let start = bytes.len();
                put_varint(&mut bytes, (self.draw(200) << 1) | u64::from(n > 1));
                if n > 1 {
                    put_varint(&mut bytes, n - 2);
                    for _ in 1..n {
                        put_varint(&mut bytes, self.draw(5));
                    }
                }
                lengths.push((bytes.len() - start) as u32);
            }
            let mut info = SiftTermInfo::default();
            let blob = unsafe {
                *grouped = min;
                let mut writer = CSiftPostingWriter::begin(None, &score, &*mcxt).unwrap();
                writer.add(&keys, &tf, &dl, pos.then_some((&bytes, &lengths))).unwrap();
                writer.end_term_mem(&mut info, mcxt.as_ref()).unwrap()
            };
            let mut header = [0u8; 25];
            header[..4].copy_from_slice(&info.df.to_ne_bytes());
            header[4] = info.flags;
            header[5] = info.max_bound;
            for (dst, n) in
                header[6..22].chunks_exact_mut(4).zip([info.post_len, info.codec_len, info.nnib as u64, info.pos_len])
            {
                dst.copy_from_slice(&(n as u32).to_ne_bytes());
            }
            let inline = info.flags & SIFT_TERM_INLINE != 0;
            let pos_len = if info.flags & SIFT_TERM_POS != 0 { info.pos_len as usize } else { 0 };
            let data = if inline {
                header[24] = 1;
                unsafe { crate::guard::opt_slice(info.inline_pos, pos_len) }
            } else {
                blob.unwrap()
            };
            self.emit("term", k, 2, &header, data);
            if !inline {
                let codec = &data[..(data.len() - pos_len).min(info.codec_len as usize)];
                self.emit("blob", k, 0, &[], codec);
                self.emit("checked", k, 1, &[], codec);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sift_bm25_seeds(path: *const std::ffi::c_char, mcxt: *mut HostMemCtx, grouped: *mut i32) {
    let dir = Path::new(std::ffi::OsStr::from_bytes(unsafe { CStr::from_ptr(path) }.to_bytes()));
    let mut seeds = Seeds { dir, state: SIFT_FIB64 };
    unsafe { seeds.terms(mcxt, grouped) };
    seeds.codecs();
    seeds.chunks();
}
