//! Removes metadata from photo attachments before they are encrypted and
//! uploaded.
//!
//! Camera JPEGs carry EXIF (GPS position, device model, timestamps), XMP,
//! IPTC and comments, and recipients can read all of it. The native resize
//! re-encodes photos, but an encoder may still write its own EXIF, so the
//! core rewrites the file keeping only what a decoder needs. Orientation is
//! not needed: the native resize bakes the EXIF rotation into the pixels.

use crate::error::ObscuraError;

const SOI: u8 = 0xD8;
const EOI: u8 = 0xD9;
const SOS: u8 = 0xDA;
const APP0: u8 = 0xE0;
const APP2: u8 = 0xE2;
const APP14: u8 = 0xEE;

/// Rebuilds `jpeg` from its decoding segments only.
///
/// Kept byte for byte: frame, Huffman, arithmetic-coding, quantization and
/// restart-interval segments, every scan header and its entropy-coded data,
/// a JFIF APP0, an ICC profile (APP2 `ICC_PROFILE`, which colours the
/// pixels) and an Adobe APP14 (which says how to convert CMYK/YCCK).
/// Dropped: every other APPn (EXIF and XMP in APP1, MPF in APP2, IPTC in
/// APP13, vendor blocks), comments, and anything after EOI, such as an
/// appended motion-photo video.
///
/// A file that does not parse as a baseline or progressive JPEG is an
/// error, not passed through: the only photo source is the native resize,
/// which always writes JPEG, and bytes the parser cannot account for are
/// exactly where metadata would go unnoticed.
pub fn strip_jpeg_metadata(jpeg: &[u8]) -> Result<Vec<u8>, ObscuraError> {
    if !jpeg.starts_with(&[0xFF, SOI]) {
        return Err(malformed());
    }
    let mut out = Vec::with_capacity(jpeg.len());
    out.extend_from_slice(&[0xFF, SOI]);
    let mut pos = 2;
    let mut scanned = false;
    loop {
        if jpeg.get(pos) != Some(&0xFF) {
            return Err(malformed());
        }
        // A marker may be preceded by any number of 0xFF fill bytes.
        while jpeg.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        let marker = *jpeg.get(pos).ok_or_else(malformed)?;
        let segment_start = pos - 1;
        pos += 1;
        match marker {
            EOI if scanned => {
                out.extend_from_slice(&[0xFF, EOI]);
                return Ok(out);
            }
            // SOFn, DHT, DAC, SOS, DQT, DNL, DRI, DHP, EXP, APPn and COM
            // carry a length; anything else here (a second SOI, a stray
            // RSTn, EOI before any scan, reserved codes) is not a JPEG we
            // can account for.
            0xC0..=0xCF | 0xDA..=0xDF | 0xE0..=0xEF | 0xFE => {}
            _ => return Err(malformed()),
        }
        let len_bytes = jpeg.get(pos..pos + 2).ok_or_else(malformed)?;
        let len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
        if len < 2 {
            return Err(malformed());
        }
        let end = pos + len;
        let segment = jpeg.get(segment_start..end).ok_or_else(malformed)?;
        if is_kept(marker, &jpeg[pos + 2..end]) {
            out.extend_from_slice(segment);
        }
        pos = end;
        if marker == SOS {
            scanned = true;
            let scan_end = entropy_coded_end(jpeg, pos)?;
            out.extend_from_slice(&jpeg[pos..scan_end]);
            pos = scan_end;
        }
    }
}

fn is_kept(marker: u8, payload: &[u8]) -> bool {
    match marker {
        APP0 => payload.starts_with(b"JFIF\0"),
        APP2 => payload.starts_with(b"ICC_PROFILE\0"),
        APP14 => payload.starts_with(b"Adobe"),
        0xE0..=0xEF | 0xFE => false,
        _ => true,
    }
}

/// The offset of the marker that ends the entropy-coded data starting at
/// `start`. Inside it, `FF 00` is a stuffed data byte and `FF D0`..`FF D7`
/// are restart markers.
fn entropy_coded_end(jpeg: &[u8], start: usize) -> Result<usize, ObscuraError> {
    let mut pos = start;
    while pos + 1 < jpeg.len() {
        if jpeg[pos] != 0xFF {
            pos += 1;
            continue;
        }
        match jpeg[pos + 1] {
            0x00 | 0xD0..=0xD7 => pos += 2,
            0xFF => pos += 1,
            _ => return Ok(pos),
        }
    }
    Err(malformed())
}

fn malformed() -> ObscuraError {
    ObscuraError::invalid_arg("Photo is not a well-formed JPEG")
}
