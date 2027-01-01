// SPDX-License-Identifier: MIT OR Apache-2.0

//! The title, caption, keywords and credits in a photo's embedded XMP, for
//! the platforms without ImageIO, which reads them itself.

use super::image_decode::Credits;

const DC_NS: &str = "http://purl.org/dc/elements/1.1/";
/// Far more than any caption, and a bound on what is parsed.
const MAX_XMP_BYTES: usize = 4 << 20;

/// Empty for a packet that is too large or isn't XML.
pub(super) fn credits(packet: &[u8]) -> Credits {
    let packet = packet.get(..MAX_XMP_BYTES + 1).map_or(packet, |_| &[]);
    let text = String::from_utf8_lossy(packet);
    let text = text.trim_matches(|c: char| c == '\0' || c == '\u{feff}' || c.is_whitespace());
    let Ok(doc) = roxmltree::Document::parse(text) else {
        return Credits::default();
    };
    // Each is an `rdf:Alt`, `Bag` or `Seq` of `rdf:li`. An `Alt` has a text
    // per language, the default one first.
    let items = |name: &str| -> Vec<String> {
        let property = doc
            .descendants()
            .find(|n| n.tag_name().namespace() == Some(DC_NS) && n.tag_name().name() == name);
        property
            .into_iter()
            .flat_map(|p| p.descendants().filter(|n| n.tag_name().name() == "li"))
            .filter_map(|li| li.text().map(str::to_string))
            .collect()
    };
    let first = |name| items(name).into_iter().next();
    Credits {
        title: first("title"),
        caption: first("description"),
        keywords: items("subject"),
        creators: items("creator"),
        copyright: first("rights"),
    }
    .tidied()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\
        <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
        <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
        <rdf:Description xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\
        <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Dusk</rdf:li>\
        <rdf:li xml:lang=\"fr\">Soir</rdf:li></rdf:Alt></dc:title>\
        <dc:description><rdf:Alt><rdf:li> Boats &amp; sea </rdf:li></rdf:Alt></dc:description>\
        <dc:subject><rdf:Bag><rdf:li>boat</rdf:li><rdf:li> </rdf:li>\
        <rdf:li>Z\u{fc}rich</rdf:li></rdf:Bag></dc:subject>\
        <dc:creator><rdf:Seq><rdf:li>Ann</rdf:li><rdf:li>Bo</rdf:li></rdf:Seq></dc:creator>\
        <dc:rights><rdf:Alt><rdf:li>\u{a9} Ann</rdf:li></rdf:Alt></dc:rights>\
        </rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>";

    #[test]
    fn a_packet_gives_its_credits_tidied() {
        let found = credits(PACKET.as_bytes());
        assert_eq!(found.title.as_deref(), Some("Dusk"));
        assert_eq!(found.caption.as_deref(), Some("Boats & sea"));
        assert_eq!(found.keywords, ["boat", "Z\u{fc}rich"]);
        assert_eq!(found.creators, ["Ann", "Bo"]);
        assert_eq!(found.copyright.as_deref(), Some("\u{a9} Ann"));
    }

    /// A JPEG file with `segments` as its APP1 blocks, read back.
    fn read_with(tag: &str, segments: &[Vec<u8>]) -> Credits {
        use crate::decode::image_decode::read_metadata;
        use crate::decode::image_encode::{encode_jpeg, JpegQuality};
        let name = format!("lp-credits-{tag}-{}.jpg", std::process::id());
        let path = std::env::temp_dir().join(name);
        encode_jpeg(&path, 16, 16, &[128; 16 * 16 * 4], JpegQuality::Export).unwrap();
        let jpeg = std::fs::read(&path).unwrap();
        let mut out = jpeg[..2].to_vec();
        for segment in segments {
            out.extend([0xFF, 0xE1]);
            out.extend(((segment.len() + 2) as u16).to_be_bytes());
            out.extend(segment);
        }
        out.extend(&jpeg[2..]);
        std::fs::write(&path, out).unwrap();
        let credits = read_metadata(&path).credits;
        let _ = std::fs::remove_file(&path);
        credits
    }

    #[test]
    fn a_photos_xmp_is_read_from_its_file() {
        let segment = [b"http://ns.adobe.com/xap/1.0/\0", PACKET.as_bytes()].concat();
        assert_eq!(read_with("xmp", &[segment]), credits(PACKET.as_bytes()));
        assert_eq!(read_with("none", &[]), Credits::default());
    }

    #[test]
    fn a_cameras_exif_credits_are_read_from_its_file() {
        use exif::{Field, In, Tag, Value};
        let fields = [
            (Tag::ImageDescription, "Harbour"),
            (Tag::Artist, "Ann "),
            (Tag::Copyright, "Ann Ltd"),
        ]
        .map(|(tag, text)| Field {
            tag,
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![text.as_bytes().to_vec()]),
        });
        let mut writer = exif::experimental::Writer::new();
        fields.iter().for_each(|f| writer.push_field(f));
        let mut tiff = std::io::Cursor::new(Vec::new());
        writer.write(&mut tiff, false).unwrap();
        let segment = [b"Exif\0\0", tiff.into_inner().as_slice()].concat();
        let expected = Credits {
            caption: Some("Harbour".into()),
            creators: vec!["Ann".into()],
            copyright: Some("Ann Ltd".into()),
            ..Default::default()
        };
        assert_eq!(read_with("exif", &[segment]), expected);
    }

    #[test]
    fn a_cut_or_bad_or_huge_packet_gives_none() {
        let packet = PACKET.as_bytes();
        for cut in 0..packet.len() - 20 {
            let _ = credits(&packet[..cut]);
        }
        let mut huge = packet.to_vec();
        huge.resize(MAX_XMP_BYTES + 1, b' ');
        for bad in [&packet[..packet.len() / 2], b"\xff\xfe\0", b"", &huge] {
            assert_eq!(credits(bad), Credits::default());
        }
    }

    #[test]
    fn a_long_text_and_a_long_list_are_cut() {
        let long = Credits {
            caption: Some("\u{e9}".repeat(100_000)),
            keywords: vec!["k".into(); 100_000],
            ..Default::default()
        }
        .tidied();
        assert!(long.caption.is_some_and(|c| c.chars().count() < 10_000));
        assert!(long.keywords.len() < 1_000);
    }
}
