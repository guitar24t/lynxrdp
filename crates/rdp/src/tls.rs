//! The TLS upgrade, and the decision whether to trust the server.

use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Context as _, Result};
use ironrdp_tls::{CertificateValidation, CertificateValidationCallback};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::ServerName;

use crate::certs::{self, CertificatePins, PinCheck};
use crate::prompt::Questions;
use crate::Cancelled;

pub(crate) type TlsStream<S> = tokio_rustls::client::TlsStream<S>;

/// Why the certificate was not accepted, when that was our decision rather
/// than TLS's: rustls reports only "invalid certificate", which says nothing.
enum Refusal {
    Cancelled,
    Reason(String),
}

/// Upgrade `stream` to TLS with `host`, trusting the server's certificate if
/// a certificate authority vouches for it, if it is the one pinned for
/// `endpoint`, or if the user says so -- in which case it is pinned.
pub(crate) async fn upgrade<S>(
    stream: S,
    host: &str,
    endpoint: &str,
    pins: &CertificatePins,
    questions: Arc<dyn Questions>,
) -> Result<(TlsStream<S>, x509_cert::Certificate)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let refusal: Arc<Mutex<Option<Refusal>>> = Arc::new(Mutex::new(None));
    let callback: CertificateValidationCallback = {
        let pins = pins.clone();
        let refusal = Arc::clone(&refusal);
        let questions = Arc::clone(&questions);
        Arc::new(move |der: &[u8], endpoint: &str, problem: &str| {
            // The user may be asked, which takes as long as they take. The
            // session's thread is its own, so waiting here holds up nothing
            // else.
            let verdict = decide(&pins, endpoint, der, problem, &*questions);
            match verdict {
                Ok(()) => true,
                Err(why) => {
                    *refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
                    false
                }
            }
        })
    };
    // Where the platform has no certificate store to read -- iOS, where
    // rustls-native-certs finds none -- no authority can vouch for anything.
    // The handshake then completes unverified and the certificate is checked
    // against the pins, or asked about, straight after it: before anything,
    // credentials least of all, is sent.
    let (mut config, check_after) = match ironrdp_tls::rustls_client_config(
        CertificateValidation::Strict,
        endpoint,
        Some(callback),
    ) {
        Ok(config) => (config, false),
        Err(error) => {
            log::info!("no certificate authorities to consult ({error}); trusting on first use");
            let config = ironrdp_tls::rustls_client_config(
                CertificateValidation::DangerouslyAcceptInvalidCertificate,
                endpoint,
                None,
            )
            .context("TLS configuration")?;
            (config, true)
        }
    };
    // IronRDP's configuration writes the session's TLS secrets to the file
    // SSLKEYLOGFILE names, if it is set: never for us.
    config.key_log = Arc::new(rustls::NoKeyLog);
    let name = ServerName::try_from(host.to_owned())
        .map_err(|e| anyhow!("{host} is not a usable host name: {e}"))?;
    let connected = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await;
    let mut tls = match connected {
        Ok(tls) => tls,
        Err(error) => {
            return Err(
                match refusal.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    Some(Refusal::Cancelled) => anyhow!(Cancelled),
                    Some(Refusal::Reason(reason)) => anyhow!(reason),
                    None => anyhow!(error).context("TLS handshake"),
                },
            )
        }
    };
    tls.flush().await?;
    let der = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or_else(|| anyhow!("the server sent no certificate"))?
        .to_vec();
    if check_after {
        let problem = "nothing on this device can vouch for a certificate";
        match decide(pins, endpoint, &der, problem, &*questions) {
            Ok(()) => {}
            Err(Refusal::Cancelled) => return Err(anyhow!(Cancelled)),
            Err(Refusal::Reason(reason)) => return Err(anyhow!(reason)),
        }
    }
    let certificate = {
        use x509_cert::der::Decode as _;
        x509_cert::Certificate::from_der(&der)
            .map_err(|e| anyhow!("the server's certificate is unreadable: {e}"))?
    };
    Ok((tls, certificate))
}

/// Trust a certificate TLS could not: if pinned, or if the user says so.
fn decide(
    pins: &CertificatePins,
    endpoint: &str,
    der: &[u8],
    problem: &str,
    questions: &dyn Questions,
) -> Result<(), Refusal> {
    let fingerprint = certs::fingerprint(der);
    let check = pins.check(endpoint, &fingerprint).map_err(|e| {
        Refusal::Reason(format!(
            "could not read the trusted certificates in {}: {e}",
            pins.path().display()
        ))
    })?;
    match check {
        PinCheck::Pinned => Ok(()),
        PinCheck::Changed { pinned } => Err(Refusal::Reason(format!(
            "{endpoint} presented a different certificate from the one trusted before \
             ({fingerprint}, not {pinned}). This happens when Windows renews or replaces its \
             Remote Desktop certificate -- and when someone is intercepting the connection. If you \
             know why it changed, forget this computer's certificate in its settings and connect \
             again to check the new one."
        ))),
        PinCheck::Unknown => {
            let details = certs::details(endpoint, der, problem)
                .map_err(|e| Refusal::Reason(e.to_string()))?;
            if !questions.confirm_certificate(&details) {
                return Err(Refusal::Cancelled);
            }
            pins.pin(endpoint, &fingerprint).map_err(|e| {
                Refusal::Reason(format!(
                    "could not remember the certificate in {}: {e}",
                    pins.path().display()
                ))
            })
        }
    }
}
