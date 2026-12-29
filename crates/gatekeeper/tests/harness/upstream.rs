//! A model server that answers each request with the next [`Reply`] of its script.
//!
//! ```ignore
//! let upstream = Upstream::start().await;
//! let gate = gate();
//! let events = [("content-type", "text/event-stream")];
//! upstream.script(Reply::default().head(200, &events).send("data: 1\n\n").wait(&gate).send("data: 2\n\n"));
//! // ... a request to `upstream.address`, and the first event arrives
//! gate.add_permits(1);
//! ```

use std::{
    collections::VecDeque,
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
};

use bytes::Bytes;
use futures_util::stream;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt as _, StreamBody};
use hyper::{
    body::{Body, Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use tokio::{
    net::TcpListener,
    sync::Semaphore,
    task::{JoinSet, yield_now},
};
use tokio_util::task::AbortOnDropHandle;

/// Dropping it closes the port and every connection.
pub struct Upstream {
    pub address: SocketAddr,
    shared: Arc<Shared>,
    _task: AbortOnDropHandle<()>,
}

#[derive(Default)]
struct Shared {
    script: Mutex<VecDeque<Reply>>,
    lists: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<Seen>>,
    running: AtomicUsize,
}

/// A request as it arrived.
pub struct Seen {
    pub method: Method,
    pub uri: Uri,
    pub headers: HeaderMap,
    pub body: Bytes,
}

/// Each permit lets one [`Reply::wait`] pass.
pub type Gate = Arc<Semaphore>;

pub fn gate() -> Gate {
    Arc::new(Semaphore::new(0))
}

/// What happens to a request, step by step. The answer is complete after the last step.
#[derive(Default)]
#[must_use]
pub struct Reply(VecDeque<Step>);

enum Step {
    Head(StatusCode, HeaderMap),
    Send(Bytes),
    Wait(Gate),
    Disconnect,
}

impl Reply {
    fn then(mut self, step: Step) -> Self {
        self.0.push_back(step);
        self
    }

    /// Sends the status and headers. Comes before any [`Reply::send`].
    pub fn head(self, status: u16, headers: &[(&'static str, &str)]) -> Self {
        let headers = headers.iter().map(|&(name, value)| {
            let name = HeaderName::from_static(name);
            (name, HeaderValue::from_str(value).expect("a valid value"))
        });
        let status = StatusCode::from_u16(status).expect("a valid status");
        self.then(Step::Head(status, headers.collect()))
    }

    /// Sends a piece of the body at once.
    pub fn send(self, piece: impl Into<Bytes>) -> Self {
        self.then(Step::Send(piece.into()))
    }

    pub fn wait(self, gate: &Gate) -> Self {
        self.then(Step::Wait(Arc::clone(gate)))
    }

    /// Breaks the connection off.
    pub fn disconnect(self) -> Self {
        self.then(Step::Disconnect)
    }
}

impl Upstream {
    pub async fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let listener = listener.expect("a free port");
        let shared = Arc::default();
        Self {
            address: listener.local_addr().expect("bound"),
            _task: AbortOnDropHandle::new(tokio::spawn(accept(listener, Arc::clone(&shared)))),
            shared,
        }
    }

    /// Adds the reply to the next request that has none.
    pub fn script(&self, reply: Reply) {
        self.shared.script.lock().push_back(reply);
    }

    /// Adds the reply to the next request for the list of models. The server asks for it whenever it
    /// likes, so such a request takes no other reply, and without one of its own it gets an empty
    /// list and is not [seen](Self::take_seen).
    pub fn script_list(&self, reply: Reply) {
        self.shared.lists.lock().push_back(reply);
    }

    /// The requests since the last call, also those without a reply.
    pub fn take_seen(&self) -> Vec<Seen> {
        std::mem::take(&mut self.shared.seen.lock())
    }

    /// How many requests have no complete answer yet and a client that still waits for it.
    pub fn running(&self) -> usize {
        self.shared.running.load(SeqCst)
    }
}

async fn accept(listener: TcpListener, shared: Arc<Shared>) {
    let mut connections = JoinSet::new();
    loop {
        let (socket, _) = listener.accept().await.expect("accepts");
        let shared = Arc::clone(&shared);
        connections.spawn(async move {
            let service = service_fn(|request| answer(Arc::clone(&shared), request));
            // Fails when either side has disconnected.
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(socket), service)
                .await;
        });
    }
}

/// Counts a request until it is dropped.
struct Running(Arc<Shared>);

impl Running {
    fn new(shared: Arc<Shared>) -> Self {
        shared.running.fetch_add(1, SeqCst);
        Self(shared)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, SeqCst);
    }
}

/// An error closes the connection without an answer.
async fn answer(
    shared: Arc<Shared>,
    request: Request<Incoming>,
) -> io::Result<Response<impl Body<Data = Bytes, Error = io::Error>>> {
    let running = Running::new(shared);
    let (head, body) = request.into_parts();
    let body = body.collect().await.map_err(io::Error::other)?;
    let is_list = head.method == Method::GET && head.uri.path().ends_with("/models");
    let script = if is_list {
        &running.0.lists
    } else {
        &running.0.script
    };
    let reply = script.lock().pop_front();
    let missing = format!("no reply for {} {}", head.method, head.uri);
    if reply.is_some() || !is_list {
        running.0.seen.lock().push(Seen {
            method: head.method,
            uri: head.uri,
            headers: head.headers,
            body: body.to_bytes(),
        });
    }
    let empty = is_list.then(|| Reply::default().head(200, &[]).send(r#"{"data":[]}"#));
    let Reply(mut steps) = reply.or(empty).expect(&missing);

    let (status, headers) = loop {
        match steps.pop_front() {
            Some(Step::Head(status, headers)) => break (status, headers),
            Some(Step::Wait(gate)) => pass(&gate).await,
            Some(Step::Disconnect) => return Err(io::ErrorKind::ConnectionAborted.into()),
            Some(Step::Send(_)) | None => panic!("a reply needs a head before its body"),
        }
    };
    let pieces = stream::unfold((steps, running), |(mut steps, running)| async {
        let piece = loop {
            match steps.pop_front()? {
                Step::Send(piece) => break Ok(Frame::data(piece)),
                Step::Wait(gate) => pass(&gate).await,
                Step::Disconnect => {
                    // hyper sends what it has whenever the body makes it wait.
                    yield_now().await;
                    break Err(io::ErrorKind::ConnectionAborted.into());
                }
                Step::Head(..) => panic!("a reply has one head"),
            }
        };
        Some((piece, (steps, running)))
    });
    let mut response = Response::new(StreamBody::new(pieces));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    Ok(response)
}

async fn pass(gate: &Semaphore) {
    gate.acquire().await.expect("never closed").forget();
}
