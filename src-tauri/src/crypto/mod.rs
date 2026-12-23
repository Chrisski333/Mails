//! Encryption and signatures: OpenPGP (pgp.rs) and S/MIME (smime.rs), the
//! MIME structure of protected messages (mime.rs), certificate checks
//! (certcheck.rs) and the glue towards the mail service (mail.rs).

pub mod asn1;
pub mod pgp;
pub mod x509;
pub mod pkcs12;
pub mod smime;
