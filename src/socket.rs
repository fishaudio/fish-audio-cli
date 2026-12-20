use crate::auth;
use anyhow::{Context, Result};
use reqwest_websocket::{RequestBuilderExt, WebSocket};
use std::time::Duration;

pub(crate) async fn connect(
    issuer: &str,
    path: &str,
    bearer: &str,
    model: &str,
    operation: &str,
) -> Result<WebSocket> {
    // reqwest handles the same proxy discovery and native trust roots as the HTTP endpoints.
    let client = reqwest::Client::builder()
        .user_agent(auth::user_agent())
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()?;
    let response = client
        .get(format!("{issuer}{path}"))
        .bearer_auth(bearer)
        .header("model", model)
        .timeout(Duration::from_secs(30))
        .upgrade()
        .send()
        .await
        .map_err(|e| {
            let reason = if matches!(&e, reqwest_websocket::Error::Reqwest(err) if err.is_timeout())
            {
                "connection timed out"
            } else if matches!(&e, reqwest_websocket::Error::Reqwest(err) if err.is_connect()) {
                "connection failed (check DNS, TLS, or proxy settings)"
            } else {
                "connection closed before the handshake completed"
            };
            crate::failure(
                "websocket_connect_failed",
                5,
                &format!("{operation}: {reason}."),
            )
        })?;
    let status = response.status();
    if status != reqwest::StatusCode::SWITCHING_PROTOCOLS {
        let (code, exit) = match status.as_u16() {
            401 | 403 => ("authorization_failed", 3),
            402 => ("insufficient_credit", 4),
            429 | 500..=599 => ("service_unavailable", 5),
            _ => ("request_failed", 1),
        };
        let meta = auth::extract_headers(response.headers());
        let mut raw = response.into_inner();
        let mut body = Vec::new();
        while body.len() < 16 * 1024 {
            match raw.chunk().await {
                Ok(Some(chunk)) => {
                    let take = (16 * 1024 - body.len()).min(chunk.len());
                    body.extend_from_slice(&chunk[..take]);
                }
                _ => break,
            }
        }
        let mut message = format!("{operation} handshake: HTTP {status}.");
        if let Some(detail) = auth::extract_body_detail(&body) {
            message.push(' ');
            message.push_str(&detail);
            if !detail.ends_with(['.', '!', '?']) {
                message.push('.');
            }
        }
        if matches!(status.as_u16(), 401 | 403)
            && let Some(scope) = &meta.required_scope
        {
            message.push_str(&format!(" Required scope: {scope}."));
        }
        if (status.is_server_error() || status.as_u16() == 429)
            && let Some(retry_after) = &meta.retry_after
        {
            message.push_str(&format!(" Retry-After: {retry_after}."));
        }
        if let Some(id) = &meta.request_id {
            message.push_str(&format!(" Request ID {id}."));
        }
        return Err(meta.failure(code, exit, message, status.as_u16(), Vec::new()));
    }
    let socket = response
        .into_websocket()
        .await
        .with_context(|| format!("Invalid {operation} handshake."))?;
    crate::update::notice::record_response();
    Ok(socket)
}

#[cfg(test)]
#[tokio::test]
async fn websocket_handshake_uses_the_same_client_identity() {
    for (path, model, label) in [
        ("/v1/tts/live", "s3-pro", "TTS"),
        ("/v1/asr/realtime", "transcribe-stream-2", "ASR"),
    ] {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", server.server_addr());
        let listener =
            std::thread::spawn(move || {
                let req = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                crate::assert_api_agent(&req);
                assert_eq!(req.url(), path);
                assert!(
                    req.headers()
                        .iter()
                        .any(|h| h.field.equiv("model") && h.value.as_str() == model)
                );
                assert!(req.headers().iter().any(|h| h.field.equiv("Upgrade")
                    && h.value.as_str().eq_ignore_ascii_case("websocket")));
                req.respond(tiny_http::Response::empty(401)).unwrap();
            });
        let err = connect(&issuer, path, "fixture", model, label)
            .await
            .err()
            .unwrap();
        assert_eq!(
            err.downcast_ref::<crate::Failure>().unwrap().0,
            "authorization_failed"
        );
        listener.join().unwrap();
    }
}
