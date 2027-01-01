//! A model server over HTTP/1 and HTTP/2, near and far.

use std::{
    convert::Infallible,
    io::{self, Write as _},
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use futures_util::stream;
use http_body_util::{BodyExt as _, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    Request, Response, StatusCode,
    body::{Frame, Incoming},
    header::CONTENT_TYPE,
    server::conn::{http1, http2},
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rand::{SeedableRng as _, rngs::StdRng};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::{Instant, sleep_until},
};

use crate::{Answer, load::words};

/// One way.
const DISTANCE: Duration = Duration::from_millis(50);

type Body = UnsyncBoxBody<Bytes, Infallible>;

/// What each model answers, in pieces.
struct Answers(Vec<(Answer, Arc<[Bytes]>)>);

/// Prints the addresses of HTTP/1, HTTP/2 and the same two from afar, and runs until it is killed.
pub async fn serve() -> anyhow::Result<()> {
    let answers = Arc::new(Answers::new());
    let mut near = Vec::new();
    for is_http2 in [false, true] {
        let (listener, address) = listen().await?;
        near.push(address);
        // Detached, as all tasks here: they end with the process.
        tokio::spawn(accept(listener, is_http2, Arc::clone(&answers)));
    }
    let mut all = near.clone();
    for target in near {
        let (listener, address) = listen().await?;
        all.push(address);
        tokio::spawn(relay(listener, target));
    }
    let all: Vec<_> = all.iter().map(SocketAddr::to_string).collect();
    writeln!(io::stdout(), "{}", all.join(" "))?;
    std::future::pending().await
}

async fn listen() -> anyhow::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    Ok((listener, address))
}

async fn accept(listener: TcpListener, is_http2: bool, answers: Arc<Answers>) -> io::Result<()> {
    loop {
        let (socket, _) = listener.accept().await?;
        socket.set_nodelay(true)?;
        let answers = Arc::clone(&answers);
        let service = service_fn(move |request| answer(request, Arc::clone(&answers)));
        let socket = TokioIo::new(socket);
        tokio::spawn(async move {
            // It ends with an error when the gateway closes the connection.
            if is_http2 {
                let http = http2::Builder::new(TokioExecutor::new());
                _ = http.serve_connection(socket, service).await;
            } else {
                _ = http1::Builder::new()
                    .serve_connection(socket, service)
                    .await;
            }
        });
    }
}

/// Reads the whole body first, as a model server does.
async fn answer(
    request: Request<Incoming>,
    answers: Arc<Answers>,
) -> Result<Response<Body>, hyper::Error> {
    let mut body = request.into_body();
    let mut start = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame?.into_data()
            && start.len() < 100
        {
            start.extend_from_slice(&data);
        }
    }
    let Some((answer, pieces)) = answers.to(&start) else {
        let mut response =
            Response::new(Full::new(Bytes::from_static(b"unknown model")).boxed_unsync());
        *response.status_mut() = StatusCode::BAD_REQUEST;
        return Ok(response);
    };
    let content_type = if answer.is_stream() {
        "text/event-stream"
    } else {
        "application/json"
    };
    let body = if let [whole] = &*pieces {
        Full::new(whole.clone()).boxed_unsync()
    } else {
        let pieces = (0..pieces.len()).map(move |index| Ok(Frame::data(pieces[index].clone())));
        UnsyncBoxBody::new(StreamBody::new(stream::iter(pieces)))
    };
    let mut response = Response::new(body);
    let content_type = hyper::header::HeaderValue::from_static(content_type);
    response.headers_mut().insert(CONTENT_TYPE, content_type);
    Ok(response)
}

impl Answers {
    fn new() -> Self {
        let mut rng = StdRng::seed_from_u64(7);
        let usage = json!({ "prompt_tokens": 100, "completion_tokens": 50, "total_tokens": 150 });
        let mut whole = |size, has_null_error| {
            let message = json!({ "role": "assistant", "content": words(&mut rng, size) });
            let choice = json!({ "index": 0, "message": message, "finish_reason": "stop" });
            let mut answer = json!({ "id": "chatcmpl-bench", "object": "chat.completion", "created": 0,
                "model": "bench", "choices": [choice], "usage": usage });
            if has_null_error {
                answer["error"] = Value::Null;
            }
            Arc::from([Bytes::from(answer.to_string())])
        };
        let (short, prose_error, large) = (
            whole(20, false),
            whole(16_000, true),
            whole(10_000_000, false),
        );
        let event = |choices: Value, usage: &Value| {
            let event = json!({ "id": "chatcmpl-bench", "object": "chat.completion.chunk",
                "created": 1_767_225_600, "model": "bench", "choices": choices, "usage": usage });
            Bytes::from(format!("data: {event}\n\n"))
        };
        let mut events = |count| -> Arc<[Bytes]> {
            let texts = (0..count).map(|_| {
                let delta = json!({ "content": words(&mut rng, 24) });
                let choice = json!({ "index": 0, "delta": delta, "finish_reason": null });
                event(json!([choice]), &Value::Null)
            });
            let end = [event(json!([]), &usage), "data: [DONE]\n\n".into()];
            texts.chain(end).collect()
        };
        Self(vec![
            (Answer::Short, short),
            (Answer::ProseError, prose_error),
            (Answer::Events, events(20)),
            (Answer::Stream, events(1_000)),
            (Answer::Large, large),
        ])
    }

    /// The model comes first in the bodies of this bench.
    fn to(&self, start: &[u8]) -> Option<(Answer, Arc<[Bytes]>)> {
        let is_asked = |(answer, _): &&(Answer, _)| {
            let model = format!(r#""model":"{}""#, answer.model());
            start
                .windows(model.len())
                .any(|part| part == model.as_bytes())
        };
        let (answer, pieces) = self.0.iter().find(is_asked)?;
        Some((*answer, Arc::clone(pieces)))
    }
}

/// Passes on what it gets after the time of the way.
async fn relay(listener: TcpListener, target: SocketAddr) -> io::Result<()> {
    loop {
        let (near, _) = listener.accept().await?;
        let far = TcpStream::connect(target).await?;
        for socket in [&near, &far] {
            socket.set_nodelay(true)?;
        }
        let ((near_read, near_write), (far_read, far_write)) =
            (near.into_split(), far.into_split());
        tokio::spawn(delay(near_read, far_write));
        tokio::spawn(delay(far_read, near_write));
    }
}

async fn delay(mut from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin + Send + 'static) {
    // Enough for all that the two ends send without an answer.
    let (sender, mut on_its_way) = mpsc::channel::<(Instant, Bytes)>(4096);
    tokio::spawn(async move {
        while let Some((at, bytes)) = on_its_way.recv().await {
            sleep_until(at).await;
            if to.write_all(&bytes).await.is_err() {
                return;
            }
        }
        _ = to.shutdown().await;
    });
    let mut buffer = vec![0; 256 << 10];
    while let Ok(read @ 1..) = from.read(&mut buffer).await {
        let bytes = Bytes::copy_from_slice(&buffer[..read]);
        let arrival = Instant::now() + DISTANCE;
        if sender.send((arrival, bytes)).await.is_err() {
            return;
        }
    }
}
