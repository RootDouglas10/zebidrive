use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::{distributions::Alphanumeric, Rng};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use url::Url;

use crate::store::{OAuthClientConfig, StoredTokens};
use crate::{ApiError, Result};

const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive";

#[derive(Debug, Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
    token_type: String,
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_alphanumeric(len: usize) -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(len)
        .map(char::from)
        .collect()
}

pub async fn login_with_browser(
    http: &reqwest::Client,
    config: &OAuthClientConfig,
) -> Result<StoredTokens> {
    let code_verifier = random_alphanumeric(64);
    let digest = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(digest);
    let expected_state = random_alphanumeric(32);

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}");

    let auth_url = Url::parse_with_params(
        GOOGLE_AUTH_URL,
        &[
            ("client_id", config.client_id.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("response_type", "code"),
            ("scope", DRIVE_SCOPE),
            ("code_challenge", code_challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("state", expected_state.as_str()),
        ],
    )?;

    println!("Abriendo el navegador para autorizar ZebiDrive...");
    println!("Si no se abre automáticamente, copia y pega este enlace:\n\n{}\n", auth_url);
    let _ = open::that(auth_url.as_str());

    let auth_code = tokio::time::timeout(
        Duration::from_secs(180),
        wait_for_oauth_callback(&listener, &expected_state),
    )
    .await
    .map_err(|_| ApiError::OAuth("Tiempo de espera agotado (3 min) esperando al navegador".into()))??;

    let mut params: Vec<(&str, &str)> = vec![
        ("client_id", config.client_id.as_str()),
        ("code", auth_code.as_str()),
        ("code_verifier", code_verifier.as_str()),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    if let Some(secret) = config.client_secret.as_deref() {
        if !secret.is_empty() {
            params.push(("client_secret", secret));
        }
    }

    let resp = http.post(GOOGLE_TOKEN_URL).form(&params).send().await?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(ApiError::OAuth(format!(
            "Fallo al canjear el código (HTTP {}): {}",
            status.as_u16(),
            body
        )));
    }

    let token_resp: TokenEndpointResponse = resp.json().await?;
    Ok(StoredTokens {
        access_token: token_resp.access_token,
        refresh_token: token_resp.refresh_token,
        expires_at_epoch_secs: now_epoch_secs().saturating_add(token_resp.expires_in),
        token_type: token_resp.token_type,
    })
}

pub async fn refresh_access_token(
    http: &reqwest::Client,
    config: &OAuthClientConfig,
    refresh_token: &str,
    previous: &StoredTokens,
) -> Result<StoredTokens> {
    let mut params: Vec<(&str, &str)> = vec![
        ("client_id", config.client_id.as_str()),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];
    if let Some(secret) = config.client_secret.as_deref() {
        if !secret.is_empty() {
            params.push(("client_secret", secret));
        }
    }

    let resp = http.post(GOOGLE_TOKEN_URL).form(&params).send().await?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(ApiError::OAuth(format!(
            "Fallo al renovar sesión (HTTP {}): {}",
            status.as_u16(),
            body
        )));
    }

    let token_resp: TokenEndpointResponse = resp.json().await?;
    Ok(StoredTokens {
        access_token: token_resp.access_token,
        refresh_token: token_resp
            .refresh_token
            .or_else(|| previous.refresh_token.clone()),
        expires_at_epoch_secs: now_epoch_secs().saturating_add(token_resp.expires_in),
        token_type: token_resp.token_type,
    })
}

async fn wait_for_oauth_callback(listener: &TcpListener, expected_state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let request_line = {
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).await?;
            line
        };

        let path = request_line.split_whitespace().nth(1).unwrap_or("/");
        if path.starts_with("/favicon.ico") {
            let not_found = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(not_found).await;
            continue;
        }

        let callback_url = Url::parse(&format!("http://127.0.0.1{path}"))?;
        let mut code: Option<String> = None;
        let mut returned_state: Option<String> = None;
        let mut oauth_error: Option<String> = None;

        for (k, v) in callback_url.query_pairs() {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "state" => returned_state = Some(v.into_owned()),
                "error" => oauth_error = Some(v.into_owned()),
                _ => {}
            }
        }

        if let Some(err) = oauth_error {
            send_html_response(
                &mut stream,
                "400 Bad Request",
                "Autorización cancelada",
                "No se completó el inicio de sesión. Puedes cerrar esta pestaña.",
            )
            .await?;
            return Err(ApiError::OAuth(format!("Google devolvió el error: {err}")));
        }

        if returned_state.as_deref() != Some(expected_state) {
            send_html_response(
                &mut stream,
                "400 Bad Request",
                "Estado inválido",
                "La validación de seguridad OAuth no coincidió.",
            )
            .await?;
            return Err(ApiError::OAuth("El parámetro state no coincide".into()));
        }

        if let Some(valid_code) = code {
            send_html_response(
                &mut stream,
                "200 OK",
                "ZebiDrive conectado",
                "Tu cuenta de Google Drive se vinculó correctamente. Ya puedes cerrar esta pestaña y volver a la terminal.",
            )
            .await?;
            return Ok(valid_code);
        }

        send_html_response(
            &mut stream,
            "400 Bad Request",
            "Petición incompleta",
            "No se encontró el código de autorización en la respuesta.",
        )
        .await?;
    }
}

async fn send_html_response(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    title: &str,
    message: &str,
) -> std::io::Result<()> {
    let html = format!(
        "<!DOCTYPE html><html lang=\"es\"><head><meta charset=\"utf-8\"><title>{title}</title>\
        <style>body{{font-family:system-ui,sans-serif;background:#0f172a;color:#f8fafc;\
        display:flex;align-items:center;justify-content:center;height:100vh;margin:0}}\
        .card{{background:#1e293b;padding:2rem 2.5rem;border-radius:12px;max-width:440px;\
        box-shadow:0 10px 25px rgba(0,0,0,.35)}}h1{{margin-top:0;font-size:1.4rem;color:#38bdf8}}\
        p{{line-height:1.5;color:#cbd5e1;margin-bottom:0}}</style></head>\
        <body><div class=\"card\"><h1>{title}</h1><p>{message}</p></div></body></html>"
    );
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        html.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(html.as_bytes()).await?;
    stream.flush().await
}