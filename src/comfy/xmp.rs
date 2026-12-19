//! The XMP packet: description and tags in the forms photo managers read.
//!
//! - `digiKam:TagsList` (levels joined by `/`): what Immich reads first.
//! - `lr:hierarchicalSubject` (levels joined by `|`): Lightroom and others.
//! - `dc:subject`: the last levels, as plain keywords.

use std::collections::HashSet;

use super::Generation;

pub(super) fn packet(g: &Generation, tags: &[[String; 3]]) -> String {
    let mut body = String::new();
    if let Some(text) = &g.positive {
        body.push_str(&format!(
            "   <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:description>\n",
            escape(text)
        ));
    }
    if !tags.is_empty() {
        let list = |kind: &str, items: Vec<String>| {
            let items: String = items
                .iter()
                .map(|i| format!("<rdf:li>{}</rdf:li>", escape(i)))
                .collect();
            format!("<rdf:{kind}>{items}</rdf:{kind}>")
        };
        let mut seen = HashSet::new();
        let leaves: Vec<String> = tags
            .iter()
            .map(|t| t[2].clone())
            .filter(|l| seen.insert(l.clone()))
            .collect();
        body.push_str(&format!(
            "   <dc:subject>{}</dc:subject>\n",
            list("Bag", leaves)
        ));
        let joined = |sep: &str| tags.iter().map(|t| t.join(sep)).collect();
        body.push_str(&format!(
            "   <lr:hierarchicalSubject>{}</lr:hierarchicalSubject>\n",
            list("Bag", joined("|"))
        ));
        body.push_str(&format!(
            "   <digiKam:TagsList>{}</digiKam:TagsList>\n",
            list("Seq", joined("/"))
        ));
    }
    format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n \
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n  \
<rdf:Description rdf:about=\"\"\n    \
xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n    \
xmlns:lr=\"http://ns.adobe.com/lightroom/1.0/\"\n    \
xmlns:digiKam=\"http://www.digikam.org/ns/1.0/\"\n    \
xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\">\n   \
<xmp:CreatorTool>ComfyUI</xmp:CreatorTool>\n\
{body}  </rdf:Description>\n </rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"r\"?>"
    )
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            // Not allowed in XML 1.0.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}
