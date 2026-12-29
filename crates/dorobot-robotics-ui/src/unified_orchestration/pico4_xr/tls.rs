//! Self-signed ECDSA P-256 TLS certificate generation (`rcgen`, ring-only) and cache.

use chrono::{Datelike, Duration as ChronoDuration, Utc};
use rcgen::{
    date_time_ymd, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, SanType, PKCS_ECDSA_P256_SHA256,
};
use rustls::ServerConfig;
use rustls_pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

const CERT_VALIDITY_DAYS: i64 = 365;
const CERT_RENEW_BEFORE_SECS: i64 = 7 * 86_400;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SanMeta {
    san_host: String,
    not_after_unix: i64,
}

#[derive(Clone, Debug)]
pub struct TlsCertBundle {
    pub cert_path: PathBuf,
    #[cfg(test)]
    pub key_path: PathBuf,
    pub cert_pem: Vec<u8>,
    pub key_pem: Vec<u8>,
    #[cfg(test)]
    pub san_host: String,
    #[cfg(test)]
    pub not_after_unix: i64,
}

/// Build a `rustls::ServerConfig` strictly using the `ring` crypto provider (zero `aws-lc-sys`).
pub fn build_server_config(cert_pem: &[u8], key_pem: &[u8]) -> Result<Arc<ServerConfig>, String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to parse TLS certificate PEM: {e}"))?;
    if certs.is_empty() {
        return Err("TLS certificate PEM contained no certificates".into());
    }
    let key = PrivateKeyDer::from_pem_slice(key_pem)
        .map_err(|e| format!("failed to parse TLS private key PEM: {e}"))?;

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("failed to configure TLS protocol versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("failed to load TLS cert/key into rustls: {e}"))?;
    Ok(Arc::new(cfg))
}

fn normalize_san_host(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        inner
    } else {
        trimmed
    }
}

fn push_san(sans: &mut Vec<SanType>, raw: &str) -> Result<(), String> {
    let trimmed = normalize_san_host(raw);
    if trimmed.is_empty() {
        return Err("TLS SAN host must not be empty".into());
    }
    let candidate = if let Ok(ip) = trimmed.parse::<IpAddr>() {
        SanType::IpAddress(ip)
    } else {
        if trimmed
            .bytes()
            .any(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b':' | b'[' | b']'))
        {
            return Err(format!("invalid TLS DNS SAN host: {trimmed:?}"));
        }
        let dns = trimmed
            .to_string()
            .try_into()
            .map_err(|_| format!("invalid TLS DNS SAN host: {trimmed:?}"))?;
        SanType::DnsName(dns)
    };
    if !sans.contains(&candidate) {
        sans.push(candidate);
    }
    Ok(())
}

fn write_key_file_restricted(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    file.flush()
        .map_err(|e| format!("failed to flush {}: {e}", path.display()))?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, perms)
            .map_err(|e| format!("failed to chmod 0600 {}: {e}", path.display()))?;
    }
    Ok(())
}

fn atomic_replace(src: &Path, dst: &Path) -> Result<(), String> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            #[cfg(windows)]
            {
                if dst.exists() {
                    fs::remove_file(dst).map_err(|e| {
                        format!(
                            "failed to remove existing {} before replace: {e}",
                            dst.display()
                        )
                    })?;
                    return fs::rename(src, dst).map_err(|e| {
                        format!(
                            "failed to rename {} -> {}: {e}",
                            src.display(),
                            dst.display()
                        )
                    });
                }
            }
            Err(format!(
                "failed to rename {} -> {}: {first_err}",
                src.display(),
                dst.display()
            ))
        }
    }
}

/// Ensure a valid 365-day ECDSA P-256 SAN cert exists for `[san_host, 127.0.0.1, localhost]`.
/// Reuses cached PEM files when `san_host` matches and more than 7 days of validity remain.
pub fn ensure_tls_cert(cert_dir: &Path, san_host: &str) -> Result<TlsCertBundle, String> {
    let expected_san = normalize_san_host(san_host);
    if expected_san.is_empty() {
        return Err("TLS SAN host must not be empty".into());
    }
    fs::create_dir_all(cert_dir)
        .map_err(|e| format!("failed to create TLS cache dir {}: {e}", cert_dir.display()))?;

    let cert_path = cert_dir.join("cert.pem");
    let key_path = cert_dir.join("key.pem");
    let meta_path = cert_dir.join("san_meta.json");
    let now = Utc::now();
    let now_unix = now.timestamp();

    if cert_path.is_file() && key_path.is_file() && meta_path.is_file() {
        if let (Ok(meta_raw), Ok(cert_pem), Ok(key_pem)) = (
            fs::read_to_string(&meta_path),
            fs::read(&cert_path),
            fs::read(&key_path),
        ) {
            if let Ok(meta) = serde_json::from_str::<SanMeta>(&meta_raw) {
                if meta.san_host == expected_san
                    && meta.not_after_unix > now_unix + CERT_RENEW_BEFORE_SECS
                    && build_server_config(&cert_pem, &key_pem).is_ok()
                {
                    return Ok(TlsCertBundle {
                        cert_path,
                        #[cfg(test)]
                        key_path,
                        cert_pem,
                        key_pem,
                        #[cfg(test)]
                        san_host: meta.san_host,
                        #[cfg(test)]
                        not_after_unix: meta.not_after_unix,
                    });
                }
            }
        }
    }

    let mut sans = Vec::new();
    push_san(&mut sans, expected_san)?;
    push_san(&mut sans, "127.0.0.1")?;
    push_san(&mut sans, "localhost")?;

    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, expected_san);
    params.distinguished_name = dn;
    params.subject_alt_names = sans;
    params.is_ca = IsCa::ExplicitNoCa;
    // ECDSA P-256 leaf certs MUST NOT advertise RSA-only KeyEncipherment.
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

    let before = now - ChronoDuration::days(1);
    let after = now + ChronoDuration::days(CERT_VALIDITY_DAYS);
    params.not_before = date_time_ymd(before.year(), before.month() as u8, before.day() as u8);
    params.not_after = date_time_ymd(after.year(), after.month() as u8, after.day() as u8);

    let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("ECDSA P-256 key generation failed: {e}"))?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| format!("self-signed certificate generation failed: {e}"))?;

    let cert_pem = cert.pem().into_bytes();
    let key_pem = key_pair.serialize_pem().into_bytes();
    build_server_config(&cert_pem, &key_pem)?;

    let not_after_unix = after.timestamp();
    let meta = SanMeta {
        san_host: expected_san.to_string(),
        not_after_unix,
    };
    let meta_bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|e| format!("failed to encode TLS metadata: {e}"))?;

    let cert_tmp = cert_dir.join("cert.pem.tmp");
    let key_tmp = cert_dir.join("key.pem.tmp");
    let meta_tmp = cert_dir.join("san_meta.json.tmp");
    fs::write(&cert_tmp, &cert_pem)
        .map_err(|e| format!("failed to write {}: {e}", cert_tmp.display()))?;
    write_key_file_restricted(&key_tmp, &key_pem)?;
    fs::write(&meta_tmp, &meta_bytes)
        .map_err(|e| format!("failed to write {}: {e}", meta_tmp.display()))?;

    atomic_replace(&cert_tmp, &cert_path)?;
    atomic_replace(&key_tmp, &key_path)?;
    atomic_replace(&meta_tmp, &meta_path)?;

    Ok(TlsCertBundle {
        cert_path,
        #[cfg(test)]
        key_path,
        cert_pem,
        key_pem,
        #[cfg(test)]
        san_host: expected_san.to_string(),
        #[cfg(test)]
        not_after_unix,
    })
}
