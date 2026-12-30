//! A model server that knows the models of the demo and always answers the same, except in the
//! folder `litellm`, which wants a user's token.

use std::net::{Ipv4Addr, SocketAddr};

use anyhow::Context as _;
use axum::{
    Json, Router,
    extract::Path,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use http::{
    StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// The folder of each endpoint below the server's address, and its models.
const MODELS: [(&str, &[&str]); 6] = [
    (
        "openai",
        &[
            "gpt-5",
            "gpt-5-mini",
            "gpt-5-nano",
            "text-embedding-3-large",
        ],
    ),
    ("anthropic", &["claude-haiku-4-5", "claude-sonnet-4-5"]),
    ("gpu-01", &["openai/gpt-oss-120b", "Qwen/Qwen3-Coder"]),
    ("gpu-02", &["Qwen/Qwen3-Coder"]),
    ("cloud-01", &["mistralai/Mistral-Small", "zai-org/GLM-4.6"]),
    // Only for the browser test of per-user tokens.
    ("litellm", &["team-small"]),
];

const TEXT: &str = "This answer comes from the model server of the demo.";

#[derive(Deserialize)]
struct Request {
    model: String,
    #[serde(default)]
    stream: bool,
}

/// Runs until the process ends.
pub async fn start(port: u16) -> anyhow::Result<SocketAddr> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await;
    let listener = listener.context("starting the model server")?;
    let address = listener.local_addr()?;
    let routes = Router::new()
        .route("/{endpoint}/v1/models", get(models))
        .route("/{endpoint}/v1/chat/completions", post(chat))
        .route("/{endpoint}/v1/responses", post(responses))
        .route("/{endpoint}/v1/messages", post(messages))
        .route("/{endpoint}/v1/embeddings", post(embeddings))
        .layer(middleware::from_fn(virtual_keys));
    // Detached: the demo ends with its process.
    tokio::spawn(async move { axum::serve(listener, routes).await });
    Ok(address)
}

/// The folder `litellm` answers only to the token of one user, as a `LiteLLM` with virtual keys does.
async fn virtual_keys(request: axum::extract::Request, next: Next) -> Response {
    let token = request.headers().get(AUTHORIZATION);
    if request.uri().path().starts_with("/litellm/")
        && token.is_none_or(|token| token != "Bearer sk-demo-user")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

async fn models(Path(endpoint): Path<String>) -> Json<Value> {
    let names = MODELS.iter().find(|(folder, _)| *folder == endpoint);
    let names = names.map_or(&[][..], |(_, names)| names);
    let data: Vec<Value> = names.iter().map(|name| json!({ "id": name })).collect();
    Json(json!({ "object": "list", "data": data }))
}

/// Server-sent events, all at once.
fn events(events: &[Value], end: &str) -> Response {
    let events = events.iter().map(|event| {
        let name = event["type"].as_str();
        let name = name.map_or_else(String::new, |name| format!("event: {name}\n"));
        format!("{name}data: {event}\n\n")
    });
    let body = events.collect::<String>() + end;
    ([(CONTENT_TYPE, "text/event-stream")], body).into_response()
}

async fn chat(Json(Request { model, stream }): Json<Request>) -> Response {
    let usage = json!({ "prompt_tokens": 1200, "completion_tokens": 60, "total_tokens": 1260,
        "prompt_tokens_details": { "cached_tokens": 800 } });
    let message = json!({ "role": "assistant", "content": TEXT });
    let mut answer = json!({ "id": "chatcmpl-demo", "created": 0, "model": model });
    if !stream {
        answer["object"] = "chat.completion".into();
        answer["choices"] = json!([{ "index": 0, "message": message, "finish_reason": "stop" }]);
        answer["usage"] = usage;
        return Json(answer).into_response();
    }
    answer["object"] = "chat.completion.chunk".into();
    let (mut text, mut end) = (answer.clone(), answer);
    text["choices"] = json!([{ "index": 0, "delta": message, "finish_reason": "stop" }]);
    end["choices"] = json!([]);
    end["usage"] = usage;
    events(&[text, end], "data: [DONE]\n\n")
}

async fn responses(Json(Request { model, stream }): Json<Request>) -> Response {
    let content = json!([{ "type": "output_text", "text": TEXT, "annotations": [] }]);
    let item = json!({ "type": "message", "id": "msg_demo", "role": "assistant",
        "status": "completed", "content": content });
    let answer = json!({ "id": "resp_demo", "object": "response", "created_at": 0, "model": model,
        "status": "completed", "output": [item],
        "usage": { "input_tokens": 1200, "output_tokens": 60, "total_tokens": 1260,
            "input_tokens_details": { "cached_tokens": 800 } } });
    if !stream {
        return Json(answer).into_response();
    }
    let place = json!({ "item_id": "msg_demo", "output_index": 0, "content_index": 0 });
    let mut delta = place;
    delta["type"] = "response.output_text.delta".into();
    delta["delta"] = TEXT.into();
    let started = json!({ "type": "response.created",
        "response": { "id": "resp_demo", "status": "in_progress", "output": [] } });
    let added = json!({ "type": "response.output_item.added", "output_index": 0,
        "item": { "type": "message", "id": "msg_demo", "role": "assistant", "content": [] } });
    let done = json!({ "type": "response.output_item.done", "output_index": 0, "item": item });
    let completed = json!({ "type": "response.completed", "response": answer });
    events(&[started, added, delta, done, completed], "")
}

async fn messages(Json(Request { model, stream }): Json<Request>) -> Response {
    let mut answer = json!({ "id": "msg_demo", "type": "message", "role": "assistant",
        "model": model, "content": [{ "type": "text", "text": TEXT }], "stop_reason": "end_turn",
        "stop_sequence": null, "usage": { "input_tokens": 400, "cache_read_input_tokens": 800,
            "cache_creation_input_tokens": 0, "output_tokens": 60 } });
    if !stream {
        return Json(answer).into_response();
    }
    answer["content"] = json!([]);
    answer["stop_reason"] = Value::Null;
    events(
        &[
            json!({ "type": "message_start", "message": answer }),
            json!({ "type": "content_block_start", "index": 0,
                "content_block": { "type": "text", "text": "" } }),
            json!({ "type": "content_block_delta", "index": 0,
                "delta": { "type": "text_delta", "text": TEXT } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_delta", "usage": { "output_tokens": 60 },
                "delta": { "stop_reason": "end_turn", "stop_sequence": null } }),
            json!({ "type": "message_stop" }),
        ],
        "",
    )
}

async fn embeddings(Json(Request { model, .. }): Json<Request>) -> Json<Value> {
    let embedding = json!({ "object": "embedding", "index": 0, "embedding": [0.6, 0.8] });
    Json(
        json!({ "object": "list", "model": model, "data": [embedding],
        "usage": { "prompt_tokens": 1200, "total_tokens": 1200 } }),
    )
}
