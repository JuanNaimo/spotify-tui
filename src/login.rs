//! Métodos de login soportados por Spotify para librespot.
//!
//! Spotify desactivó el login con usuario/contraseña (AUTHENTICATION_USER_PASS),
//! así que hay dos alternativas:
//! - **Spotify Connect (zeroconf)**: el dispositivo se anuncia por mDNS en la red
//!   local; al elegirlo desde la app de Spotify del celular, la app le pasa las
//!   credenciales. Ideal para la consola (sin teclado ni navegador).
//! - **OAuth (PKCE)**: se abre el navegador, el usuario autoriza y Spotify
//!   redirige a `http://127.0.0.1:5588/login` con el código. Ideal para la PC.
//!
//! En ambos casos `PlayerManager::login` conecta con `store_credentials=true`,
//! así librespot guarda un token reutilizable y los próximos arranques no piden login.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use futures_util::StreamExt;
use librespot::core::authentication::Credentials;
use librespot::core::config::SessionConfig;
use librespot::discovery::{DeviceType, Discovery};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Client ID que usa librespot (el de Spotify "keymaster").
/// Tiene registrado `http://127.0.0.1:<puerto>/login` como redirect URI.
const CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
const OAUTH_PORT: u16 = 5588;
const OAUTH_TIMEOUT: Duration = Duration::from_secs(300);

/// Scopes que pide librespot (todos los del cliente keymaster).
const OAUTH_SCOPES: &[&str] = &[
    "app-remote-control",
    "playlist-modify",
    "playlist-modify-private",
    "playlist-modify-public",
    "playlist-read",
    "playlist-read-collaborative",
    "playlist-read-private",
    "streaming",
    "ugc-image-upload",
    "user-follow-modify",
    "user-follow-read",
    "user-library-modify",
    "user-library-read",
    "user-modify",
    "user-modify-playback-state",
    "user-modify-private",
    "user-personalized",
    "user-read-birthdate",
    "user-read-currently-playing",
    "user-read-email",
    "user-read-play-history",
    "user-read-playback-position",
    "user-read-playback-state",
    "user-read-private",
    "user-read-recently-played",
    "user-top-read",
];

/// Device ID estable derivado del nombre del dispositivo (igual criterio que
/// librespot: el mismo nombre siempre da el mismo ID). Se usa tanto en el
/// anuncio de Spotify Connect como en la sesión, porque las credenciales
/// recibidas por zeroconf están ligadas a ese ID.
pub fn device_id(name: &str) -> String {
    let digest = Sha256::digest(name.as_bytes());
    digest.iter().take(20).map(|b| format!("{:02x}", b)).collect()
}

/// Esperar a que alguien elija este dispositivo desde la app de Spotify.
/// Bloqueante: llamar desde un hilo propio. Se corta si `cancel` pasa a true.
pub fn discovery_login(device_name: &str, cancel: Arc<AtomicBool>) -> Result<Credentials> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let device_name = device_name.to_string();

    rt.block_on(async move {
        let client_id = SessionConfig::default().client_id;
        let mut discovery = Discovery::builder(device_id(&device_name), client_id)
            .name(device_name.clone())
            .device_type(DeviceType::Computer)
            .launch()
            .map_err(|e| anyhow!("no se pudo iniciar Spotify Connect: {}", e))?;
        log::info!("Spotify Connect: anunciando '{}' en la red local", device_name);

        loop {
            tokio::select! {
                creds = discovery.next() => {
                    discovery.shutdown().await;
                    return match creds {
                        Some(c) => {
                            log::info!("Spotify Connect: credenciales recibidas");
                            Ok(c)
                        }
                        None => Err(anyhow!("Spotify Connect se detuvo (error de mDNS o del servidor)")),
                    };
                }
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if cancel.load(Ordering::Relaxed) {
                        discovery.shutdown().await;
                        bail!("cancelado");
                    }
                }
            }
        }
    })
}

/// Datos para iniciar el flujo OAuth: la URL a abrir y el verificador PKCE.
pub struct OAuthRequest {
    pub auth_url: String,
    verifier: String,
}

impl OAuthRequest {
    pub fn new() -> Result<Self> {
        let mut raw = [0u8; 48];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut raw))
            .context("no se pudo leer /dev/urandom")?;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let verifier = b64.encode(raw);
        let challenge = b64.encode(Sha256::digest(verifier.as_bytes()));

        let mut url = url::Url::parse("https://accounts.spotify.com/authorize")?;
        url.query_pairs_mut()
            .append_pair("client_id", CLIENT_ID)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &redirect_uri())
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge)
            .append_pair("scope", &OAUTH_SCOPES.join(" "));

        Ok(Self { auth_url: url.to_string(), verifier })
    }

    /// Intentar abrir la URL en el navegador (silencioso si no hay navegador).
    pub fn open_browser(&self) {
        let _ = std::process::Command::new("xdg-open")
            .arg(&self.auth_url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    /// Esperar el callback en 127.0.0.1:5588, canjear el código y devolver
    /// credenciales de librespot. Bloqueante: llamar desde un hilo propio.
    pub fn wait_for_credentials(self, cancel: Arc<AtomicBool>) -> Result<Credentials> {
        let code = wait_for_code(&cancel)?;
        let token = exchange_code(&code, &self.verifier)?;
        Ok(Credentials::with_access_token(token))
    }
}

fn redirect_uri() -> String {
    format!("http://127.0.0.1:{}/login", OAUTH_PORT)
}

/// Mini servidor HTTP que espera `GET /login?code=...`.
fn wait_for_code(cancel: &AtomicBool) -> Result<String> {
    let listener = TcpListener::bind(("127.0.0.1", OAUTH_PORT))
        .with_context(|| format!("no se pudo escuchar en 127.0.0.1:{}", OAUTH_PORT))?;
    listener.set_nonblocking(true)?;
    let start = Instant::now();

    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelado");
        }
        if start.elapsed() > OAUTH_TIMEOUT {
            bail!("tiempo de espera agotado");
        }
        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;

        let mut request_line = String::new();
        BufReader::new(&stream).read_line(&mut request_line)?;
        // "GET /login?code=XXX&state=YYY HTTP/1.1"
        let path = request_line.split_whitespace().nth(1).unwrap_or("");
        let url = url::Url::parse(&format!("http://127.0.0.1{}", path));
        let params: Vec<(String, String)> = url
            .map(|u| u.query_pairs().into_owned().collect())
            .unwrap_or_default();
        let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());

        let (body, result) = if let Some(code) = get("code") {
            ("Listo, ya pod&eacute;s volver a spoty-tui.", Some(Ok(code)))
        } else if let Some(err) = get("error") {
            ("Spotify rechaz&oacute; la autorizaci&oacute;n.", Some(Err(anyhow!("Spotify devolvió: {}", err))))
        } else {
            // favicon u otra petición: ignorar y seguir esperando
            ("", None)
        };

        let html = format!(
            "<!doctype html><meta charset=utf-8><title>spoty-tui</title><p style=\"font-family:sans-serif\">{}</p>",
            body
        );
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            html.len(),
            html
        );

        if let Some(r) = result {
            return r;
        }
    }
}

/// Canjear el código de autorización por un access token.
fn exchange_code(code: &str, verifier: &str) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct TokenResponse {
        access_token: String,
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let redirect = redirect_uri();
    rt.block_on(async {
        let resp = reqwest::Client::new()
            .post("https://accounts.spotify.com/api/token")
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect.as_str()),
                ("client_id", CLIENT_ID),
                ("code_verifier", verifier),
            ])
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            bail!("error al canjear el código ({}): {}", status, text);
        }
        let token: TokenResponse = serde_json::from_str(&text)?;
        Ok(token.access_token)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_is_stable_hex() {
        let a = device_id("spoty-tui");
        assert_eq!(a, device_id("spoty-tui"));
        assert_eq!(a.len(), 40);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn auth_url_has_pkce_and_redirect() {
        let req = OAuthRequest::new().unwrap();
        assert!(req.auth_url.contains("code_challenge_method=S256"));
        assert!(req.auth_url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A5588%2Flogin"));
    }
}
