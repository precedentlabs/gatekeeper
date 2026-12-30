//! `/service/invoices` and `/service/usage`: what the tenants used of the service's models.

use std::sync::Arc;

use axum::{Json, Router, extract::State, response::Response, routing::get};
use gk_policy::Month;
use gk_proto::username::is_valid_slug;
use serde::Deserialize;

use super::QueryString;
use crate::{
    api::{attachment, csv::push_line, usage},
    error::ApiError,
    state::AppState,
    store::{
        ledger::{self, Group, InvoiceRow},
        tenants::SLUG_RULE,
        usage_report::{Bucket, Range, Step},
    },
};

/// The numbers are whole ones, so the cost is in nano-USD: where `.` separates thousands, as in
/// German, a spreadsheet reads a cost of `2.216` dollars as 2216.
const CSV_COLUMNS: [&str; 13] = [
    "month",
    "tenant_id",
    "tenant",
    "name",
    "provider",
    "model",
    "requests",
    "estimated",
    "tok_in",
    "tok_cache_read",
    "tok_cache_write",
    "tok_out",
    "cost_nusd",
];

#[derive(Deserialize)]
struct Invoiced {
    /// As `2027-01`.
    month: String,
    /// The slug; without it those of all.
    tenant: Option<String>,
}

#[derive(Deserialize)]
struct Reported {
    from: i64,
    to: i64,
    group_by: Group,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/invoices", get(show))
        .route("/invoices.csv", get(download))
        .route("/usage", get(report))
}

impl Invoiced {
    /// The month, if the slug is valid too: both become part of a file name.
    fn month(&self) -> Result<Month, ApiError> {
        if self
            .tenant
            .as_deref()
            .is_some_and(|slug| !is_valid_slug(slug))
        {
            return Err(ApiError::InvalidRequest(SLUG_RULE));
        }
        let month = self.month.parse();
        month.map_err(|_| ApiError::InvalidRequest("A month is written like 2027-01."))
    }
}

async fn invoices(
    state: &AppState,
    month: Month,
    tenant: Option<String>,
) -> Result<Vec<InvoiceRow>, ApiError> {
    usage::read(state, move |conn| {
        Ok(ledger::invoices(conn, month, tenant.as_deref())?)
    })
    .await
}

async fn show(
    State(state): State<Arc<AppState>>,
    QueryString(asked): QueryString<Invoiced>,
) -> Result<Json<Vec<InvoiceRow>>, ApiError> {
    let month = asked.month()?;
    invoices(&state, month, asked.tenant).await.map(Json)
}

async fn download(
    State(state): State<Arc<AppState>>,
    QueryString(asked): QueryString<Invoiced>,
) -> Result<Response, ApiError> {
    let month = asked.month()?;
    let mut name = format!("invoices-{month}");
    if let Some(slug) = &asked.tenant {
        name.extend(["-", slug]);
    }
    let mut csv = String::new();
    push_line(&mut csv, CSV_COLUMNS);
    let rows = invoices(&state, month, asked.tenant).await?;
    let month = month.to_string();
    for row in rows {
        let amounts = [
            row.requests,
            row.estimated,
            row.tok_in,
            row.tok_cache_read,
            row.tok_cache_write,
            row.tok_out,
            row.cost_nusd,
        ];
        let (id, amounts) = (row.tenant_id.to_string(), amounts.map(|n| n.to_string()));
        let texts = [
            &month,
            &id,
            &row.tenant,
            &row.name,
            &row.provider,
            &row.model,
        ];
        let cells = texts.into_iter().chain(&amounts);
        push_line(&mut csv, cells.map(String::as_str));
    }
    Ok(attachment(
        "text/csv; charset=utf-8",
        &format!(r#"attachment; filename="{name}.csv""#),
        csv,
    ))
}

/// By day of the server's time zone.
async fn report(
    State(state): State<Arc<AppState>>,
    QueryString(Reported { from, to, group_by }): QueryString<Reported>,
) -> Result<Json<Vec<Bucket>>, ApiError> {
    let range = Range {
        from,
        to,
        bucket: Step::Day,
    };
    let zone = state.shared.zone.clone();
    usage::read(&state, move |conn| {
        ledger::report(conn, &zone, &range, group_by)
    })
    .await
    .map(Json)
}
