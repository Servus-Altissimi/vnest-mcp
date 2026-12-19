use std::{fmt, net::Ipv4Addr, sync::Arc};

use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};

const SCHEME: &str = "vnest://";
const HEX: usize = 64;
pub const UNPAIRED: &str = "the key is not the paired one";

#[derive(Clone, PartialEq, Eq)]
pub struct Pairing {
    pub host: Ipv4Addr,
    pub port: u16,
    token: String,
    pin: [u8; 32],
}

impl fmt::Debug for Pairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pairing({}:{})", self.host, self.port)
    }
}

impl Pairing {
    pub fn parse(code: &str) -> Result<Self, String> {
        let wrong = |what: &str| format!("not a Virtual Nest pairing code: {what}");
        let rest =
            code.trim().strip_prefix(SCHEME).ok_or_else(|| wrong("it starts with vnest://"))?;
        let (place, secret) = rest.split_once('#').ok_or_else(|| wrong("no # before the token"))?;
        let (host, port) = place.rsplit_once(':').ok_or_else(|| wrong("no port"))?;
        let host = host.parse().map_err(|_| wrong("the address is not IPv4"))?;
        let port = port.parse().map_err(|_| wrong("the port is not a number"))?;
        let (token, pin) =
            secret.split_once('.').ok_or_else(|| wrong("no . between the token and the pin"))?;
        if token.len() != HEX || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(wrong("the token is not 64 hex digits"));
        }
        let pin = unhex(pin).ok_or_else(|| wrong("the pin is not 64 hex digits"))?;
        Ok(Self { host, port, token: token.to_owned(), pin })
    }

    pub fn place(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    pub fn bearer(&self) -> String {
        format!("Bearer {}", self.token)
    }

    pub fn tls(&self) -> Result<rustls::ClientConfig, String> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let pinned = Pinned { pin: self.pin, provider: provider.clone() };
        Ok(rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(pinned))
            .with_no_client_auth())
    }
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    if text.len() != HEX {
        return None;
    }
    let mut bytes = [0; 32];
    for (at, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(at * 2..at * 2 + 2)?, 16).ok()?;
    }
    Some(bytes)
}

pub fn pin(certificate: &CertificateDer<'_>) -> Option<[u8; 32]> {
    let parsed = webpki::EndEntityCert::try_from(certificate).ok()?;
    let digest = aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA256,
        parsed.subject_public_key_info().as_ref(),
    );
    digest.as_ref().try_into().ok()
}

#[derive(Debug)]
struct Pinned {
    pin: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match pin(end_entity) {
            Some(pin) if pin == self.pin => Ok(ServerCertVerified::assertion()),
            Some(_) => Err(rustls::Error::General(UNPAIRED.into())),
            None => Err(rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const PIN: &str = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

    #[test]
    fn reads_code() {
        let pairing =
            Pairing::parse(&format!(" vnest://192.168.1.5:5558#{TOKEN}.{PIN}\n")).unwrap();
        assert_eq!(pairing.place(), "192.168.1.5:5558");
        assert_eq!(pairing.bearer(), format!("Bearer {TOKEN}"));
        assert_eq!(pairing.pin[0], 0xff);
        assert_eq!(pairing.pin[31], 0x00);
    }

    #[test]
    fn rejects_bad_codes() {
        for code in [
            format!("http://192.168.1.5:5558#{TOKEN}.{PIN}"),
            format!("vnest://phone.local:5558#{TOKEN}.{PIN}"),
            format!("vnest://192.168.1.5#{TOKEN}.{PIN}"),
            format!("vnest://192.168.1.5:5558#{TOKEN}{PIN}"),
            format!("vnest://192.168.1.5:5558#{}.{PIN}", &TOKEN[1..]),
            format!("vnest://192.168.1.5:5558#{TOKEN}.{}", &PIN[2..]),
            format!("vnest://192.168.1.5:5558#{TOKEN}.{}zz", &PIN[2..]),
        ] {
            assert!(Pairing::parse(&code).is_err(), "{code}");
        }
    }

    #[test]
    fn hides_token() {
        let pairing = Pairing::parse(&format!("vnest://10.0.0.2:5558#{TOKEN}.{PIN}")).unwrap();
        assert!(!format!("{pairing:?}").contains(TOKEN));
    }
}
