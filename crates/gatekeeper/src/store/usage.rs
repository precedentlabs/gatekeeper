//! Records of finished requests.

use std::{sync::Arc, time::Duration};

use http::HeaderValue;
use jiff::Timestamp;
use rusqlite::{Statement, Transaction, named_params};

use super::monthly_use::{self, Additions, Charged};
use crate::{
    audit,
    catalog::{Endpoint, Model},
    prices::Usage,
    ssh::Identity,
};

/// The `api` of a call that only counts tokens. Usage reports leave these out.
pub const COUNT_TOKENS: &str = "count_tokens";

const INSERT: &str = "INSERT INTO usage (ts, user_id, username, key_id, model_id, model_name, \
    provider_name, endpoint_id, endpoint_name, api, status, error_code, queued_ms, duration_ms, \
    ttfb_ms, tok_in, tok_cache_read, tok_cache_write, tok_out, cost_nusd, estimated, conn_id, ip, \
    user_agent, bytes_in, bytes_out, global) \
    VALUES (:ts, :user_id, :username, :key_id, :model_id, :model_name, :provider_name, \
    :endpoint_id, :endpoint_name, :api, :status, :error_code, :queued_ms, :duration_ms, :ttfb_ms, \
    :tok_in, :tok_cache_read, :tok_cache_write, :tok_out, :cost_nusd, :estimated, :conn_id, :ip, \
    :user_agent, :bytes_in, :bytes_out, :global)";

/// A request that was let through, at its end.
pub struct Completion {
    /// When it was let through.
    pub ts: Timestamp,
    pub identity: Identity,
    pub model: Arc<Model>,
    /// The one that was asked last, if any.
    pub endpoint: Option<Arc<Endpoint>>,
    pub api: &'static str,
    /// What the client got; 499 if it left before the end.
    pub status: u16,
    pub error_code: Option<&'static str>,
    /// Waiting for a free endpoint; part of the other two times.
    pub queued: Duration,
    pub duration: Duration,
    /// Until the first byte of the answer's body.
    pub ttfb: Option<Duration>,
    pub usage: Usage,
    pub cost_nusd: i64,
    pub estimated: bool,
    pub user_agent: Option<HeaderValue>,
    /// Of the bodies.
    pub bytes_in: u64,
    pub bytes_out: u64,
    /// What it counted toward the monthly limits.
    pub charged: Charged,
}

pub fn insert(transaction: &Transaction<'_>, completions: &[Completion]) -> rusqlite::Result<()> {
    let mut statement = transaction.prepare_cached(INSERT)?;
    let mut additions = Additions::default();
    for completion in completions {
        insert_one(&mut statement, completion)?;
        additions.add(&completion.charged);
        monthly_use::audit_crossed(transaction, completion)?;
    }
    additions.write(transaction)
}

fn insert_one(statement: &mut Statement<'_>, completion: &Completion) -> rusqlite::Result<()> {
    let Completion {
        identity,
        model,
        endpoint,
        usage,
        ..
    } = completion;
    let is_global = model.global.is_some();
    // The tenant may not know which endpoints the service has.
    let endpoint = endpoint.as_deref().filter(|_| !is_global);
    let user_agent = completion.user_agent.as_ref();
    let user_agent =
        user_agent.map(|value| audit::clean(&String::from_utf8_lossy(value.as_bytes())));
    statement.execute(named_params! {
        ":ts": completion.ts.as_millisecond(),
        ":user_id": identity.user_id,
        ":username": identity.username,
        ":key_id": identity.key_id,
        ":model_id": model.id,
        ":model_name": model.public_name,
        ":provider_name": model.provider,
        ":endpoint_id": endpoint.map(|endpoint| endpoint.id),
        ":endpoint_name": endpoint.map(|endpoint| &endpoint.name),
        ":api": completion.api,
        ":status": completion.status,
        ":error_code": completion.error_code,
        ":queued_ms": millis(completion.queued),
        ":duration_ms": millis(completion.duration),
        ":ttfb_ms": completion.ttfb.map(millis),
        ":tok_in": saturated(usage.input_uncached),
        ":tok_cache_read": saturated(usage.cache_read),
        ":tok_cache_write": saturated(usage.cache_write),
        ":tok_out": saturated(usage.output),
        ":cost_nusd": completion.cost_nusd,
        ":estimated": completion.estimated,
        ":conn_id": saturated(identity.conn_id),
        ":ip": &*identity.ip_str,
        ":user_agent": user_agent,
        ":bytes_in": saturated(completion.bytes_in),
        ":bytes_out": saturated(completion.bytes_out),
        ":global": is_global,
    })?;
    Ok(())
}

/// Token counts are whatever the upstream says, and SQLite has no unsigned numbers.
pub(super) fn saturated(count: u64) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use crate::{prices::Prices, realm::Realm, store::testing::NOW};

    /// A chat request of bob that no endpoint was asked for.
    pub fn completion() -> Completion {
        Completion {
            ts: NOW,
            identity: Identity {
                realm: Realm::Tenant(1),
                user_id: 1,
                username: "bob".into(),
                key_id: 2,
                key_fingerprint: "SHA512:x".into(),
                is_admin_key: false,
                conn_id: 3,
                ip: [192, 0, 2, 1].into(),
                ip_str: "192.0.2.1".into(),
            },
            model: Arc::new(Model {
                id: 4,
                provider_id: 5,
                public_name: "m".into(),
                display_name: "".into(),
                description: "".into(),
                provider: "p".into(),
                per_user_token: false,
                prices: Prices::default(),
                routes: Arc::default(),
                global: None,
            }),
            endpoint: None,
            api: "chat",
            status: 200,
            error_code: None,
            queued: Duration::ZERO,
            duration: Duration::ZERO,
            ttfb: None,
            usage: Usage::default(),
            cost_nusd: 0,
            estimated: false,
            user_agent: None,
            bytes_in: 6,
            bytes_out: 7,
            charged: Charged::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{
        audit::Stream,
        testing::{open, write},
    };

    #[tokio::test]
    async fn values_from_outside_do_not_lose_or_disguise_the_record() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let user_agent = [b"a\xe2\x80\xae\xff".as_slice(), &[b'x'; 300]].concat();
        let completion = Completion {
            duration: Duration::MAX,
            usage: Usage {
                input_uncached: u64::MAX,
                ..Usage::default()
            },
            cost_nusd: i64::MAX,
            user_agent: Some(HeaderValue::from_bytes(&user_agent).expect("a valid value")),
            ..testing::completion()
        };
        let mut ipv6 = testing::completion();
        ipv6.identity.ip = std::net::IpAddr::V6("2001:db8::1".parse().expect("IPv6"));
        ipv6.identity.ip_str = "2001:db8::1".into();
        let lines = write(&db, move |t| {
            insert(t, &[completion, ipv6])?;
            Ok(Stream::Usage
                .lines_after(t, None, 0)?
                .expect("two records")
                .lines)
        });
        let lines = lines.await.expect("stored");
        let mut rows = lines
            .split(|&b| b == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice::<serde_json::Value>(line).expect("JSON"));
        let first = rows.next().expect("first record");
        let second = rows.next().expect("second record");
        assert!(rows.next().is_none(), "exactly two records");
        for field in ["tok_in", "duration_ms", "cost_nusd"] {
            assert_eq!(first[field], i64::MAX, "{field}");
        }
        let expected = format!("a\\u{{202e}}\u{fffd}{}", "x".repeat(197));
        assert_eq!(first["user_agent"], expected);
        assert_eq!(first["ip"], "192.0.2.1");
        assert_eq!(second["ip"], "2001:db8::1");
    }
}
