//! S/MIME: the encryption and signature standard of Outlook, Apple Mail
//! and most companies, with certificates of a certification authority.
//!
//! * own certificate and key from a .p12/.pfx file (pkcs12.rs)
//! * sign: detached CMS SignedData ("multipart/signed") with RSA, ECDSA
//!   (P-256, P-384, P-521) or Ed25519
//! * encrypt: CMS EnvelopedData with AES-256-CBC, which every program
//!   reads; RSA key transport (PKCS#1 v1.5) or ECDH key agreement (RFC 5753)
//! * decrypt: EnvelopedData (AES-CBC, 3DES) and AuthEnvelopedData
//!   (AES-GCM, RFC 5083/5084); RSA PKCS#1 v1.5 or OAEP, ECDH
//! * verify: the signature itself, the certificate's validity and its chain
//!   up to a trusted root (Mozilla's list plus the operating system's
//!   store, so company authorities count too); certcheck.rs adds missing
//!   intermediates and asks whether certificates were revoked
//!
//! Certificates of others are collected from their signed messages: that
//! is how S/MIME exchanges keys.

use super::asn1::{self, Node};
use super::pkcs12;
use super::x509::{Cert, Hash, Padding, PrivKey, PubKey, fail, oid, pss_params, signature_alg};
use crate::error::ApiResult;
use serde_json::{Value, json};
use std::sync::OnceLock;

pub mod cms {
    pub const DATA: &str = "1.2.840.113549.1.7.1";
    pub const SIGNED_DATA: &str = "1.2.840.113549.1.7.2";
    pub const ENVELOPED_DATA: &str = "1.2.840.113549.1.7.3";
    pub const AUTH_ENVELOPED_DATA: &str = "1.2.840.113549.1.9.16.1.23";
    pub const CONTENT_TYPE: &str = "1.2.840.113549.1.9.3";
    pub const MESSAGE_DIGEST: &str = "1.2.840.113549.1.9.4";
    pub const SIGNING_TIME: &str = "1.2.840.113549.1.9.5";
    pub const SMIME_CAPABILITIES: &str = "1.2.840.113549.1.9.15";
    pub const AES128_CBC: &str = "2.16.840.1.101.3.4.1.2";
    pub const AES256_CBC: &str = "2.16.840.1.101.3.4.1.42";
    pub const AES128_GCM: &str = "2.16.840.1.101.3.4.1.6";
    pub const AES192_GCM: &str = "2.16.840.1.101.3.4.1.26";
    pub const AES256_GCM: &str = "2.16.840.1.101.3.4.1.46";
    pub const DES3_WRAP: &str = "1.2.840.113549.1.9.16.3.6";
    pub const AES128_WRAP: &str = "2.16.840.1.101.3.4.1.5";
    pub const AES192_WRAP: &str = "2.16.840.1.101.3.4.1.25";
    pub const AES256_WRAP: &str = "2.16.840.1.101.3.4.1.45";
    pub const ECDH_SHA256: &str = "1.3.132.1.11.1";
    pub const ECDH_SHA384: &str = "1.3.132.1.11.2";
    pub const ECDH_SHA512: &str = "1.3.132.1.11.3";
}

fn random(n: usize) -> Vec<u8> {
    use rand::RngExt;
    let mut rng = rand::rng();
    (0..n).map(|_| rng.random::<u8>()).collect()
}

/* ------------------------------------------------------------------ */
/* Own certificate                                                     */
/* ------------------------------------------------------------------ */

/// The own certificate as imported: description, certificate PEM, key PEM
/// (PKCS#8), chain PEMs.
pub struct Imported {
    pub info: Value,
    pub cert_pem: String,
    pub key_pem: String,
    pub chain: Vec<String>,
}

/// Import the own certificate and key from a PKCS#12 file.
pub fn import_p12(buf: &[u8], password: &str) -> ApiResult<Imported> {
    let p = pkcs12::read(buf, password)?;
    Ok(Imported { info: p.cert.info(), cert_pem: p.cert.pem(), key_pem: pkcs12::key_pem(&p.key_der), chain: p.chain.iter().map(Cert::pem).collect() })
}

/// A .p12 backup of the own key and certificates.
pub fn to_p12(key_pem: &str, cert_pems: &[String], password: &str, name: &str) -> ApiResult<Vec<u8>> {
    let der = super::x509::pem_blocks(key_pem, "PRIVATE KEY").into_iter().next().ok_or_else(|| fail("No private key.", "SMIME_KEY"))?;
    let certs: Vec<Cert> = cert_pems.iter().filter_map(|p| Cert::parse(p.as_bytes()).ok()).collect();
    pkcs12::write(&der, &certs, password, name)
}

/// Description of a certificate (PEM or DER).
pub fn cert_info(input: &[u8]) -> ApiResult<Value> {
    Ok(Cert::parse(input)?.info())
}

/// "micalg" parameter of multipart/signed for an own key.
pub fn micalg_for(key_pem: &str) -> String {
    PrivKey::from_pem(key_pem).map(|k| k.public().hash()).unwrap_or(Hash::Sha256).micalg().to_string()
}

/* ------------------------------------------------------------------ */
/* Signing                                                             */
/* ------------------------------------------------------------------ */

/// Detached signature of a MIME part (canonical, CRLF line ends): CMS
/// SignedData with signed attributes (content type, time, hash of the
/// content, capabilities). Returns the DER of the ContentInfo.
pub fn sign(content: &[u8], key_pem: &str, cert_pem: &str, chain: &[String]) -> ApiResult<Vec<u8>> {
    let unusable = || fail("The own certificate cannot be used for signing.", "SMIME_KEY");
    let key = PrivKey::from_pem(key_pem).map_err(|_| unusable())?;
    let cert = Cert::parse(cert_pem.as_bytes()).map_err(|_| unusable())?;
    let hash = key.public().hash();
    let digest = hash.digest(content);
    let attr = |id: &str, value: &[u8]| asn1::seq(&[&asn1::oid(id), &asn1::set(&[value])]);
    // What Mails can read, so others may encrypt with it.
    let caps = asn1::seq(&[
        &asn1::alg(cms::AES256_GCM, None),
        &asn1::alg(cms::AES256_CBC, None),
        &asn1::alg(cms::AES128_GCM, None),
        &asn1::alg(cms::AES128_CBC, None),
    ]);
    let attrs = asn1::set(&[
        &attr(cms::CONTENT_TYPE, &asn1::oid(cms::DATA)),
        &attr(cms::SIGNING_TIME, &asn1::time(chrono::Utc::now().timestamp_millis())),
        &attr(cms::MESSAGE_DIGEST, &asn1::octets(&digest)),
        &attr(cms::SMIME_CAPABILITIES, &caps),
    ]);
    let (signature, sig_alg) = key.sign(hash, &attrs)?;
    let signer_info = asn1::seq(&[
        &asn1::int(1),
        &cert.issuer_and_serial(),
        &asn1::alg(hash.oid(), None),
        &asn1::retag(&attrs, 0xa0), // signedAttrs [0] IMPLICIT
        &sig_alg,
        &asn1::octets(&signature),
    ]);
    let mut certs: Vec<Vec<u8>> = vec![cert.der.clone()];
    certs.extend(chain.iter().filter_map(|p| Cert::parse(p.as_bytes()).ok()).map(|c| c.der));
    certs.sort();
    let signed_data = asn1::seq(&[
        &asn1::int(1),
        &asn1::set(&[&asn1::alg(hash.oid(), None)]),
        &asn1::seq(&[&asn1::oid(cms::DATA)]),
        &asn1::implicit_cons(0, &certs.concat()),
        &asn1::set(&[&signer_info]),
    ]);
    Ok(asn1::seq(&[&asn1::oid(cms::SIGNED_DATA), &asn1::explicit(0, &[&signed_data])]))
}

/* ------------------------------------------------------------------ */
/* Encrypting                                                          */
/* ------------------------------------------------------------------ */

/// ANSI X9.63 key derivation (RFC 5753): hash(Z || counter || sharedInfo)...
fn x963(hash: Hash, z: &[u8], shared_info: &[u8], length: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut counter = 1u32;
    while out.len() < length {
        out.extend(hash.digest_parts(&[z, &counter.to_be_bytes(), shared_info]));
        counter += 1;
    }
    out.truncate(length);
    out
}

/// ECC-CMS-SharedInfo (RFC 5753). `wrap_alg`: the key-wrap
/// AlgorithmIdentifier exactly as in the message.
fn shared_info(wrap_alg: &[u8], key_bits: u32, ukm: Option<&[u8]>) -> Vec<u8> {
    let len = asn1::explicit(2, &[&asn1::octets(&key_bits.to_be_bytes())]);
    match ukm {
        Some(u) => asn1::seq(&[wrap_alg, &asn1::explicit(0, &[&asn1::octets(u)]), &len]),
        None => asn1::seq(&[wrap_alg, &len]),
    }
}

fn aes_wrap(kek: &[u8], key: &[u8]) -> ApiResult<Vec<u8>> {
    use aes_kw::cipher::KeyInit;
    let mut buf = vec![0u8; key.len() + 8];
    let err = |_| fail("Key wrap failed.", "SMIME_ERROR");
    match kek.len() {
        16 => aes_kw::KwAes128::new_from_slice(kek).map_err(|_| fail("Key wrap failed.", "SMIME_ERROR"))?.wrap_key(key, &mut buf).map_err(err)?,
        24 => aes_kw::KwAes192::new_from_slice(kek).map_err(|_| fail("Key wrap failed.", "SMIME_ERROR"))?.wrap_key(key, &mut buf).map_err(err)?,
        _ => aes_kw::KwAes256::new_from_slice(kek).map_err(|_| fail("Key wrap failed.", "SMIME_ERROR"))?.wrap_key(key, &mut buf).map_err(err)?,
    };
    Ok(buf)
}

fn aes_unwrap(kek: &[u8], wrapped: &[u8]) -> ApiResult<Vec<u8>> {
    use aes_kw::cipher::KeyInit;
    let wrong = || fail("The key could not be unwrapped (wrong key).", "SMIME_DECRYPT");
    if wrapped.len() < 24 || !wrapped.len().is_multiple_of(8) {
        return Err(wrong());
    }
    let mut buf = vec![0u8; wrapped.len() - 8];
    match kek.len() {
        16 => aes_kw::KwAes128::new_from_slice(kek).map_err(|_| wrong())?.unwrap_key(wrapped, &mut buf).map_err(|_| wrong())?,
        24 => aes_kw::KwAes192::new_from_slice(kek).map_err(|_| wrong())?.unwrap_key(wrapped, &mut buf).map_err(|_| wrong())?,
        _ => aes_kw::KwAes256::new_from_slice(kek).map_err(|_| wrong())?.unwrap_key(wrapped, &mut buf).map_err(|_| wrong())?,
    };
    Ok(buf)
}

/// Triple-DES key unwrap of RFC 3217 (older programs; reading only).
fn des3_unwrap(kek: &[u8], wrapped: &[u8]) -> ApiResult<Vec<u8>> {
    use cbc::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::NoPadding};
    let wrong = || fail("The key could not be unwrapped (wrong key).", "SMIME_DECRYPT");
    if wrapped.len() != 40 {
        return Err(wrong());
    }
    let cbc = |iv: &[u8], data: &[u8]| cbc::Decryptor::<des::TdesEde3>::new_from_slices(kek, iv).ok().and_then(|d| d.decrypt_padded_vec::<NoPadding>(data).ok());
    let temp3 = cbc(&[0x4a, 0xdd, 0xa2, 0x2c, 0x79, 0xe8, 0x21, 0x05], wrapped).ok_or_else(wrong)?;
    let temp2: Vec<u8> = temp3.into_iter().rev().collect();
    let cek_icv = cbc(&temp2[..8], &temp2[8..]).ok_or_else(wrong)?;
    let cek = &cek_icv[..24];
    if Hash::Sha1.digest(cek)[..8] != cek_icv[24..] {
        return Err(wrong());
    }
    Ok(cek.to_vec())
}

/// Can messages be encrypted to this certificate (PEM)?
pub fn can_encrypt_to(cert_pem: &str) -> bool {
    Cert::parse(cert_pem.as_bytes()).is_ok_and(|c| c.can_encrypt_to())
}

/// RecipientInfo for one certificate: (version, DER).
fn recipient_info(cert: &Cert, cek: &[u8]) -> ApiResult<(u8, Vec<u8>)> {
    let public = cert.public_key()?;
    match &public {
        PubKey::Rsa(k) => {
            let mut rng = rand::rng();
            let encrypted = k.encrypt(&mut rng, rsa::Pkcs1v15Encrypt, cek).map_err(|e| fail(&e.to_string(), "SMIME_RECIPIENT"))?;
            Ok((0, asn1::seq(&[&asn1::int(0), &cert.issuer_and_serial(), &asn1::alg(oid::RSA, Some(&asn1::null())), &asn1::octets(&encrypted)])))
        }
        PubKey::P256(_) | PubKey::P384(_) | PubKey::P521(_) => {
            let (hash, kdf) = match public {
                PubKey::P384(_) => (Hash::Sha384, cms::ECDH_SHA384),
                PubKey::P521(_) => (Hash::Sha512, cms::ECDH_SHA512),
                _ => (Hash::Sha256, cms::ECDH_SHA256),
            };
            let (z, point) = super::x509::ecdh_ephemeral(&public)?;
            let wrap_alg = asn1::alg(cms::AES256_WRAP, None);
            let kek = x963(hash, &z, &shared_info(&wrap_alg, 256, None), 32);
            let wrapped = aes_wrap(&kek, cek)?;
            // OriginatorPublicKey: id-ecPublicKey without parameters (the
            // curve is the recipient's) and the ephemeral point.
            let originator = asn1::explicit(0, &[&asn1::implicit_cons(1, &[asn1::alg(oid::EC_PUBLIC_KEY, None), asn1::bits(&point)].concat())]);
            let kari = asn1::implicit_cons(
                1,
                &[
                    asn1::int(3),
                    originator,
                    asn1::alg(kdf, Some(&wrap_alg)),
                    asn1::seq(&[&asn1::seq(&[&cert.issuer_and_serial(), &asn1::octets(&wrapped)])]),
                ]
                .concat(),
            );
            Ok((2, kari))
        }
        PubKey::Ed25519(_) => Err(fail("A recipient certificate uses a key type that cannot be used for encryption.", "SMIME_RECIPIENT")),
    }
}

/// Encrypt a MIME entity for certificates (the sender's own included):
/// AES-256-CBC EnvelopedData, read by Outlook, Apple Mail and Thunderbird.
pub fn encrypt(content: &[u8], cert_pems: &[String]) -> ApiResult<Vec<u8>> {
    let cek = random(32);
    let iv = random(16);
    let mut infos = Vec::new();
    for pem in cert_pems {
        let cert = Cert::parse(pem.as_bytes())?;
        infos.push(recipient_info(&cert, &cek)?);
    }
    let encrypted = pkcs12::encrypt_aes256_cbc(&cek, &iv, content);
    let eci = asn1::seq(&[&asn1::oid(cms::DATA), &asn1::alg(cms::AES256_CBC, Some(&asn1::octets(&iv))), &asn1::implicit_prim(0, &encrypted)]);
    let version = if infos.iter().any(|(v, _)| *v != 0) { 2 } else { 0 };
    let ders: Vec<&[u8]> = infos.iter().map(|(_, d)| d.as_slice()).collect();
    let env = asn1::seq(&[&asn1::int(version), &asn1::set(&ders), &eci]);
    Ok(asn1::seq(&[&asn1::oid(cms::ENVELOPED_DATA), &asn1::explicit(0, &[&env])]))
}

/* ------------------------------------------------------------------ */
/* Decrypting                                                          */
/* ------------------------------------------------------------------ */

/// RSA key transport: the content key with the own private key.
fn rsa_unwrap(key: &PrivKey, alg: &Node, encrypted: &[u8]) -> ApiResult<Vec<u8>> {
    let PrivKey::Rsa(k) = key else { return Err(fail("The own key is no RSA key.", "SMIME_DECRYPT")) };
    let err = |e: rsa::Error| fail(&format!("S/MIME: {e}"), "SMIME_DECRYPT");
    if alg.alg() == oid::RSA_OAEP {
        // RSAES-OAEP-params: [0] hash (default SHA-1).
        let mut hash = Hash::Sha1;
        if let Some(params) = alg.kid(1) {
            for p in params.children.iter().filter(|p| p.is_ctx(0)) {
                if let Some(h) = p.kid(0).and_then(|a| Hash::from_oid(&a.alg())) {
                    hash = h;
                }
            }
        }
        return match hash {
            Hash::Sha1 => k.decrypt(rsa::Oaep::<sha1::Sha1>::new(), encrypted),
            Hash::Sha224 => k.decrypt(rsa::Oaep::<sha2::Sha224>::new(), encrypted),
            Hash::Sha256 => k.decrypt(rsa::Oaep::<sha2::Sha256>::new(), encrypted),
            Hash::Sha384 => k.decrypt(rsa::Oaep::<sha2::Sha384>::new(), encrypted),
            Hash::Sha512 => k.decrypt(rsa::Oaep::<sha2::Sha512>::new(), encrypted),
        }
        .map_err(err);
    }
    // PKCS#1 v1.5 (what almost all programs send). Its weakness (answers
    // to many tries reveal the key) concerns servers, not a mail program
    // that decrypts each message once.
    k.decrypt(rsa::Pkcs1v15Encrypt, encrypted).map_err(err)
}

/// ECDH key agreement (RFC 5753): the content key with the own private key.
fn ecdh_unwrap(key: &PrivKey, kari: &Node, encrypted_key: &[u8]) -> ApiResult<Vec<u8>> {
    let unsupported = || fail("This message uses a key agreement Mails does not know.", "SMIME_UNSUPPORTED");
    let fields = &kari.children;
    let mut i = 1;
    let originator = fields.get(i).and_then(|n| n.kid(0)).ok_or_else(unsupported)?;
    i += 1;
    if !originator.is_ctx(1) {
        return Err(fail("S/MIME: static key agreement is not supported.", "SMIME_UNSUPPORTED"));
    }
    let mut ukm = None;
    if fields.get(i).is_some_and(|n| n.is_ctx(1)) {
        ukm = fields[i].kid(0).map(Node::bytes);
        i += 1;
    }
    let kdf = fields.get(i).ok_or_else(unsupported)?;
    let hash = match kdf.alg().as_str() {
        "1.3.133.16.840.63.0.2" | "1.3.133.16.840.63.0.3" => Hash::Sha1,
        "1.3.132.1.11.0" | "1.3.132.1.14.0" => Hash::Sha224,
        "1.3.132.1.11.1" | "1.3.132.1.14.1" => Hash::Sha256,
        "1.3.132.1.11.2" | "1.3.132.1.14.2" => Hash::Sha384,
        "1.3.132.1.11.3" | "1.3.132.1.14.3" => Hash::Sha512,
        _ => return Err(unsupported()),
    };
    let wrap = kdf.kid(1).ok_or_else(unsupported)?;
    let size = match wrap.alg().as_str() {
        cms::AES128_WRAP => 16,
        cms::AES192_WRAP => 24,
        cms::AES256_WRAP => 32,
        cms::DES3_WRAP => 24,
        _ => return Err(unsupported()),
    };
    // The sender's ephemeral point on the curve of the own certificate.
    let point = originator.kid(1).map(Node::bit_string).ok_or_else(unsupported)?;
    let z = super::x509::ecdh(key, &point)?;
    let kek = x963(hash, &z, &shared_info(wrap.raw(), (size * 8) as u32, ukm.as_deref()), size);
    if wrap.alg() == cms::DES3_WRAP { des3_unwrap(&kek, encrypted_key) } else { aes_unwrap(&kek, encrypted_key) }
}

/// AES-GCM decryption with a 12-byte nonce and a tag of 12 to 16 bytes.
fn gcm_decrypt(key: &[u8], nonce: &[u8], tag_len: usize, aad: &[u8], data: &[u8], tag: &[u8]) -> Option<Vec<u8>> {
    use aes_gcm::aead::consts::{U12, U13, U14, U15, U16};
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    if nonce.len() != 12 || tag.len() != tag_len {
        return None;
    }
    let msg = [data, tag].concat();
    let payload = Payload { msg: &msg, aad };
    macro_rules! run {
        ($aes:ty) => {
            match tag_len {
                12 => aes_gcm::AesGcm::<$aes, U12, U12>::new_from_slice(key).ok()?.decrypt(nonce.try_into().ok()?, payload).ok(),
                13 => aes_gcm::AesGcm::<$aes, U12, U13>::new_from_slice(key).ok()?.decrypt(nonce.try_into().ok()?, payload).ok(),
                14 => aes_gcm::AesGcm::<$aes, U12, U14>::new_from_slice(key).ok()?.decrypt(nonce.try_into().ok()?, payload).ok(),
                15 => aes_gcm::AesGcm::<$aes, U12, U15>::new_from_slice(key).ok()?.decrypt(nonce.try_into().ok()?, payload).ok(),
                16 => aes_gcm::AesGcm::<$aes, U12, U16>::new_from_slice(key).ok()?.decrypt(nonce.try_into().ok()?, payload).ok(),
                _ => None,
            }
        };
    }
    match key.len() {
        16 => run!(aes::Aes128),
        24 => run!(aes::Aes192),
        32 => run!(aes::Aes256),
        _ => None,
    }
}

/// Decrypt CMS EnvelopedData (AES-CBC, 3DES) or AuthEnvelopedData
/// (AES-GCM) with one of the own keys: `own` = [(key PEM, certificate PEM)].
pub fn decrypt(der: &[u8], own: &[(String, String)]) -> ApiResult<Vec<u8>> {
    let damaged = || fail("Damaged S/MIME message.", "SMIME_DECRYPT");
    let ci = asn1::decode(der).map_err(|_| damaged())?;
    let kind = ci.kid(0).map(Node::oid).unwrap_or_default();
    let body = ci.kid(1).and_then(|n| n.kid(0)).ok_or_else(damaged)?;
    let auth = kind == cms::AUTH_ENVELOPED_DATA;
    if !auth && kind != cms::ENVELOPED_DATA {
        return Err(fail("This is no encrypted S/MIME message.", "SMIME_DECRYPT"));
    }
    let fields = &body.children;
    let mut i = 1;
    if fields.get(i).is_some_and(|n| n.is_ctx(0)) {
        i += 1; // originatorInfo
    }
    let recipients = fields.get(i).ok_or_else(damaged)?;
    let eci = fields.get(i + 1).ok_or_else(damaged)?;
    i += 2;
    let mut auth_attrs: Option<&Node> = None;
    if auth && fields.get(i).is_some_and(|n| n.is_ctx(1)) {
        auth_attrs = fields.get(i);
        i += 1;
    }
    let mac = if auth { fields.get(i).map(Node::bytes).unwrap_or_default() } else { Vec::new() };
    if own.is_empty() {
        return Err(fail("No own S/MIME certificate.", "SMIME_NO_KEY"));
    }
    let mine: Vec<(PrivKey, Cert)> = own.iter().filter_map(|(k, c)| Some((PrivKey::from_pem(k).ok()?, Cert::parse(c.as_bytes()).ok()?))).collect();
    let mut cek: Option<Vec<u8>> = None;
    let mut last_error = None;
    'outer: for ri in &recipients.children {
        for (key, cert) in &mine {
            let result = if ri.is(asn1::t::SEQUENCE) {
                // KeyTransRecipientInfo: version, rid, algorithm, encryptedKey.
                match (ri.kid(1), ri.kid(2), ri.kid(3)) {
                    (Some(rid), Some(alg), Some(enc)) if cert.named_by(rid) => Some(rsa_unwrap(key, alg, &enc.bytes())),
                    _ => None,
                }
            } else if ri.is_ctx(1) {
                // KeyAgreeRecipientInfo: the last field lists the recipients.
                let entry = ri.children.last().and_then(|l| l.children.iter().find(|e| e.kid(0).is_some_and(|rid| cert.named_by(rid))));
                entry.map(|e| ecdh_unwrap(key, ri, &e.kid(1).map(Node::bytes).unwrap_or_default()))
            } else {
                None
            };
            match result {
                Some(Ok(k)) => {
                    cek = Some(k);
                    break 'outer;
                }
                Some(Err(e)) => last_error = Some(e),
                None => {}
            }
        }
    }
    let cek = match (cek, last_error) {
        (Some(k), _) => k,
        (None, Some(e)) => return Err(e),
        (None, None) => return Err(fail("The message is not encrypted for any own certificate.", "SMIME_NO_KEY")),
    };
    // The content itself.
    let alg = eci.kid(1).ok_or_else(damaged)?;
    let encrypted = eci.kid(2).map(Node::bytes).unwrap_or_default();
    let cipher = alg.alg();
    let failed = || fail("S/MIME: the message could not be decrypted.", "SMIME_DECRYPT");
    match cipher.as_str() {
        cms::AES128_GCM | cms::AES192_GCM | cms::AES256_GCM => {
            // GCMParameters: nonce, tag length (default 12).
            let params = alg.kid(1).ok_or_else(damaged)?;
            let nonce = params.kid(0).map(Node::bytes).unwrap_or_default();
            let tag_len = params.kid(1).map(|n| n.int() as usize).unwrap_or(12);
            // Authenticated attributes are covered as a SET (RFC 5083).
            let aad = auth_attrs.map(|a| asn1::retag(a.raw(), 0x31)).unwrap_or_default();
            gcm_decrypt(&cek, &nonce, tag_len, &aad, &encrypted, &mac).ok_or_else(failed)
        }
        _ => {
            let iv = alg.kid(1).map(Node::bytes).unwrap_or_default();
            match cipher.as_str() {
                cms::AES128_CBC | "2.16.840.1.101.3.4.1.22" | cms::AES256_CBC | "1.2.840.113549.3.7" => pkcs12::decrypt_cbc(&cipher, &cek, &iv, &encrypted).ok_or_else(failed),
                _ => Err(fail("This message uses an encryption method Mails does not know.", "SMIME_UNSUPPORTED")),
            }
        }
    }
}

/* ------------------------------------------------------------------ */
/* Trust                                                               */
/* ------------------------------------------------------------------ */

/// Trusted root certificates, parsed once: Mozilla's list built into Mails
/// plus the certificates the operating system trusts (Windows certificate
/// store, macOS keychains, the CA bundle of Linux distributions), so
/// authorities a company installs on its computers count, too.
pub fn system_anchors() -> &'static [Cert] {
    static ANCHORS: OnceLock<Vec<Cert>> = OnceLock::new();
    ANCHORS.get_or_init(|| {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        let native = rustls_native_certs::load_native_certs().certs;
        for der in webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().map(|c| c.as_ref().to_vec()).chain(native.iter().map(|c| c.as_ref().to_vec())) {
            if let Ok(c) = Cert::from_der(&der)
                && seen.insert(c.fingerprint.clone())
            {
                out.push(c);
            }
        }
        out
    })
}

/// The chain of `cert` up to a trusted root (`extra_roots`: authorities the
/// user trusts in Mails), checked at time `at` (ms), or None.
pub fn build_chain(cert: &Cert, pool: &[Cert], extra_roots: &[Cert], at: i64) -> Option<Vec<Cert>> {
    let anchors: Vec<&Cert> = extra_roots.iter().chain(system_anchors().iter()).collect();
    let mut chain = vec![cert.clone()];
    let mut cur = cert.clone();
    for _ in 0..8 {
        // A trusted root (or a trusted intermediate) is the current certificate or issued it.
        if anchors.iter().any(|r| r.fingerprint == cur.fingerprint) {
            return Some(chain);
        }
        if let Some(root) = anchors.iter().find(|r| cur.issued_by(r)) {
            chain.push((*root).clone());
            return Some(chain);
        }
        // A root certificate sent along in the message is not trusted by itself.
        let next = pool.iter().find(|c| c.fingerprint != cur.fingerprint && cur.issued_by(c))?;
        if !next.is_ca || next.not_after < at || next.not_before > at + 86_400_000 {
            return None;
        }
        chain.push(next.clone());
        cur = next.clone();
    }
    None
}

/* ------------------------------------------------------------------ */
/* Checking signatures                                                 */
/* ------------------------------------------------------------------ */

/// Result of checking an S/MIME signature.
#[derive(Debug, Clone, Default)]
pub struct Verified {
    /// "good", "bad" or "error"
    pub status: String,
    /// notSigned, damaged, noContent, noSigner, algorithm, changed,
    /// noCert, expired, untrusted
    pub reason: String,
    /// The signed data (from the signature for opaque signatures).
    pub content: Option<Vec<u8>>,
    pub signer: Option<Value>,
    pub cert_pem: String,
    pub trusted: bool,
    pub signed_at: Option<String>,
    /// All certificates of the message (PEM), to build the chain later.
    pub pool: Vec<String>,
}

impl Verified {
    pub fn to_json(&self) -> Value {
        json!({
            "status": self.status, "reason": self.reason, "signer": self.signer,
            "certPem": self.cert_pem, "trusted": self.trusted, "signedAt": self.signed_at,
        })
    }
}

fn finish_signer(mut out: Verified, certs: &[Cert]) -> Verified {
    if out.signer.is_none()
        && let Some(c) = certs.iter().find(|c| !c.is_ca).or(certs.first())
    {
        out.signer = Some(c.info());
        out.cert_pem = c.pem();
    }
    out
}

/// Check an S/MIME signature. `der`: CMS SignedData; `content`: the signed
/// part for detached signatures; `extra_roots`: authorities trusted in Mails.
pub fn verify(der: &[u8], content: Option<&[u8]>, extra_roots: &[Cert]) -> Verified {
    let mut out = Verified { status: "error".into(), content: content.map(<[u8]>::to_vec), ..Default::default() };
    let Ok(ci) = asn1::decode(der) else {
        out.reason = "damaged".into();
        return out;
    };
    if ci.kid(0).map(Node::oid).as_deref() != Some(cms::SIGNED_DATA) {
        out.reason = "notSigned".into();
        return out;
    }
    let Some(sd) = ci.kid(1).and_then(|n| n.kid(0)) else {
        out.reason = "damaged".into();
        return out;
    };
    // version, digestAlgorithms, encapContentInfo, [0] certificates?, [1] crls?, signerInfos
    let fields = &sd.children;
    if out.content.is_none()
        && let Some(inner) = fields.get(2).and_then(|e| e.kid(1)).filter(|n| n.is_ctx(0)).and_then(|n| n.kid(0))
    {
        // Opaque signature: the content is inside.
        out.content = Some(inner.bytes());
    }
    let Some(data) = out.content.clone() else {
        out.reason = "noContent".into();
        return out;
    };
    let mut certs: Vec<Cert> = Vec::new();
    let mut signer_infos: Vec<&Node> = Vec::new();
    for node in fields.iter().skip(3) {
        if node.is_ctx(0) {
            certs.extend(node.children.iter().filter(|c| c.is(asn1::t::SEQUENCE)).filter_map(|c| Cert::from_der(c.raw()).ok()));
        } else if node.is(asn1::t::SET) {
            signer_infos = node.children.iter().collect();
        }
    }
    out.pool = certs.iter().map(Cert::pem).collect();
    let Some(si) = signer_infos.first().map(|n| &n.children).filter(|c| !c.is_empty()) else {
        out.reason = "noSigner".into();
        return out;
    };
    // version, sid, digestAlgorithm, [0] signedAttrs?, signatureAlgorithm, signature, [1]?
    let mut i = 1;
    let sid = &si[i];
    i += 1;
    let hash = si.get(i).and_then(|a| Hash::from_oid(&a.alg()));
    i += 1;
    let mut attrs = None;
    if si.get(i).is_some_and(|n| n.is_ctx(0)) {
        attrs = si.get(i);
        i += 1;
    }
    let sig_alg_node = si.get(i);
    let alg = sig_alg_node.and_then(|a| signature_alg(&a.alg()));
    let signature = si.get(i + 1).map(Node::bytes).unwrap_or_default();
    let (Some(hash), Some((sig_hash, padding))) = (hash, alg) else {
        out.reason = "algorithm".into();
        return out;
    };
    let (pss_hash, salt) = sig_alg_node.map(pss_params).unwrap_or((Hash::Sha1, 20));
    let sig_hash = match padding {
        Padding::Pss => pss_hash,
        _ => sig_hash.unwrap_or(hash),
    };
    // What is signed: the attributes (with the content's hash inside) or the content.
    let mut signed = data.clone();
    if let Some(attrs) = attrs {
        let mut digest = None;
        for a in &attrs.children {
            let id = a.kid(0).map(Node::oid).unwrap_or_default();
            let value = a.kid(1).and_then(|v| v.kid(0));
            if id == cms::MESSAGE_DIGEST {
                digest = value.map(Node::bytes);
            }
            if id == cms::SIGNING_TIME {
                out.signed_at = value.and_then(Node::time).map(|ms| chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
            }
        }
        if digest.as_deref() != Some(hash.digest(&data).as_slice()) {
            out.status = "bad".into();
            out.reason = "changed".into();
            return finish_signer(out, &certs);
        }
        // The attributes are signed as a SET (tag 0x31), exactly as received.
        signed = asn1::retag(attrs.raw(), 0x31);
    }
    // The signer's certificate: named by issuer and serial, or by its key
    // identifier; every certificate is tried when none matches.
    let named: Vec<&Cert> = certs.iter().filter(|c| c.named_by(sid)).collect();
    let candidates: Vec<&Cert> = if named.is_empty() { certs.iter().collect() } else { named };
    for cert in &candidates {
        let Ok(key) = cert.public_key() else { continue };
        if !key.verify(sig_hash, padding, salt, &signed, &signature) {
            continue;
        }
        out.status = "good".into();
        out.signer = Some(cert.info());
        out.cert_pem = cert.pem();
        let at = out.signed_at.as_deref().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp_millis()).unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        let in_time = at >= cert.not_before - 86_400_000 && at <= cert.not_after + 86_400_000;
        out.trusted = in_time && build_chain(cert, &certs, extra_roots, chrono::Utc::now().timestamp_millis()).is_some();
        if !in_time {
            out.reason = "expired".into();
        } else if !out.trusted {
            out.reason = "untrusted".into();
        }
        return out;
    }
    out.status = if candidates.is_empty() { "error" } else { "bad" }.into();
    out.reason = if candidates.is_empty() { "noCert" } else { "changed" }.into();
    finish_signer(out, &certs)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::crypto::x509::to_pem;

    /// A self-made certificate (authority-signed when `issuer` is given) for tests.
    pub fn make_cert(key: &PrivKey, subject_cn: &str, email: &str, issuer: Option<(&PrivKey, &Cert)>, ca: bool) -> Cert {
        let name = |cn: &str| asn1::seq(&[&asn1::set(&[&asn1::seq(&[&asn1::oid("2.5.4.3"), &asn1::utf8(cn)])])]);
        let spki = match key.public() {
            PubKey::Rsa(k) => {
                use rsa::pkcs8::EncodePublicKey;
                k.to_public_key_der().unwrap().as_bytes().to_vec()
            }
            PubKey::P256(k) => {
                use p256::elliptic_curve::sec1::ToSec1Point;
                asn1::seq(&[&asn1::alg(oid::EC_PUBLIC_KEY, Some(&asn1::oid(oid::P256))), &asn1::bits(k.to_sec1_point(false).as_bytes())])
            }
            _ => unimplemented!(),
        };
        let subject = name(subject_cn);
        let issuer_name = issuer.map(|(_, c)| c.subject_raw.clone()).unwrap_or_else(|| subject.clone());
        let san = asn1::seq(&[&asn1::oid(oid::SUBJECT_ALT_NAME), &asn1::octets(&asn1::seq(&[&asn1::implicit_prim(1, email.as_bytes())]))]);
        let bc = asn1::seq(&[&asn1::oid(oid::BASIC_CONSTRAINTS), &asn1::boolean(true), &asn1::octets(&asn1::seq(&[&asn1::boolean(true)]))]);
        let exts: Vec<Vec<u8>> = if ca { vec![bc] } else { vec![san] };
        let refs: Vec<&[u8]> = exts.iter().map(Vec::as_slice).collect();
        let now = chrono::Utc::now().timestamp_millis();
        let (signer, sig_hash) = match issuer {
            Some((k, _)) => (k, Hash::Sha256),
            None => (key, Hash::Sha256),
        };
        let (_, sig_alg) = signer.sign(sig_hash, b"x").unwrap();
        let sig_alg = if sig_alg == asn1::alg(oid::RSA, Some(&asn1::null())) { asn1::alg("1.2.840.113549.1.1.11", Some(&asn1::null())) } else { sig_alg };
        let tbs = asn1::seq(&[
            &asn1::explicit(0, &[&asn1::int(2)]),
            &asn1::int(now as u64 & 0xffffff),
            &sig_alg,
            &issuer_name,
            &asn1::seq(&[&asn1::time(now - 86_400_000), &asn1::time(now + 365 * 86_400_000)]),
            &subject,
            &spki,
            &asn1::explicit(3, &[&asn1::seq(&refs)]),
        ]);
        let (sig, _) = signer.sign(sig_hash, &tbs).unwrap();
        let der = asn1::seq(&[&tbs, &sig_alg, &asn1::bits(&sig)]);
        Cert::from_der(&der).unwrap()
    }

    pub fn rsa_key() -> (PrivKey, String) {
        use rsa::pkcs8::EncodePrivateKey;
        let mut rng = rand::rng();
        let k = rsa::PrivateKey::new(&mut rng, 2048).unwrap();
        let der = k.to_pkcs8_der().unwrap().as_bytes().to_vec();
        (PrivKey::Rsa(Box::new(k)), to_pem(&der, "PRIVATE KEY"))
    }

    pub fn ec_key() -> (PrivKey, String) {
        use p256::elliptic_curve::Generate;
        let k = p256::SecretKey::generate_from_rng(&mut rand::rng());
        let ec = asn1::seq(&[&asn1::int(1), &asn1::octets(&k.to_bytes())]);
        let der = asn1::seq(&[&asn1::int(0), &asn1::alg(oid::EC_PUBLIC_KEY, Some(&asn1::oid(oid::P256))), &asn1::octets(&ec)]);
        (PrivKey::P256(k), to_pem(&der, "PRIVATE KEY"))
    }

    #[test]
    fn sign_verify_encrypt_decrypt() {
        let (ca_key, _) = rsa_key();
        let ca = make_cert(&ca_key, "Test CA", "", None, true);
        for (key, key_pem) in [rsa_key(), ec_key()] {
            let cert = make_cert(&key, "Anna", "anna@example.org", Some((&ca_key, &ca)), false);
            assert!(cert.signed_by(&ca));
            assert_eq!(cert.emails(), vec!["anna@example.org".to_string()]);
            let content = b"Content-Type: text/plain\r\n\r\nHello\r\n";
            let sig = sign(content, &key_pem, &cert.pem(), &[]).unwrap();
            let v = verify(&sig, Some(content), std::slice::from_ref(&ca));
            assert_eq!((v.status.as_str(), v.trusted), ("good", true), "{v:?}");
            let v = verify(&sig, Some(content), &[]);
            assert_eq!((v.status.as_str(), v.reason.as_str()), ("good", "untrusted"));
            let v = verify(&sig, Some(b"changed"), &[]);
            assert_eq!(v.status, "bad");
            // Encryption round trip.
            let enc = encrypt(content, &[cert.pem()]).unwrap();
            let plain = decrypt(&enc, &[(key_pem.clone(), cert.pem())]).unwrap();
            assert_eq!(plain, content);
            // .p12 round trip.
            let p12 = to_p12(&key_pem, &[cert.pem(), ca.pem()], "secret password", "Anna").unwrap();
            assert_eq!(import_p12(&p12, "wrong").err().map(|e| e.code), Some("SMIME_PASSWORD".to_string()));
            let imported = import_p12(&p12, "secret password").unwrap();
            assert_eq!(imported.info["fingerprint"], cert.fingerprint);
            assert_eq!(imported.chain.len(), 1);
            let plain = decrypt(&enc, &[(imported.key_pem, imported.cert_pem)]).unwrap();
            assert_eq!(plain, content);
        }
    }
}

/// Interoperability check against files written by OpenSSL; runs only when
/// MAILS_SMIME_INTEROP names a directory prepared for it.
#[cfg(test)]
mod interop {
    use super::*;

    #[test]
    fn openssl_files() {
        let Ok(dir) = std::env::var("MAILS_SMIME_INTEROP") else { return };
        let read = |n: &str| std::fs::read(format!("{dir}/{n}")).unwrap();
        let msg = read("msg.txt");
        let ca = Cert::parse(&read("ca.pem")).unwrap();
        for t in ["rsa", "ec"] {
            for p12 in [format!("{t}.p12"), format!("{t}-legacy.p12")] {
                let own = import_p12(&read(&p12), "geheim123").unwrap_or_else(|e| panic!("{p12}: {}", e.message));
                let pair = [(own.key_pem.clone(), own.cert_pem.clone())];
                for f in ["cbc", "gcm", "oaep"] {
                    let name = format!("{t}-{f}.der");
                    if std::path::Path::new(&format!("{dir}/{name}")).exists() {
                        assert_eq!(decrypt(&read(&name), &pair).unwrap_or_else(|e| panic!("{name}: {}", e.message)), msg, "{name}");
                    }
                }
                let sig = sign(&msg, &own.key_pem, &own.cert_pem, &own.chain).unwrap();
                std::fs::write(format!("{dir}/{t}-sig.der"), &sig).unwrap();
                assert_eq!(verify(&sig, Some(&msg), std::slice::from_ref(&ca)).trusted, true);
                std::fs::write(format!("{dir}/{t}-enc.der"), encrypt(&msg, &[own.cert_pem.clone()]).unwrap()).unwrap();
                let backup = to_p12(&own.key_pem, &[own.cert_pem.clone(), ca.pem()], "backup-pass", "Anna").unwrap();
                std::fs::write(format!("{dir}/{t}-backup.p12"), backup).unwrap();
            }
        }
    }
}
