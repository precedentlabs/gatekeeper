//! The only place where the client speaks HTTP: one request on a channel of its own.

use std::{net::Ipv4Addr, time::Duration};

use bytes::Bytes;
use gk_proto::display;
use http::{
    HeaderValue, Method, Request, StatusCode, Uri,
    header::{CONTENT_TYPE, HOST},
};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;

use crate::{ClientError, session::Session};

const REPLY_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REPLY_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
struct Refusal {
    error: RefusalDetail,
}

#[derive(Deserialize)]
struct RefusalDetail {
    code: String,
    message: String,
}

/// Sends `method path`, with `body` as JSON, to `host` in the server and decodes the answer of a
/// 200. The server's error answer is [`ClientError::Refused`], anything else that cannot be
/// decoded or shown [`ClientError::UnexpectedReply`].
///
/// A channel that the server opens only after the time limit stays open until `session` is
/// dropped.
pub(super) async fn exchange<T: DeserializeOwned>(
    session: &Session,
    host: &str,
    method: Method,
    path: &'static str,
    body: Option<&(impl Serialize + Sync)>,
) -> Result<T, ClientError> {
    let request = request(method, path, body);
    let answer = async {
        let channel = session.open(host, (Ipv4Addr::LOCALHOST, 0).into()).await?;
        let (mut sender, connection) =
            http1::handshake(TokioIo::new(channel.into_stream())).await?;
        let _connection = AbortOnDropHandle::new(tokio::spawn(connection));

        let (head, body) = sender.send_request(request).await?.into_parts();
        let body = Limited::new(body, MAX_REPLY_BYTES)
            .collect()
            .await
            .map_err(|_| ClientError::UnexpectedReply)?
            .to_bytes();
        if head.status == StatusCode::OK {
            return serde_json::from_slice(&body).map_err(|_| ClientError::UnexpectedReply);
        }
        match serde_json::from_slice(&body) {
            Ok(Refusal {
                error: RefusalDetail { code, message },
            }) if !message.contains(display::is_unsafe) => {
                Err(ClientError::Refused { code, message })
            }
            _ => Err(ClientError::UnexpectedReply),
        }
    };
    timeout(REPLY_TIMEOUT, answer)
        .await
        .map_err(|_| ClientError::Timeout)?
}

#[expect(
    clippy::expect_used,
    reason = "the bodies are structs of numbers and strings, which always serialise"
)]
fn request(
    method: Method,
    path: &'static str,
    body: Option<&impl Serialize>,
) -> Request<Full<Bytes>> {
    let json =
        body.map(|body| serde_json::to_vec(body).expect("numbers and strings always serialise"));
    let is_json = json.is_some();
    let mut request = Request::new(Full::new(json.map_or_else(Bytes::new, Bytes::from)));
    *request.method_mut() = method;
    *request.uri_mut() = Uri::from_static(path);
    // The server's guard admits local names only.
    let headers = request.headers_mut();
    headers.insert(HOST, HeaderValue::from_static("localhost"));
    if is_json {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_request_with_a_body_says_that_it_is_json() {
        for (method, body, content_type, sent) in [
            (
                Method::POST,
                Some([7, 8]),
                Some("application/json"),
                "[7,8]",
            ),
            (Method::GET, None, None, ""),
        ] {
            let case = method.to_string();
            let request = request(method, "/path", body.as_ref());
            assert_eq!(request.method().as_str(), case);
            assert_eq!(request.uri(), "/path", "{case}");
            assert_eq!(request.headers()[HOST], "localhost", "{case}");
            let header = request.headers().get(CONTENT_TYPE);
            assert_eq!(
                header.map(HeaderValue::as_bytes),
                content_type.map(str::as_bytes),
                "{case}"
            );
            let body = request.into_body().collect().await.expect("in memory");
            assert_eq!(body.to_bytes(), sent, "{case}");
        }
    }
}
