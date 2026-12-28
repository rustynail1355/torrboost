//! TLS для https-трекеров и ссылок на .torrent. Сертификат проверяется всегда, корневые — из набора
//! Mozilla внутри программы: так одинаково на всех системах, включая Android и пустой образ Docker.

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::io::{Read, Write};
use std::sync::{Arc, OnceLock};

pub fn wrap<S: Read + Write>(host: &str, c: S) -> Option<StreamOwned<ClientConnection, S>> {
    static SET: OnceLock<Option<Arc<ClientConfig>>> = OnceLock::new();
    let set = SET.get_or_init(|| {
        let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let crypto = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let b = ClientConfig::builder_with_provider(crypto).with_safe_default_protocol_versions().ok()?;
        Some(Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
    });
    let name = ServerName::try_from(host.to_string()).ok()?;
    Some(StreamOwned::new(ClientConnection::new(set.clone()?, name).ok()?, c))
}
