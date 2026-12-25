//! Golden test vectors for pure-Rust FIPS 180-4 SHA-256, RFC 4231 HMAC-SHA256,
//! Castagnoli CRC32C, official AWS S3 Signature Version 4 examples, and
//! `S3RequestBuilder` / `S3ObjectStore`.

use std::sync::Mutex;

use sift_f2_tier::{
    EMPTY_SHA256_HEX, ObjectStore, S3Config, S3Credentials, S3HttpResponse, S3HttpTransport,
    S3ObjectStore, S3RequestBuilder, Sha256, SigHeader, SigV4Input, SignedHttpRequest, TierResult,
    TierStatus, canonicalize_query, canonicalize_query_str, crc32c_extend, hex_encode, hmac_sha256,
    parse_complete_etag_xml, parse_list_v2_xml, parse_upload_id_xml, retryable_http_status, sha256,
    sha256_hex, sigv4_sign, uri_encode, validate_range_response, xml_unescape,
};
use sift_f2_wire::page::crc32c;

#[test]
fn sha256_fips_180_4_golden_vectors() {
    assert_eq!(sha256_hex(b""), EMPTY_SHA256_HEX);
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(
        sha256_hex(
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmno\
              ijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
        ),
        "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
    );

    // 1,000,000 repetitions of 'a' (FIPS 180-4 long message vector).
    let mut h = Sha256::new();
    let chunk = [b'a'; 1000];
    for _ in 0..1000 {
        h.update(&chunk);
    }
    assert_eq!(
        hex_encode(&h.finalize()),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );

    // Streaming split across arbitrary chunk sizes matches one-shot sha256.
    let msg: Vec<u8> = (0..517).map(|i| (i * 37 % 251) as u8).collect();
    let expected = sha256(&msg);
    for step in [1usize, 3, 7, 55, 56, 63, 64, 65, 128] {
        let mut s = Sha256::new();
        for piece in msg.chunks(step) {
            s.update(piece);
        }
        assert_eq!(s.finalize(), expected, "streaming step {step} mismatch");
    }
}

#[test]
fn hmac_sha256_rfc_4231_golden_vectors() {
    // Test Case 1: 20-byte key 0x0b, "Hi There"
    let tc1 = hmac_sha256(&[0x0b; 20], b"Hi There");
    assert_eq!(
        hex_encode(&tc1),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );

    // Test Case 2: "Jefe", "what do ya want for nothing?"
    let tc2 = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
    assert_eq!(
        hex_encode(&tc2),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );

    // Test Case 3: 20-byte key 0xaa, 50-byte data 0xdd
    let tc3 = hmac_sha256(&[0xaa; 20], &[0xdd; 50]);
    assert_eq!(
        hex_encode(&tc3),
        "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
    );

    // Test Case 4: 25-byte key 0x01..=0x19, 50-byte data 0xcd
    let key4: Vec<u8> = (0x01u8..=0x19u8).collect();
    let tc4 = hmac_sha256(&key4, &[0xcd; 50]);
    assert_eq!(
        hex_encode(&tc4),
        "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"
    );

    // Test Case 6: 131-byte key 0xaa (> 64-byte block size -> hashed first)
    let tc6 = hmac_sha256(
        &[0xaa; 131],
        b"Test Using Larger Than Block-Size Key - Hash Key First",
    );
    assert_eq!(
        hex_encode(&tc6),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );

    // Test Case 7: 131-byte key + 152-byte data
    let tc7 = hmac_sha256(
        &[0xaa; 131],
        b"This is a test using a larger than block-size key and a larger than block-size data. \
          The key needs to be hashed before being used by the HMAC algorithm.",
    );
    assert_eq!(
        hex_encode(&tc7),
        "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"
    );
}

#[test]
fn crc32c_matches_rfc3720_and_wire_and_extends_incrementally() {
    assert_eq!(crc32c_extend(0, b"123456789"), 0xE306_9283);
    let data: Vec<u8> = (0..4099).map(|i| ((i * 73 + 11) & 0xFF) as u8).collect();
    let one_shot = crc32c_extend(0, &data);
    assert_eq!(one_shot, crc32c(&data));

    let mut running = 0u32;
    for chunk in data.chunks(137) {
        running = crc32c_extend(running, chunk);
    }
    assert_eq!(running, one_shot);
}

#[test]
fn aws_sigv4_official_s3_golden_vectors() -> TierResult<()> {
    const AK: &str = "AKIAIOSFODNN7EXAMPLE";
    const SK: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    const DATE: &str = "20130524T000000Z";
    const HOST: &str = "examplebucket.s3.amazonaws.com";

    // Example 1: GET Object (/test.txt, Range: bytes=0-9)
    let hdrs1 = [
        SigHeader {
            name: "x-amz-date",
            value: DATE,
        },
        SigHeader {
            name: "Host",
            value: HOST,
        },
        SigHeader {
            name: "Range",
            value: "  bytes=0-9  ",
        },
        SigHeader {
            name: "x-amz-content-sha256",
            value: EMPTY_SHA256_HEX,
        },
    ];
    let out1 = sigv4_sign(&SigV4Input {
        method: "GET",
        canon_uri: "/test.txt",
        canon_query: "",
        headers: &hdrs1,
        payload_hash: EMPTY_SHA256_HEX,
        amz_date: DATE,
        region: "us-east-1",
        service: "s3",
        access_key: AK,
        secret_key: SK,
    })?;
    assert_eq!(
        out1.signed_headers,
        "host;range;x-amz-content-sha256;x-amz-date"
    );
    assert_eq!(
        out1.signature,
        "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
    );
    assert_eq!(
        out1.authorization,
        "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
         SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
         Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
    );

    // Example 2: PUT Object (/test$file.text)
    let payload_hash2 = sha256_hex(b"Welcome to Amazon S3.");
    assert_eq!(
        payload_hash2,
        "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072"
    );
    let uri2 = uri_encode("/test$file.text", true);
    assert_eq!(uri2, "/test%24file.text");
    let hdrs2 = [
        SigHeader {
            name: "host",
            value: HOST,
        },
        SigHeader {
            name: "date",
            value: "Fri, 24 May 2013 00:00:00 GMT",
        },
        SigHeader {
            name: "x-amz-storage-class",
            value: "REDUCED_REDUNDANCY",
        },
        SigHeader {
            name: "x-amz-content-sha256",
            value: &payload_hash2,
        },
        SigHeader {
            name: "x-amz-date",
            value: DATE,
        },
    ];
    let out2 = sigv4_sign(&SigV4Input {
        method: "PUT",
        canon_uri: &uri2,
        canon_query: "",
        headers: &hdrs2,
        payload_hash: &payload_hash2,
        amz_date: DATE,
        region: "us-east-1",
        service: "s3",
        access_key: AK,
        secret_key: SK,
    })?;
    assert_eq!(
        out2.signed_headers,
        "date;host;x-amz-content-sha256;x-amz-date;x-amz-storage-class"
    );
    assert_eq!(
        out2.signature,
        "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
    );

    // Example 3: GET Bucket Lifecycle (/?lifecycle)
    let q3 = canonicalize_query_str("lifecycle");
    assert_eq!(q3, "lifecycle=");
    let hdrs3 = [
        SigHeader {
            name: "host",
            value: HOST,
        },
        SigHeader {
            name: "x-amz-content-sha256",
            value: EMPTY_SHA256_HEX,
        },
        SigHeader {
            name: "x-amz-date",
            value: DATE,
        },
    ];
    let out3 = sigv4_sign(&SigV4Input {
        method: "GET",
        canon_uri: "/",
        canon_query: &q3,
        headers: &hdrs3,
        payload_hash: EMPTY_SHA256_HEX,
        amz_date: DATE,
        region: "us-east-1",
        service: "s3",
        access_key: AK,
        secret_key: SK,
    })?;
    assert_eq!(
        out3.signature,
        "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"
    );

    // Example 4: GET Bucket List Objects (unsorted query input -> sorted canonical query)
    let q4 = canonicalize_query(&[("prefix", "J"), ("max-keys", "2")]);
    assert_eq!(q4, "max-keys=2&prefix=J");
    let out4 = sigv4_sign(&SigV4Input {
        method: "GET",
        canon_uri: "/",
        canon_query: &q4,
        headers: &hdrs3,
        payload_hash: EMPTY_SHA256_HEX,
        amz_date: DATE,
        region: "us-east-1",
        service: "s3",
        access_key: AK,
        secret_key: SK,
    })?;
    assert_eq!(
        out4.signature,
        "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
    );
    Ok(())
}

#[test]
fn sigv4_rejects_duplicate_headers_and_bad_dates() {
    let dup = [
        SigHeader {
            name: "Host",
            value: "example.com",
        },
        SigHeader {
            name: "host",
            value: "example.com",
        },
    ];
    let err = sigv4_sign(&SigV4Input {
        method: "GET",
        canon_uri: "/",
        canon_query: "",
        headers: &dup,
        payload_hash: EMPTY_SHA256_HEX,
        amz_date: "20240101T000000Z",
        region: "us-east-1",
        service: "s3",
        access_key: "ak",
        secret_key: "sk",
    })
    .err();
    assert_eq!(err.map(|e| e.status), Some(TierStatus::Arg));

    let ok_hdr = [SigHeader {
        name: "host",
        value: "example.com",
    }];
    let bad_date = sigv4_sign(&SigV4Input {
        method: "GET",
        canon_uri: "/",
        canon_query: "",
        headers: &ok_hdr,
        payload_hash: EMPTY_SHA256_HEX,
        amz_date: "2024-01-01",
        region: "us-east-1",
        service: "s3",
        access_key: "ak",
        secret_key: "sk",
    })
    .err();
    assert_eq!(bad_date.map(|e| e.status), Some(TierStatus::Arg));
}

#[derive(Debug, Default)]
struct MockS3Transport {
    requests: Mutex<Vec<SignedHttpRequest>>,
    response: Mutex<S3HttpResponse>,
}

impl MockS3Transport {
    fn set_response(&self, resp: S3HttpResponse) {
        *self.response.lock().unwrap_or_else(|e| e.into_inner()) = resp;
    }

    fn last_request(&self) -> Option<SignedHttpRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .cloned()
    }
}

impl S3HttpTransport for MockS3Transport {
    fn execute(
        &self,
        req: &SignedHttpRequest,
        _upload_body: Option<&[u8]>,
    ) -> TierResult<S3HttpResponse> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(req.clone());
        Ok(self
            .response
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone())
    }
}

#[test]
fn s3_request_builder_and_transport_bridge() -> TierResult<()> {
    // Verify UTC date formatting on epoch and leap day.
    assert_eq!(S3RequestBuilder::format_amz_date(0), "19700101T000000Z");
    assert_eq!(
        S3RequestBuilder::format_amz_date(1_709_164_800),
        "20240229T000000Z"
    );

    // Credentials Debug never leaks secrets.
    let creds = S3Credentials {
        access_key: "AKIDEXAMPLE".to_owned(),
        secret_key: "SUPER_SECRET_KEY_VALUE".to_owned(),
        session_token: Some("SESSION_TOK_SECRET".to_owned()),
    };
    let dbg = format!("{creds:?}");
    assert!(!dbg.contains("SUPER_SECRET_KEY_VALUE"));
    assert!(!dbg.contains("SESSION_TOK_SECRET"));

    let cfg = S3Config {
        scheme: "https".to_owned(),
        host: "r2.example.com".to_owned(),
        bucket: "cold-bucket".to_owned(),
        prefix: "prod/sift".to_owned(),
        region: "auto".to_owned(),
        path_style: true,
        credentials: creds,
    };
    let builder = S3RequestBuilder::new(cfg.clone());
    let get_req = builder.build_get_range(
        "r0000000000000001/n1-p0-g5-v2.siftpart",
        100,
        64,
        "20240229T120000Z",
    )?;
    assert_eq!(get_req.method, "GET");
    assert_eq!(
        get_req.url,
        "https://r2.example.com/cold-bucket/prod/sift/r0000000000000001/n1-p0-g5-v2.siftpart"
    );
    assert!(
        get_req
            .headers
            .iter()
            .any(|(k, v)| k == "range" && v == "bytes=100-163")
    );
    assert!(
        get_req
            .headers
            .iter()
            .any(|(k, _)| k == "x-amz-security-token")
    );
    assert!(
        get_req
            .headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v.starts_with("AWS4-HMAC-SHA256 "))
    );

    // Response validation + XML parsing.
    assert!(retryable_http_status(429));
    assert!(retryable_http_status(503));
    assert!(!retryable_http_status(404));

    assert_eq!(
        xml_unescape("a&amp;b&lt;c&gt;&quot;d&quot;&apos;"),
        "a&b<c>\"d\"'"
    );
    assert_eq!(
        parse_upload_id_xml("<InitiateMultipartUploadResult><UploadId>up-42</UploadId></InitiateMultipartUploadResult>").as_deref(),
        Some("up-42")
    );
    assert_eq!(
        parse_complete_etag_xml("<CompleteMultipartUploadResult><ETag>\"deadbeef-2\"</ETag></CompleteMultipartUploadResult>").as_deref(),
        Some("deadbeef-2")
    );

    let list_xml = "<ListBucketResult><IsTruncated>true</IsTruncated>\
        <NextContinuationToken>tok+1</NextContinuationToken>\
        <Contents><Key>prod/sift/r0000000000000001/n1-p0-g1.siftpart</Key></Contents>\
        <Contents><Key>prod/sift/r0000000000000001/n1-p0-g2-v2.siftpart</Key></Contents>\
        </ListBucketResult>";
    let page = parse_list_v2_xml(list_xml, "prod/sift", "r0000000000000001/")?;
    assert_eq!(page.keys.len(), 2);
    assert_eq!(page.next_cursor.as_deref(), Some("tok+1"));

    // S3ObjectStore through mock transport.
    let transport = MockS3Transport::default();
    transport.set_response(S3HttpResponse {
        status: 206,
        content_length: Some(4),
        content_range: Some("bytes 10-13/100".to_owned()),
        etag: None,
        body: b"SIFT".to_vec(),
    });
    let s3 = S3ObjectStore::new(cfg, transport);
    let got = s3.get_range("r0000000000000001/n1-p0-g1.siftpart", 10, 4)?;
    assert_eq!(got, b"SIFT");
    assert!(s3.transport().last_request().is_some());

    // Mismatched Content-Range is rejected as Corrupt.
    let bad_resp = S3HttpResponse {
        status: 206,
        content_length: Some(4),
        content_range: Some("bytes 0-3/100".to_owned()),
        etag: None,
        body: b"SIFT".to_vec(),
    };
    let cr_err = validate_range_response(&bad_resp, "k", 10, 4).err();
    assert_eq!(cr_err.map(|e| e.status), Some(TierStatus::Corrupt));
    Ok(())
}
