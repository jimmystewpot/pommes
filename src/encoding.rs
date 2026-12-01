use std::borrow::Cow;
use std::ops::Range;

use encoding_rs::{DecoderResult, Encoding, UTF_16BE, UTF_16LE, UTF_8};

use crate::PomError;

/// Strips a single leading UTF-8 BOM (`\u{FEFF}`) from `input`, if present.
pub fn strip_utf8_bom(input: &str) -> &str {
    input.strip_prefix('\u{FEFF}').unwrap_or(input)
}

/// Decodes raw XML bytes into UTF-8 text, handling UTF-8/UTF-16 BOMs and
/// `<?xml ... encoding="..."?>` declarations while enforcing `max_decoded_bytes`.
pub fn decode_xml_bytes(bytes: &[u8], max_decoded_bytes: usize) -> Result<Cow<'_, str>, PomError> {
    if let Some((encoding, bom_len)) = Encoding::for_bom(bytes) {
        let rest = &bytes[bom_len..];
        if encoding == UTF_8 {
            return validate_utf8_borrowed(rest, max_decoded_bytes);
        }
        if encoding == UTF_16LE || encoding == UTF_16BE {
            let mut decoded = decode_bounded(rest, encoding, max_decoded_bytes)?;
            normalise_prolog_encoding_to_utf8(&mut decoded, max_decoded_bytes)?;
            return Ok(Cow::Owned(decoded));
        }
    }

    if let Some(span) = find_xml_prolog_encoding_span(bytes) {
        let label = std::str::from_utf8(&bytes[span.clone()]).map_err(|_| PomError::UnsupportedEncoding {
            encoding: String::from_utf8_lossy(&bytes[span]).into_owned(),
        })?;
        if is_iso_8859_1_label(label) {
            let mut decoded = decode_iso_8859_1_bounded(bytes, max_decoded_bytes)?;
            normalise_prolog_encoding_to_utf8(&mut decoded, max_decoded_bytes)?;
            return Ok(Cow::Owned(decoded));
        }
        let encoding = Encoding::for_label(label.as_bytes()).ok_or_else(|| PomError::UnsupportedEncoding {
            encoding: label.to_string(),
        })?;
        if encoding == UTF_8 {
            return validate_utf8_borrowed(bytes, max_decoded_bytes);
        }
        let mut decoded = decode_bounded(bytes, encoding, max_decoded_bytes)?;
        normalise_prolog_encoding_to_utf8(&mut decoded, max_decoded_bytes)?;
        return Ok(Cow::Owned(decoded));
    }

    validate_utf8_borrowed(bytes, max_decoded_bytes)
}

fn is_iso_8859_1_label(label: &str) -> bool {
    let trimmed = label.trim_matches(|c: char| c.is_ascii_whitespace());
    trimmed.eq_ignore_ascii_case("iso-8859-1")
        || trimmed.eq_ignore_ascii_case("iso_8859-1")
        || trimmed.eq_ignore_ascii_case("iso8859-1")
        || trimmed.eq_ignore_ascii_case("iso88591")
        || trimmed.eq_ignore_ascii_case("latin1")
        || trimmed.eq_ignore_ascii_case("latin-1")
        || trimmed.eq_ignore_ascii_case("l1")
        || trimmed.eq_ignore_ascii_case("csisolatin1")
        || trimmed.eq_ignore_ascii_case("ibm819")
        || trimmed.eq_ignore_ascii_case("cp819")
}

fn decode_iso_8859_1_bounded(bytes: &[u8], max_decoded_bytes: usize) -> Result<String, PomError> {
    let mut decoded_len = 0usize;
    for &b in bytes {
        decoded_len = decoded_len.saturating_add(if b < 0x80 { 1 } else { 2 });
        if decoded_len > max_decoded_bytes {
            return Err(PomError::SizeLimitExceeded {
                limit: max_decoded_bytes as u64,
            });
        }
    }

    let mut out = String::with_capacity(decoded_len);
    for &b in bytes {
        out.push(char::from(b));
    }
    Ok(out)
}

fn validate_utf8_borrowed(bytes: &[u8], max_decoded_bytes: usize) -> Result<Cow<'_, str>, PomError> {
    if bytes.len() > max_decoded_bytes {
        return Err(PomError::SizeLimitExceeded {
            limit: max_decoded_bytes as u64,
        });
    }

    match std::str::from_utf8(bytes) {
        Ok(valid) => Ok(Cow::Borrowed(valid)),
        Err(_) => match String::from_utf8(bytes.to_vec()) {
            Err(err) => Err(PomError::InvalidUtf8(err)),
            Ok(_) => unreachable!("str::from_utf8 failed so String::from_utf8 must also fail"),
        },
    }
}

fn decode_bounded(bytes: &[u8], encoding: &'static Encoding, max_decoded_bytes: usize) -> Result<String, PomError> {
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let max_buf = max_decoded_bytes.saturating_add(4);
    let mut out = String::new();
    let mut offset = 0usize;

    loop {
        let target_cap = if out.capacity() == 0 {
            bytes.len().min(max_decoded_bytes).saturating_add(4)
        } else {
            out.capacity().saturating_mul(2).min(max_buf)
        };
        if target_cap > out.capacity() {
            out.reserve_exact(target_cap - out.len());
        }

        let (result, read) = decoder.decode_to_string_without_replacement(&bytes[offset..], &mut out, true);
        offset = offset.saturating_add(read);

        if out.len() > max_decoded_bytes {
            return Err(PomError::SizeLimitExceeded {
                limit: max_decoded_bytes as u64,
            });
        }

        match result {
            DecoderResult::InputEmpty => return Ok(out),
            DecoderResult::Malformed(_, _) => {
                return Err(PomError::InvalidEncoding {
                    encoding: encoding.name().to_string(),
                });
            },
            DecoderResult::OutputFull => {
                if out.capacity() >= max_buf {
                    return Err(PomError::SizeLimitExceeded {
                        limit: max_decoded_bytes as u64,
                    });
                }
            },
        }
    }
}

fn normalise_prolog_encoding_to_utf8(decoded: &mut String, max_decoded_bytes: usize) -> Result<(), PomError> {
    if let Some(span) = find_xml_prolog_encoding_span(decoded.as_bytes()) {
        if &decoded[span.clone()] != "UTF-8" {
            decoded.replace_range(span, "UTF-8");
        }
        if decoded.len() > max_decoded_bytes {
            return Err(PomError::SizeLimitExceeded {
                limit: max_decoded_bytes as u64,
            });
        }
    }
    Ok(())
}

fn find_xml_prolog_encoding_span(bytes: &[u8]) -> Option<Range<usize>> {
    if !bytes.starts_with(b"<?xml") {
        return None;
    }
    let after_xml = bytes.get(5)?;
    if !after_xml.is_ascii_whitespace() {
        return None;
    }

    let rest = &bytes[5..];
    let mut end = None;
    let mut idx = 0;
    while idx + 1 < rest.len() {
        let b = rest[idx];
        if b == b'?' && rest[idx + 1] == b'>' {
            end = Some(idx);
            break;
        }
        if b == b'<' || !b.is_ascii() {
            return None;
        }
        idx += 1;
    }
    let end = end?;
    let attrs = &rest[..end];
    let mut i = 0;

    while i < attrs.len() {
        while i < attrs.len() && attrs[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= attrs.len() {
            break;
        }

        let name_start = i;
        while i < attrs.len()
            && (attrs[i].is_ascii_alphanumeric() || attrs[i] == b'_' || attrs[i] == b'-' || attrs[i] == b'.')
        {
            i += 1;
        }
        let name = &attrs[name_start..i];
        if name.is_empty() {
            break;
        }

        while i < attrs.len() && attrs[i].is_ascii_whitespace() {
            i += 1;
        }
        if attrs.get(i) != Some(&b'=') {
            break;
        }
        i += 1;

        while i < attrs.len() && attrs[i].is_ascii_whitespace() {
            i += 1;
        }
        let quote = match attrs.get(i).copied() {
            Some(q @ (b'"' | b'\'')) => q,
            _ => break,
        };
        i += 1;

        let val_start = i;
        while i < attrs.len() && attrs[i] != quote {
            i += 1;
        }
        if i >= attrs.len() {
            break;
        }
        let val_end = i;
        i += 1;

        if name == b"encoding" {
            return Some((5 + val_start)..(5 + val_end));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::{decode_xml_bytes, strip_utf8_bom};
    use crate::{parse_reader, parse_str_with_limits, ParseLimits, PomError};

    #[test]
    fn plain_utf8_borrows_without_copying() {
        let xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><project/>";
        let decoded = decode_xml_bytes(xml, 1024).expect("plain UTF-8 should decode");
        assert!(
            matches!(decoded, Cow::Borrowed(_)),
            "expected Cow::Borrowed for plain UTF-8, got Owned"
        );
        assert_eq!(decoded.as_ref(), "<?xml version=\"1.0\" encoding=\"UTF-8\"?><project/>");
    }

    #[test]
    fn strip_utf8_bom_removes_single_leading_bom() {
        assert_eq!(strip_utf8_bom("\u{FEFF}<project/>"), "<project/>");
        assert_eq!(strip_utf8_bom("<project/>"), "<project/>");
    }

    #[test]
    fn decode_xml_bytes_strips_utf8_bom_and_borrows() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"<project/>");
        let decoded = decode_xml_bytes(&bytes, 1024).expect("UTF-8 with BOM should decode");
        assert!(
            matches!(decoded, Cow::Borrowed(_)),
            "expected Cow::Borrowed after stripping UTF-8 BOM"
        );
        assert_eq!(decoded.as_ref(), "<project/>");
    }

    #[test]
    fn decode_iso_8859_1_with_accented_character() {
        let mut bytes = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><name>Jos".to_vec();
        bytes.push(0xE9); // 'é' in ISO-8859-1
        bytes.extend_from_slice(b"</name>");

        let decoded = decode_xml_bytes(&bytes, 1024).expect("ISO-8859-1 should decode");
        assert!(
            decoded.contains("<name>Jos\u{00E9}</name>"),
            "unexpected decoded output: {}",
            decoded
        );
        assert!(
            decoded.contains("encoding=\"UTF-8\""),
            "expected prolog encoding to be normalised to UTF-8, got: {}",
            decoded
        );
    }

    #[test]
    fn decode_iso_8859_1_preserves_c1_byte_0x80_without_windows_1252_aliasing() {
        let mut bytes = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><name>".to_vec();
        bytes.push(0x80); // U+0080 in strict ISO-8859-1, NOT '€' (U+20AC)
        bytes.push(0xE9); // 'é'
        bytes.extend_from_slice(b"</name>");

        let decoded = decode_xml_bytes(&bytes, 1024).expect("ISO-8859-1 should decode strictly");
        assert!(
            decoded.contains("<name>\u{0080}\u{00E9}</name>"),
            "expected U+0080 + U+00E9 for ISO-8859-1, got: {:?}",
            decoded
        );
        assert!(
            !decoded.contains('\u{20AC}'),
            "ISO-8859-1 must not map 0x80 to Windows-1252 Euro sign"
        );
    }

    #[test]
    fn decode_iso_8859_1_with_long_whitespace_in_prolog() {
        let padding = " ".repeat(320);
        let mut bytes = format!(
            "<?xml version=\"1.0\"{}encoding=\"ISO-8859-1\"{}?><name>Jos",
            padding, padding
        )
        .into_bytes();
        bytes.push(0xE9);
        bytes.extend_from_slice(b"</name>");

        let decoded =
            decode_xml_bytes(&bytes, 4096).expect("ISO-8859-1 with >300 bytes prolog whitespace should decode");
        assert!(
            decoded.contains("<name>Jos\u{00E9}</name>"),
            "unexpected decoded output: {}",
            decoded
        );
        assert!(
            decoded.contains("encoding=\"UTF-8\""),
            "expected prolog encoding to be normalised to UTF-8"
        );
    }

    #[test]
    fn decode_windows_1252_with_euro_sign() {
        let mut bytes = b"<?xml version=\"1.0\" encoding='Windows-1252'?><name>100".to_vec();
        bytes.push(0x80); // '€' in Windows-1252
        bytes.extend_from_slice(b"</name>");

        let decoded = decode_xml_bytes(&bytes, 1024).expect("Windows-1252 should decode");
        assert!(
            decoded.contains("<name>100\u{20AC}</name>"),
            "unexpected decoded output: {}",
            decoded
        );
    }

    #[test]
    fn decode_utf16le_with_bom() {
        let text = "<?xml version=\"1.0\" encoding=\"UTF-16\"?><name>Jos\u{00E9}</name>";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }

        let decoded = decode_xml_bytes(&bytes, 1024).expect("UTF-16LE with BOM should decode");
        assert!(
            decoded.contains("<name>Jos\u{00E9}</name>"),
            "unexpected decoded output: {}",
            decoded
        );
    }

    #[test]
    fn decode_utf16be_with_bom() {
        let text = "<?xml version=\"1.0\" encoding=\"UTF-16\"?><name>Jos\u{00E9}</name>";
        let mut bytes = vec![0xFE, 0xFF];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }

        let decoded = decode_xml_bytes(&bytes, 1024).expect("UTF-16BE with BOM should decode");
        assert!(
            decoded.contains("<name>Jos\u{00E9}</name>"),
            "unexpected decoded output: {}",
            decoded
        );
    }

    #[test]
    fn unknown_encoding_returns_unsupported_encoding() {
        let xml = b"<?xml version=\"1.0\" encoding=\"NOT-A-REAL-ENCODING\"?><project/>";
        let err = decode_xml_bytes(xml, 1024).expect_err("unknown encoding should fail");
        match err {
            PomError::UnsupportedEncoding { encoding } => assert_eq!(encoding, "NOT-A-REAL-ENCODING"),
            other => panic!("expected UnsupportedEncoding, got {:?}", other),
        }
    }

    #[test]
    fn unpaired_utf16_surrogate_returns_invalid_encoding() {
        // UTF-16LE BOM followed by lone high surrogate 0xD800
        let bytes = [0xFF, 0xFE, 0x00, 0xD8];
        let err = decode_xml_bytes(&bytes, 1024).expect_err("unpaired UTF-16 surrogate should fail");
        match err {
            PomError::InvalidEncoding { encoding } => assert_eq!(encoding, "UTF-16LE"),
            other => panic!("expected InvalidEncoding, got {:?}", other),
        }
    }

    #[test]
    fn truncated_utf16le_returns_invalid_encoding() {
        // UTF-16LE BOM followed by an odd trailing byte
        let bytes = [0xFF, 0xFE, 0xFD];
        let err = decode_xml_bytes(&bytes, 1024).expect_err("truncated UTF-16LE should fail");
        match err {
            PomError::InvalidEncoding { encoding } => assert_eq!(encoding, "UTF-16LE"),
            other => panic!("expected InvalidEncoding, got {:?}", other),
        }
    }

    #[test]
    fn invalid_raw_utf8_returns_invalid_utf8() {
        let bytes = [0x80, 0x81, 0x82];
        let err = decode_xml_bytes(&bytes, 1024).expect_err("invalid raw UTF-8 should fail");
        match err {
            PomError::InvalidUtf8(_) => {},
            other => panic!("expected InvalidUtf8, got {:?}", other),
        }
    }

    #[test]
    fn decoded_output_exceeding_max_decoded_bytes_returns_size_limit_exceeded() {
        // 20 ISO-8859-1 0xE9 bytes expand to 40 UTF-8 bytes, plus the prolog.
        let mut bytes = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>".to_vec();
        bytes.extend_from_slice(&[0xE9; 20]);
        // Raw length is 43 + 20 = 63, decoded length is 43 + 40 = 83 (before prolog normalisation).
        // Set max_decoded_bytes = 70 so raw fits but decoded exceeds cap.
        let err = decode_xml_bytes(&bytes, 70).expect_err("expanded output should exceed limit");
        match err {
            PomError::SizeLimitExceeded { limit } => assert_eq!(limit, 70),
            other => panic!("expected SizeLimitExceeded, got {:?}", other),
        }
    }

    #[test]
    fn parse_reader_end_to_end_iso_8859_1_pom() {
        let mut bytes = br#"<?xml version="1.0" encoding="ISO-8859-1"?>
<project>
  <modelVersion>4.0.0</modelVersion>
  <groupId>org.example</groupId>
  <artifactId>demo</artifactId>
  <version>1.0.0</version>
  <name>Jos"#
            .to_vec();
        bytes.push(0xE9);
        bytes.extend_from_slice(
            br#"</name>
</project>
"#,
        );

        let project = parse_reader(&bytes[..], &ParseLimits::default()).expect("ISO-8859-1 POM should parse");
        assert_eq!(project.artifact_id, "demo");
        assert_eq!(project.name.as_deref(), Some("Jos\u{00E9}"));
    }

    #[test]
    fn parse_reader_and_parse_str_handle_utf8_bom_pom() {
        let pom_str = "\u{FEFF}<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<project>
  <modelVersion>4.0.0</modelVersion>
  <groupId>org.example</groupId>
  <artifactId>bom-demo</artifactId>
  <version>1.0.0</version>
</project>";

        let from_str = parse_str_with_limits(pom_str, &ParseLimits::default()).expect("UTF-8 BOM str should parse");
        assert_eq!(from_str.artifact_id, "bom-demo");

        let from_reader =
            parse_reader(pom_str.as_bytes(), &ParseLimits::default()).expect("UTF-8 BOM reader should parse");
        assert_eq!(from_reader.artifact_id, "bom-demo");
    }

    #[test]
    fn parse_reader_end_to_end_utf16le_pom() {
        let pom_str = "<?xml version=\"1.0\" encoding=\"UTF-16\"?>
<project>
  <modelVersion>4.0.0</modelVersion>
  <groupId>org.example</groupId>
  <artifactId>utf16-demo</artifactId>
  <version>1.0.0</version>
  <name>Jos\u{00E9}</name>
</project>";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in pom_str.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }

        let project = parse_reader(&bytes[..], &ParseLimits::default()).expect("UTF-16LE POM should parse");
        assert_eq!(project.artifact_id, "utf16-demo");
        assert_eq!(project.name.as_deref(), Some("Jos\u{00E9}"));
    }

    #[test]
    fn parse_reader_end_to_end_utf16be_pom() {
        let pom_str = "<?xml version=\"1.0\" encoding=\"UTF-16\"?>
<project>
  <modelVersion>4.0.0</modelVersion>
  <groupId>org.example</groupId>
  <artifactId>utf16be-demo</artifactId>
  <version>1.0.0</version>
  <name>Jos\u{00E9}</name>
</project>";
        let mut bytes = vec![0xFE, 0xFF];
        for unit in pom_str.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }

        let project = parse_reader(&bytes[..], &ParseLimits::default()).expect("UTF-16BE POM should parse");
        assert_eq!(project.artifact_id, "utf16be-demo");
        assert_eq!(project.name.as_deref(), Some("Jos\u{00E9}"));
    }
}
