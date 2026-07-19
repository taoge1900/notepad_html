//! Encoding detection and read/write helpers.
//!
//! Pipeline mirrors Notepad3: BOM sniff first, then statistical detection via
//! [`chardetng`] (Mozilla's detector, the Rust successor to uchardet). Falls
//! back to UTF-8. Decoding uses [`encoding_rs`] for non-UTF-8 legacy codepages.

use chardetng::EncodingDetector;
use content_inspector::ContentType;

/// Result of reading a file's bytes into a String, retaining the encoding used.
pub struct DecodedText {
    pub text: String,
    /// Human-readable label, e.g. "UTF-8", "UTF-16LE", "GBK".
    pub label: String,
    /// Whether a BOM was present and should be written back on save.
    pub has_bom: bool,
}

/// Possible BOMs, longest first.
fn sniff_bom(bytes: &[u8]) -> Option<(&'static str, usize)> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Some(("UTF-8", 3))
    } else if bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        Some(("UTF-32LE", 4))
    } else if bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) {
        Some(("UTF-32BE", 4))
    } else if bytes.starts_with(&[0xFF, 0xFE]) {
        Some(("UTF-16LE", 2))
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        Some(("UTF-16BE", 2))
    } else {
        None
    }
}

/// Quick ASCII / valid-UTF-8 check via content_inspector.
fn content_type(bytes: &[u8]) -> ContentType {
    content_inspector::inspect(bytes)
}

/// Decode raw file bytes into a String with detected encoding.
pub fn decode(bytes: &[u8]) -> DecodedText {
    // 1. BOM sniff.
    if let Some((enc, bom_len)) = sniff_bom(bytes) {
        let body = &bytes[bom_len..];
        let (text, label) = match enc {
            "UTF-8" => (
                String::from_utf8_lossy(body).into_owned(),
                "UTF-8".to_string(),
            ),
            "UTF-16LE" => decode_utf16(body, true),
            "UTF-16BE" => decode_utf16(body, false),
            "UTF-32LE" => decode_utf32(body, true),
            "UTF-32BE" => decode_utf32(body, false),
            _ => unreachable!(),
        };
        return DecodedText {
            text,
            label,
            has_bom: true,
        };
    }

    // 2. Binary? Replace invalid bytes; keep going as text.
    let _ = content_type(bytes);

    // 3. If it's already valid UTF-8, accept directly (most common case).
    if let Ok(s) = std::str::from_utf8(bytes) {
        return DecodedText {
            text: s.to_string(),
            label: "UTF-8".to_string(),
            has_bom: false,
        };
    }

    // 4. Statistical detection.
    let mut det = EncodingDetector::new();
    det.feed(bytes, true);
    let enc = det.guess(None, true);
    let (cow, _enc_used, _had_errors) = enc.decode(bytes);
    DecodedText {
        text: cow.into_owned(),
        label: enc.name().to_string(),
        has_bom: false,
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> (String, String) {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    let label = if little_endian {
        "UTF-16LE"
    } else {
        "UTF-16BE"
    };
    (String::from_utf16_lossy(&units), label.to_string())
}

fn decode_utf32(bytes: &[u8], little_endian: bool) -> (String, String) {
    let text = bytes
        .chunks_exact(4)
        .map(|quad| {
            let value = if little_endian {
                u32::from_le_bytes([quad[0], quad[1], quad[2], quad[3]])
            } else {
                u32::from_be_bytes([quad[0], quad[1], quad[2], quad[3]])
            };
            char::from_u32(value).unwrap_or('\u{FFFD}')
        })
        .collect();
    let label = if little_endian {
        "UTF-32LE"
    } else {
        "UTF-32BE"
    };
    (text, label.to_string())
}

/// Encode a String back to bytes given a label. UTF-8 with optional BOM by default.
pub fn encode(text: &str, label: &str, with_bom: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let upper = label.to_uppercase();
    match upper.as_str() {
        "UTF-8" => {
            if with_bom {
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            out.extend_from_slice(text.as_bytes());
        }
        "UTF-16LE" => {
            if with_bom {
                out.extend_from_slice(&[0xFF, 0xFE]);
            }
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
        }
        "UTF-16BE" => {
            if with_bom {
                out.extend_from_slice(&[0xFE, 0xFF]);
            }
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
        }
        "UTF-32LE" => {
            if with_bom {
                out.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x00]);
            }
            for ch in text.chars() {
                out.extend_from_slice(&(ch as u32).to_le_bytes());
            }
        }
        "UTF-32BE" => {
            if with_bom {
                out.extend_from_slice(&[0x00, 0x00, 0xFE, 0xFF]);
            }
            for ch in text.chars() {
                out.extend_from_slice(&(ch as u32).to_be_bytes());
            }
        }
        other => {
            if let Some(enc) = encoding_rs::Encoding::for_label(other.as_bytes()) {
                let (cow, _enc, _err) = enc.encode(text);
                out.extend_from_slice(&cow);
            } else {
                out.extend_from_slice(text.as_bytes());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_surrogate_pair_decodes_once() {
        let bytes = [0xFF, 0xFE, 0x3D, 0xD8, 0x00, 0xDE]; // U+1F600
        let decoded = decode(&bytes);
        assert_eq!(decoded.text, "😀");
        assert_eq!(decoded.label, "UTF-16LE");
        assert!(decoded.has_bom);
    }

    #[test]
    fn utf16_round_trip_preserves_bom_and_non_bmp_text() {
        let bytes = encode("A😀中", "UTF-16BE", true);
        assert!(bytes.starts_with(&[0xFE, 0xFF]));
        assert_eq!(decode(&bytes).text, "A😀中");
    }

    #[test]
    fn utf32_round_trip_is_not_misdecoded_as_utf8() {
        for label in ["UTF-32LE", "UTF-32BE"] {
            let bytes = encode("A😀中", label, true);
            let decoded = decode(&bytes);
            assert_eq!(decoded.text, "A😀中");
            assert_eq!(decoded.label, label);
        }
    }
}
