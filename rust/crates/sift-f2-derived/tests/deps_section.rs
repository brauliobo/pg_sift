use sift_f2_derived::lookup::section::DepsSection;
use sift_f2_derived::lookup::{
    DepsRefRec, GranuleDepsInput, LookupDepsHdr, LookupDepsSlot, LookupDepsWriter, SIFT_LDEP_CODEC_BLOOM_ONLY,
    SIFT_LDEP_CODEC_PACKED_OFF, SIFT_LDEP_SLOT_BYPASS, SIFT_LOOKUP_DEPS_VERSION, SIFT_LOOKUP_DEPS_VERSION_V2,
    make_lookup_spec,
};
use sift_f2_wire::lookup_deps::DepRef;

const HDR: usize = LookupDepsHdr::WIRE_SIZE;
const DIR_END: usize = HDR + 2 * LookupDepsSlot::WIRE_SIZE;

fn spec() -> u64 {
    make_lookup_spec(2, 3, 0)
}

fn reference(fk: i64, key: &[u8], out: Option<&[u8]>) -> DepsRefRec {
    DepsRefRec { fk, keys: [Some(key.to_vec()), None], outs: [out.map(<[u8]>::to_vec), None] }
}

/// Granule 0 depends on 200 even entities and two maps, granule 1 on nothing.
fn section(version: u16, pooled: bool, rdep: bool) -> Vec<u8> {
    let mut writer = LookupDepsWriter::new(version, spec(), 2, pooled, rdep);
    let input = GranuleDepsInput {
        fks: (0..200).map(|i| 1000 + i * 2).collect(),
        map_hashes: vec![70, 90],
        refs: vec![reference(1000, b"tag", Some(b"label")), reference(-17, b"tag", None)],
        ..Default::default()
    };
    writer.set_granule(0, input).unwrap();
    writer.set_granule(1, GranuleDepsInput { bypass: true, ..Default::default() }).unwrap();
    writer.finish().unwrap()
}

fn damage(section: &[u8]) -> Option<String> {
    let read = DepsSection::open_for(section, 2, spec()).and_then(|section| section.check());
    read.err().map(|damage| damage.to_str().unwrap().to_owned())
}

fn with_slot(section: &[u8], change: impl Fn(&mut LookupDepsSlot)) -> Vec<u8> {
    let mut section = section.to_vec();
    let mut slot = LookupDepsSlot::decode(&section[HDR..]).unwrap();
    change(&mut slot);
    slot.encode(&mut section[HDR..DIR_END]).unwrap();
    section
}

fn with_header(section: &[u8], change: impl Fn(&mut LookupDepsHdr)) -> Vec<u8> {
    let mut section = section.to_vec();
    let mut header = LookupDepsHdr::decode(&section).unwrap();
    change(&mut header);
    header.encode(&mut section[..HDR]).unwrap();
    section
}

#[test]
fn reads_what_each_version_wrote() {
    let forms = [(SIFT_LOOKUP_DEPS_VERSION, false, false), (SIFT_LOOKUP_DEPS_VERSION_V2, false, true)];
    for (version, pooled, rdep) in forms.into_iter().chain([(SIFT_LOOKUP_DEPS_VERSION_V2, true, true)]) {
        let bytes = section(version, pooled, rdep);
        assert_eq!(damage(&bytes), None);
        let section = DepsSection::open(&bytes, 2).unwrap();
        assert_eq!((section.is_dependent(0), section.is_dependent(1)), (true, false));
        assert_eq!(section.rdep().is_some(), rdep);
        let granule = section.granule(0).unwrap();
        assert_eq!(granule.slot().fk_codec == SIFT_LDEP_CODEC_PACKED_OFF, version == SIFT_LOOKUP_DEPS_VERSION_V2);
        assert!(granule.has_entity(&[5, 1398]) && granule.has_entity(&[1000]));
        assert!(!granule.has_entity(&[5, 1399]));
        assert!(granule.has_map(&[3, 90]) && !granule.has_map(&[3, 80]));
        assert!(granule.lists_map(70) && !granule.lists_map(71));
        let refs: Vec<_> = granule.refs(2).map(Result::unwrap).collect();
        let tag = [Some(&b"tag"[..]), None];
        let first = DepRef { fk: 1000, keys: tag, outs: [Some(b"label"), None] };
        assert_eq!(refs, [first, DepRef { fk: -17, keys: tag, outs: [None; 2] }]);
    }
}

#[test]
fn finds_damaged_headers_and_slots() {
    let plain = section(SIFT_LOOKUP_DEPS_VERSION, false, false);
    let pooled = section(SIFT_LOOKUP_DEPS_VERSION_V2, true, true);
    for bytes in [&plain, &pooled] {
        for end in 0..bytes.len() {
            assert!(DepsSection::open(&bytes[..end], 2).and_then(|section| section.check()).is_err(), "{end}");
        }
        for damaged in [
            with_header(bytes, |h| h.magic ^= 1),
            with_header(bytes, |h| h.version = 3),
            with_header(bytes, |h| h.flags |= 1 << 9),
            with_header(bytes, |h| h.ngranules = 1),
            with_header(bytes, |h| h.directory_off = 0),
            with_header(bytes, |h| h.data_bytes = u64::MAX),
            with_header(bytes, |h| h.spec = make_lookup_spec(2, 4, 0)),
            with_slot(bytes, |s| s.fk_codec = 4),
            with_slot(bytes, |s| s.map_codec = 2),
            with_slot(bytes, |s| s.flags |= SIFT_LDEP_SLOT_BYPASS),
            with_slot(bytes, |s| s.fk_off = u32::MAX),
            with_slot(bytes, |s| s.refs_len = u32::MAX),
            with_slot(bytes, |s| s.nmaps = u32::MAX),
        ] {
            assert!(damage(&damaged).is_some());
        }
    }
    let packed_in_unpacked_version = with_slot(&plain, |s| s.fk_codec = SIFT_LDEP_CODEC_PACKED_OFF);
    assert!(damage(&packed_in_unpacked_version).is_some());
    let bloom_only = with_slot(&plain, |s| (s.fk_codec, s.fk_off) = (SIFT_LDEP_CODEC_BLOOM_ONLY, 0));
    assert_eq!(damage(&bloom_only), None);
    assert!(DepsSection::open(&bloom_only, 2).unwrap().granule(0).unwrap().has_entity(&[5]));
    assert!(damage(&with_header(&pooled, |h| h.version = SIFT_LOOKUP_DEPS_VERSION)).is_some());
}

#[test]
fn finds_damaged_strings_and_references() {
    let bytes = section(SIFT_LOOKUP_DEPS_VERSION_V2, true, false);
    let slot = LookupDepsSlot::decode(&bytes[HDR..]).unwrap();
    let mut bad_code = bytes.clone();
    bad_code[(slot.refs_off + slot.refs_len) as usize - 1] = 9;
    assert_eq!(damage(&bad_code).unwrap(), "a pooled lookup dependencies ref string id is out of range");
    let mut cut = bytes.clone();
    cut[(slot.refs_off + slot.refs_len) as usize - 1] = 0x80;
    assert_eq!(damage(&cut).unwrap(), "a pooled lookup dependencies ref record is truncated");
    let table = (slot.refs_off + slot.refs_len).next_multiple_of(4) as usize + 4;
    let mut unordered = bytes.clone();
    unordered[table + 4] = 200;
    assert_eq!(damage(&unordered).unwrap(), "the lookup dependencies string pool offsets are not monotonic");
    let refs = DepsSection::open(&unordered, 2).unwrap().granule(0).unwrap().refs(2);
    assert_eq!(refs.map(|read| read.is_ok()).collect::<Vec<_>>(), [false]);
}

#[test]
fn a_section_may_say_only_that_nothing_depends() {
    let header = with_header(&section(SIFT_LOOKUP_DEPS_VERSION_V2, false, false), |h| {
        (h.flags, h.directory_off, h.data_bytes) = (1, 0, 0);
    });
    let section = DepsSection::open(&header[..HDR], 2).unwrap();
    assert!(section.is_bypass_only() && !section.has_slots() && !section.is_dependent(0));
    assert_eq!(section.check(), Ok(0));
    assert!(DepsSection::open(&header, 2).is_err());
}
