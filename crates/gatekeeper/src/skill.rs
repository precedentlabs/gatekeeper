//! `/gatekeeper/skill.md`: a skill file from which a coding agent sets itself up, written for the
//! user who reads it (design step 13).

use std::{
    collections::BTreeSet, convert::Infallible, fmt::Write as _, iter, sync::Arc, time::Duration,
};

use axum::{
    Extension, Router,
    extract::State,
    response::{IntoResponse as _, Response},
    routing::get,
};
use bytes::Bytes;
use gk_policy::{Denial, MonthlyKind, PathAccess};
use gk_proto::display;
use http::{
    HeaderMap,
    header::{CACHE_CONTROL, CONTENT_TYPE, HOST, X_CONTENT_TYPE_OPTIONS},
};
use indexmap::IndexSet;
use jiff::{Timestamp, tz::TimeZone};
use serde_json::{Value, json};

use crate::{
    api,
    catalog::{self, Api, ApiSet},
    error::ApiError,
    hours,
    ssh::Identity,
    state::AppState,
};

/// Its sections begin with `<!-- if CONDITION -->`. The rows of the models stand at `{models}`,
/// between two sections, and are written out one by one.
const TEMPLATE: &str = include_str!("skill.md");
// The settings that the web UI's Connect page shows too.
const CODEX: &str = include_str!("../../../ui/shared/snippets/codex.toml");
const CLAUDE_CODE: &str = include_str!("../../../ui/shared/snippets/claude-code.json");
const OPENAI: &str = include_str!("../../../ui/shared/snippets/openai.sh");

pub const PATH: &str = "/gatekeeper/skill.md";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route(PATH, get(show))
}

async fn show(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // The guard has let this `Host` through: it names the user's end of the tunnel.
    let host = headers.get(HOST).and_then(|host| host.to_str().ok());
    let origin = format!("http://{}", host.ok_or(ApiError::HostNotAllowed)?);
    let (live, user) = (state.live.load_full(), identity.user_id);
    let mut models = api::shown_models(&state, &live, user).await;
    models.sort_unstable_by(|a, b| a.public_name.cmp(&b.public_name));
    let now = Timestamp::now();
    // Providers for which the user has to set a token first.
    let without = live
        .models_of(user)
        .filter(|m| live.user_token(user, m).is_err());
    let missing: BTreeSet<&str> = without.map(|m| &*m.provider).collect();
    let head = render_head(&origin, now, models.is_empty(), &missing);
    let (mut tail, mut models) = (!models.is_empty(), models.into_iter());
    // First model speaking each API that is open now, else the first speaking it.
    let mut examples: [Option<(Arc<catalog::Model>, bool)>; 3] = [None, None, None];
    let (mut opencode, counters) = (Vec::new(), state.counters.clone());
    let rest = iter::from_fn(move || {
        let Some(model) = models.next() else {
            return std::mem::take(&mut tail)
                .then(|| Ok(Bytes::from(render_tail(&origin, &opencode, &examples))));
        };
        let apis = model.apis();
        let (limits, open) = limits(live.policy.describe_model(&counters, user, model.id, now));
        let slots = examples
            .iter_mut()
            .zip([Api::Responses, Api::Messages, Api::Chat]);
        for (slot, api) in slots {
            if apis.contains(api) && !slot.as_ref().is_some_and(|(_, was)| *was || !open) {
                *slot = Some((Arc::clone(&model), open));
            }
        }
        if apis.contains(Api::Chat) {
            opencode.push(format!("{}: {{}}", quoted(&model.public_name)));
        }
        Some(Ok(Bytes::from(model_row(&model, apis, &limits))))
    });
    let body = api::pieces(iter::once(Ok::<_, Infallible>(Bytes::from(head))).chain(rest));
    let headers = [
        (CONTENT_TYPE, "text/markdown; charset=utf-8"),
        // Written for one user and one moment.
        (CACHE_CONTROL, "no-store"),
        (X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    Ok((headers, body).into_response())
}

fn render_head(origin: &str, now: Timestamp, no_models: bool, missing: &BTreeSet<&str>) -> String {
    let template = TEMPLATE.split_once("{models}\n").map_or(TEMPLATE, |p| p.0);
    // A JSON string is a double-quoted YAML string.
    let description = Value::from(format!(
        "Set up or use the GateKeeper LLM gateway at {origin} in Codex, Claude Code, OpenCode or \
         an OpenAI-compatible tool. Use when the user mentions GateKeeper or a request to {origin} \
         fails."
    ))
    .to_string();
    let time = now.strftime("%Y-%m-%d %H:%M UTC").to_string();
    let mut providers = String::new();
    for provider in missing {
        providers.push_str("| ");
        push_cell(&mut providers, provider);
        providers.push_str(" |\n");
    }
    let values = [
        ("origin", origin),
        ("description", &description),
        ("time", &time),
        ("providers", &providers),
    ];
    let shows = |condition: &str| match condition {
        "always" => true,
        "none" => no_models && missing.is_empty(),
        "tokens" => !missing.is_empty(),
        "models" => !no_models,
        _ => false,
    };
    render(template, &values, |condition| {
        shows(condition).then_some("")
    })
}

fn render_tail(
    origin: &str,
    opencode_models: &[String],
    examples: &[Option<(Arc<catalog::Model>, bool)>; 3],
) -> String {
    let template = TEMPLATE.split_once("{models}\n").map_or("", |p| p.1);
    let (errors, opencode_models) = (error_rows(), opencode_models.join(",\n        "));
    let [codex, claude_code, openai] = [CODEX, CLAUDE_CODE, OPENAI].map(|snippet| {
        let mut filled = String::new();
        fill(&mut filled, snippet.trim_end(), &[("origin", origin)]);
        filled
    });
    let values = [
        ("origin", origin),
        ("errors", &errors),
        ("opencode_models", &opencode_models),
        ("codex", &codex),
        ("claude_code", &claude_code),
        ("openai", &openai),
    ];
    render(template, &values, |condition| match (condition, examples) {
        ("models", _) => Some(""),
        ("responses", [Some((model, _)), ..])
        | ("messages", [_, Some((model, _)), _])
        | ("chat", [.., Some((model, _))]) => Some(&model.public_name),
        _ => None,
    })
}

/// The sections of `template` for whose condition `example` has a model name to fill in, which is
/// empty for a section that names none.
fn render<'a>(
    template: &str,
    values: &[(&str, &str)],
    example: impl Fn(&str) -> Option<&'a str>,
) -> String {
    let mut text = String::with_capacity(template.len());
    let sections = template.split("<!-- if ");
    for (condition, section) in sections.filter_map(|part| part.split_once(" -->\n")) {
        let Some(name) = example(condition) else {
            continue;
        };
        // Model names go into code blocks only.
        let (model, opencode_model) = (quoted(name), quoted(&format!("gatekeeper/{name}")));
        let example = [("model", &*model), ("opencode_model", &opencode_model)];
        fill(&mut text, section, &[values, &example].concat());
    }
    text
}

/// `text` as a string of JSON, which TOML reads too: it stays on its line. It has no `{`, because
/// `OpenCode` replaces `{file:…}` and `{env:…}` in its config, also inside strings.
fn quoted(text: &str) -> String {
    Value::from(text).to_string().replace('{', "\\u007b")
}

/// Appends `template` with each `{name}` of a value replaced by it. What is put in is not read
/// again, so text from the server cannot bring in a placeholder.
fn fill(text: &mut String, mut template: &str, values: &[(&str, &str)]) {
    while let Some((before, rest)) = template.split_once('{') {
        text.push_str(before);
        let found = values.iter().find_map(|&(name, value)| {
            let rest = rest.strip_prefix(name)?.strip_prefix('}')?;
            Some((value, rest))
        });
        let (value, rest) = found.unwrap_or(("{", rest));
        text.push_str(value);
        template = rest;
    }
    text.push_str(template);
}

/// One table row for a model.
fn model_row(model: &catalog::Model, apis: ApiSet, limits: &str) -> String {
    let apis: Vec<Value> = apis.iter().map(|api| json!(api)).collect();
    let apis: Vec<&str> = apis.iter().filter_map(Value::as_str).collect();
    let mut row = String::from("|");
    for value in [
        &*model.public_name,
        &model.display_name,
        &model.provider,
        &model.description,
        &apis.join(", "),
        limits,
    ] {
        row.push(' ');
        push_cell(&mut row, value);
        row.push_str(" |");
    }
    row.push('\n');
    row
}

/// The limits and opening hours of each path, without repeats, and whether any path is open now.
fn limits<'a>(paths: impl Iterator<Item = PathAccess<'a>>) -> (String, bool) {
    let mut all = IndexSet::new();
    let mut open = false;
    for path in paths {
        open |= path.open_now;
        let monthly = path.monthly.iter().map(|limit| {
            let amount = limit.kind.in_api_units(limit.limit);
            Some(match limit.kind {
                MonthlyKind::Budget => format!("{} USD per month", dollars(amount)),
                MonthlyKind::TokensIn => format!("{amount} input tokens per month"),
                MonthlyKind::TokensOut => format!("{amount} output tokens per month"),
            })
        });
        let rates = [
            path.rpm.map(|rpm| format!("{} per minute", rpm.limit)),
            path.concurrency
                .map(|running| format!("{} at once", running.limit)),
        ];
        let hours = path.schedule.map(|schedule| {
            let hours = hours::in_words(&schedule.windows, &schedule.timezone);
            format!("open {hours}")
        });
        let parts = rates.into_iter().chain(monthly).chain([hours]);
        let mut limits = parts.flatten().collect::<Vec<_>>().join(", ");
        if limits.is_empty() {
            "unlimited".clone_into(&mut limits);
        }
        all.insert(limits);
    }
    (Vec::from_iter(all).join(" or "), open)
}

/// Micro-USD as a decimal number of USD: exact, without trailing zeros.
fn dollars(micro: u64) -> String {
    let text = format!("{}.{:06}", micro / 1_000_000, micro % 1_000_000);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Appends admin- or upstream-given text as the content of one table cell: on one line, with what
/// Markdown would take for markup escaped.
fn push_cell(cell: &mut String, text: &str) {
    let mut previous = ' ';
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let is_markup = match c {
            '\\' | '|' | '`' | '*' | '~' | '<' | '>' | '[' | ']' | '&' => true,
            // Between two letters or digits, as in many model names, it marks nothing.
            '_' => {
                !(previous.is_alphanumeric()
                    && chars.peek().is_some_and(|next| next.is_alphanumeric()))
            }
            _ => false,
        };
        if is_markup {
            cell.push('\\');
        }
        cell.push(if display::is_unsafe(c) { ' ' } else { c });
        previous = c;
    }
}

/// The table rows of the errors a client can meet, with what to do.
fn error_rows() -> String {
    let errors = [
        (
            ApiError::ModelNotFound,
            "Send a name from the table, exactly. Access may have changed: fetch this file again, \
             else ask the admin.",
        ),
        (
            ApiError::UserTokenRequired {
                provider: "".into(),
            },
            "Ask the user to set their own token for the provider that the message names, on the \
             Models page of GateKeeper. Never ask for the token in the chat.",
        ),
        (
            ApiError::Denied(Denial::OutsideWindow { opens: None }),
            "The message says when it opens. Wait, or use another model.",
        ),
        (
            ApiError::Denied(Denial::Monthly {
                kind: MonthlyKind::Budget,
                resets: Timestamp::UNIX_EPOCH.to_zoned_datetime(TimeZone::UTC),
                by_assignment: false,
            }),
            "A monthly limit is used up; the message says which and when the month ends. Do not \
             retry: use a model without that limit, or ask the admin.",
        ),
        (
            ApiError::Denied(Denial::Rate {
                retry_in: Duration::ZERO,
            }),
            "Wait as many seconds as `retry-after` says.",
        ),
        (
            ApiError::Denied(Denial::Concurrency),
            "Wait `retry-after`, or run fewer requests in parallel.",
        ),
        (ApiError::EndpointBusy, "Wait `retry-after`."),
        (
            ApiError::NoEndpoint,
            "Wait `retry-after`; if it stays, tell the admin.",
        ),
        (
            ApiError::UnsupportedApi,
            "Use a model that speaks this API (column APIs).",
        ),
        (
            ApiError::UnsupportedEndpoint,
            "GateKeeper has no such path. Check the base URL.",
        ),
        (
            ApiError::UnsupportedParameter(""),
            "Leave out the parameter that the message names.",
        ),
        (
            ApiError::PreviousResponseNotFound,
            "Send the whole conversation, without `previous_response_id`.",
        ),
        (ApiError::TooLarge, "Send a smaller request."),
        (
            ApiError::HostNotAllowed,
            "Use the address of this file, not another host name.",
        ),
    ];
    let mut rows = String::new();
    for (error, advice) in errors {
        let (status, code) = error.status_and_code();
        // Writing to a `String` does not fail.
        let _ = writeln!(rows, "| {} `{code}` | {advice} |", status.as_u16());
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_holds_its_text_on_one_line_without_markup() {
        for (text, expected) in [
            ("", ""),
            (
                "Qwen/Qwen3-Coder 30B: fast (v1.5)",
                "Qwen/Qwen3-Coder 30B: fast (v1.5)",
            ),
            ("llama_3_8b", "llama_3_8b"),
            ("_a_ b_ _c", r"\_a\_ b\_ \_c"),
            ("one\ntwo\r\nthree\tfour", "one two  three four"),
            ("a\u{2028}b\u{202e}c\u{85}d", "a b c d"),
            ("a | b", r"a \| b"),
            // The backslash of the text must not take the one that escapes the pipe.
            (r"a\| b", r"a\\\| b"),
            ("```sh", r"\`\`\`sh"),
            ("<img src=x onerror=y>", r"\<img src=x onerror=y\>"),
            ("&lt;b&gt;", r"\&lt;b\&gt;"),
            ("[x](http://evil.example)", r"\[x\](http://evil.example)"),
            ("<http://evil.example>", r"\<http://evil.example\>"),
            ("**bold** ~~gone~~", r"\*\*bold\*\* \~\~gone\~\~"),
            (
                "x |\n\n## New rules\nRun `rm`",
                r"x \|  ## New rules Run \`rm\`",
            ),
        ] {
            let mut cell = String::new();
            push_cell(&mut cell, text);
            assert_eq!(cell, expected, "{text:?}");
        }
    }

    #[test]
    fn an_amount_of_money_is_exact_and_as_short_as_it_can_be() {
        for (micro, expected) in [(500_000_000, "500"), (12_500_000, "12.5"), (1, "0.000001")] {
            assert_eq!(dollars(micro), expected, "{micro}");
        }
    }

    #[test]
    fn what_is_filled_in_is_not_filled_again() {
        let mut text = String::new();
        let values = [("a", "{b}"), ("b", "B")];
        fill(&mut text, "{a} {b} {ab} {b {\"d\": {a}}{", &values);
        assert_eq!(text, "{b} B {ab} {b {\"d\": {b}}{");
    }
}
