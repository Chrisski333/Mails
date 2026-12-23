//! PKCS#12 files (.p12 / .pfx, RFC 7292): the own S/MIME certificate with
//! its private key, as certification authorities and Windows hand them out.
//!
//! Reading understands what common programs write:
//! * PBES2 (PBKDF2 with HMAC-SHA1/-SHA256/-SHA384/-SHA512, AES-CBC or
//!   3DES-CBC), written by OpenSSL 3, Windows 10+, macOS
//! * the older PKCS#12 schemes (SHA-1 with 3DES or RC2), written by older
//!   Windows and OpenSSL versions
//! * the HMAC integrity check (SHA-1 or SHA-2)
//!
//! Writing produces PBES2 with AES-256-CBC and an HMAC-SHA-256 check, what
//! OpenSSL 3 writes by default and every current program reads.

use super::asn1::{self, Node};
use super::x509::{Cert, Hash, PrivKey, fail, to_pem};
use crate::error::ApiResult;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, InnerIvInit, KeyIvInit};

const DATA: &str = "1.2.840.113549.1.7.1";
const ENCRYPTED_DATA: &str = "1.2.840.113549.1.7.6";
const KEY_BAG: &str = "1.2.840.113549.1.12.10.1.1";
const SHROUDED_KEY_BAG: &str = "1.2.840.113549.1.12.10.1.2";
const CERT_BAG: &str = "1.2.840.113549.1.12.10.1.3";
const X509_CERT: &str = "1.2.840.113549.1.9.22.1";
const FRIENDLY_NAME: &str = "1.2.840.113549.1.9.20";
const LOCAL_KEY_ID: &str = "1.2.840.113549.1.9.21";
const PBES2: &str = "1.2.840.113549.1.5.13";
const PBKDF2: &str = "1.2.840.113549.1.5.12";
const HMAC_SHA256: &str = "1.2.840.113549.2.9";
const AES256_CBC: &str = "2.16.840.1.101.3.4.1.42";

/// A .p12 file as read: the private key (PKCS#8 DER), the certificate of
/// that key and the other certificates (its chain).
pub struct P12 {
    pub key_der: Vec<u8>,
    pub key: PrivKey,
    pub cert: Cert,
    pub chain: Vec<Cert>,
}

/* ------------------------------------------------------------------ */
/* Key derivation                                                      */
/* ------------------------------------------------------------------ */

/// Password as BMPString with two zero bytes at the end (PKCS#12 rules).
fn bmp_password(password: &str) -> Vec<u8> {
    let mut out: Vec<u8> = password.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
    out.extend([0, 0]);
    out
}

/// The PKCS#12 key derivation (RFC 7292, appendix B): id 1 key, 2 IV, 3 MAC key.
fn pkcs12_kdf(hash: Hash, password: &[u8], salt: &[u8], iterations: u32, id: u8, length: usize) -> Vec<u8> {
    let (u, v) = (hash.size(), hash.block());
    let fill = |s: &[u8]| -> Vec<u8> {
        if s.is_empty() {
            return Vec::new();
        }
        let len = v * s.len().div_ceil(v);
        s.iter().cycle().take(len).copied().collect()
    };
    let d = vec![id; v];
    let mut i: Vec<u8> = [fill(salt), fill(password)].concat();
    let mut out = Vec::new();
    while out.len() < length {
        let mut a = hash.digest_parts(&[&d, &i]);
        for _ in 1..iterations.max(1) {
            a = hash.digest(&a);
        }
        out.extend_from_slice(&a);
        // B = A repeated to v bytes; each v-byte block of I: (I_j + B + 1) mod 2^(8v).
        let b: Vec<u8> = a.iter().cycle().take(v).copied().collect();
        for chunk in i.chunks_mut(v) {
            let mut carry = 1u16;
            for k in (0..v).rev() {
                let sum = chunk[k] as u16 + b[k] as u16 + carry;
                chunk[k] = sum as u8;
                carry = sum >> 8;
            }
        }
    }
    let _ = u;
    out.truncate(length);
    out
}

/// PBKDF2 with an HMAC.
fn pbkdf2(hash: Hash, password: &[u8], salt: &[u8], iterations: u32, length: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut block = 1u32;
    while out.len() < length {
        let mut u = hash.hmac(password, &[salt, &block.to_be_bytes()].concat());
        let mut t = u.clone();
        for _ in 1..iterations.max(1) {
            u = hash.hmac(password, &u);
            for (x, y) in t.iter_mut().zip(&u) {
                *x ^= y;
            }
        }
        out.extend(t);
        block += 1;
    }
    out.truncate(length);
    out
}

/* ------------------------------------------------------------------ */
/* Ciphers                                                             */
/* ------------------------------------------------------------------ */

fn cbc_decrypt(cipher: &str, key: &[u8], iv: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    match cipher {
        "aes" => match key.len() {
            16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv).ok()?.decrypt_padded_vec::<Pkcs7>(data).ok(),
            24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(key, iv).ok()?.decrypt_padded_vec::<Pkcs7>(data).ok(),
            32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(key, iv).ok()?.decrypt_padded_vec::<Pkcs7>(data).ok(),
            _ => None,
        },
        "3des" => cbc::Decryptor::<des::TdesEde3>::new_from_slices(key, iv).ok()?.decrypt_padded_vec::<Pkcs7>(data).ok(),
        "2des" => cbc::Decryptor::<des::TdesEde2>::new_from_slices(key, iv).ok()?.decrypt_padded_vec::<Pkcs7>(data).ok(),
        "rc2" => {
            let inner = rc2::Rc2::new_with_eff_key_len(key, key.len() * 8);
            cbc::Decryptor::<rc2::Rc2>::inner_iv_slice_init(inner, iv).ok()?.decrypt_padded_vec::<Pkcs7>(data).ok()
        }
        _ => None,
    }
}

/// AES or 3DES in CBC mode with PKCS#7 padding (also used by CMS).
pub fn decrypt_cbc(cipher_oid: &str, key: &[u8], iv: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    match cipher_oid {
        "2.16.840.1.101.3.4.1.2" | "2.16.840.1.101.3.4.1.22" | AES256_CBC => cbc_decrypt("aes", key, iv, data),
        "1.2.840.113549.3.7" => cbc_decrypt("3des", key, iv, data),
        _ => None,
    }
}

/// AES-256-CBC encryption with PKCS#7 padding.
pub fn encrypt_aes256_cbc(key: &[u8], iv: &[u8], data: &[u8]) -> Vec<u8> {
    cbc::Encryptor::<aes::Aes256>::new_from_slices(key, iv).map(|c| c.encrypt_padded_vec::<Pkcs7>(data)).unwrap_or_default()
}

/// Key length of a CBC cipher OID.
fn cbc_key_len(oid: &str) -> Option<usize> {
    Some(match oid {
        "2.16.840.1.101.3.4.1.2" => 16,
        "2.16.840.1.101.3.4.1.22" => 24,
        AES256_CBC => 32,
        "1.2.840.113549.3.7" => 24,
        _ => return None,
    })
}

/// Decrypt data protected with a password-based scheme (PBES2 or PKCS#12 PBE).
fn pbe_decrypt(alg: &Node, password: &str, data: &[u8]) -> Option<Vec<u8>> {
    let params = alg.kid(1)?;
    match alg.alg().as_str() {
        PBES2 => {
            let kdf = params.kid(0)?;
            let scheme = params.kid(1)?;
            if kdf.alg() != PBKDF2 {
                return None;
            }
            let kp = kdf.kid(1)?;
            let salt = kp.kid(0)?.bytes();
            let iterations = kp.kid(1)?.int() as u32;
            let mut prf = Hash::Sha1;
            for k in kp.children.iter().skip(2) {
                if k.is(asn1::t::SEQUENCE) {
                    prf = match k.alg().as_str() {
                        HMAC_SHA256 => Hash::Sha256,
                        "1.2.840.113549.2.8" => Hash::Sha224,
                        "1.2.840.113549.2.10" => Hash::Sha384,
                        "1.2.840.113549.2.11" => Hash::Sha512,
                        _ => Hash::Sha1,
                    };
                }
            }
            let cipher = scheme.alg();
            let len = cbc_key_len(&cipher)?;
            let iv = scheme.kid(1)?.bytes();
            let key = pbkdf2(prf, password.as_bytes(), &salt, iterations, len);
            decrypt_cbc(&cipher, &key, &iv, data)
        }
        id => {
            // pbeWithSHAAnd...: SHA-1 with the PKCS#12 key derivation.
            let (cipher, len) = match id {
                "1.2.840.113549.1.12.1.3" => ("3des", 24),
                "1.2.840.113549.1.12.1.4" => ("2des", 16),
                "1.2.840.113549.1.12.1.5" => ("rc2", 16),
                "1.2.840.113549.1.12.1.6" => ("rc2", 5),
                _ => return None,
            };
            let salt = params.kid(0)?.bytes();
            let iterations = params.kid(1)?.int() as u32;
            let pw = bmp_password(password);
            let key = pkcs12_kdf(Hash::Sha1, &pw, &salt, iterations, 1, len);
            let iv = pkcs12_kdf(Hash::Sha1, &pw, &salt, iterations, 2, 8);
            cbc_decrypt(cipher, &key, &iv, data)
        }
    }
}

/* ------------------------------------------------------------------ */
/* Reading                                                             */
/* ------------------------------------------------------------------ */

/// Content of a ContentInfo of type data: the OCTET STRING (possibly split).
fn data_content(ci: &Node) -> Option<Vec<u8>> {
    if ci.kid(0)?.oid() != DATA {
        return None;
    }
    Some(ci.kid(1)?.kid(0)?.bytes())
}

/// Check the HMAC of a PFX; true when it matches (or when there is none).
fn mac_ok(pfx: &Node, auth: &[u8], password: &str) -> bool {
    let Some(mac) = pfx.kid(2) else { return true };
    let (Some(digest_info), Some(salt)) = (mac.kid(0), mac.kid(1)) else { return false };
    let iterations = mac.kid(2).map(|n| n.int() as u32).unwrap_or(1);
    let Some(hash) = digest_info.kid(0).and_then(|a| Hash::from_oid(&a.alg())) else { return false };
    let expected = digest_info.kid(1).map(Node::bytes).unwrap_or_default();
    let salt = salt.bytes();
    // An empty password is written as two zero bytes by most programs and
    // as nothing by some.
    let mut candidates = vec![bmp_password(password)];
    if password.is_empty() {
        candidates.push(Vec::new());
    }
    candidates.iter().any(|pw| {
        let key = pkcs12_kdf(hash, pw, &salt, iterations, 3, hash.size());
        hash.hmac(&key, auth) == expected
    })
}

/// Read a .p12/.pfx file. Errors: SMIME_PASSWORD (wrong password),
/// SMIME_P12 (unreadable), SMIME_P12_KEY (no key or no certificate for it).
pub fn read(buf: &[u8], password: &str) -> ApiResult<P12> {
    let unreadable = |what: &str| fail(&format!("The certificate file cannot be read: {what}"), "SMIME_P12");
    let pfx = asn1::decode(buf).map_err(|_| unreadable("no PKCS#12 data"))?;
    let auth_safe = pfx.kid(1).and_then(data_content).ok_or_else(|| unreadable("no content"))?;
    if !mac_ok(&pfx, &auth_safe, password) {
        return Err(fail("Wrong password for the certificate file.", "SMIME_PASSWORD"));
    }
    let contents = asn1::decode(&auth_safe).map_err(|_| unreadable("damaged content"))?;
    let mut keys: Vec<Vec<u8>> = Vec::new();
    let mut certs: Vec<Cert> = Vec::new();
    let mut wrong_password = false;
    for ci in &contents.children {
        let bags = match ci.kid(0).map(Node::oid).as_deref() {
            Some(DATA) => data_content(ci),
            Some(ENCRYPTED_DATA) => {
                // EncryptedData: version, EncryptedContentInfo(type, alg, [0] content).
                let eci = ci.kid(1).and_then(|n| n.kid(0)).and_then(|n| n.kid(1));
                let decrypted = eci.and_then(|e| {
                    let alg = e.kid(1)?;
                    let data = e.kid(2)?.bytes();
                    pbe_decrypt(alg, password, &data)
                });
                if decrypted.is_none() {
                    wrong_password = true;
                }
                decrypted
            }
            _ => None,
        };
        let Some(bags) = bags else { continue };
        let Ok(list) = asn1::decode(&bags) else { continue };
        for bag in &list.children {
            let Some(value) = bag.kid(1).and_then(|n| n.kid(0)) else { continue };
            match bag.kid(0).map(Node::oid).as_deref() {
                Some(KEY_BAG) => keys.push(value.raw().to_vec()),
                Some(SHROUDED_KEY_BAG) => {
                    let plain = value.kid(0).zip(value.kid(1)).and_then(|(alg, data)| pbe_decrypt(alg, password, &data.bytes()));
                    match plain {
                        Some(k) => keys.push(k),
                        None => wrong_password = true,
                    }
                }
                Some(CERT_BAG) => {
                    if value.kid(0).map(Node::oid).as_deref() == Some(X509_CERT)
                        && let Some(der) = value.kid(1).and_then(|n| n.kid(0)).map(Node::bytes)
                        && let Ok(c) = Cert::from_der(&der)
                    {
                        certs.push(c);
                    }
                }
                _ => {}
            }
        }
    }
    if keys.is_empty() {
        if wrong_password {
            return Err(fail("Wrong password for the certificate file.", "SMIME_PASSWORD"));
        }
        return Err(fail("The file contains no key.", "SMIME_P12_KEY"));
    }
    // The own certificate is the one with the key's public key.
    for key_der in keys {
        let Ok(key) = PrivKey::from_pkcs8(&key_der) else { continue };
        let id = key.public().id_bytes();
        if let Some(pos) = certs.iter().position(|c| c.public_key().is_ok_and(|k| k.id_bytes() == id)) {
            let cert = certs.remove(pos);
            return Ok(P12 { key_der, key, cert, chain: certs });
        }
    }
    Err(fail("The file contains no certificate for its key.", "SMIME_P12_KEY"))
}

/// PEM text ("PRIVATE KEY") of a PKCS#8 DER key.
pub fn key_pem(der: &[u8]) -> String {
    to_pem(der, "PRIVATE KEY")
}

/* ------------------------------------------------------------------ */
/* Writing                                                             */
/* ------------------------------------------------------------------ */

fn random(n: usize) -> Vec<u8> {
    use rand::RngExt;
    let mut rng = rand::rng();
    (0..n).map(|_| rng.random::<u8>()).collect()
}

const ITERATIONS: u32 = 600_000;

/// PBES2 (PBKDF2-HMAC-SHA256, AES-256-CBC): (AlgorithmIdentifier, ciphertext).
fn pbes2_encrypt(password: &str, data: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let salt = random(16);
    let iv = random(16);
    let key = pbkdf2(Hash::Sha256, password.as_bytes(), &salt, ITERATIONS, 32);
    let kdf = asn1::alg(PBKDF2, Some(&asn1::seq(&[&asn1::octets(&salt), &asn1::int(ITERATIONS as u64), &asn1::alg(HMAC_SHA256, Some(&asn1::null()))])));
    let scheme = asn1::alg(AES256_CBC, Some(&asn1::octets(&iv)));
    let alg = asn1::alg(PBES2, Some(&asn1::seq(&[&kdf, &scheme])));
    (alg, encrypt_aes256_cbc(&key, &iv, data))
}

/// A .p12 file with the own key and certificates (backup), AES-256 protected.
/// `certs`: own certificate first, then its chain.
pub fn write(key_der: &[u8], certs: &[Cert], password: &str, name: &str) -> ApiResult<Vec<u8>> {
    let own = certs.first().ok_or_else(|| fail("No certificate.", "SMIME_NO_CERT"))?;
    // localKeyId ties the key to its certificate: SHA-1 of the certificate.
    let key_id = Hash::Sha1.digest(&own.der);
    let attrs = |with_name: bool| {
        let mut list = vec![asn1::seq(&[&asn1::oid(LOCAL_KEY_ID), &asn1::set(&[&asn1::octets(&key_id)])])];
        if with_name && !name.is_empty() {
            let bmp: Vec<u8> = name.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
            list.push(asn1::seq(&[&asn1::oid(FRIENDLY_NAME), &asn1::set(&[&asn1::tlv(0x1e, &bmp)])]));
        }
        let refs: Vec<&[u8]> = list.iter().map(Vec::as_slice).collect();
        asn1::set(&refs)
    };
    // Certificates in an encrypted SafeContents.
    let cert_bags: Vec<Vec<u8>> = certs
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let value = asn1::seq(&[&asn1::oid(X509_CERT), &asn1::explicit(0, &[&asn1::octets(&c.der)])]);
            let mut parts = vec![asn1::oid(CERT_BAG), asn1::explicit(0, &[&value])];
            if i == 0 {
                parts.push(attrs(true));
            }
            let refs: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
            asn1::seq(&refs)
        })
        .collect();
    let refs: Vec<&[u8]> = cert_bags.iter().map(Vec::as_slice).collect();
    let cert_safe = asn1::seq(&refs);
    let (alg, encrypted) = pbes2_encrypt(password, &cert_safe);
    let eci = asn1::seq(&[&asn1::oid(DATA), &alg, &asn1::implicit_prim(0, &encrypted)]);
    let enc_data = asn1::seq(&[&asn1::oid(ENCRYPTED_DATA), &asn1::explicit(0, &[&asn1::seq(&[&asn1::int(0), &eci])])]);
    // The key in a shrouded key bag inside a plain SafeContents.
    let (kalg, kenc) = pbes2_encrypt(password, key_der);
    let shrouded = asn1::seq(&[&kalg, &asn1::octets(&kenc)]);
    let key_bag = asn1::seq(&[&asn1::oid(SHROUDED_KEY_BAG), &asn1::explicit(0, &[&shrouded]), &attrs(true)]);
    let key_safe = asn1::seq(&[&key_bag]);
    let key_data = asn1::seq(&[&asn1::oid(DATA), &asn1::explicit(0, &[&asn1::octets(&key_safe)])]);
    let auth_safe = asn1::seq(&[&enc_data, &key_data]);
    // Integrity: HMAC-SHA-256 with the PKCS#12 key derivation.
    let salt = random(16);
    let iterations = 2048u32;
    let mac_key = pkcs12_kdf(Hash::Sha256, &bmp_password(password), &salt, iterations, 3, 32);
    let mac = Hash::Sha256.hmac(&mac_key, &auth_safe);
    let mac_data = asn1::seq(&[
        &asn1::seq(&[&asn1::alg(Hash::Sha256.oid(), Some(&asn1::null())), &asn1::octets(&mac)]),
        &asn1::octets(&salt),
        &asn1::int(iterations as u64),
    ]);
    let content = asn1::seq(&[&asn1::oid(DATA), &asn1::explicit(0, &[&asn1::octets(&auth_safe)])]);
    Ok(asn1::seq(&[&asn1::int(3), &content, &mac_data]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kdf_vectors() {
        // RFC 6070 PBKDF2-HMAC-SHA1, 2 iterations.
        assert_eq!(super::super::x509::hex(&pbkdf2(Hash::Sha1, b"password", b"salt", 2, 20)), "ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957");
        // PKCS#12 KDF (known vector: password "smeg", salt 0a58cf64530d823f, 1 iteration, id 1, 24 bytes).
        let salt = [0x0a, 0x58, 0xcf, 0x64, 0x53, 0x0d, 0x82, 0x3f];
        let key = pkcs12_kdf(Hash::Sha1, &bmp_password("smeg"), &salt, 1, 1, 24);
        assert_eq!(super::super::x509::hex(&key), "8aaae6297b6cb04642ab5b077851284eb7128f1a2a7fbca3");
    }
}
