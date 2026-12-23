//! XML signatures as SAML uses them (for `xml-crypto`): one signature inside the
//! element it signs, exclusive canonicalization, RSA. Anything else is refused.

use super::media::decode;
use ring::{digest, signature};
use roxmltree::{Document, Node, NodeType};
use std::collections::{BTreeMap, BTreeSet, HashSet};

const DSIG: &str = "http://www.w3.org/2000/09/xmldsig#";
const ENVELOPED: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
const EXCLUSIVE: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const EXCLUSIVE_WITH_COMMENTS: &str = "http://www.w3.org/2001/10/xml-exc-c14n#WithComments";
/// Canonicalization is recursive.
const MAX_DEPTH: usize = 64;
/// The most namespaces an element may see; real responses have about ten.
const MAX_NAMESPACES: usize = 100;
/// The most bytes of `SignedInfo`, which is read before the signature is checked.
const MAX_SIGNED_INFO: usize = 8 * 1024;

/// `None` also for a document type declaration, so there are no entities, and
/// for two elements with one ID.
pub fn parse(xml: &str) -> Option<Document<'_>> {
    // Anybody can send a message, and the parser needs quadratic time for the
    // attributes of an element and quadratic memory for nested namespaces.
    if xml.matches("xmlns").count() > 5000 || xml.split('<').any(|tag| tag.matches('=').count() > 1000) {
        return None;
    }
    let doc = Document::parse(xml).ok()?;
    let mut ids = HashSet::new();
    let fine = doc.descendants().all(|n| {
        let mut own = n.attributes().filter(|a| a.name().eq_ignore_ascii_case("id"));
        n.ancestors().nth(MAX_DEPTH).is_none()
            && n.namespaces().len() <= MAX_NAMESPACES
            && own.all(|a| ids.insert(a.value()))
    });
    fine.then_some(doc)
}

pub fn children<'a, 'i>(el: Node<'a, 'i>, ns: &'a str, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> {
    el.children().filter(move |c| c.has_tag_name((ns, name)))
}

/// The child element with this name, if there is exactly one.
pub fn only<'a, 'i>(el: Node<'a, 'i>, ns: &'a str, name: &'a str) -> Option<Node<'a, 'i>> {
    let mut found = children(el, ns, name);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// All of the element's own text. A comment inside splits it into several nodes.
pub fn text(el: Node) -> String {
    el.children().filter(Node::is_text).filter_map(|t| t.text()).collect()
}

/// The canonical text of `el` without its signature, if that signature was made
/// with `key` (an `RSAPublicKey`). Only this text is signed: read it, never `el`.
pub fn signed_content(el: Node, key: &[u8]) -> Option<String> {
    let id = el.attribute("ID")?;
    let signature = only(el, DSIG, "Signature")?;
    let info = only(signature, DSIG, "SignedInfo").filter(|i| i.range().len() <= MAX_SIGNED_INFO)?;
    let method = only(info, DSIG, "CanonicalizationMethod")?;
    let comments = match method.attribute("Algorithm")? {
        EXCLUSIVE => false,
        EXCLUSIVE_WITH_COMMENTS => true,
        _ => return None,
    };
    let info_text = canonical(info, None, &inclusive_prefixes(method), comments);
    // SHA-1 and 1024 bits because node-saml takes them.
    let algorithm: &dyn signature::VerificationAlgorithm =
        match only(info, DSIG, "SignatureMethod")?.attribute("Algorithm")? {
            "http://www.w3.org/2000/09/xmldsig#rsa-sha1" => &signature::RSA_PKCS1_1024_8192_SHA1_FOR_LEGACY_USE_ONLY,
            "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256" => {
                &signature::RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY
            }
            "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512" => {
                &signature::RSA_PKCS1_1024_8192_SHA512_FOR_LEGACY_USE_ONLY
            }
            "http://www.w3.org/2007/05/xmldsig-more#sha256-rsa-MGF1" => &signature::RSA_PSS_2048_8192_SHA256,
            _ => return None,
        };
    let value = decode(&text(only(signature, DSIG, "SignatureValue")?));
    signature::UnparsedPublicKey::new(algorithm, key).verify(info_text.as_bytes(), &value).ok()?;

    // What follows is read from the text the key has signed.
    let info = Document::parse(&info_text).ok()?;
    let reference = only(info.root_element(), DSIG, "Reference")?;
    if reference.attribute("URI")?.strip_prefix('#')? != id {
        return None;
    }
    let transforms: Vec<Node> = only(reference, DSIG, "Transforms")?.children().filter(Node::is_element).collect();
    let [first, second] = transforms[..] else { return None };
    // The reference leaves comments out, with either name of the second one.
    if !first.has_tag_name((DSIG, "Transform"))
        || !second.has_tag_name((DSIG, "Transform"))
        || first.attribute("Algorithm")? != ENVELOPED
        || !matches!(second.attribute("Algorithm")?, EXCLUSIVE | EXCLUSIVE_WITH_COMMENTS)
    {
        return None;
    }
    let algorithm = match only(reference, DSIG, "DigestMethod")?.attribute("Algorithm")? {
        "http://www.w3.org/2000/09/xmldsig#sha1" => &digest::SHA1_FOR_LEGACY_USE_ONLY,
        "http://www.w3.org/2001/04/xmlenc#sha256" => &digest::SHA256,
        "http://www.w3.org/2001/04/xmlenc#sha512" => &digest::SHA512,
        _ => return None,
    };
    let content = canonical(el, Some(signature), &inclusive_prefixes(second), false);
    let expected = decode(&text(only(reference, DSIG, "DigestValue")?));
    (digest::digest(algorithm, content.as_bytes()).as_ref() == expected).then_some(content)
}

/// The `PrefixList` of a canonicalization, `""` for the default namespace.
fn inclusive_prefixes<'a>(method: Node<'a, '_>) -> Vec<&'a str> {
    let list = only(method, EXCLUSIVE, "InclusiveNamespaces").and_then(|n| n.attribute("PrefixList"));
    list.unwrap_or("").split_ascii_whitespace().map(|p| if p == "#default" { "" } else { p }).collect()
}

/// <https://www.w3.org/TR/xml-exc-c14n/> of `el`, leaving out `skip`.
fn canonical(el: Node, skip: Option<Node>, inclusive: &[&str], comments: bool) -> String {
    let mut out = String::new();
    write_node(el, skip, inclusive, comments, &BTreeMap::new(), &mut out);
    out
}

/// `declared` holds the namespaces the elements around this one were written with.
fn write_node<'a>(
    node: Node<'a, '_>,
    skip: Option<Node>,
    inclusive: &[&'a str],
    comments: bool,
    declared: &BTreeMap<&'a str, &'a str>,
    out: &mut String,
) {
    match node.node_type() {
        NodeType::Text => escape(node.text().unwrap_or(""), "&<>\r", out),
        NodeType::Comment if comments => out.extend(["<!--", node.text().unwrap_or(""), "-->"]),
        NodeType::PI => {
            if let Some(pi) = node.pi() {
                out.extend(["<?", pi.target]);
                out.extend(pi.value.into_iter().flat_map(|v| [" ", v]));
                out.push_str("?>");
            }
        }
        NodeType::Element if Some(node) != skip => {
            let source = node.document().input_text();
            let tag = source.get(node.range().start + 1..).unwrap_or("");
            let tag = tag.split([' ', '\t', '\r', '\n', '/', '>']).next().unwrap_or("");
            out.extend(["<", tag]);

            let prefix = |name: &'a str| name.split_once(':').map(|(p, _)| p);
            let mut attributes: Vec<_> =
                node.attributes().map(|a| (a, source.get(a.range_qname()).unwrap_or(""))).collect();
            let mut used: BTreeSet<&str> = attributes.iter().filter_map(|(_, name)| prefix(name)).collect();
            used.insert(prefix(tag).unwrap_or(""));
            used.extend(inclusive);
            used.remove("xml");
            let mut declared = declared.clone();
            for p in used {
                let uri = node.lookup_namespace_uri((!p.is_empty()).then_some(p)).unwrap_or("");
                if declared.get(p).copied().unwrap_or("") != uri {
                    declared.insert(p, uri);
                    out.extend([" xmlns", if p.is_empty() { "" } else { ":" }, p, "=\""]);
                    escape(uri, "&<\"\t\n\r", out);
                    out.push('"');
                }
            }
            attributes.sort_by_key(|(a, _)| (a.namespace().unwrap_or(""), a.name()));
            for (a, name) in attributes {
                out.extend([" ", name, "=\""]);
                escape(a.value(), "&<\"\t\n\r", out);
                out.push('"');
            }
            out.push('>');
            for child in node.children() {
                write_node(child, skip, inclusive, comments, &declared, out);
            }
            out.extend(["</", tag, ">"]);
        }
        _ => {}
    }
}

fn escape(text: &str, special: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            c if !special.contains(c) => out.push(c),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            _ => out.push_str("&#xD;"),
        }
    }
}

/// The `RSAPublicKey` in an X.509 certificate.
pub fn rsa_key(certificate: &[u8]) -> Option<&[u8]> {
    const RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 1];
    let (0x30, certificate, []) = der(certificate)? else { return None };
    let (0x30, mut fields, _) = der(certificate)? else { return None };
    if fields.first() == Some(&0xa0) {
        fields = der(fields)?.2;
    }
    // Serial number, signature algorithm, issuer, validity, subject.
    for _ in 0..5 {
        fields = der(fields)?.2;
    }
    let (0x30, key_info, _) = der(fields)? else { return None };
    let (0x30, algorithm, key) = der(key_info)? else { return None };
    let (0x06, RSA_ENCRYPTION, _) = der(algorithm)? else { return None };
    let (0x03, [0, key @ ..], []) = der(key)? else { return None };
    Some(key)
}

/// The first DER value: tag, content, and what comes after it.
fn der(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let [tag, len, rest @ ..] = input else { return None };
    let (len, rest) = match len {
        0..=0x7f => (usize::from(*len), rest),
        0x81..=0x83 => {
            let (len, rest) = rest.split_at_checked(usize::from(len & 0x7f))?;
            (len.iter().fold(0, |n, b| n << 8 | usize::from(*b)), rest)
        }
        _ => return None,
    };
    let (content, rest) = rest.split_at_checked(len)?;
    Some((*tag, content, rest))
}

#[test]
fn refuses_what_would_take_too_long() {
    let names = |n: usize, of: fn(usize) -> String| (0..n).map(of).collect::<String>();
    let nested = |n: usize| format!("{}{}", "<a>".repeat(n), "</a>".repeat(n));
    let attributes = |n| format!("<a{}/>", names(n, |i| format!(" a{i}=''")));
    let namespaces = |n| format!("<a{}/>", names(n, |i| format!(" xmlns:n{i}='u{i}'")));
    let siblings = |n| format!("<a>{}</a>", "<b xmlns='u'/>".repeat(n));
    // One node of the depth is the document; the prefix `xml` is always there.
    let cases = [
        (nested(MAX_DEPTH - 1), nested(MAX_DEPTH)),
        (attributes(1000), attributes(1001)),
        (namespaces(MAX_NAMESPACES - 1), namespaces(MAX_NAMESPACES + 1)),
        (siblings(5000), siblings(5001)),
    ];
    for (fine, too_much) in cases {
        assert!(parse(&fine).is_some() && parse(&too_much).is_none(), "{}", &fine[..40.min(fine.len())]);
    }
}
