//! Monthly limits as the API shows them: those of policies and those of assignments.

use gk_policy::{Counted, LimitsUse, MonthlyKind, MonthlyUse, Scope, is_reached};
use gk_proto::limits::{LimitKind, LimitState, MonthlyLimit, Source};
use jiff::Timestamp;
use serde_json::json;

use crate::{
    realm::Realm,
    state::AppState,
    store::{assignments::Assignment, monthly_use::scope_name},
};

/// What the tenant has used of an assignment. `provider` is the tenant's id of the provider: that of
/// the service would tell how many providers it has.
pub(super) fn used(
    assignment: &Assignment,
    provider: i64,
    state: &AppState,
    now: Timestamp,
) -> LimitsUse {
    let mut used = assignment.limits.describe(&state.counters, now);
    for limit in &mut used.monthly {
        limit.of = Counted::Assigned { provider };
    }
    used
}

/// The monthly limits of everything that is assigned to the tenant, whose mirrored providers are
/// `mirrored`: see [`Snapshot::mirrored`](crate::snapshot::Snapshot::mirrored).
pub(super) fn all_monthly_limits(
    mirrored: &[(i64, i64)],
    state: &AppState,
    now: Timestamp,
) -> Vec<MonthlyLimit> {
    let Realm::Tenant(tenant) = state.realm else {
        return Vec::new();
    };
    let globals = state.shared.globals.load();
    let mut limits = Vec::new();
    for &(service_id, id) in mirrored {
        if let Some(assignment) = globals.assignment(tenant, service_id) {
            let used = used(assignment, id, state, now);
            limits.extend(monthly_limits(assignment, &used.monthly));
        }
    }
    limits
}

/// The monthly limits of an assignment, of which the tenant has used `used`.
pub(super) fn monthly_limits(assignment: &Assignment, used: &[MonthlyUse]) -> Vec<MonthlyLimit> {
    let warn_percent = assignment.terms.warn_percent;
    used.iter()
        .map(|limit| monthly_limit(limit, assignment.provider.clone(), warn_percent))
        .collect()
}

/// `name` is that of the block or provider that sets the limit.
pub(super) fn monthly_limit(limit: &MonthlyUse, name: String, warn_percent: u8) -> MonthlyLimit {
    let kind = json!(limit.kind);
    let kind = kind.as_str().unwrap_or_default();
    let (id, source, shared) = match limit.of {
        Counted::Block { block, scope } => {
            let (holder, holder_id) = scope_name(scope);
            let id = format!("{block}:{holder}:{holder_id}:{kind}");
            (id, Source::Policy, matches!(scope, Scope::Group(_)))
        }
        Counted::Assigned { provider } => {
            let id = format!("assignment:{provider}:{kind}");
            (id, Source::Assignment, true)
        }
    };
    MonthlyLimit {
        id,
        source,
        name,
        kind: limit_kind(limit.kind),
        shared,
        limit: limit.kind.in_api_units(limit.limit),
        used: limit.kind.in_api_units(limit.used),
        month: limit.month.to_string(),
        resets_at: limit.resets.timestamp().as_millisecond(),
        warn_percent,
        state: if is_reached(limit.used, limit.limit, 100) {
            LimitState::UsedUp
        } else if is_reached(limit.used, limit.limit, warn_percent) {
            LimitState::Warning
        } else {
            LimitState::Ok
        },
    }
}

const fn limit_kind(kind: MonthlyKind) -> LimitKind {
    match kind {
        MonthlyKind::Budget => LimitKind::Budget,
        MonthlyKind::TokensIn => LimitKind::TokensIn,
        MonthlyKind::TokensOut => LimitKind::TokensOut,
    }
}
