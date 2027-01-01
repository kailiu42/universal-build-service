//! Public X.509 certificates for OBS signing keys.

use aws_lc_rs::rand;
use rcgen::{
    CertificateParams, DnType, IsCa, KeyUsagePurpose, PKCS_RSA_SHA256, PublicKeyData, SerialNumber,
    SignatureAlgorithm, SigningKey,
};
use rsa::PrivateKey;
use rsa::pkcs1::EncodeRsaPublicKey as _;
use rsa::pkcs8::Document;
use rsa::sha2::Sha256;
use time::{Duration, OffsetDateTime};

use crate::backend::CryptoError;
use crate::keys::DEFAULT_EXPIRY_DAYS;

const MAX_CERTIFICATE_PEM_BYTES: usize = 16 * 1024;
const MAX_COMMON_NAME_CHARS: usize = 64;

pub(super) fn issue(
    private: &PrivateKey,
    user_id: &str,
    now: OffsetDateTime,
    key_expiry: Option<OffsetDateTime>,
) -> Result<String, CryptoError> {
    let not_after =
        key_expiry.unwrap_or_else(|| now + Duration::days(i64::from(DEFAULT_EXPIRY_DAYS)));
    if not_after <= now {
        return Err(CryptoError::InvalidInput("signing key has expired"));
    }

    let mut serial = [0; 16];
    rand::fill(&mut serial).map_err(|_| CryptoError::Crypto)?;
    // Keep serials positive and nonzero, including for repeated imports of the same key.
    serial[0] |= 0x80;
    let mut params = CertificateParams::new(Vec::new()).map_err(|_| CryptoError::Crypto)?;
    params.not_before = now;
    params.not_after = not_after;
    params.serial_number = Some(SerialNumber::from_slice(&serial));
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages.push(KeyUsagePurpose::DigitalSignature);
    let user_id = user_id.trim();
    // X.520 common names have a 64-character limit; preserve the full OpenPGP UID separately.
    let common_name = user_id
        .char_indices()
        .nth(MAX_COMMON_NAME_CHARS)
        .map_or(user_id, |(end, _)| &user_id[..end]);
    params
        .distinguished_name
        .push(DnType::CommonName, common_name);

    let public_der = private
        .as_public_key()
        .to_pkcs1_der()
        .map_err(|_| CryptoError::Crypto)?;
    let pem = params
        .self_signed(&CertificateKey {
            private,
            public_der,
        })
        .map_err(|_| CryptoError::Crypto)?
        .pem();
    if pem.len() > MAX_CERTIFICATE_PEM_BYTES {
        return Err(CryptoError::InvalidInput(
            "signing certificate is too large",
        ));
    }
    Ok(pem)
}

struct CertificateKey<'a> {
    private: &'a PrivateKey,
    public_der: Document,
}

impl PublicKeyData for CertificateKey<'_> {
    fn der_bytes(&self) -> &[u8] {
        self.public_der.as_bytes()
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &PKCS_RSA_SHA256
    }
}

impl SigningKey for CertificateKey<'_> {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        self.private
            .pkcs1v15_sign::<Sha256>(message)
            .map_err(|_| rcgen::Error::RemoteKeyError)
    }
}
