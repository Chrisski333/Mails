//! X.509 certificates and the keys inside them, for S/MIME.
//!
//! Certificates are read with the small ASN.1 module (asn1.rs) into an
//! owned `Cert`; public and private keys become `PubKey` / `PrivKey`, which
//! sign, verify, encrypt and agree keys with the RustCrypto primitives:
//! RSA (PKCS#1 v1.5, PSS, OAEP), ECDSA and ECDH on P-256, P-384 and P-521,
//! and Ed25519 signatures.

use super::asn1::{self, Node};
use crate::error::{ApiError, ApiResult};
use base64::Engine;
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey};
use rsa::traits::PublicKeyParts;
use serde_json::{Value, json};
use sha2::Digest;
use std::collections::HashMap;

/// Error with a code that the window translates.
pub fn fail(message: &str, code: &str) -> ApiError {
    ApiError::new(message, code)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/* ------------------------------------------------------------------ */
/* Object identifiers                                                  */
/* ------------------------------------------------------------------ */

pub mod oid {
    pub const RSA: &str = "1.2.840.113549.1.1.1";
    pub const RSA_OAEP: &str = "1.2.840.113549.1.1.7";
    pub const RSA_PSS: &str = "1.2.840.113549.1.1.10";
    pub const EC_PUBLIC_KEY: &str = "1.2.840.10045.2.1";
    pub const ED25519: &str = "1.3.101.112";
    pub const P256: &str = "1.2.840.10045.3.1.7";
    pub const P384: &str = "1.3.132.0.34";
    pub const P521: &str = "1.3.132.0.35";
    pub const SHA1: &str = "1.3.14.3.2.26";
    pub const SHA224: &str = "2.16.840.1.101.3.4.2.4";
    pub const SHA256: &str = "2.16.840.1.101.3.4.2.1";
    pub const SHA384: &str = "2.16.840.1.101.3.4.2.2";
    pub const SHA512: &str = "2.16.840.1.101.3.4.2.3";
    pub const ECDSA_SHA256: &str = "1.2.840.10045.4.3.2";
    pub const ECDSA_SHA384: &str = "1.2.840.10045.4.3.3";
    pub const ECDSA_SHA512: &str = "1.2.840.10045.4.3.4";
    pub const SUBJECT_KEY_ID: &str = "2.5.29.14";
    pub const KEY_USAGE: &str = "2.5.29.15";
    pub const SUBJECT_ALT_NAME: &str = "2.5.29.17";
    pub const BASIC_CONSTRAINTS: &str = "2.5.29.19";
    pub const EMAIL_ADDRESS: &str = "1.2.840.113549.1.9.1";
}

/* ------------------------------------------------------------------ */
/* Hashes                                                              */
/* ------------------------------------------------------------------ */

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    pub fn from_oid(id: &str) -> Option<Hash> {
        Some(match id {
            oid::SHA1 => Hash::Sha1,
            oid::SHA224 => Hash::Sha224,
            oid::SHA256 => Hash::Sha256,
            oid::SHA384 => Hash::Sha384,
            oid::SHA512 => Hash::Sha512,
            _ => return None,
        })
    }
    pub fn oid(self) -> &'static str {
        match self {
            Hash::Sha1 => oid::SHA1,
            Hash::Sha224 => oid::SHA224,
            Hash::Sha256 => oid::SHA256,
            Hash::Sha384 => oid::SHA384,
            Hash::Sha512 => oid::SHA512,
        }
    }
    /// "sha-256" for the micalg parameter.
    pub fn micalg(self) -> &'static str {
        match self {
            Hash::Sha1 => "sha-1",
            Hash::Sha224 => "sha-224",
            Hash::Sha256 => "sha-256",
            Hash::Sha384 => "sha-384",
            Hash::Sha512 => "sha-512",
        }
    }
    pub fn digest(self, data: &[u8]) -> Vec<u8> {
        self.digest_parts(&[data])
    }
    pub fn digest_parts(self, parts: &[&[u8]]) -> Vec<u8> {
        fn run<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut h = D::new();
            for p in parts {
                h.update(p);
            }
            h.finalize().to_vec()
        }
        match self {
            Hash::Sha1 => run::<sha1::Sha1>(parts),
            Hash::Sha224 => run::<sha2::Sha224>(parts),
            Hash::Sha256 => run::<sha2::Sha256>(parts),
            Hash::Sha384 => run::<sha2::Sha384>(parts),
            Hash::Sha512 => run::<sha2::Sha512>(parts),
        }
    }
    pub fn size(self) -> usize {
        match self {
            Hash::Sha1 => 20,
            Hash::Sha224 => 28,
            Hash::Sha256 => 32,
            Hash::Sha384 => 48,
            Hash::Sha512 => 64,
        }
    }
    /// Block size (for HMAC and the PKCS#12 key derivation).
    pub fn block(self) -> usize {
        match self {
            Hash::Sha384 | Hash::Sha512 => 128,
            _ => 64,
        }
    }
    /// HMAC of data with key.
    pub fn hmac(self, key: &[u8], data: &[u8]) -> Vec<u8> {
        let b = self.block();
        let mut k = if key.len() > b { self.digest(key) } else { key.to_vec() };
        k.resize(b, 0);
        let ipad: Vec<u8> = k.iter().map(|x| x ^ 0x36).collect();
        let opad: Vec<u8> = k.iter().map(|x| x ^ 0x5c).collect();
        let inner = self.digest_parts(&[&ipad, data]);
        self.digest_parts(&[&opad, &inner])
    }
}

/// How a signature algorithm OID signs: (hash or None for "the digest
/// algorithm's", padding).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Padding {
    Pkcs1,
    Pss,
    Ecdsa,
    EdDsa,
}

pub fn signature_alg(id: &str) -> Option<(Option<Hash>, Padding)> {
    Some(match id {
        oid::RSA => (None, Padding::Pkcs1),
        "1.2.840.113549.1.1.5" => (Some(Hash::Sha1), Padding::Pkcs1),
        "1.2.840.113549.1.1.14" => (Some(Hash::Sha224), Padding::Pkcs1),
        "1.2.840.113549.1.1.11" => (Some(Hash::Sha256), Padding::Pkcs1),
        "1.2.840.113549.1.1.12" => (Some(Hash::Sha384), Padding::Pkcs1),
        "1.2.840.113549.1.1.13" => (Some(Hash::Sha512), Padding::Pkcs1),
        oid::RSA_PSS => (None, Padding::Pss),
        oid::EC_PUBLIC_KEY => (None, Padding::Ecdsa),
        "1.2.840.10045.4.1" => (Some(Hash::Sha1), Padding::Ecdsa),
        "1.2.840.10045.4.3.1" => (Some(Hash::Sha224), Padding::Ecdsa),
        oid::ECDSA_SHA256 => (Some(Hash::Sha256), Padding::Ecdsa),
        oid::ECDSA_SHA384 => (Some(Hash::Sha384), Padding::Ecdsa),
        oid::ECDSA_SHA512 => (Some(Hash::Sha512), Padding::Ecdsa),
        oid::ED25519 => (None, Padding::EdDsa),
        _ => return None,
    })
}

/// Parameters of RSASSA-PSS (hash, salt length) from the AlgorithmIdentifier.
pub fn pss_params(alg: &Node) -> (Hash, usize) {
    let mut hash = Hash::Sha1;
    let mut salt = 20;
    if let Some(params) = alg.kid(1) {
        for p in &params.children {
            if p.is_ctx(0)
                && let Some(h) = p.kid(0).and_then(|a| Hash::from_oid(&a.alg()))
            {
                hash = h;
            }
            if p.is_ctx(2)
                && let Some(n) = p.kid(0)
            {
                salt = n.int() as usize;
            }
        }
    }
    (hash, salt)
}

/* ------------------------------------------------------------------ */
/* Keys                                                                */
/* ------------------------------------------------------------------ */

/// A public key of a certificate.
#[derive(Clone, Debug)]
pub enum PubKey {
    Rsa(rsa::PublicKey),
    P256(p256::PublicKey),
    P384(p384::PublicKey),
    P521(p521::PublicKey),
    Ed25519(ed25519_dalek::VerifyingKey),
}

/// A private key (from PKCS#8).
#[derive(Clone)]
pub enum PrivKey {
    Rsa(Box<rsa::PrivateKey>),
    P256(p256::SecretKey),
    P384(p384::SecretKey),
    P521(p521::SecretKey),
    Ed25519(ed25519_dalek::SigningKey),
}

/// Run an expression for each digest type.
macro_rules! with_hash {
    ($hash:expr, $D:ident => $body:expr) => {
        match $hash {
            Hash::Sha1 => {
                type $D = sha1::Sha1;
                $body
            }
            Hash::Sha224 => {
                type $D = sha2::Sha224;
                $body
            }
            Hash::Sha256 => {
                type $D = sha2::Sha256;
                $body
            }
            Hash::Sha384 => {
                type $D = sha2::Sha384;
                $body
            }
            Hash::Sha512 => {
                type $D = sha2::Sha512;
                $body
            }
        }
    };
}

impl PubKey {
    /// Public key of a SubjectPublicKeyInfo.
    pub fn from_spki(spki: &[u8]) -> ApiResult<PubKey> {
        let node = asn1::decode(spki)?;
        let alg = node.kid(0).ok_or_else(|| fail("Damaged key.", "SMIME_NO_CERT"))?;
        let bits = node.kid(1).map(Node::bit_string).unwrap_or_default();
        let bad = |_| fail("The key of the certificate cannot be read.", "SMIME_NO_CERT");
        Ok(match alg.alg().as_str() {
            oid::RSA | oid::RSA_PSS | oid::RSA_OAEP => PubKey::Rsa(rsa::PublicKey::from_public_key_der(spki).map_err(|e| bad(e.to_string()))?),
            oid::EC_PUBLIC_KEY => match alg.kid(1).map(Node::oid).unwrap_or_default().as_str() {
                oid::P256 => PubKey::P256(p256::PublicKey::from_sec1_bytes(&bits).map_err(|e| bad(e.to_string()))?),
                oid::P384 => PubKey::P384(p384::PublicKey::from_sec1_bytes(&bits).map_err(|e| bad(e.to_string()))?),
                oid::P521 => PubKey::P521(p521::PublicKey::from_sec1_bytes(&bits).map_err(|e| bad(e.to_string()))?),
                other => return Err(fail(&format!("Unknown elliptic curve {other}."), "SMIME_UNSUPPORTED")),
            },
            oid::ED25519 => {
                let b: [u8; 32] = bits.as_slice().try_into().map_err(|_| fail("Damaged Ed25519 key.", "SMIME_NO_CERT"))?;
                PubKey::Ed25519(ed25519_dalek::VerifyingKey::from_bytes(&b).map_err(|e| bad(e.to_string()))?)
            }
            other => return Err(fail(&format!("Unknown key type {other}."), "SMIME_UNSUPPORTED")),
        })
    }

    /// Canonical bytes to compare keys (modulus and exponent, uncompressed point).
    pub fn id_bytes(&self) -> Vec<u8> {
        use p256::elliptic_curve::sec1::ToSec1Point;
        match self {
            PubKey::Rsa(k) => [k.n().to_be_bytes().to_vec(), k.e().to_be_bytes().to_vec()].concat(),
            PubKey::P256(k) => k.to_sec1_point(false).as_bytes().to_vec(),
            PubKey::P384(k) => k.to_sec1_point(false).as_bytes().to_vec(),
            PubKey::P521(k) => k.to_sec1_point(false).as_bytes().to_vec(),
            PubKey::Ed25519(k) => k.to_bytes().to_vec(),
        }
    }

    /// "RSA 2048", "ECDSA (P-256)", "Ed25519".
    pub fn describe(&self) -> String {
        match self {
            PubKey::Rsa(k) => format!("RSA {}", k.size() * 8),
            PubKey::P256(_) => "ECDSA (P-256)".into(),
            PubKey::P384(_) => "ECDSA (P-384)".into(),
            PubKey::P521(_) => "ECDSA (P-521)".into(),
            PubKey::Ed25519(_) => "Ed25519".into(),
        }
    }

    /// Hash that goes with the key: SHA-256, larger for large curves and Ed25519.
    pub fn hash(&self) -> Hash {
        match self {
            PubKey::P384(_) => Hash::Sha384,
            PubKey::P521(_) | PubKey::Ed25519(_) => Hash::Sha512,
            _ => Hash::Sha256,
        }
    }

    /// Check a signature over `data`.
    pub fn verify(&self, hash: Hash, padding: Padding, pss_salt: usize, data: &[u8], sig: &[u8]) -> bool {
        use p256::ecdsa::signature::hazmat::PrehashVerifier;
        let digest = hash.digest(data);
        match (self, padding) {
            (PubKey::Rsa(k), Padding::Pkcs1) => with_hash!(hash, D => k.verify(rsa::pkcs1v15::Pkcs1v15Sign::new::<D>(), &digest, sig).is_ok()),
            (PubKey::Rsa(k), Padding::Pss) => with_hash!(hash, D => k.verify(rsa::pss::Pss::<D>::new_with_salt(pss_salt), &digest, sig).is_ok()),
            (PubKey::P256(k), Padding::Ecdsa) => p256::ecdsa::Signature::from_der(sig).is_ok_and(|s| p256::ecdsa::VerifyingKey::from(k).verify_prehash(&digest, &s).is_ok()),
            (PubKey::P384(k), Padding::Ecdsa) => p384::ecdsa::Signature::from_der(sig).is_ok_and(|s| p384::ecdsa::VerifyingKey::from(k).verify_prehash(&digest, &s).is_ok()),
            (PubKey::P521(k), Padding::Ecdsa) => p521::ecdsa::Signature::from_der(sig).is_ok_and(|s| p521::ecdsa::VerifyingKey::from(k).verify_prehash(&digest, &s).is_ok()),
            (PubKey::Ed25519(k), Padding::EdDsa) => ed25519_dalek::Signature::from_slice(sig).is_ok_and(|s| k.verify_strict(data, &s).is_ok()),
            _ => false,
        }
    }
}

impl PrivKey {
    /// A private key from PKCS#8 DER (PrivateKeyInfo, unencrypted).
    pub fn from_pkcs8(der: &[u8]) -> ApiResult<PrivKey> {
        let bad = |e: String| fail(&format!("The key cannot be read: {e}"), "SMIME_KEY");
        let node = asn1::decode(der)?;
        let alg = node.kid(1).ok_or_else(|| bad("structure".into()))?;
        let inner = node.kid(2).map(Node::bytes).unwrap_or_default();
        Ok(match alg.alg().as_str() {
            oid::RSA | oid::RSA_PSS => PrivKey::Rsa(Box::new(rsa::PrivateKey::from_pkcs8_der(der).map_err(|e| bad(e.to_string()))?)),
            oid::EC_PUBLIC_KEY => {
                // ECPrivateKey: version, privateKey, [0] parameters, [1] publicKey.
                let ec = asn1::decode(&inner)?;
                let scalar = ec.kid(1).map(Node::bytes).unwrap_or_default();
                let mut curve = alg.kid(1).map(Node::oid).unwrap_or_default();
                if curve.is_empty() {
                    curve = ec.children.iter().find(|n| n.is_ctx(0)).and_then(|n| n.kid(0)).map(Node::oid).unwrap_or_default();
                }
                match curve.as_str() {
                    oid::P256 => PrivKey::P256(p256::SecretKey::from_slice(&scalar).map_err(|e| bad(e.to_string()))?),
                    oid::P384 => PrivKey::P384(p384::SecretKey::from_slice(&scalar).map_err(|e| bad(e.to_string()))?),
                    oid::P521 => PrivKey::P521(p521::SecretKey::from_slice(&scalar).map_err(|e| bad(e.to_string()))?),
                    other => return Err(fail(&format!("Unknown elliptic curve {other}."), "SMIME_UNSUPPORTED")),
                }
            }
            oid::ED25519 => {
                let seed = asn1::decode(&inner).map(|n| n.bytes()).unwrap_or_default();
                let b: [u8; 32] = seed.as_slice().try_into().map_err(|_| bad("Ed25519".into()))?;
                PrivKey::Ed25519(ed25519_dalek::SigningKey::from_bytes(&b))
            }
            other => return Err(fail(&format!("Unknown key type {other}."), "SMIME_UNSUPPORTED")),
        })
    }

    /// A private key from PEM ("PRIVATE KEY") text.
    pub fn from_pem(pem: &str) -> ApiResult<PrivKey> {
        let der = pem_blocks(pem, "PRIVATE KEY").into_iter().next().ok_or_else(|| fail("No private key.", "SMIME_KEY"))?;
        PrivKey::from_pkcs8(&der)
    }

    pub fn public(&self) -> PubKey {
        match self {
            PrivKey::Rsa(k) => PubKey::Rsa(k.to_public_key()),
            PrivKey::P256(k) => PubKey::P256(k.public_key()),
            PrivKey::P384(k) => PubKey::P384(k.public_key()),
            PrivKey::P521(k) => PubKey::P521(k.public_key()),
            PrivKey::Ed25519(k) => PubKey::Ed25519(k.verifying_key()),
        }
    }

    /// Sign `data`: returns (signature, signature AlgorithmIdentifier DER).
    pub fn sign(&self, hash: Hash, data: &[u8]) -> ApiResult<(Vec<u8>, Vec<u8>)> {
        use p256::ecdsa::signature::hazmat::PrehashSigner;
        let err = |e: String| fail(&format!("Signing failed: {e}"), "SMIME_KEY");
        let digest = hash.digest(data);
        let ecdsa_alg = || {
            asn1::alg(
                match hash {
                    Hash::Sha384 => oid::ECDSA_SHA384,
                    Hash::Sha512 => oid::ECDSA_SHA512,
                    _ => oid::ECDSA_SHA256,
                },
                None,
            )
        };
        Ok(match self {
            PrivKey::Rsa(k) => {
                let sig = with_hash!(hash, D => k.sign(rsa::pkcs1v15::Pkcs1v15Sign::new::<D>(), &digest)).map_err(|e| err(e.to_string()))?;
                (sig, asn1::alg(oid::RSA, Some(&asn1::null())))
            }
            PrivKey::P256(k) => {
                let s: p256::ecdsa::Signature = p256::ecdsa::SigningKey::from(k).sign_prehash(&digest).map_err(|e| err(e.to_string()))?;
                (s.to_der().as_bytes().to_vec(), ecdsa_alg())
            }
            PrivKey::P384(k) => {
                let s: p384::ecdsa::Signature = p384::ecdsa::SigningKey::from(k).sign_prehash(&digest).map_err(|e| err(e.to_string()))?;
                (s.to_der().as_bytes().to_vec(), ecdsa_alg())
            }
            PrivKey::P521(k) => {
                let s: p521::ecdsa::Signature = p521::ecdsa::SigningKey::from(k).sign_prehash(&digest).map_err(|e| err(e.to_string()))?;
                (s.to_der().as_bytes().to_vec(), ecdsa_alg())
            }
            PrivKey::Ed25519(k) => {
                use ed25519_dalek::Signer;
                (k.sign(data).to_bytes().to_vec(), asn1::alg(oid::ED25519, None))
            }
        })
    }
}

/* ------------------------------------------------------------------ */
/* PEM                                                                 */
/* ------------------------------------------------------------------ */

/// DER contents of the PEM blocks with this label ("CERTIFICATE" ...).
pub fn pem_blocks(text: &str, label: &str) -> Vec<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(a) = rest.find(&begin) {
        let after = &rest[a + begin.len()..];
        let Some(b) = after.find(&end) else { break };
        let body: String = after[..b].chars().filter(|c| !c.is_whitespace()).collect();
        if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(body) {
            out.push(der);
        }
        rest = &after[b + end.len()..];
    }
    out
}

/// PEM text of DER bytes.
pub fn to_pem(der: &[u8], label: &str) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let lines: Vec<&str> = b64.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect();
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", lines.join("\n"))
}

/* ------------------------------------------------------------------ */
/* Certificates                                                        */
/* ------------------------------------------------------------------ */

/// A parsed certificate (owned).
#[derive(Clone, Debug)]
pub struct Cert {
    pub der: Vec<u8>,
    pub tbs: Vec<u8>,
    pub sig_alg: Vec<u8>,
    pub signature: Vec<u8>,
    pub serial_raw: Vec<u8>,
    /// Serial number as upper-case hex.
    pub serial: String,
    pub issuer_raw: Vec<u8>,
    pub subject_raw: Vec<u8>,
    /// Distinguished names as (short name, value) pairs.
    pub issuer: Vec<(String, String)>,
    pub subject: Vec<(String, String)>,
    pub not_before: i64,
    pub not_after: i64,
    pub spki: Vec<u8>,
    pub spki_alg_raw: Vec<u8>,
    pub key_bits: Vec<u8>,
    pub extensions: HashMap<String, Vec<u8>>,
    /// Subject key identifier (extension, else SHA-1 of the key bits).
    pub ski: Vec<u8>,
    pub is_ca: bool,
    /// SHA-256 of the DER, lower-case hex.
    pub fingerprint: String,
}

fn dn_name(id: &str) -> String {
    match id {
        "2.5.4.3" => "CN",
        "2.5.4.4" => "SN",
        "2.5.4.5" => "serialNumber",
        "2.5.4.6" => "C",
        "2.5.4.7" => "L",
        "2.5.4.8" => "ST",
        "2.5.4.9" => "street",
        "2.5.4.10" => "O",
        "2.5.4.11" => "OU",
        "2.5.4.12" => "title",
        "2.5.4.42" => "GN",
        "2.5.4.97" => "organizationIdentifier",
        oid::EMAIL_ADDRESS => "emailAddress",
        "0.9.2342.19200300.100.1.25" => "DC",
        "0.9.2342.19200300.100.1.1" => "UID",
        other => other,
    }
    .to_string()
}

fn parse_dn(node: &Node) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for rdn in &node.children {
        for atv in &rdn.children {
            if let (Some(t), Some(v)) = (atv.kid(0), atv.kid(1)) {
                out.push((dn_name(&t.oid()), v.text()));
            }
        }
    }
    out
}

impl Cert {
    /// Read a certificate from DER bytes.
    pub fn from_der(der: &[u8]) -> ApiResult<Cert> {
        let no = || fail("This is no certificate.", "SMIME_NO_CERT");
        let root = asn1::decode(der).map_err(|_| no())?;
        let tbs_node = root.kid(0).ok_or_else(no)?;
        let tbs = &tbs_node.children;
        let mut i = usize::from(tbs.first().is_some_and(|n| n.is_ctx(0)));
        let serial = tbs.get(i).ok_or_else(no)?;
        i += 2; // serial, signature algorithm
        let issuer = tbs.get(i).ok_or_else(no)?;
        let validity = tbs.get(i + 1).ok_or_else(no)?;
        let subject = tbs.get(i + 2).ok_or_else(no)?;
        let spki = tbs.get(i + 3).ok_or_else(no)?;
        let mut extensions = HashMap::new();
        for node in tbs.iter().skip(i + 4) {
            if !node.is_ctx(3) {
                continue;
            }
            for ext in node.kid(0).map(|n| n.children.as_slice()).unwrap_or_default() {
                if let (Some(id), Some(value)) = (ext.kid(0), ext.children.last()) {
                    extensions.insert(id.oid(), value.bytes());
                }
            }
        }
        let key_bits = spki.kid(1).map(Node::bit_string).unwrap_or_default();
        let ski = extensions
            .get(oid::SUBJECT_KEY_ID)
            .and_then(|v| asn1::decode(v).ok().map(|n| n.bytes()))
            .unwrap_or_else(|| Hash::Sha1.digest(&key_bits));
        let is_ca = extensions
            .get(oid::BASIC_CONSTRAINTS)
            .and_then(|v| asn1::decode(v).ok().map(|n| n.kid(0).is_some_and(|b| b.tag == 1 && b.value().first().is_some_and(|x| *x != 0))))
            .unwrap_or(false);
        let cert = Cert {
            der: root.raw().to_vec(),
            tbs: tbs_node.raw().to_vec(),
            sig_alg: root.kid(1).map(|n| n.raw().to_vec()).unwrap_or_default(),
            signature: root.kid(2).map(Node::bit_string).unwrap_or_default(),
            serial_raw: serial.raw().to_vec(),
            serial: serial.int_hex().to_uppercase(),
            issuer_raw: issuer.raw().to_vec(),
            subject_raw: subject.raw().to_vec(),
            issuer: parse_dn(issuer),
            subject: parse_dn(subject),
            not_before: validity.kid(0).and_then(Node::time).unwrap_or(0),
            not_after: validity.kid(1).and_then(Node::time).unwrap_or(0),
            spki: spki.raw().to_vec(),
            spki_alg_raw: spki.kid(0).map(|n| n.raw().to_vec()).unwrap_or_default(),
            key_bits,
            extensions,
            ski,
            is_ca,
            fingerprint: hex(&Hash::Sha256.digest(root.raw())),
        };
        Ok(cert)
    }

    /// A certificate from PEM text or DER bytes.
    pub fn parse(input: &[u8]) -> ApiResult<Cert> {
        let text = String::from_utf8_lossy(input);
        match pem_blocks(&text, "CERTIFICATE").into_iter().next() {
            Some(der) => Cert::from_der(&der),
            None => Cert::from_der(input),
        }
    }

    pub fn pem(&self) -> String {
        to_pem(&self.der, "CERTIFICATE")
    }

    pub fn public_key(&self) -> ApiResult<PubKey> {
        PubKey::from_spki(&self.spki)
    }

    /// Distinguished name in the multi-line form "CN=...\nO=...".
    pub fn dn_text(dn: &[(String, String)]) -> String {
        dn.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n")
    }

    fn common_name(dn: &[(String, String)]) -> String {
        dn.iter().rev().find(|(k, _)| k == "CN").or_else(|| dn.last()).map(|(_, v)| v.clone()).unwrap_or_default()
    }

    /// E-mail addresses (subject alternative names and the subject).
    pub fn emails(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Some(san) = self.extensions.get(oid::SUBJECT_ALT_NAME).and_then(|v| asn1::decode(v).ok()) {
            for name in san.children.iter().filter(|n| n.is_ctx(1)) {
                out.push(String::from_utf8_lossy(name.value()).trim().to_lowercase());
            }
        }
        for (k, v) in &self.subject {
            if k == "emailAddress" {
                out.push(v.trim().to_lowercase());
            }
        }
        let mut seen = Vec::new();
        out.retain(|e| !e.is_empty() && !seen.contains(e) && {
            seen.push(e.clone());
            true
        });
        out
    }

    /// Was `self` issued by `issuer` (names match, issuer may sign
    /// certificates, signature checks out)?
    pub fn issued_by(&self, issuer: &Cert) -> bool {
        if self.issuer_raw != issuer.subject_raw && Cert::dn_text(&self.issuer) != Cert::dn_text(&issuer.subject) {
            return false;
        }
        // keyUsage, when present, must allow keyCertSign (bit 5).
        if let Some(ku) = issuer.extensions.get(oid::KEY_USAGE).and_then(|v| asn1::decode(v).ok()) {
            let bits = ku.bit_string();
            if bits.first().is_some_and(|b| b & 0x04 == 0) {
                return false;
            }
        }
        self.signed_by(issuer)
    }

    /// Does the certificate's signature verify with `issuer`'s key?
    pub fn signed_by(&self, issuer: &Cert) -> bool {
        let Ok(key) = issuer.public_key() else { return false };
        let Ok(alg) = asn1::decode(&self.sig_alg) else { return false };
        let Some((hash, padding)) = signature_alg(&alg.alg()) else { return false };
        let (pss_hash, salt) = pss_params(&alg);
        let hash = match padding {
            Padding::Pss => pss_hash,
            _ => hash.unwrap_or(Hash::Sha256),
        };
        key.verify(hash, padding, salt, &self.tbs, &self.signature)
    }

    /// Description for storage and display.
    pub fn info(&self) -> Value {
        let iso = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        json!({
            "fingerprint": self.fingerprint,
            "emails": self.emails(),
            "label": Cert::common_name(&self.subject),
            "subject": Cert::dn_text(&self.subject),
            "issuer": Cert::common_name(&self.issuer),
            "serial": self.serial,
            "created": iso(self.not_before),
            "expires": iso(self.not_after),
            "expired": self.not_after < chrono::Utc::now().timestamp_millis(),
            "algorithm": self.public_key().map(|k| k.describe()).unwrap_or_else(|_| "?".into()),
            "pem": self.pem(),
        })
    }

    /// Can messages be encrypted to this certificate (RSA or P-256/384/521)?
    pub fn can_encrypt_to(&self) -> bool {
        matches!(self.public_key(), Ok(PubKey::Rsa(_) | PubKey::P256(_) | PubKey::P384(_) | PubKey::P521(_)))
    }

    /// Does a CMS RecipientIdentifier / SignerIdentifier (issuer and serial,
    /// or [0] key identifier) name this certificate?
    pub fn named_by(&self, rid: &Node) -> bool {
        if rid.is(asn1::t::SEQUENCE) {
            return match (rid.kid(0), rid.kid(1)) {
                (Some(issuer), Some(serial)) => issuer.raw() == self.issuer_raw.as_slice() && serial.int_hex().eq_ignore_ascii_case(&self.serial),
                _ => false,
            };
        }
        if rid.is_ctx(0) {
            let id = if rid.constructed { rid.kid(0).map(Node::bytes).unwrap_or_default() } else { rid.value().to_vec() };
            return id == self.ski;
        }
        false
    }

    /// IssuerAndSerialNumber (DER).
    pub fn issuer_and_serial(&self) -> Vec<u8> {
        asn1::seq(&[&self.issuer_raw, &self.serial_raw])
    }
}

/// The certificates of a .pem/.crt/.cer file (PEM or DER).
pub fn read_certs(buf: &[u8]) -> ApiResult<Vec<Cert>> {
    let text = String::from_utf8_lossy(buf);
    let blocks = pem_blocks(&text, "CERTIFICATE");
    if blocks.is_empty() {
        return Ok(vec![Cert::from_der(buf)?]);
    }
    blocks.iter().map(|d| Cert::from_der(d)).collect()
}

/* ------------------------------------------------------------------ */
/* ECDH (RFC 5753)                                                     */
/* ------------------------------------------------------------------ */

/// Shared secret of an own private key and a public point on the same curve.
pub fn ecdh(own: &PrivKey, point: &[u8]) -> ApiResult<Vec<u8>> {
    let err = |_| fail("S/MIME: the sender's key cannot be read.", "SMIME_DECRYPT");
    Ok(match own {
        PrivKey::P256(k) => {
            let p = p256::PublicKey::from_sec1_bytes(point).map_err(err)?;
            p256::ecdh::diffie_hellman(k.to_nonzero_scalar(), p.as_affine()).raw_secret_bytes().to_vec()
        }
        PrivKey::P384(k) => {
            let p = p384::PublicKey::from_sec1_bytes(point).map_err(err)?;
            p384::ecdh::diffie_hellman(k.to_nonzero_scalar(), p.as_affine()).raw_secret_bytes().to_vec()
        }
        PrivKey::P521(k) => {
            let p = p521::PublicKey::from_sec1_bytes(point).map_err(err)?;
            p521::ecdh::diffie_hellman(k.to_nonzero_scalar(), p.as_affine()).raw_secret_bytes().to_vec()
        }
        _ => return Err(fail("This key cannot agree keys.", "SMIME_UNSUPPORTED")),
    })
}

/// An ephemeral key pair on the curve of `public`: (shared secret,
/// uncompressed ephemeral point).
pub fn ecdh_ephemeral(public: &PubKey) -> ApiResult<(Vec<u8>, Vec<u8>)> {
    use p256::elliptic_curve::Generate;
    use p256::elliptic_curve::sec1::ToSec1Point;
    let mut rng = rand::rng();
    Ok(match public {
        PubKey::P256(p) => {
            let e = p256::SecretKey::generate_from_rng(&mut rng);
            let z = p256::ecdh::diffie_hellman(e.to_nonzero_scalar(), p.as_affine()).raw_secret_bytes().to_vec();
            (z, e.public_key().to_sec1_point(false).as_bytes().to_vec())
        }
        PubKey::P384(p) => {
            let e = p384::SecretKey::generate_from_rng(&mut rng);
            let z = p384::ecdh::diffie_hellman(e.to_nonzero_scalar(), p.as_affine()).raw_secret_bytes().to_vec();
            (z, e.public_key().to_sec1_point(false).as_bytes().to_vec())
        }
        PubKey::P521(p) => {
            let e = p521::SecretKey::generate_from_rng(&mut rng);
            let z = p521::ecdh::diffie_hellman(e.to_nonzero_scalar(), p.as_affine()).raw_secret_bytes().to_vec();
            (z, e.public_key().to_sec1_point(false).as_bytes().to_vec())
        }
        _ => return Err(fail("A recipient certificate uses a key type that cannot be used for encryption.", "SMIME_RECIPIENT")),
    })
}
