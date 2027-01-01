//! One-time import of transferable OpenPGP secret keys.

use std::io::{self, Read};

use pgp::armor::{BlockType, Dearmor};
use pgp::composed::{PacketBodyReader, SignedPublicKey, SignedPublicKeyParser};
use pgp::crypto::public_key::PublicKeyAlgorithm;
use pgp::errors::Error as PgpError;
use pgp::packet::{Packet, PacketHeader, PublicKey, PublicSubkey, SubpacketData};
use pgp::ser::Serialize;
use pgp::types::{
    KeyDetails, KeyVersion, PacketLength, Password, PlainSecretParams, PublicParams, S2kUsage,
    SecretParams, Tag, Timestamp,
};
use rsa::traits::PublicKeyParts;
use rsa::{BoxedUint, PrivateKey};
use time::OffsetDateTime;
use ubs_storage_client::sign::openpgp::{direct_certification, user_certification};
use zeroize::Zeroizing;

use crate::backend::{CryptoError, KeyBackend};
use crate::keys::{KeyMaterial, datetime, rsa_bits};

const INVALID_ENCODING: CryptoError = CryptoError::InvalidImport("invalid key encoding");
const CANNOT_UNLOCK: CryptoError = CryptoError::InvalidImport("could not unlock secret key");
const INVALID_RSA: CryptoError = CryptoError::InvalidImport("invalid RSA private key");

/// Imports one RSA v4 secret key, retaining its OpenPGP certificate and issuing an X.509 certificate.
///
/// The passphrase is used only to unlock the imported OpenPGP packet. The resulting
/// key is immediately wrapped by the configured backend, rather than kept in OpenPGP
/// secret key form.
///
/// # Errors
/// Fails on an unusable key, or a failure to issue the certificate or wrap the key.
pub fn import(
    backend: &dyn KeyBackend,
    secret_key: &[u8],
    passphrase: Option<&str>,
) -> Result<KeyMaterial, CryptoError> {
    let mut decoded;
    let first = secret_key.first().ok_or(INVALID_ENCODING)?;
    let input = if first & 0x80 == 0 {
        let mut dearmor = Dearmor::new(secret_key);
        dearmor.read_header().map_err(|_| INVALID_ENCODING)?;
        if !matches!(dearmor.typ, Some(BlockType::PrivateKey | BlockType::File)) {
            return Err(INVALID_ENCODING);
        }
        // Decoded data is smaller than its armor. Reserve once so plaintext
        // never moves to a different allocation while reading.
        decoded = Zeroizing::new(Vec::with_capacity(secret_key.len()));
        dearmor
            .read_to_end(&mut decoded)
            .map_err(|_| INVALID_ENCODING)?;
        decoded.as_slice()
    } else {
        secret_key
    };
    let (cert, private) = parse_key(input)?;
    rsa_bits(&cert.primary_key).map_err(|_| {
        CryptoError::InvalidImport("requires a v4 RSA signing key of at least 2048 bits")
    })?;
    let private = unlock(&cert.primary_key, private, passphrase)?;
    if !cert.details.revocation_signatures.is_empty() {
        return Err(CryptoError::InvalidImport("primary key is revoked"));
    }

    let (user_id, cert_signature) = cert
        .details
        .users
        .iter()
        .filter_map(|user| {
            let name = user.id.as_str()?;
            if name.trim().is_empty() || name.contains('\0') {
                return None;
            }
            let sig = user_certification(&cert.primary_key, user)?;
            Some((name, sig))
        })
        .max_by_key(|(_, sig)| (sig.is_primary(), sig.created()))
        .ok_or(CryptoError::InvalidImport(
            "missing a valid self-certified user ID",
        ))?;
    let newest = direct_certification(&cert)
        .filter(|sig| sig.created() >= cert_signature.created())
        .unwrap_or(cert_signature);
    if newest.config().is_some_and(|config| {
        config
            .hashed_subpackets
            .iter()
            .any(|packet| matches!(&packet.data, SubpacketData::KeyFlags(flags) if !flags.sign()))
    }) {
        return Err(CryptoError::InvalidImport(
            "primary key is not enabled for signing",
        ));
    }
    let expires_at = newest
        .key_expiration_time()
        .and_then(|duration| duration.as_secs())
        .map(|duration| datetime(i64::from(cert.created_at().as_secs()) + i64::from(duration)))
        .transpose()?;
    let now = OffsetDateTime::now_utc();
    if i64::from(cert.created_at().as_secs()) > now.unix_timestamp() {
        return Err(CryptoError::InvalidImport(
            "primary key was created in the future",
        ));
    }
    KeyMaterial::seal(
        backend,
        &private,
        &cert,
        user_id.to_owned(),
        now,
        expires_at,
    )
}

fn parse_key(input: &[u8]) -> Result<(SignedPublicKey, &[u8]), CryptoError> {
    let mut packets = PublicPackets {
        input,
        private: None,
        additional: false,
    };
    let mut keys = SignedPublicKeyParser::from_packets(packets.by_ref().peekable());
    let cert = keys
        .next()
        .ok_or(CryptoError::InvalidImport("no secret key found"))?
        .map_err(|_| INVALID_ENCODING)?;
    let additional = keys.next().is_some();
    if additional || packets.additional {
        return Err(CryptoError::InvalidImport("expected one secret key"));
    }
    Ok((
        cert,
        packets
            .private
            .ok_or(CryptoError::InvalidImport("no secret key found"))?,
    ))
}

/// Projects the certificate without decoding private subkeys or requiring their passphrases.
struct PublicPackets<'a> {
    input: &'a [u8],
    private: Option<&'a [u8]>,
    additional: bool,
}

impl<'a> PublicPackets<'a> {
    fn project_secret(
        &mut self,
        header: PacketHeader,
        mut body: &'a [u8],
    ) -> pgp::errors::Result<Packet> {
        let version = KeyVersion::from(read_octet(&mut body)?);
        let created = Timestamp::from_secs(u32::from_be_bytes(*take_array(&mut body)?));
        let expiration = match version {
            KeyVersion::V2 | KeyVersion::V3 => Some(u16::from_be_bytes(*take_array(&mut body)?)),
            KeyVersion::V4 | KeyVersion::V6 => None,
            _ => {
                return Err(PgpError::Unsupported {
                    message: format!("key version {version:?}"),
                    backtrace: None,
                });
            }
        };
        let algorithm = PublicKeyAlgorithm::from(read_octet(&mut body)?);
        let params = if version == KeyVersion::V6 {
            let len = u32::from_be_bytes(*take_array(&mut body)?) as usize;
            let mut params = take(&mut body, len)?;
            let public = PublicParams::try_from_reader(algorithm, Some(len), &mut params)?;
            if !params.is_empty() {
                return Err(PgpError::InvalidInput { backtrace: None });
            }
            public
        } else {
            PublicParams::try_from_reader(algorithm, None, &mut body)?
        };
        if body.is_empty() {
            return Err(PgpError::InvalidInput { backtrace: None });
        }

        // Secret and public packets have the same public fields. Use a fixed
        // header for just those fields, retaining the original header format.
        let len = 6
            + if expiration.is_some() { 2 } else { 0 }
            + if version == KeyVersion::V6 { 4 } else { 0 }
            + params.write_len();
        let len = PacketLength::Fixed(len.try_into()?);
        if header.tag() == Tag::SecretKey {
            let header = PacketHeader::from_parts(header.version(), Tag::PublicKey, len)?;
            let public = PublicKey::new_with_header(
                header, version, algorithm, created, expiration, params,
            )?;
            self.private = Some(body);
            Ok(Packet::PublicKey(public))
        } else {
            let header = PacketHeader::from_parts(header.version(), Tag::PublicSubkey, len)?;
            PublicSubkey::new_with_header(header, version, algorithm, created, expiration, params)
                .map(Packet::PublicSubkey)
        }
    }

    fn read_packet(&mut self) -> pgp::errors::Result<Option<Packet>> {
        let header = PacketHeader::try_from_reader(&mut self.input)?;
        let tag = header.tag();
        if tag == Tag::SecretKey && self.private.is_some() {
            self.additional = true;
            return Ok(None);
        }
        let packet = match header.packet_length() {
            PacketLength::Partial(_) if !matches!(tag, Tag::SecretKey | Tag::SecretSubkey) => {
                Packet::from_reader(header, PacketBodyReader::new(header, &mut self.input)?)
            }
            length => {
                let len = match length {
                    PacketLength::Fixed(len) => len as usize,
                    PacketLength::Indeterminate => self.input.len(),
                    PacketLength::Partial(_) => {
                        return Err(PgpError::InvalidInput { backtrace: None });
                    }
                };
                let body = take(&mut self.input, len)?;
                match tag {
                    Tag::SecretKey | Tag::SecretSubkey => self.project_secret(header, body),
                    _ => Packet::from_reader(header, body),
                }
            }
        };
        // Classify malformed public subkeys by their underlying errors, as with other packets.
        let packet = packet.map_err(|error| match error {
            PgpError::InvalidPublicSubkey { source } => *source,
            other => other,
        });
        match packet {
            Ok(Packet::PublicKey(_)) if tag == Tag::PublicKey => Ok(None),
            Ok(Packet::Marker(_) | Packet::Padding(_))
            | Err(
                PgpError::Unsupported { .. }
                | PgpError::PacketIncomplete { .. }
                | PgpError::EllipticCurve { .. },
            ) => Ok(None),
            Err(PgpError::InvalidPacketContent { source })
                if matches!(
                    *source,
                    PgpError::Unsupported { .. } | PgpError::EllipticCurve { .. }
                ) =>
            {
                Ok(None)
            }
            other => other.map(Some),
        }
    }
}

impl Iterator for PublicPackets<'_> {
    type Item = pgp::errors::Result<Packet>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.input.is_empty() && !self.additional {
            match self.read_packet() {
                Ok(Some(packet)) => return Some(Ok(packet)),
                Ok(None) => {}
                Err(error) => {
                    self.input = &[];
                    return Some(Err(error));
                }
            }
        }
        None
    }
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> io::Result<&'a [u8]> {
    let (head, tail) = input
        .split_at_checked(len)
        .ok_or(io::ErrorKind::UnexpectedEof)?;
    *input = tail;
    Ok(head)
}

fn take_array<'a, const N: usize>(input: &mut &'a [u8]) -> io::Result<&'a [u8; N]> {
    let (head, tail) = input
        .split_first_chunk()
        .ok_or(io::ErrorKind::UnexpectedEof)?;
    *input = tail;
    Ok(head)
}

fn read_octet(input: &mut &[u8]) -> io::Result<u8> {
    Ok(take_array::<1>(input)?[0])
}

fn unlock(
    public: &PublicKey,
    private: &[u8],
    passphrase: Option<&str>,
) -> Result<PrivateKey, CryptoError> {
    let PublicParams::RSA(public_rsa) = public.public_params() else {
        return Err(INVALID_RSA);
    };
    let usage = S2kUsage::from(*private.first().ok_or(INVALID_ENCODING)?);
    let password = if usage == S2kUsage::Unprotected {
        Password::empty()
    } else {
        Password::from(passphrase.ok_or(CryptoError::InvalidImport("passphrase required"))?)
    };
    let params = SecretParams::from_slice(
        private,
        public.version(),
        public.algorithm(),
        public.public_params(),
    )
    .map_err(|error| match error {
        PgpError::RSAError { .. } => INVALID_RSA,
        _ => INVALID_ENCODING,
    })?;
    let plain;
    let params = match &params {
        SecretParams::Plain(params) => params,
        SecretParams::Encrypted(params) => {
            plain = params
                .unlock(&password, public, Some(Tag::SecretKey))
                .map_err(|_| CANNOT_UNLOCK)?;
            &plain
        }
    };
    let PlainSecretParams::RSA(secret) = params else {
        return Err(INVALID_RSA);
    };
    // rPGP exposes the decoded RSA components as bytes, not the underlying key.
    // RustCrypto validates and derives the PKCS#1 parameters from d, p, and q.
    let components = Zeroizing::new(secret.to_bytes().map_err(|_| INVALID_RSA)?);
    let (d, p, q, _) = &*components;
    let bits = public_rsa.key.n().as_ref().bits_precision();
    let decode = |bytes: &[u8]| BoxedUint::from_be_slice(bytes, bits).map_err(|_| INVALID_RSA);
    PrivateKey::from_components(
        public_rsa.key.n().clone().get(),
        public_rsa.key.e().clone(),
        decode(d)?,
        vec![decode(p)?, decode(q)?],
    )
    .map_err(|_| INVALID_RSA)
}

#[cfg(test)]
mod tests {
    use pgp::composed::{SignedKeyDetails, SignedSecretSubKey};
    use pgp::crypto::{
        aead::AeadAlgorithm, checksum, hash::HashAlgorithm, sym::SymmetricKeyAlgorithm,
    };
    use pgp::packet::{SignatureConfig, SignatureType, Subpacket, UserId};
    use pgp::types::{
        Mpi, PacketHeaderVersion, S2kParams, SignatureBytes, StringToKey, VerifyingKey,
    };
    use rand::{SeedableRng as _, rngs::StdRng};

    use super::*;
    use crate::envelope::EnvelopeBackend;
    use crate::keys::{fingerprint, parse_public_key, rsa_public_packet};

    const USER: &str = "Importer <import@example.test>";
    const PASSWORD: &str = "import passphrase ";

    fn fixture() -> pgp::composed::SignedSecretKey {
        use pgp::composed::SignedSecretKey;
        use pgp::packet::{SecretKey, SecretSubkey};

        let created = Timestamp::from_secs(1_700_000_000);
        let private = PrivateKey::new(&mut StdRng::seed_from_u64(21), 2048)
            .expect("generate fixture RSA key");
        let public = rsa_public_packet(&private, created).expect("build fixture public key");
        let private = SecretParams::Plain(PlainSecretParams::RSA(private.into()));
        let primary = SecretKey::new(public.clone(), private.clone()).expect("build fixture key");
        let user = UserId::from_str(PacketHeaderVersion::New, USER).expect("encode user ID");
        let mut config = SignatureConfig::v4(
            SignatureType::CertPositive,
            public.algorithm(),
            HashAlgorithm::Sha256,
        );
        config.hashed_subpackets.push(
            Subpacket::regular(SubpacketData::SignatureCreationTime(created))
                .expect("encode certification creation time"),
        );
        let sig = config
            .sign_certification(&primary, &public, &Password::empty(), Tag::UserId, &user)
            .expect("certify imported user ID");
        let details = SignedKeyDetails::new(vec![], vec![], vec![user.into_signed(sig)], vec![]);

        let subkey = PublicSubkey::new(
            KeyVersion::V4,
            PublicKeyAlgorithm::RSA,
            Timestamp::from_secs(created.as_secs() + 1),
            None,
            public.public_params().clone(),
        )
        .expect("build subkey");
        let binding = SignatureConfig::v4(
            SignatureType::SubkeyBinding,
            public.algorithm(),
            HashAlgorithm::Sha256,
        )
        .sign_subkey_binding(&primary, &public, &Password::empty(), &subkey)
        .expect("bind subkey");
        let subkey = SecretSubkey::new(subkey, private).expect("build secret subkey");
        let subkey = SignedSecretSubKey::new(subkey, vec![binding]);
        SignedSecretKey::new(primary, details, vec![], vec![subkey])
    }

    fn replace_primary_secret(
        public: &PublicKey,
        plain: &[u8],
        protected: &[u8],
    ) -> Zeroizing<Vec<u8>> {
        let mut suffix = plain;
        let original = PacketHeader::try_from_reader(&mut suffix).expect("read fixture packet");
        let len = original
            .packet_length()
            .maybe_len()
            .expect("fixed packet length");
        let _ = take(&mut suffix, len as usize).expect("skip original secret key");
        let len = public.write_len() + protected.len();
        let header = PacketHeader::new_fixed(Tag::SecretKey, len.try_into().expect("fixture size"));
        let mut result =
            Zeroizing::new(Vec::with_capacity(header.write_len() + len + suffix.len()));
        header
            .to_writer(&mut *result)
            .expect("write secret packet header");
        public
            .to_writer(&mut *result)
            .expect("write public key fields");
        result.extend_from_slice(protected);
        result.extend_from_slice(suffix);
        result
    }

    fn protect_old_cfb(public: &PublicKey, plain: &[u8], legacy: bool) -> Zeroizing<Vec<u8>> {
        let (_, unprotected) = parse_key(plain).expect("find clear secret fields");
        let symmetric = SymmetricKeyAlgorithm::AES128;
        let iv = [7; 16];
        let mut protected = Zeroizing::new(Vec::with_capacity(unprotected.len() + 32));
        let s2k = if legacy {
            protected.push(symmetric.into());
            StringToKey::Simple {
                hash_alg: HashAlgorithm::Md5,
            }
        } else {
            protected.extend_from_slice(&[255, symmetric.into()]);
            let s2k = StringToKey::Salted {
                hash_alg: HashAlgorithm::Sha256,
                salt: [5; 8],
            };
            s2k.to_writer(&mut *protected).expect("write fixture S2K");
            s2k
        };
        protected.extend_from_slice(&iv);
        let start = protected.len();
        let key = s2k
            .derive_key(PASSWORD.as_bytes(), symmetric.key_size())
            .expect("derive fixture encryption key");
        protected.extend_from_slice(&unprotected[1..]);
        symmetric
            .encrypt_with_iv_regular(key.as_ref(), &iv, &mut protected[start..])
            .expect("protect fixture secret MPIs");
        replace_primary_secret(public, plain, &protected)
    }

    #[test]
    fn imports_and_signs_with_each_v4_secret_key_protection() {
        let mut fixture = fixture();
        let plain = Zeroizing::new(fixture.to_bytes().expect("serialize unencrypted key"));
        let public = fixture.primary_key.public_key();
        let legacy = protect_old_cfb(public, &plain, true);
        let malleable = protect_old_cfb(public, &plain, false);
        let password = Password::from(PASSWORD);
        let s2k = StringToKey::IteratedAndSalted {
            hash_alg: HashAlgorithm::Sha256,
            salt: [4; 8],
            count: 0,
        };
        fixture
            .primary_key
            .set_password_with_s2k(
                &password,
                S2kParams::Cfb {
                    sym_alg: SymmetricKeyAlgorithm::AES256,
                    s2k: s2k.clone(),
                    iv: vec![3; 16].into(),
                },
            )
            .expect("encrypt CFB fixture");
        let cfb = fixture.to_bytes().expect("serialize CFB fixture");
        fixture
            .primary_key
            .remove_password(&password)
            .expect("unlock fixture");
        fixture
            .primary_key
            .set_password_with_s2k(
                &password,
                S2kParams::Aead {
                    sym_alg: SymmetricKeyAlgorithm::AES256,
                    aead_mode: AeadAlgorithm::Ocb,
                    s2k,
                    nonce: vec![2; 15].into(),
                },
            )
            .expect("encrypt AEAD fixture");
        let aead = Zeroizing::new(
            fixture
                .to_armored_bytes(Default::default())
                .expect("armor AEAD"),
        );
        let backend = EnvelopeBackend::new(&[1; 32]).expect("initialize KEK");
        let expected_cert = fixture.to_public_key();

        for (input, mode) in [
            (plain.as_slice(), "clear"),
            (legacy.as_slice(), "legacy CFB"),
            (malleable.as_slice(), "malleable CFB"),
            (cfb.as_slice(), "CFB"),
            (aead.as_slice(), "AEAD"),
        ] {
            if mode != "clear" {
                assert!(
                    matches!(
                        import(&backend, input, None),
                        Err(CryptoError::InvalidImport("passphrase required"))
                    ),
                    "{mode}"
                );
                assert!(import(&backend, input, Some("wrong")).is_err(), "{mode}");
            }
            let material = import(&backend, input, Some(PASSWORD)).expect(mode);
            let public = material.new_key();
            assert_eq!(public.user_id, USER, "{mode}");
            assert_eq!(public.fingerprint, fingerprint(&expected_cert), "{mode}");
            let cert = parse_public_key(public.public_key).expect("read imported certificate");
            assert_eq!(cert.public_subkeys, expected_cert.public_subkeys, "{mode}");
            let key = backend
                .unlock(public.fingerprint, public.public_key, &material.secret)
                .expect("unwrap imported key");
            let digest = [7; 32];
            let signature = backend
                .sign_digest(&key, &digest)
                .expect("sign with imported key");
            expected_cert
                .verify(
                    HashAlgorithm::Sha256,
                    &digest,
                    &SignatureBytes::Mpis(vec![Mpi::from_slice(&signature)]),
                )
                .expect("verify under the original certificate");
        }

        let mut bad_factors = vec![0, 0, 1, 1, 0, 1, 1, 0, 2, 3, 0, 1, 1];
        let sum = checksum::calculate_simple(&bad_factors[1..]).to_be_bytes();
        bad_factors.extend_from_slice(&sum);
        let bad = replace_primary_secret(fixture.primary_key.public_key(), &plain, &bad_factors);
        let error = import(&backend, &bad, None).expect_err("reject invalid RSA factors");
        assert!(
            matches!(error, CryptoError::InvalidImport("invalid RSA private key")),
            "{error}"
        );
        let mut multiple = Zeroizing::new(Vec::with_capacity(plain.len() * 2));
        multiple.extend_from_slice(&plain);
        multiple.extend_from_slice(&plain);
        assert!(matches!(
            import(&backend, &multiple, None),
            Err(CryptoError::InvalidImport("expected one secret key"))
        ));
    }
}
