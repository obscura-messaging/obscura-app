use obscura_core::error::ObscuraError;
use obscura_core::media::strip_jpeg_metadata;

fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let len = u16::try_from(payload.len() + 2).unwrap();
    let mut seg = vec![0xFF, marker];
    seg.extend_from_slice(&len.to_be_bytes());
    seg.extend_from_slice(payload);
    seg
}

struct Parts {
    jfif: Vec<u8>,
    icc: Vec<u8>,
    adobe: Vec<u8>,
    dqt: Vec<u8>,
    sof: Vec<u8>,
    dht: Vec<u8>,
    dri: Vec<u8>,
    sos1: Vec<u8>,
    sos2: Vec<u8>,
}

fn parts() -> Parts {
    Parts {
        jfif: segment(0xE0, b"JFIF\0\x01\x02\x00\x00\x01\x00\x01\x00\x00"),
        icc: segment(0xE2, b"ICC_PROFILE\0\x01\x01profile-bytes"),
        adobe: segment(0xEE, b"Adobe\0\x64\0\0\0\0\x01"),
        dqt: segment(0xDB, &[0u8; 65]),
        sof: segment(0xC2, &[8, 0, 16, 0, 16, 1, 1, 0x11, 0]),
        dht: segment(
            0xC4,
            &[0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x2A],
        ),
        dri: segment(0xDD, &[0, 4]),
        // Scan header, then entropy-coded data with a stuffed 0xFF00, a
        // restart marker, and an 0xFF fill byte before the next marker.
        sos1: [
            segment(0xDA, &[1, 1, 0, 0, 63, 0]),
            vec![0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56, 0xFF],
        ]
        .concat(),
        sos2: [segment(0xDA, &[1, 1, 0, 0, 63, 0x10]), vec![0x78, 0x9A]].concat(),
    }
}

#[test]
fn strips_exif_xmp_iptc_mpf_comments_and_trailers_keeping_image_segments_verbatim() {
    let p = parts();
    let exif = segment(0xE1, b"Exif\0\0MM\0*GPS 51.5007N 0.1246W iPhone 15 Pro");
    let xmp = segment(
        0xE1,
        b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>secret</x:xmpmeta>",
    );
    let mpf = segment(0xE2, b"MPF\0secondary image index");
    let iptc = segment(0xED, b"Photoshop 3.0\08BIM byline: secret");
    let vendor = segment(0xEB, b"vendor block secret");
    let comment = segment(0xFE, b"shot at home secret");
    let input = [
        vec![0xFF, 0xD8],
        p.jfif.clone(),
        exif,
        xmp,
        p.icc.clone(),
        mpf,
        p.adobe.clone(),
        iptc,
        vec![0xFF, 0xFF], // fill bytes before a marker
        p.dqt.clone(),
        p.sof.clone(),
        comment,
        p.dht.clone(),
        p.dri.clone(),
        p.sos1.clone(),
        vendor,
        p.sos2.clone(),
        vec![0xFF, 0xD9],
        b"appended motion photo secret".to_vec(),
    ]
    .concat();

    let stripped = strip_jpeg_metadata(&input).unwrap();

    let expected = [
        vec![0xFF, 0xD8],
        p.jfif,
        p.icc,
        p.adobe,
        p.dqt,
        p.sof,
        p.dht,
        p.dri,
        p.sos1,
        p.sos2,
        vec![0xFF, 0xD9],
    ]
    .concat();
    assert_eq!(stripped, expected);
    assert!(!stripped.windows(6).any(|w| w == b"secret"));
    assert_eq!(strip_jpeg_metadata(&stripped).unwrap(), stripped);
}

#[test]
fn rejects_what_it_cannot_account_for() {
    let p = parts();
    let valid = [
        vec![0xFF, 0xD8],
        p.dqt.clone(),
        p.sof.clone(),
        p.dht.clone(),
        p.sos2.clone(),
        vec![0xFF, 0xD9],
    ]
    .concat();
    assert!(strip_jpeg_metadata(&valid).is_ok());

    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    let no_eoi = valid[..valid.len() - 2].to_vec();
    let truncated_segment = valid[..2 + p.dqt.len() - 10].to_vec();
    let no_scan = [vec![0xFF, 0xD8], p.dqt.clone(), vec![0xFF, 0xD9]].concat();
    let short_length = [
        vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x01],
        valid[2..].to_vec(),
    ]
    .concat();
    let reserved_marker = [
        vec![0xFF, 0xD8],
        segment(0xF0, b"jpg0"),
        valid[2..].to_vec(),
    ]
    .concat();
    let stray_restart = [vec![0xFF, 0xD8, 0xFF, 0xD0], valid[2..].to_vec()].concat();
    let junk_between_segments = [vec![0xFF, 0xD8, 0x00], valid[2..].to_vec()].concat();
    let truncated_scan_trailing_ff = [
        vec![0xFF, 0xD8],
        p.dqt.clone(),
        p.sof.clone(),
        p.dht.clone(),
        p.sos2.clone(),
        vec![0xFF],
    ]
    .concat();

    for (name, bytes) in [
        ("empty", vec![]),
        ("soi only", vec![0xFF, 0xD8]),
        ("png", png),
        ("no eoi", no_eoi),
        ("truncated segment", truncated_segment),
        ("eoi before any scan", no_scan),
        ("length below 2", short_length),
        ("reserved marker", reserved_marker),
        ("restart marker outside a scan", stray_restart),
        ("bytes between segments", junk_between_segments),
        ("truncated scan ending in 0xFF", truncated_scan_trailing_ff),
    ] {
        assert!(
            matches!(
                strip_jpeg_metadata(&bytes),
                Err(ObscuraError::InvalidArgument { .. })
            ),
            "{name} was accepted"
        );
    }
}

#[test]
fn accepts_and_strips_empty_zero_payload_metadata_segments() {
    let p = parts();
    let empty_app1 = segment(0xE1, b"");
    let empty_comment = segment(0xFE, b"");
    let input = [
        vec![0xFF, 0xD8],
        empty_app1,
        p.dqt.clone(),
        p.sof.clone(),
        empty_comment,
        p.dht.clone(),
        p.sos2.clone(),
        vec![0xFF, 0xD9],
    ]
    .concat();

    let expected = [
        vec![0xFF, 0xD8],
        p.dqt,
        p.sof,
        p.dht,
        p.sos2,
        vec![0xFF, 0xD9],
    ]
    .concat();
    assert_eq!(strip_jpeg_metadata(&input).unwrap(), expected);
}
