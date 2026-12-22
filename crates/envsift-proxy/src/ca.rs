//! The certificate authority of one run.
//!
//! Both private keys stay in memory. Only the authority's certificate is written to disk, in the
//! run's private folder, and nothing but the started program is told to trust it. The few
//! certificate fields needed here are encoded by hand (DER, RFC 5280): this module only writes
//! certificates, it never parses one.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};

use aws_lc_rs::error::Unspecified;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _};
use envsift_core::time::{iso_from_unix, now_unix};
use rustls::ServerConfig;
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

const DAY: i64 = 24 * 60 * 60;
/// How long the certificates are valid. The keys are gone long before, when the run ends.
const VALID_DAYS: i64 = 90;
const LEAF_NAME: &str = "EnvSift proxy certificate";

// Object identifiers, already encoded.
const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
const ECDSA_WITH_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const SUBJECT_KEY_ID: &[u8] = &[0x55, 0x1d, 0x0e];
const KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
const SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
const BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const AUTHORITY_KEY_ID: &[u8] = &[0x55, 0x1d, 0x23];
const EXTENDED_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
const SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

// DER tags.
const BOOLEAN: u8 = 0x01;
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OCTET_STRING: u8 = 0x04;
const OBJECT_ID: u8 = 0x06;
const UTF8_STRING: u8 = 0x0c;
const UTC_TIME: u8 = 0x17;
const GENERALIZED_TIME: u8 = 0x18;
const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;

/// Creating a key or a certificate failed.
#[derive(Debug, thiserror::Error)]
pub enum CaError {
    /// The crypto library refused.
    #[error("could not create the certificates of this run")]
    Crypto,
    /// The TLS library did not accept the result.
    #[error("could not set up TLS: {0}")]
    Tls(#[from] rustls::Error),
}

impl From<Unspecified> for CaError {
    fn from(_: Unspecified) -> Self {
        Self::Crypto
    }
}

/// A certificate authority that lives as long as one run.
pub struct Authority {
    name: String,
    key: EcdsaKeyPair,
    certificate: CertificateDer<'static>,
    /// All host certificates share one key: they are only ever used by this process.
    leaf_key: Zeroizing<Vec<u8>>,
    leaf_public: Vec<u8>,
    not_before: i64,
    not_after: i64,
    configs: Mutex<HashMap<String, Arc<ServerConfig>>>,
}

impl Authority {
    /// Creates the keys and the authority's own certificate.
    pub fn new() -> Result<Self, CaError> {
        let key = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING)?;
        let leaf = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING)?;
        let mut id = [0u8; 4];
        aws_lc_rs::rand::fill(&mut id)?;
        let mut authority = Self {
            name: format!("EnvSift proxy {:08x}", u32::from_be_bytes(id)),
            key,
            certificate: CertificateDer::from(Vec::new()),
            leaf_key: Zeroizing::new(leaf.to_pkcs8v1()?.as_ref().to_vec()),
            leaf_public: leaf.public_key().as_ref().to_vec(),
            // Clocks of containers and virtual machines drift.
            not_before: now_unix() - DAY,
            not_after: now_unix() + VALID_DAYS * DAY,
            configs: Mutex::default(),
        };
        authority.certificate = authority.issue(None)?;
        Ok(authority)
    }

    /// The authority's certificate, for the started program to trust.
    pub fn certificate(&self) -> &CertificateDer<'static> {
        &self.certificate
    }

    /// The TLS settings to answer as `host`, created on first use.
    pub fn server_config(&self, host: &str) -> Result<Arc<ServerConfig>, CaError> {
        let mut configs = self.configs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(config) = configs.get(host) {
            return Ok(Arc::clone(config));
        }
        let certificate = self.issue(Some(host))?;
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(self.leaf_key.to_vec()));
        let mut config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let config = Arc::new(config);
        configs.insert(host.to_owned(), Arc::clone(&config));
        Ok(config)
    }

    /// Issues the certificate of `host`, or the authority's own without a host.
    fn issue(&self, host: Option<&str>) -> Result<CertificateDer<'static>, CaError> {
        let own_public = self.key.public_key().as_ref();
        let (subject, public) = match host {
            Some(_) => (LEAF_NAME, self.leaf_public.as_slice()),
            None => (self.name.as_str(), own_public),
        };

        let mut serial = [0u8; 16];
        aws_lc_rs::rand::fill(&mut serial)?;
        // Positive and without a leading zero byte.
        serial[0] = (serial[0] & 0x3f) | 0x40;

        let algorithm = sequence(&[&der(OBJECT_ID, &[ECDSA_WITH_SHA256])]);
        let key_algorithm =
            sequence(&[&der(OBJECT_ID, &[EC_PUBLIC_KEY]), &der(OBJECT_ID, &[P256])]);
        let to_sign = sequence(&[
            &der(0xa0, &[&der(INTEGER, &[&[2]])]),
            &der(INTEGER, &[&serial]),
            &algorithm,
            &name(&self.name),
            &sequence(&[&time(self.not_before), &time(self.not_after)]),
            &name(subject),
            &sequence(&[&key_algorithm, &der(BIT_STRING, &[&[0], public])]),
            &der(0xa3, &[&extensions(host, public, own_public)]),
        ]);
        let signature = self.key.sign(&SystemRandom::new(), &to_sign)?;
        let signature = der(BIT_STRING, &[&[0], signature.as_ref()]);
        Ok(sequence(&[&to_sign, &algorithm, &signature]).into())
    }
}

fn extensions(host: Option<&str>, public: &[u8], issuer_public: &[u8]) -> Vec<u8> {
    let subject_id = der(OCTET_STRING, &[&key_id(public)]);
    let subject_id = extension(SUBJECT_KEY_ID, false, &subject_id);
    let Some(host) = host else {
        // May sign host certificates, but no further authorities.
        let constraints = sequence(&[&der(BOOLEAN, &[&[0xff]]), &der(INTEGER, &[&[0]])]);
        return sequence(&[
            &extension(BASIC_CONSTRAINTS, true, &constraints),
            &extension(KEY_USAGE, true, &der(BIT_STRING, &[&[1, 0x06]])),
            &subject_id,
        ]);
    };
    let alt_name = match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => der(0x87, &[&address.octets()]),
        Ok(IpAddr::V6(address)) => der(0x87, &[&address.octets()]),
        Err(_) => der(0x82, &[host.as_bytes()]),
    };
    let usage = sequence(&[&der(OBJECT_ID, &[SERVER_AUTH])]);
    let issuer = sequence(&[&der(0x80, &[&key_id(issuer_public)])]);
    sequence(&[
        &extension(BASIC_CONSTRAINTS, true, &sequence(&[])),
        &extension(KEY_USAGE, true, &der(BIT_STRING, &[&[7, 0x80]])),
        &extension(EXTENDED_KEY_USAGE, false, &usage),
        &extension(SUBJECT_ALT_NAME, false, &sequence(&[&alt_name])),
        &subject_id,
        &extension(AUTHORITY_KEY_ID, false, &issuer),
    ])
}

fn extension(id: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
    let id = der(OBJECT_ID, &[id]);
    let value = der(OCTET_STRING, &[value]);
    if critical {
        sequence(&[&id, &der(BOOLEAN, &[&[0xff]]), &value])
    } else {
        sequence(&[&id, &value])
    }
}

/// Any 20 bytes that identify the key will do (RFC 5280, 4.2.1.2).
fn key_id(public: &[u8]) -> [u8; 20] {
    let digest = Sha256::digest(public);
    let mut id = [0u8; 20];
    id.copy_from_slice(&digest[..20]);
    id
}

fn name(common_name: &str) -> Vec<u8> {
    let value = der(UTF8_STRING, &[common_name.as_bytes()]);
    let attribute = sequence(&[&der(OBJECT_ID, &[COMMON_NAME]), &value]);
    sequence(&[&der(SET, &[&attribute])])
}

/// RFC 5280 wants the two-digit year form until 2049.
fn time(unix_seconds: i64) -> Vec<u8> {
    let iso = iso_from_unix(unix_seconds);
    let digits: String = iso.chars().filter(char::is_ascii_digit).collect();
    if digits.as_str() < "2050" {
        der(UTC_TIME, &[&digits.as_bytes()[2..], b"Z"])
    } else {
        der(GENERALIZED_TIME, &[digits.as_bytes(), b"Z"])
    }
}

fn sequence(parts: &[&[u8]]) -> Vec<u8> {
    der(SEQUENCE, parts)
}

/// Tag, length and the concatenated parts.
fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let length: usize = parts.iter().map(|part| part.len()).sum();
    let bytes = length.to_be_bytes();
    let first = bytes.iter().position(|byte| *byte != 0);
    let significant = &bytes[first.unwrap_or(bytes.len() - 1)..];
    let mut out = Vec::with_capacity(length + 6);
    out.push(tag);
    if length >= 0x80 {
        out.push(0x80 | u8::try_from(significant.len()).unwrap_or_default());
    }
    out.extend_from_slice(significant);
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

#[cfg(test)]
mod tests {
    use rustls::client::WebPkiServerVerifier;
    use rustls::client::danger::ServerCertVerifier as _;
    use rustls::pki_types::{ServerName, UnixTime};
    use rustls::{CertificateError, Error, RootCertStore};

    use super::*;

    fn verify(authority: &Authority, issued: &str, asked: &str) -> Result<(), Error> {
        let mut roots = RootCertStore::empty();
        roots.add(authority.certificate().clone()).unwrap();
        let provider = Arc::new(default_provider());
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .unwrap();
        let certificate = authority.issue(Some(issued)).unwrap();
        let name = ServerName::try_from(asked).unwrap();
        verifier
            .verify_server_cert(&certificate, &[], &name, &[], UnixTime::now())
            .map(|_| ())
    }

    #[test]
    fn issues_certificates_that_verify() {
        let authority = Authority::new().unwrap();
        verify(&authority, "api.example.test", "api.example.test").unwrap();
        verify(&authority, "192.0.2.7", "192.0.2.7").unwrap();
        verify(&authority, "2001:db8::1", "2001:db8::1").unwrap();
    }

    #[test]
    fn certificates_only_cover_their_host() {
        let authority = Authority::new().unwrap();
        let error = verify(&authority, "api.example.test", "example.test").unwrap_err();
        assert!(matches!(
            error,
            Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }
            )
        ));
    }

    #[test]
    fn runs_do_not_trust_each_other() {
        let (one, other) = (Authority::new().unwrap(), Authority::new().unwrap());
        assert_ne!(one.certificate(), other.certificate());
        assert_ne!(one.name, other.name);
    }

    #[test]
    fn reuses_the_settings_of_a_host() {
        let authority = Authority::new().unwrap();
        let first = authority.server_config("api.example.test").unwrap();
        let second = authority.server_config("api.example.test").unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn encodes_lengths_and_times() {
        assert_eq!(der(0x04, &[]), [0x04, 0x00]);
        assert_eq!(der(0x04, &[b"ab", b"c"]), [0x04, 0x03, b'a', b'b', b'c']);
        assert_eq!(der(0x04, &[&[0; 200]])[..3], [0x04, 0x81, 200]);
        assert_eq!(der(0x04, &[&[0; 300]])[..4], [0x04, 0x82, 0x01, 0x2c]);
        assert_eq!(time(0)[..], *b"\x17\x0d700101000000Z");
        assert_eq!(time(2_524_608_000)[..], *b"\x18\x0f20500101000000Z");
    }
}
