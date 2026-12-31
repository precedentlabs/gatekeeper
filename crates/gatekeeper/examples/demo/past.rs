//! What the people of a made-up organization have done with `GateKeeper` so far.

use std::{sync::Arc, time::Duration};

use anyhow::Context as _;
use gatekeeper::{
    catalog::{Catalog, Model},
    prices::Usage,
    realm::Realm,
    ssh::Identity,
    store::{monthly_use::Charged, usage::Completion},
};
use http::HeaderValue;
use jiff::{SignedDuration, Timestamp, ToSpan as _, civil::Weekday, tz::TimeZone};
use rand::{RngExt as _, rngs::StdRng, seq::IndexedRandom as _};

use crate::seed::{TIMEZONE, Who};

const DAYS: i32 = 31;

/// A connection of someone.
pub struct Shift<'a> {
    pub who: &'a Who,
    pub from: Timestamp,
    to: Timestamp,
}

/// Everyone's connections until `now`, oldest first.
pub fn shifts<'a>(
    rng: &mut StdRng,
    now: Timestamp,
    people: &'a [Who],
) -> anyhow::Result<Vec<Shift<'a>>> {
    let zone = TimeZone::get(TIMEZONE)?;
    let today = now.to_zoned_datetime(zone.clone()).date();
    let mut shifts = Vec::new();
    for back in 0..=DAYS {
        let day = today.checked_sub(back.days())?;
        let is_weekend = matches!(day.weekday(), Weekday::Saturday | Weekday::Sunday);
        let midnight = day.to_zoned_datetime(zone.clone())?.timestamp();
        for who in people {
            // Minutes after midnight.
            let (works, from, to) = if who.group.is_none() {
                (1.0, 22 * 60 + 2, 29 * 60)
            } else if who.is_admin {
                (0.4, 10 * 60, 11 * 60)
            } else {
                (0.92, 7 * 60 + 30, 17 * 60)
            };
            let works = if is_weekend && who.group.is_some() {
                0.07
            } else {
                works
            };
            let is_there = rng.random_bool(works);
            let from = midnight + minutes(from + rng.random_range(0..100));
            let to = midnight + minutes(to + rng.random_range(0..100));
            if is_there && from < now {
                shifts.push(Shift { who, from, to });
            }
        }
    }
    shifts.sort_by_key(|shift| shift.from);
    Ok(shifts)
}

const fn minutes(count: i64) -> SignedDuration {
    SignedDuration::from_mins(count)
}

/// The requests of these connections, oldest first.
pub fn usage(
    rng: &mut StdRng,
    now: Timestamp,
    shifts: &[Shift<'_>],
    (realm, catalog): (Realm, &Catalog),
) -> anyhow::Result<Vec<Completion>> {
    let mut completions = Vec::new();
    for shift in shifts {
        let requests = shift.who.requests * rng.random_range(50..150) / 100;
        for _ in 0..requests {
            let length = shift.to.duration_since(shift.from).as_millis();
            let after = rng.random_range(0..i64::try_from(length)?);
            let ts = shift.from + SignedDuration::from_millis(after);
            if ts < now {
                let name = favourites(shift.who.group)
                    .choose(rng)
                    .context("no models")?;
                let model = catalog.by_name(name).context("an unknown model")?;
                completions.push(completion(rng, (realm, shift), ts, model)?);
            }
        }
    }
    completions.sort_by_key(|completion| completion.ts);
    Ok(completions)
}

/// The models of a group; those used more are there more often.
fn favourites(group: Option<&str>) -> &'static [&'static str] {
    match group {
        Some("Engineering") => &[
            "claude-sonnet-4-5",
            "claude-sonnet-4-5",
            "claude-sonnet-4-5",
            "qwen3-coder",
            "qwen3-coder",
            "claude-haiku-4-5",
        ],
        Some("Research") => &[
            "gpt-5",
            "gpt-5",
            "claude-sonnet-4-5",
            "gpt-oss-120b",
            "text-embedding-3-large",
        ],
        Some("Marketing") => &["gpt-5-mini", "mistral-small"],
        Some("Teachers" | "Course") => &["glm-4.6", "glm-4.6", "mistral-small"],
        Some(_) => &["gpt-5-mini"],
        None => &["qwen3-coder"],
    }
}

fn completion(
    rng: &mut StdRng,
    (realm, shift): (Realm, &Shift<'_>),
    ts: Timestamp,
    model: &Arc<Model>,
) -> anyhow::Result<Completion> {
    let who = shift.who;
    let route = model
        .routes
        .choose_weighted(rng, |route| route.endpoint.weight)?;
    let (api, user_agent) = match &*model.public_name {
        name if name.starts_with("claude") => ("messages", "claude-cli/2.0.14 (external, cli)"),
        "gpt-5" => ("responses", "codex_cli_rs/0.46.0"),
        "text-embedding-3-large" => ("embeddings", "OpenAI/Python 1.109.1"),
        _ => ("chat", "OpenAI/Python 1.109.1"),
    };
    let mut usage = match (who.group, api) {
        (_, "embeddings") => Usage {
            input_uncached: rng.random_range(2_000..30_000),
            ..Usage::default()
        },
        (Some("Engineering"), _) => Usage {
            input_uncached: rng.random_range(300..5_000),
            cache_read: rng.random_range(8_000..90_000),
            cache_write: if api == "messages" {
                rng.random_range(500..6_000)
            } else {
                0
            },
            output: rng.random_range(100..2_600),
        },
        _ => Usage {
            input_uncached: rng.random_range(400..3_000),
            cache_read: rng.random_range(0..4_000),
            cache_write: 0,
            output: rng.random_range(80..900),
        },
    };
    let (status, error_code) = match rng.random_range(0..200) {
        0..3 => (499, Some("client_closed")),
        3..5 => (429, Some("upstream_error")),
        5 => (503, Some("no_endpoint_available")),
        _ => (200, None),
    };
    if status == 429 || status == 503 {
        usage = Usage::default();
    }
    let is_busy = route.endpoint.max_running.is_some() && rng.random_bool(0.15);
    let queued = Duration::from_millis(if is_busy {
        rng.random_range(50..4_000)
    } else {
        0
    });
    let ttfb = queued + Duration::from_millis(rng.random_range(180..1_900));
    Ok(Completion {
        ts,
        identity: Identity {
            realm,
            user_id: who.user_id,
            username: who.username.into(),
            key_id: who.key_id,
            key_fingerprint: Arc::clone(&who.fingerprint),
            is_admin_key: false,
            conn_id: Who::conn_id(shift.from),
            ip: who.ip,
            ip_str: who.ip.to_string().into(),
        },
        model: Arc::clone(model),
        endpoint: Some(Arc::clone(&route.endpoint)),
        api,
        status,
        error_code,
        queued,
        duration: ttfb + Duration::from_millis(12 * usage.output),
        ttfb: Some(ttfb),
        usage,
        cost_nusd: model.prices.cost_nusd(&usage),
        estimated: status == 499,
        user_agent: Some(HeaderValue::from_static(user_agent)),
        bytes_in: 4 * (usage.input_uncached + usage.cache_read + usage.cache_write),
        bytes_out: 40 * usage.output,
        charged: Charged::default(),
    })
}
