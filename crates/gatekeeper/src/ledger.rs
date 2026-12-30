//! What the tenants use of the service's models, on its way to the service's database, where
//! invoices come from. Amounts stay in memory until they are written, and each is written once.

use std::{
    mem,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use jiff::tz::TimeZone;
use parking_lot::Mutex;
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{
    db::{DATABASE_WITHIN, Db},
    realm::Realm,
    state::AsyncLock,
    store::{
        ledger::{self, Batch, Key, Used},
        usage::{COUNT_TOKENS, Completion},
    },
};

/// How long to wait after a write that failed.
pub(crate) const RETRY: Duration = Duration::from_secs(1);

pub struct Ledger {
    /// The service's.
    db: Arc<Db>,
    /// The server's, in which its days begin.
    zone: TimeZone,
    /// What is not written yet: at most one entry per tenant, model and day.
    pending: Mutex<Batch>,
    added: Notify,
    /// Held until a batch is written or pending again, so that whoever has it knows of all others.
    writing: AsyncLock,
    is_failing: AtomicBool,
    /// Of the last write, as logged; empty if it succeeded.
    error: Mutex<String>,
}

impl Ledger {
    pub fn new(db: Arc<Db>, zone: TimeZone) -> Self {
        Self {
            db,
            zone,
            pending: Mutex::default(),
            added: Notify::new(),
            writing: AsyncLock::default(),
            is_failing: AtomicBool::new(false),
            error: Mutex::default(),
        }
    }

    /// Whether a request to a global model may begin: not while what others have used cannot be
    /// written.
    pub fn is_writable(&self) -> bool {
        !self.is_failing.load(Relaxed)
    }

    /// Adds a request to a global model at its end, to the day on which it was let through. As in
    /// usage reports, a call that only counts tokens is no request to a model.
    pub fn add(&self, completion: &Completion) {
        let (Realm::Tenant(tenant), Some(global)) =
            (completion.identity.realm, &completion.model.global)
        else {
            return;
        };
        if completion.api == COUNT_TOKENS {
            return;
        }
        let key = Key {
            tenant,
            day: self.zone.to_datetime(completion.ts).date(),
            provider: global.provider_id,
            model: global.model_id,
        };
        let used = Used {
            model: Arc::clone(&completion.model),
            amounts: ledger::amounts(completion),
        };
        add(&mut self.pending.lock(), key, used);
        self.added.notify_one();
    }

    /// Writes everything that was added before. Returns whether it is written; if not, it is
    /// pending again. It must not be dropped before it is done: what it writes would be lost if that
    /// fails.
    pub(crate) async fn flush(&self) -> bool {
        let _turn = self.writing.lock().await;
        let batch = Arc::new(mem::take(&mut *self.pending.lock()));
        if batch.is_empty() {
            return true;
        }
        let written = Arc::clone(&batch);
        let mut write = pin!(self.db.write(move |t| ledger::add(t, &written)));
        let result = if let Ok(result) = timeout(DATABASE_WITHIN, &mut write).await {
            result
        } else {
            if self.is_writable() {
                self.fail("the database is busy");
            }
            write.await
        };
        if let Err(error) = result {
            let mut pending = self.pending.lock();
            for (key, used) in &*batch {
                add(&mut pending, *key, used.clone());
            }
            drop(pending);
            let error = error.to_string();
            let is_known = *self.error.lock() == error;
            if !is_known {
                self.fail(&error);
                *self.error.lock() = error;
            }
            return false;
        }
        self.error.lock().clear();
        if self.is_failing.swap(false, Relaxed) {
            tracing::info!("the ledger can be written again");
        }
        true
    }

    fn fail(&self, error: &str) {
        self.is_failing.store(true, Relaxed);
        tracing::error!(
            error,
            "the ledger cannot be written, global models are refused until it can"
        );
    }

    /// Writes what is added, until `stop`. Like [`Self::flush`] it must not be dropped.
    pub async fn run(&self, stop: CancellationToken) {
        while !stop.is_cancelled() {
            if self.flush().await {
                stop.run_until_cancelled(self.added.notified()).await;
            } else {
                stop.run_until_cancelled(sleep(RETRY)).await;
            }
        }
        // What was added during the last write: [`Self::finish`] may come much later.
        self.flush().await;
    }

    /// Writes the rest after [`Self::run`], once nothing is added any more, or logs what is lost.
    pub async fn finish(&self) {
        if self.flush().await {
            return;
        }
        for (key, Used { model, amounts }) in &*self.pending.lock() {
            let [
                requests,
                estimated,
                tok_in,
                tok_cache_read,
                tok_cache_write,
                tok_out,
                cost_nusd,
            ] = amounts;
            tracing::error!(
                tenant = key.tenant,
                day = %key.day,
                provider_id = key.provider,
                provider = &*model.provider,
                model_id = key.model,
                model = &*model.public_name,
                requests,
                estimated,
                tok_in,
                tok_cache_read,
                tok_cache_write,
                tok_out,
                cost_nusd,
                "what a tenant used of a global model is lost"
            );
        }
    }
}

fn add(batch: &mut Batch, key: Key, used: Used) {
    if let Some(sum) = batch.get_mut(&key) {
        for (sum, amount) in sum.amounts.iter_mut().zip(used.amounts) {
            *sum = sum.saturating_add(amount);
        }
    } else {
        batch.insert(key, used);
    }
}

#[cfg(test)]
mod tests {
    use gk_policy::Month;
    use jiff::Timestamp;

    use super::*;
    use crate::{
        prices::Usage,
        server::testing::{self, Log, pass, until},
        state::AppState,
        store::{
            assignments,
            ledger::Group,
            testing::write,
            usage::testing::completion,
            usage_report::{Range, Step},
        },
    };

    const ZONE: &str = "Asia/Tokyo";

    /// A new service with the tenant `acme`.
    fn service(dir: &tempfile::TempDir) -> Arc<AppState> {
        let mut config = testing::config(dir);
        ZONE.clone_into(&mut config.timezone);
        testing::states_with(config).0
    }

    /// A request of acme to a global model, let through at this time.
    fn request(time: &str, output: u64) -> Completion {
        let own = completion();
        let model = own
            .model
            .assigned([5, 6], &assignments::testing::unlimited(5));
        Completion {
            ts: time.parse().expect("a time"),
            model: Arc::new(model),
            duration: Duration::from_hours(2),
            usage: Usage {
                output,
                ..Usage::default()
            },
            ..own
        }
    }

    /// `<requests> <output tokens>` of the only line of each month's invoice.
    async fn invoiced<const N: usize>(ledger: &Ledger, months: [&str; N]) -> [Option<String>; N] {
        let months = months.map(|month| month.parse::<Month>().expect("a month"));
        let read = ledger.db.read(move |conn| -> rusqlite::Result<_> {
            let mut lines = months.map(|_| None);
            for (line, month) in lines.iter_mut().zip(months) {
                let rows = ledger::invoices(conn, month, None)?;
                assert!(rows.len() <= 1, "{month}");
                *line = rows
                    .first()
                    .map(|r| format!("{} {}", r.requests, r.tok_out));
            }
            Ok(lines)
        });
        read.await.expect("a valid query")
    }

    #[tokio::test]
    async fn a_request_counts_on_the_day_it_began_in_the_timezone_of_the_server() {
        let dir = tempfile::tempdir().expect("temp dir");
        let service = service(&dir);
        let ledger = &service.shared.ledger;
        // Midnight in Tokyo is 15:00 UTC. Each runs for 2 hours, the first two into February.
        for (time, output) in [
            ("2027-01-31T14:59:59Z", 1),
            ("2027-01-31T14:00:00Z", 2),
            ("2027-01-31T15:00:00Z", 4),
            ("2027-02-01T14:59:59Z", 8),
        ] {
            ledger.add(&request(time, output));
        }
        ledger.add(&completion()); // of an own model
        let counting = Completion {
            api: COUNT_TOKENS,
            ..request("2027-01-31T14:00:00Z", 0)
        };
        ledger.add(&counting);
        ledger.finish().await;
        let months = invoiced(ledger, ["2026-12", "2027-01", "2027-02"]).await;
        let line = |line: &str| Some(line.to_owned());
        assert_eq!(months, [None, line("2 3"), line("2 12")]);

        // From within the first day to within the second one.
        let millis = |time: &str| time.parse::<Timestamp>().expect("a time").as_millisecond();
        let range = Range {
            from: millis("2027-01-31T14:59:00Z"),
            to: millis("2027-01-31T15:01:00Z"),
            bucket: Step::Day,
        };
        let zone = ledger.zone.clone();
        let read = move |conn: &_| ledger::report(conn, &zone, &range, Group::Tenant);
        let days = ledger.db.read(read).await.expect("a valid range");
        let days: Vec<_> = days
            .iter()
            .map(|day| (day.ts, day.key.as_deref(), day.requests, day.tok_out))
            .collect();
        let starts = ["2027-01-30T15:00:00Z", "2027-01-31T15:00:00Z"].map(millis);
        let expected = [
            (starts[0], Some("acme"), 2, 3),
            (starts[1], Some("acme"), 2, 12),
        ];
        assert_eq!(days, expected);
    }

    #[tokio::test]
    async fn a_database_that_hangs_refuses_requests_until_it_has_written_each_amount_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let service = service(&dir);
        let ledger = &service.shared.ledger;
        let stop = CancellationToken::new();
        let (release, is_released) = std::sync::mpsc::channel::<()>();
        ledger.db.write_detached("a test", move |_| {
            let _ = is_released.recv();
            Ok(())
        });
        let requests = async {
            ledger.add(&request("2027-01-05T00:00:00Z", u64::MAX));
            until(|| ledger.pending.lock().is_empty()).await;
            assert!(ledger.is_writable(), "it has just begun to write");
            pass(DATABASE_WITHIN).await;
            until(|| !ledger.is_writable()).await;
            // Of a request that was running already.
            ledger.add(&request("2027-01-05T00:00:00Z", 1));
            drop(release);
            stop.cancel();
        };
        tokio::join!(ledger.run(stop.clone()), requests);
        // The second one was added during the last write.
        assert!(ledger.pending.lock().is_empty(), "written before it ends");
        ledger.finish().await;
        assert!(ledger.is_writable());
        // Tokens are whatever the upstream says; the sum stops at the largest number.
        let expected = Some(format!("2 {}", i64::MAX));
        assert_eq!(invoiced(ledger, ["2027-01"]).await, [expected]);
    }

    #[tokio::test]
    async fn the_log_names_each_cause_of_a_failure_once_and_every_amount_that_is_lost() {
        const FULL: &str = "CREATE TRIGGER full BEFORE INSERT ON ledger \
                            BEGIN SELECT RAISE(ABORT, 'the disk is full'); END";
        let dir = tempfile::tempdir().expect("temp dir");
        let service = service(&dir);
        let ledger = &service.shared.ledger;
        let (log, _guard) = Log::capture();
        let lines = |text: &str| log.text().lines().filter(|l| l.contains(text)).count();
        let causes = || ["the database is busy", "the disk is full"].map(lines);

        let (release, is_released) = std::sync::mpsc::channel::<()>();
        ledger.db.write_detached("a test", move |t| {
            let _ = is_released.recv();
            t.execute_batch(FULL)
        });
        ledger.add(&request("2027-01-05T00:00:00Z", 1));
        let slow = async {
            until(|| ledger.pending.lock().is_empty()).await;
            pass(DATABASE_WITHIN).await;
            until(|| !ledger.is_writable()).await;
            drop(release);
        };
        assert!(!tokio::join!(ledger.flush(), slow).0);
        assert_eq!(causes(), [1, 1]);
        assert!(!ledger.flush().await);
        assert_eq!(causes(), [1, 1], "the same again");

        let repair = |t: &rusqlite::Transaction<'_>| Ok(t.execute_batch("DROP TRIGGER full")?);
        write(&ledger.db, repair).await.expect("a trigger");
        assert!(ledger.flush().await && ledger.is_writable());
        let fail = |t: &rusqlite::Transaction<'_>| Ok(t.execute_batch(FULL)?);
        write(&ledger.db, fail).await.expect("no trigger");
        let lost = Completion {
            usage: Usage {
                input_uncached: 11,
                cache_read: 12,
                cache_write: 13,
                output: 14,
            },
            cost_nusd: 15,
            estimated: true,
            ..request("2027-01-05T00:00:00Z", 0)
        };
        ledger.add(&lost);
        ledger.finish().await;
        assert_eq!(causes(), [1, 2], "it had worked meanwhile");
        let row = "tenant=1 day=2027-01-05 provider_id=5 provider=\"p\" model_id=4 model=\"m\" \
                   requests=1 estimated=1 tok_in=11 tok_cache_read=12 tok_cache_write=13 \
                   tok_out=14 cost_nusd=15";
        assert_eq!(lines(row), 1, "{}", log.text());
    }
}
