use sift_f2_cube::opt_dir::{OptDirHeader, OptFrames};
use sift_f2_wire::abi_consts::derived_cube::{
    SIFT_OPT_STREAM_MAGIC_DSET as DSET, SIFT_OPT_STREAM_MAGIC_GROUP as GROUP,
};

fn frames(magic: u32, nframes: u32) -> OptFrames {
    OptFrames { magic, nframes, nrestarts: nframes.div_ceil(256) }
}

#[test]
fn planned_streams_are_found_and_aligned() {
    for (nd, ng) in [(1, 0), (0, 1), (1, 1), (255, 257), (256, 3), (1000, 77)] {
        let hdr = OptDirHeader::plan(frames(DSET, nd), frames(GROUP, ng));
        let len = hdr.dset.end().max(hdr.group.end());
        for (magic, n, ft) in [(DSET, nd, hdr.dset), (GROUP, ng, hdr.group)] {
            assert_eq!(hdr.footer(magic, len).map(|f| f.nframes), (n > 0).then_some(n));
            assert_eq!(ft.restarts_off % 8, 0);
        }
        assert!(hdr.footer(if ng > 0 { GROUP } else { DSET }, len - 1).is_none());
    }
}

#[test]
fn damaged_headers_are_rejected() {
    let good = OptDirHeader::plan(frames(DSET, 300), frames(GROUP, 5));
    let len = good.group.end();
    let damage: [fn(&mut OptDirHeader); 9] = [
        |h| h.magic ^= 1,
        |h| h.version = 1,
        |h| h.flags = 1,
        |h| h.dset.magic = GROUP,
        |h| h.dset.flags = 1,
        |h| h.dset.nrestarts += 1,
        |h| h.dset.restarts_off = 71,
        |h| h.dset.restarts_off = u64::MAX,
        |h| h.dset.lengths_off += 4,
    ];
    for f in damage {
        let mut bad = good;
        f(&mut bad);
        assert!(bad.footer(DSET, len).is_none());
    }
    assert!(good.footer(DSET, len).is_some());
}
