//! Checking S/MIME certificates beyond the signature itself.
//!
//! * Missing intermediate certificates: many messages carry only the
//!   signer's certificate. Its "Authority Information Access" extension
//!   names where the issuing certificate can be downloaded; it is fetched
//!   (and cached) until the chain reaches a trusted root.
//! * Revocation: a certificate can be revoked before it expires (lost key,
//!   employee left). Asked by OCSP (RFC 6960) first, then from the
//!   revocation list (CRL, RFC 5280). Answers are signed by the authority
//!   and checked here; they are cached until they expire (at most a day).
//!
//! Network use is optional (setting "Check certificates online"): without
//! it the chain is built from what the message and the system offer and
//! revocation is reported as "off". Every request has a short timeout and
//! a size limit; only http(s) addresses are followed.

use super::asn1::{self, Node};
use super::smime::build_chain;
use super::x509::{Cert, Hash, oid, pss_params, signature_alg};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(6);
const MAX_CRL: usize = 20 * 1024 * 1024;
const MAX_ISSUER: usize = 256 * 1024;
const DAY: i64 = 86_400_000;

const OCSP_BASIC: &str = "1.3.6.1.5.5.7.48.1.1";
const OCSP_SIGNING: &str = "1.3.6.1.5.5.7.3.9";
const CRL_DISTRIBUTION_POINTS: &str = "2.5.29.31";
const AUTHORITY_INFO_ACCESS: &str = "1.3.6.1.5.5.7.1.1";
const AIA_OCSP: &str = "1.3.6.1.5.5.7.48.1";
const AIA_CA_ISSUERS: &str = "1.3.6.1.5.5.7.48.2";
const EXT_KEY_USAGE: &str = "2.5.29.37";
const SIGNED_DATA: &str = "1.2.840.113549.1.7.2";

const REASONS: [&str; 11] = [
    "unspecified",
    "keyCompromise",
    "cACompromise",
    "affiliationChanged",
    "superseded",
    "cessationOfOperation",
    "certificateHold",
    "",
    "removeFromCRL",
    "privilegeWithdrawn",
    "aACompromise",
];

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/* ------------------------------------------------------------------ */
/* Network                                                             */
/* ------------------------------------------------------------------ */

/// GET or POST with a time and size limit; None on any failure.
async fn fetch(url: &str, post: Option<(&[u8], &str)>, max: usize) -> Option<Vec<u8>> {
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return None;
    }
    let client = crate::net::client();
    let req = match post {
        Some((body, kind)) => client.post(url).header("Content-Type", kind).body(body.to_vec()),
        None => client.get(url),
    };
    let res = req.timeout(TIMEOUT).send().await.ok()?;
    if !res.status().is_success() || res.content_length().is_some_and(|l| l as usize > max) {
        return None;
    }
    let buf = res.bytes().await.ok()?;
    (buf.len() <= max).then(|| buf.to_vec())
}

/* ------------------------------------------------------------------ */
/* Certificate details                                                 */
/* ------------------------------------------------------------------ */

/// URIs ([6] uniformResourceIdentifier) of a GeneralNames sequence.
fn uris_of(names: &Node) -> Vec<String> {
    names.children.iter().filter(|n| n.is_ctx(6)).map(|n| String::from_utf8_lossy(n.value()).into_owned()).collect()
}

/// OCSP responders and issuer downloads named by a certificate.
pub fn access_info(cert: &Cert) -> (Vec<String>, Vec<String>) {
    let (mut ocsp, mut issuers) = (Vec::new(), Vec::new());
    if let Some(ext) = cert.extensions.get(AUTHORITY_INFO_ACCESS).and_then(|v| asn1::decode(v).ok()) {
        for ad in &ext.children {
            let (Some(method), Some(location)) = (ad.kid(0), ad.kid(1)) else { continue };
            if !location.is_ctx(6) {
                continue;
            }
            let uri = String::from_utf8_lossy(location.value()).into_owned();
            match method.oid().as_str() {
                AIA_OCSP => ocsp.push(uri),
                AIA_CA_ISSUERS => issuers.push(uri),
                _ => {}
            }
        }
    }
    (ocsp, issuers)
}

/// Addresses of the revocation lists of a certificate.
pub fn crl_urls(cert: &Cert) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(ext) = cert.extensions.get(CRL_DISTRIBUTION_POINTS).and_then(|v| asn1::decode(v).ok()) {
        for dp in &ext.children {
            // distributionPoint [0] { fullName [0] GeneralNames }
            if let Some(full) = dp.children.iter().find(|n| n.is_ctx(0)).and_then(|n| n.children.iter().find(|m| m.is_ctx(0))) {
                out.extend(uris_of(full));
            }
        }
    }
    out
}

/// Does a signature (algorithm node, data, signature bytes) verify with `cert`'s key?
fn signature_valid(cert: &Cert, alg: &Node, data: &[u8], signature: &[u8]) -> bool {
    let Some((hash, padding)) = signature_alg(&alg.alg()) else { return false };
    let Ok(key) = cert.public_key() else { return false };
    let (pss_hash, salt) = pss_params(alg);
    let hash = if padding == super::x509::Padding::Pss { pss_hash } else { hash.unwrap_or(Hash::Sha256) };
    key.verify(hash, padding, salt, data, signature)
}

/// Extended key usages of a certificate.
fn ext_key_usage(cert: &Cert) -> Vec<String> {
    cert.extensions.get(EXT_KEY_USAGE).and_then(|v| asn1::decode(v).ok()).map(|n| n.children.iter().map(Node::oid).collect()).unwrap_or_default()
}

/// Certificates of a download: PEM, a DER certificate, or a PKCS#7 bundle (.p7c).
fn certs_of_download(buf: &[u8]) -> Vec<Cert> {
    if let Ok(list) = super::x509::read_certs(buf) {
        return list;
    }
    let Ok(ci) = asn1::decode(buf) else { return Vec::new() };
    if ci.kid(0).map(Node::oid).as_deref() != Some(SIGNED_DATA) {
        return Vec::new();
    }
    let Some(sd) = ci.kid(1).and_then(|n| n.kid(0)) else { return Vec::new() };
    sd.children.iter().find(|n| n.is_ctx(0)).map(|c| c.children.iter().filter_map(|x| Cert::from_der(x.raw()).ok()).collect()).unwrap_or_default()
}

/* ------------------------------------------------------------------ */
/* Chain                                                               */
/* ------------------------------------------------------------------ */

static ISSUERS: Mutex<Option<HashMap<String, Vec<Cert>>>> = Mutex::new(None);

/// The chain of `cert` up to a trusted root, downloading missing
/// intermediates (AIA "CA Issuers") when `online` is on.
pub async fn complete_chain(cert: &Cert, pool: &[Cert], extra_roots: &[Cert], at: i64, online: bool) -> Option<Vec<Cert>> {
    let chain = build_chain(cert, pool, extra_roots, at);
    if chain.is_some() || !online {
        return chain;
    }
    let mut known: Vec<Cert> = pool.to_vec();
    let mut cur = cert.clone();
    for _ in 0..4 {
        // Go up as far as the known certificates reach.
        let mut top = cur.clone();
        for _ in 0..8 {
            match known.iter().find(|c| c.fingerprint != top.fingerprint && top.issued_by(c)) {
                Some(up) => top = up.clone(),
                None => break,
            }
        }
        let (_, urls) = access_info(&top);
        let mut found = None;
        for url in urls.iter().take(2) {
            let cached = ISSUERS.lock().as_ref().and_then(|m| m.get(url).cloned());
            let certs = match cached {
                Some(c) => c,
                None => {
                    let certs = fetch(url, None, MAX_ISSUER).await.map(|b| certs_of_download(&b)).unwrap_or_default();
                    ISSUERS.lock().get_or_insert_with(HashMap::new).insert(url.clone(), certs.clone());
                    certs
                }
            };
            found = certs.into_iter().find(|c| c.is_ca && top.issued_by(c));
            if found.is_some() {
                break;
            }
        }
        let found = found?;
        known.push(found.clone());
        if let Some(chain) = build_chain(cert, &known, extra_roots, at) {
            return Some(chain);
        }
        cur = found;
    }
    None
}

/* ------------------------------------------------------------------ */
/* OCSP (RFC 6960)                                                     */
/* ------------------------------------------------------------------ */

/// A revocation answer.
#[derive(Clone, Debug)]
pub struct Revocation {
    /// "good", "revoked", "unknown" or "none" (the certificate names no way to ask)
    pub status: String,
    pub source: String,
    pub revoked_at: Option<String>,
    pub reason: String,
    pub until: i64,
}

impl Revocation {
    fn new(status: &str, source: &str, until: i64) -> Self {
        Revocation { status: status.into(), source: source.into(), revoked_at: None, reason: String::new(), until }
    }
}

/// CertID (SHA-1 hashes of the issuer's name and key, serial number).
struct CertId {
    der: Vec<u8>,
    name_hash: Vec<u8>,
    key_hash: Vec<u8>,
}

fn cert_id(cert: &Cert, issuer: &Cert) -> CertId {
    let name_hash = Hash::Sha1.digest(&cert.issuer_raw);
    let key_hash = Hash::Sha1.digest(&issuer.key_bits);
    let der = asn1::seq(&[&asn1::alg(oid::SHA1, Some(&asn1::null())), &asn1::octets(&name_hash), &asn1::octets(&key_hash), &cert.serial_raw]);
    CertId { der, name_hash, key_hash }
}

/// OCSPRequest with one Request, no extensions, unsigned.
fn ocsp_request(id: &CertId) -> Vec<u8> {
    asn1::seq(&[&asn1::seq(&[&asn1::seq(&[&asn1::seq(&[&id.der])])])])
}

/// Read and check an OCSP response for `cert`; None when it is not usable.
fn read_ocsp_response(buf: &[u8], cert: &Cert, issuer: &Cert, id: &CertId, now: i64) -> Option<Revocation> {
    let resp = asn1::decode(buf).ok()?;
    // responseStatus 0 = successful, [0] responseBytes
    if resp.kid(0)?.int() != 0 || !resp.kid(1)?.is_ctx(0) {
        return None;
    }
    let rb = resp.kid(1)?.kid(0)?;
    if rb.kid(0)?.oid() != OCSP_BASIC {
        return None;
    }
    let basic_der = rb.kid(1)?.bytes();
    let basic = asn1::decode(&basic_der).ok()?;
    let tbs = basic.kid(0)?;
    let sig_alg = basic.kid(1)?;
    let signature = basic.kid(2)?.bit_string();
    // The answer is signed by the issuer itself or by a responder
    // certificate the issuer gave the "OCSP signing" purpose.
    let mut signed = signature_valid(issuer, sig_alg, tbs.raw(), &signature);
    if !signed && let Some(certs) = basic.kid(3).and_then(|n| n.kid(0)) {
        signed = certs.children.iter().filter_map(|c| Cert::from_der(c.raw()).ok()).any(|x| {
            x.issued_by(issuer) && ext_key_usage(&x).iter().any(|u| u == OCSP_SIGNING) && x.not_after >= now && x.not_before <= now + DAY && signature_valid(&x, sig_alg, tbs.raw(), &signature)
        });
    }
    if !signed {
        return None;
    }
    let fields = &tbs.children;
    let i = usize::from(fields.first().is_some_and(|n| n.is_ctx(0))) + 2; // version, responderID, producedAt
    for single in &fields.get(i)?.children {
        let f = &single.children;
        let cid = f.first()?;
        let (name_hash, key_hash, serial) = (cid.kid(1)?.bytes(), cid.kid(2)?.bytes(), cid.kid(3)?);
        if !serial.int_hex().eq_ignore_ascii_case(&cert.serial) || name_hash != id.name_hash || key_hash != id.key_hash {
            continue;
        }
        let status = f.get(1)?;
        let this_update = f.get(2).and_then(Node::time).unwrap_or(0);
        let next_update = f.iter().skip(3).find(|n| n.is_ctx(0)).and_then(|n| n.kid(0)).and_then(Node::time);
        if this_update > now + 300_000 || next_update.is_some_and(|n| n < now) || (next_update.is_none() && this_update < now - 7 * DAY) {
            return None;
        }
        let until = next_update.unwrap_or(now + 3_600_000).min(now + DAY);
        if status.is_ctx(0) {
            return Some(Revocation::new("good", "ocsp", until));
        }
        if status.is_ctx(1) {
            let mut r = Revocation::new("revoked", "ocsp", until);
            r.revoked_at = status.kid(0).and_then(Node::time).map(iso);
            r.reason = status.children.iter().find(|n| n.is_ctx(0)).and_then(|n| n.kid(0)).map(|n| REASONS.get(n.int() as usize).copied().unwrap_or("").to_string()).unwrap_or_default();
            return Some(r);
        }
        return Some(Revocation::new("unknown", "ocsp", until));
    }
    None
}

async fn ocsp(cert: &Cert, issuer: &Cert) -> Option<Revocation> {
    let id = cert_id(cert, issuer);
    let (urls, _) = access_info(cert);
    for url in urls.iter().take(2) {
        let Some(buf) = fetch(url, Some((&ocsp_request(&id), "application/ocsp-request")), MAX_ISSUER).await else { continue };
        if let Some(answer) = read_ocsp_response(&buf, cert, issuer, &id, now())
            && answer.status != "unknown"
        {
            return Some(answer);
        }
    }
    None
}

/* ------------------------------------------------------------------ */
/* Revocation lists (RFC 5280)                                         */
/* ------------------------------------------------------------------ */

#[derive(Clone)]
struct Crl {
    issuer_fp: String,
    /// serial (upper-case hex) → (revoked at, reason)
    revoked: HashMap<String, (Option<String>, String)>,
    until: i64,
}

static CRLS: Mutex<Option<HashMap<String, Crl>>> = Mutex::new(None);

/// Read and check a revocation list (DER or PEM) signed by `issuer`.
fn read_crl(buf: &[u8], issuer: &Cert, now: i64) -> Option<Crl> {
    let text = String::from_utf8_lossy(buf);
    let der = super::x509::pem_blocks(&text, "X509 CRL").into_iter().next().unwrap_or_else(|| buf.to_vec());
    let root = asn1::decode(&der).ok()?;
    let (tbs, sig_alg, sig) = (root.kid(0)?, root.kid(1)?, root.kid(2)?.bit_string());
    if !signature_valid(issuer, sig_alg, tbs.raw(), &sig) {
        return None;
    }
    let f = &tbs.children;
    let mut i = usize::from(f.first().is_some_and(|n| n.is(asn1::t::INTEGER))) + 1; // version, signature algorithm
    if f.get(i)?.raw() != issuer.subject_raw.as_slice() {
        return None;
    }
    i += 1;
    let this_update = f.get(i).and_then(Node::time).unwrap_or(0);
    i += 1;
    let mut next_update = None;
    if f.get(i).is_some_and(|n| n.is(asn1::t::UTC_TIME) || n.is(asn1::t::GENERALIZED_TIME)) {
        next_update = f[i].time();
        i += 1;
    }
    if this_update > now + 300_000 || next_update.is_some_and(|n| n < now) {
        return None;
    }
    let mut revoked = HashMap::new();
    if let Some(list) = f.get(i).filter(|n| n.is(asn1::t::SEQUENCE)) {
        for entry in &list.children {
            let Some(serial) = entry.kid(0) else { continue };
            let mut reason = String::new();
            if let Some(exts) = entry.kid(2) {
                for ext in &exts.children {
                    if ext.kid(0).map(Node::oid).as_deref() == Some("2.5.29.21")
                        && let Some(v) = ext.children.last().and_then(|v| asn1::decode(&v.bytes()).ok().map(|n| n.int()))
                    {
                        reason = REASONS.get(v as usize).copied().unwrap_or("").to_string();
                    }
                }
            }
            revoked.insert(serial.int_hex().to_uppercase(), (entry.kid(1).and_then(Node::time).map(iso), reason));
        }
    }
    Some(Crl { issuer_fp: issuer.fingerprint.clone(), revoked, until: next_update.unwrap_or(now + 3_600_000).min(now + DAY) })
}

async fn crl(cert: &Cert, issuer: &Cert) -> Option<Revocation> {
    for url in crl_urls(cert).iter().take(2) {
        let cached = CRLS.lock().as_ref().and_then(|m| m.get(url).cloned()).filter(|l| l.until >= now() && l.issuer_fp == issuer.fingerprint);
        let list = match cached {
            Some(l) => l,
            None => {
                let Some(buf) = fetch(url, None, MAX_CRL).await else { continue };
                let Some(read) = read_crl(&buf, issuer, now()) else { continue };
                CRLS.lock().get_or_insert_with(HashMap::new).insert(url.clone(), read.clone());
                read
            }
        };
        if let Some((at, reason)) = list.revoked.get(&cert.serial) {
            let mut r = Revocation::new("revoked", "crl", list.until);
            r.revoked_at = at.clone();
            r.reason = reason.clone();
            return Some(r);
        }
        return Some(Revocation::new("good", "crl", list.until));
    }
    None
}

/* ------------------------------------------------------------------ */
/* Together                                                            */
/* ------------------------------------------------------------------ */

static STATUS: Mutex<Option<HashMap<String, Revocation>>> = Mutex::new(None);

/// Revocation status of `cert` (issued by `issuer`): OCSP, then CRL; cached.
pub async fn revocation_of(cert: &Cert, issuer: &Cert) -> Revocation {
    let key = format!("{}|{}", cert.fingerprint, issuer.fingerprint);
    if let Some(r) = STATUS.lock().as_ref().and_then(|m| m.get(&key).cloned()).filter(|r| r.until > now()) {
        return r;
    }
    if access_info(cert).0.is_empty() && crl_urls(cert).is_empty() {
        return Revocation::new("none", "", 0);
    }
    let result = match ocsp(cert, issuer).await {
        Some(r) => Some(r),
        None => crl(cert, issuer).await,
    };
    match result {
        Some(r) => {
            STATUS.lock().get_or_insert_with(HashMap::new).insert(key, r.clone());
            r
        }
        None => Revocation::new("unknown", "", 0),
    }
}

/// Result of a complete certificate check.
#[derive(Clone, Debug, Default)]
pub struct Checked {
    pub trusted: bool,
    /// "" | "untrusted" | "revoked"
    pub reason: String,
    pub chain: Vec<String>,
    /// "good" | "revoked" | "unknown" | "off"
    pub revocation: String,
    pub revoked_at: Option<String>,
    pub revoked_reason: String,
    pub revocation_source: String,
}

/// Check a certificate: chain (with downloads) and revocation of every
/// certificate in it (except the root).
pub async fn check(cert_pem: &str, pool: &[String], extra_roots: &[Cert], online: bool) -> Checked {
    let mut out = Checked { reason: "untrusted".into(), revocation: "off".into(), ..Default::default() };
    let Ok(cert) = Cert::parse(cert_pem.as_bytes()) else { return out };
    let pool: Vec<Cert> = pool.iter().filter_map(|p| Cert::parse(p.as_bytes()).ok()).collect();
    let Some(chain) = complete_chain(&cert, &pool, extra_roots, now(), online).await else { return out };
    out.trusted = true;
    out.reason.clear();
    out.chain = chain.iter().map(Cert::pem).collect();
    if !online {
        return out;
    }
    let mut results = Vec::new();
    for pair in chain.windows(2) {
        results.push(revocation_of(&pair[0], &pair[1]).await);
    }
    if let Some(r) = results.iter().find(|r| r.status == "revoked") {
        out.trusted = false;
        out.reason = "revoked".into();
        out.revocation = "revoked".into();
        out.revoked_at = r.revoked_at.clone();
        out.revoked_reason = r.reason.clone();
        out.revocation_source = r.source.clone();
        return out;
    }
    let all = results.first().is_some_and(|r| r.status == "good") && results.iter().all(|r| r.status == "good" || r.status == "none");
    out.revocation = if all { "good" } else { "unknown" }.into();
    if all {
        out.revocation_source = results[0].source.clone();
    }
    out
}

/// Forget downloaded certificates and revocation answers (after the
/// trusted authorities changed).
pub fn clear_cache() {
    *ISSUERS.lock() = None;
    *CRLS.lock() = None;
    *STATUS.lock() = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::smime::tests::{make_cert, rsa_key};

    #[test]
    fn crl_and_ocsp_answers() {
        let (ca_key, _) = rsa_key();
        let ca = make_cert(&ca_key, "Test CA", "", None, true);
        let (key, _) = rsa_key();
        let cert = make_cert(&key, "Anna", "anna@example.org", Some((&ca_key, &ca)), false);
        let t = now();
        // A revocation list with the certificate in it.
        let entry = asn1::seq(&[&cert.serial_raw, &asn1::time(t - DAY)]);
        let sig_alg = asn1::alg("1.2.840.113549.1.1.11", Some(&asn1::null()));
        let tbs = asn1::seq(&[&asn1::int(1), &sig_alg, &ca.subject_raw, &asn1::time(t - DAY), &asn1::time(t + DAY), &asn1::seq(&[&entry])]);
        let (sig, _) = ca_key.sign(Hash::Sha256, &tbs).unwrap();
        let der = asn1::seq(&[&tbs, &sig_alg, &asn1::bits(&sig)]);
        let list = read_crl(&der, &ca, t).unwrap();
        assert!(list.revoked.contains_key(&cert.serial));
        // Signed by someone else: refused.
        let (other, _) = rsa_key();
        let (bad, _) = other.sign(Hash::Sha256, &tbs).unwrap();
        assert!(read_crl(&asn1::seq(&[&tbs, &sig_alg, &asn1::bits(&bad)]), &ca, t).is_none());
        // An OCSP answer "revoked", signed by the authority.
        let id = cert_id(&cert, &ca);
        let single = asn1::seq(&[&id.der, &asn1::implicit_cons(1, &asn1::time(t - DAY)), &asn1::time(t - 60_000), &asn1::explicit(0, &[&asn1::time(t + DAY)])]);
        let rtbs = asn1::seq(&[&asn1::explicit(2, &[&asn1::octets(&[1; 20])]), &asn1::time(t), &asn1::seq(&[&single])]);
        let (rsig, _) = ca_key.sign(Hash::Sha256, &rtbs).unwrap();
        let basic = asn1::seq(&[&rtbs, &sig_alg, &asn1::bits(&rsig)]);
        let resp = asn1::seq(&[&asn1::tlv(0x0a, &[0]), &asn1::explicit(0, &[&asn1::seq(&[&asn1::oid(OCSP_BASIC), &asn1::octets(&basic)])])]);
        let r = read_ocsp_response(&resp, &cert, &ca, &id, t).unwrap();
        assert_eq!(r.status, "revoked");
        assert!(!ocsp_request(&id).is_empty());
    }
}
